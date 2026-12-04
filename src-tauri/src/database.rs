//! SQLite persistence layer for RSS-DecisionRanking4Science with memory of active and archived entries.

use crate::config_toml::{apply_toml_import, ImportApplyOptions};
use crate::sqlite_conn::{SqlParam, SqliteConn};
use crate::text_query::{
    evaluate_text_query_on_entry, is_text_query_type, is_valid_query_type,
    normalize_query_type_alias, validate_text_query_by_type,
};
use crate::version_manager::{
    create_versioned_backup, find_best_recovery_toml, inspect_existing_db,
    write_rolling_toml_snapshot, ExistingDbState, UpgradeReport, APP_VERSION, SCHEMA_VERSION,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

pub const DEFAULT_ARCHIVE_RETENTION_DAYS: i64 = 30;
pub const CURRENT_ENRICHER_VERSION: i64 = 3;

pub fn utc_now_iso() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

fn val_i64(row: &HashMap<String, Value>, key: &str) -> i64 {
    row.get(key).and_then(|v| v.as_i64()).unwrap_or(0)
}

fn val_f64(row: &HashMap<String, Value>, key: &str, default: f64) -> f64 {
    row.get(key)
        .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)))
        .unwrap_or(default)
}

fn val_str(row: &HashMap<String, Value>, key: &str) -> String {
    row.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn val_opt_str(row: &HashMap<String, Value>, key: &str) -> Option<String> {
    row.get(key).and_then(|v| {
        if v.is_null() {
            None
        } else {
            v.as_str().map(|s| s.to_string())
        }
    })
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[derive(Debug, Clone)]
pub struct ResolvedRankingSpec {
    pub ranking_id: Option<i64>,
    pub force_all: bool,
    pub meta: Value,
    pub available_rankings: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct ResolvedEntrySelection {
    pub matched_ids: Vec<i64>,
    pub matched_entries: Vec<Value>,
    pub not_found: Vec<String>,
}

#[derive(Clone)]
pub struct Database {
    db_path: Arc<RwLock<PathBuf>>,
    last_upgrade: Arc<RwLock<UpgradeReport>>,
    readonly: bool,
}

impl Database {
    pub fn new(db_path: impl AsRef<Path>, seed_defaults: bool) -> Result<Self, String> {
        Self::new_with_version(db_path, APP_VERSION, seed_defaults)
    }

    pub fn new_with_version(
        db_path: impl AsRef<Path>,
        app_version: &str,
        seed_defaults: bool,
    ) -> Result<Self, String> {
        let path_buf = db_path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let db = Self {
            db_path: Arc::new(RwLock::new(path_buf)),
            last_upgrade: Arc::new(RwLock::new(UpgradeReport::fresh(app_version))),
            readonly: false,
        };
        db.open_and_upgrade_or_recover(app_version, seed_defaults)?;
        Ok(db)
    }

    /// Opens an existing SQLite database strictly in read-only mode without creating directories,
    /// running `PRAGMA journal_mode=WAL`, mutating schema, or writing rolling TOML snapshots.
    pub fn open_readonly(db_path: impl AsRef<Path>) -> Result<Self, String> {
        let path_buf = db_path.as_ref().to_path_buf();
        let conn = SqliteConn::open_readonly(&path_buf)?;
        // Verify core tables exist so empty/uninitialized files report a clear diagnostic
        let master = conn.query_rows("SELECT name FROM sqlite_master WHERE type = 'table'", &[])?;
        let names: HashSet<String> = master.iter().map(|r| val_str(r, "name")).collect();
        for req_tbl in ["settings", "feeds", "queries", "entries", "entry_scores"] {
            if !names.contains(req_tbl) {
                return Err(format!(
                    "SQLite database at '{}' is missing required table '{}'. Run a write-capable command or open the desktop app once outside any read-only sandbox to initialize the database.",
                    path_buf.display(),
                    req_tbl
                ));
            }
        }
        drop(conn);
        Ok(Self {
            db_path: Arc::new(RwLock::new(path_buf)),
            last_upgrade: Arc::new(RwLock::new(UpgradeReport::fresh(APP_VERSION))),
            readonly: true,
        })
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly
    }

    pub fn set_db_path(
        &self,
        new_path: impl AsRef<Path>,
        seed_defaults: bool,
    ) -> Result<(), String> {
        self.set_db_path_with_version(new_path, APP_VERSION, seed_defaults)
    }

    pub fn set_db_path_with_version(
        &self,
        new_path: impl AsRef<Path>,
        app_version: &str,
        seed_defaults: bool,
    ) -> Result<(), String> {
        let path_buf = new_path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut g) = self.db_path.write() {
            *g = path_buf;
        }
        self.open_and_upgrade_or_recover(app_version, seed_defaults)
    }

    pub fn get_last_upgrade_report(&self) -> UpgradeReport {
        self.last_upgrade
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| UpgradeReport::fresh(APP_VERSION))
    }

    fn open_and_upgrade_or_recover(
        &self,
        app_version: &str,
        seed_defaults: bool,
    ) -> Result<(), String> {
        let path_buf = self.get_db_path();
        let data_dir = path_buf
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));

        let mut report = UpgradeReport::fresh(app_version);
        let mut inline_toml: Option<String> = None;
        let mut preserved_settings: HashMap<String, String> = HashMap::new();
        let mut pre_feeds_count = 0usize;
        let mut pre_rules_count = 0usize;
        let mut needs_initial_rolling_toml = false;
        let mut backup_created_already = false;

        match inspect_existing_db(&path_buf) {
            ExistingDbState::MissingOrEmpty => {}
            ExistingDbState::Readable {
                detected_version,
                had_explicit_version,
                preserved_settings: ps,
                toml_snapshot,
                feeds_count,
                rules_count,
            } => {
                inline_toml = toml_snapshot;
                preserved_settings = ps;
                pre_feeds_count = feeds_count;
                pre_rules_count = rules_count;

                if detected_version != app_version {
                    if let Ok((bdir, toml_p)) = create_versioned_backup(
                        &data_dir,
                        &path_buf,
                        &detected_version,
                        app_version,
                        inline_toml.as_deref(),
                        feeds_count,
                        rules_count,
                        &preserved_settings,
                        "version_upgrade",
                    ) {
                        backup_created_already = true;
                        report.upgraded = true;
                        report.previous_version = Some(detected_version.clone());
                        report.backup_dir = Some(bdir.to_string_lossy().to_string());
                        report.toml_backup_path = toml_p.map(|p| p.to_string_lossy().to_string());
                        report.feeds_preserved = feeds_count;
                        report.rules_preserved = rules_count;
                        report.message = Some(format!(
                            "Upgraded data folder from v{} to v{} (backup saved in {}).",
                            detected_version.trim_start_matches('v'),
                            app_version.trim_start_matches('v'),
                            bdir.display()
                        ));
                    }
                } else if !had_explicit_version && (feeds_count > 0 || rules_count > 0) {
                    needs_initial_rolling_toml = true;
                }
            }
            ExistingDbState::CorruptOrUnreadable { .. } => {
                if let Ok((bdir, toml_p)) = create_versioned_backup(
                    &data_dir,
                    &path_buf,
                    "corrupt",
                    app_version,
                    None,
                    0,
                    0,
                    &preserved_settings,
                    "corrupt_db_backup",
                ) {
                    backup_created_already = true;
                    report.backup_dir = Some(bdir.to_string_lossy().to_string());
                    report.toml_backup_path = toml_p.map(|p| p.to_string_lossy().to_string());
                }
            }
        }

        match self.init_schema_and_verify() {
            Ok(()) => {
                let _ = self.prune_old_archived_entries(DEFAULT_ARCHIVE_RETENTION_DAYS, None);
                if seed_defaults {
                    self.seed_if_empty()?;
                }
            }
            Err(schema_err) => {
                // Before attempting file removal + TOML recovery, verify that `data_dir` and `path_buf`
                // are actually writable at the OS level (i.e. NOT a read-only sandbox mount, missing/inaccessible
                // path, or active file lock). Corrupt SQLite files ARE writable at the OS level (`file is not a database`),
                // whereas read-only mounts / permission errors fail OS write probes!
                let dir_writable = std::fs::metadata(&data_dir)
                    .map(|m| m.is_dir() && !m.permissions().readonly())
                    .unwrap_or(false)
                    && {
                        let probe = data_dir
                            .join(format!(".rss_dr4s_recovery_probe_{}", std::process::id()));
                        match std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&probe)
                        {
                            Ok(_) => {
                                let _ = std::fs::remove_file(&probe);
                                true
                            }
                            Err(_) => false,
                        }
                    };
                let db_file_writable = if path_buf.exists() {
                    std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&path_buf)
                        .is_ok()
                } else {
                    dir_writable
                };
                let is_busy_lock = {
                    let lower = schema_err.to_lowercase();
                    lower.contains("database is locked")
                        || lower.contains("database table is locked")
                };

                if !dir_writable || !db_file_writable || is_busy_lock {
                    return Err(schema_err);
                }

                // Automatic non-destructive TOML fallback recovery!
                if !backup_created_already && path_buf.exists() {
                    let prev_lbl = report
                        .previous_version
                        .clone()
                        .unwrap_or_else(|| "schema_incompatible".to_string());
                    if let Ok((bdir, toml_p)) = create_versioned_backup(
                        &data_dir,
                        &path_buf,
                        &prev_lbl,
                        app_version,
                        inline_toml.as_deref(),
                        pre_feeds_count,
                        pre_rules_count,
                        &preserved_settings,
                        "schema_incompatible_recovery",
                    ) {
                        report.backup_dir = Some(bdir.to_string_lossy().to_string());
                        report.toml_backup_path = toml_p.map(|p| p.to_string_lossy().to_string());
                    }
                }

                // Remove broken/incompatible DB files and initialize a clean DB
                let _ = std::fs::remove_file(&path_buf);
                for suffix in ["-wal", "-shm"] {
                    let side = PathBuf::from(format!("{}{}", path_buf.display(), suffix));
                    let _ = std::fs::remove_file(side);
                }

                self.init_schema()?;

                let recovery_toml = find_best_recovery_toml(&data_dir, inline_toml.as_deref());
                if let Some(toml_str) = recovery_toml {
                    let opts = ImportApplyOptions {
                        override_all: true,
                        ..Default::default()
                    };
                    if let Ok(summary) = apply_toml_import(self, &toml_str, &opts) {
                        report.feeds_preserved = summary.feeds_added + summary.feeds_overridden;
                        report.rules_preserved = summary.rules_added + summary.rules_overridden;
                    }
                    if !preserved_settings.is_empty() {
                        let _ = self.update_settings(&preserved_settings);
                    }
                } else if seed_defaults {
                    self.seed_if_empty()?;
                }

                report.upgraded = true;
                report.recovered_from_toml = true;
                let bdir_disp = report.backup_dir.as_deref().unwrap_or("backups/");
                report.message = Some(format!(
                    "Database schema changed or needed recovery — automatically restored {} feed(s) and {} filter rule(s) from TOML backup (previous DB preserved in {}).",
                    report.feeds_preserved, report.rules_preserved, bdir_disp
                ));
            }
        }

        self.stamp_version_metadata(app_version)?;
        if report.upgraded
            || report.recovered_from_toml
            || needs_initial_rolling_toml
            || seed_defaults
        {
            write_rolling_toml_snapshot(self);
        }

        if let Ok(mut g) = self.last_upgrade.write() {
            *g = report;
        }
        Ok(())
    }

    fn stamp_version_metadata(&self, app_version: &str) -> Result<(), String> {
        let conn = self.connect()?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('app_version', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[app_version.into()],
        )?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('schema_version', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[SCHEMA_VERSION.to_string().into()],
        )?;
        Ok(())
    }

    fn init_schema_and_verify(&self) -> Result<(), String> {
        self.init_schema()?;
        let conn = self.connect()?;
        let qc = conn.query_rows("PRAGMA quick_check(1)", &[])?;
        if let Some(first) = qc.first() {
            let status = first
                .values()
                .next()
                .and_then(|v| v.as_str())
                .unwrap_or("ok");
            if !status.eq_ignore_ascii_case("ok") {
                return Err(format!("SQLite integrity check failed: {status}"));
            }
        }
        // Verify all expected columns on core tables are selectable
        conn.query_rows(
            "SELECT id, title, url, category, tags_json, enabled, last_fetched_at, last_error, created_at FROM feeds LIMIT 1",
            &[],
        )?;
        conn.query_rows(
            "SELECT id, name, query_type, instructions, criteria_json, weight, enabled, created_at FROM queries LIMIT 1",
            &[],
        )?;
        conn.query_rows(
            "SELECT id, entry_uid, feed_id, journal_title, title, link, authors, published_at, summary, status, archived_at, evaluated_at, created_at FROM entries LIMIT 1",
            &[],
        )?;
        conn.query_rows(
            "SELECT entry_id, query_id, normalized_score, query_snapshot_json, raw_response_json, evaluated_at FROM entry_scores LIMIT 1",
            &[],
        )?;
        conn.query_rows(
            "SELECT id, name, query_ids_json, position, created_at FROM rankings LIMIT 1",
            &[],
        )?;
        Ok(())
    }

    pub fn get_db_path(&self) -> PathBuf {
        self.db_path.read().unwrap().clone()
    }

    pub fn connect(&self) -> Result<SqliteConn, String> {
        let path = self.get_db_path();
        if self.readonly {
            SqliteConn::open_readonly(&path)
        } else {
            SqliteConn::open(&path)
        }
    }

    pub fn connect_read(&self) -> Result<SqliteConn, String> {
        let path = self.get_db_path();
        if self.readonly {
            SqliteConn::open_readonly(&path)
        } else {
            SqliteConn::open(&path).or_else(|_| SqliteConn::open_readonly(&path))
        }
    }

    fn init_schema(&self) -> Result<(), String> {
        let conn = self.connect()?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS feeds (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                url TEXT NOT NULL UNIQUE,
                category TEXT NOT NULL DEFAULT 'General',
                tags_json TEXT NOT NULL DEFAULT '[]',
                enabled INTEGER NOT NULL DEFAULT 1,
                last_fetched_at TEXT,
                last_error TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS queries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                query_type TEXT NOT NULL CHECK (query_type IN ('noul', 'score', 'text_author', 'text_title_abstract')),
                instructions TEXT NOT NULL,
                criteria_json TEXT NOT NULL DEFAULT '{}',
                weight REAL NOT NULL DEFAULT 1.0,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rankings (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                query_ids_json TEXT NOT NULL DEFAULT '[]',
                position INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                entry_uid TEXT NOT NULL UNIQUE,
                feed_id INTEGER,
                journal_title TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL,
                link TEXT NOT NULL DEFAULT '',
                authors TEXT NOT NULL DEFAULT '',
                published_at TEXT NOT NULL DEFAULT '',
                summary TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'archived')),
                archived_at TEXT,
                evaluated_at TEXT,
                abstract_enriched_ver INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                FOREIGN KEY (feed_id) REFERENCES feeds(id) ON DELETE SET NULL
            );

            CREATE INDEX IF NOT EXISTS idx_entries_status ON entries(status);
            CREATE INDEX IF NOT EXISTS idx_entries_status_feed ON entries(status, feed_id);
            CREATE INDEX IF NOT EXISTS idx_entries_uid ON entries(entry_uid);

            CREATE TABLE IF NOT EXISTS entry_scores (
                entry_id INTEGER NOT NULL,
                query_id INTEGER NOT NULL,
                query_name_snapshot TEXT NOT NULL DEFAULT '',
                query_type_snapshot TEXT NOT NULL DEFAULT 'noul',
                weight_snapshot REAL NOT NULL DEFAULT 1.0,
                normalized_score REAL NOT NULL,
                weighted_score_snapshot REAL NOT NULL DEFAULT 0.0,
                raw_outcome_text TEXT NOT NULL DEFAULT '',
                confidence REAL,
                query_snapshot_json TEXT NOT NULL DEFAULT '{}',
                raw_response_json TEXT NOT NULL DEFAULT '{}',
                evaluated_at TEXT NOT NULL,
                PRIMARY KEY (entry_id, query_id),
                FOREIGN KEY (entry_id) REFERENCES entries(id) ON DELETE CASCADE
            );
            "#,
        )?;

        self.migrate_queries_if_needed(&conn)?;
        self.migrate_entries_if_needed(&conn)?;
        self.migrate_feeds_if_needed(&conn)?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('ai_provider', 'openrouter')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('provider_api_url', 'https://openrouter.ai/api/alpha/decisions')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('provider_wire_format', 'systemone')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('jev_model', 'typesafe/jev-1.14')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('custom_provider_name', '')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('custom_base_url', '')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('custom_portal_url', '')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('max_entries_per_feed', '25')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('default_ranking_name', 'Default Ranking')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('default_ranking_mode', 'all')",
            &[],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('default_ranking_query_ids', '[]')",
            &[],
        )?;
        self.migrate_provider_settings_if_needed(&conn)?;
        Ok(())
    }

    fn migrate_queries_if_needed(&self, conn: &SqliteConn) -> Result<(), String> {
        let master = conn.query_rows(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'queries'",
            &[],
        )?;
        let Some(first) = master.first() else {
            return Ok(());
        };
        let table_sql = val_str(first, "sql");
        if table_sql.contains("text_author") && table_sql.contains("text_title_abstract") {
            return Ok(());
        }

        // Verify all expected legacy columns exist before rebuilding table
        let cols = conn.query_rows("PRAGMA table_info(queries)", &[])?;
        let col_names: HashSet<String> = cols.iter().map(|r| val_str(r, "name")).collect();
        for required in [
            "id",
            "name",
            "query_type",
            "instructions",
            "criteria_json",
            "weight",
            "enabled",
            "created_at",
        ] {
            if !col_names.contains(required) {
                return Err(format!("queries table missing column '{required}'"));
            }
        }

        conn.execute_batch(
            r#"
            BEGIN IMMEDIATE;
            CREATE TABLE queries_v3_new (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                query_type TEXT NOT NULL CHECK (query_type IN ('noul', 'score', 'text_author', 'text_title_abstract')),
                instructions TEXT NOT NULL,
                criteria_json TEXT NOT NULL DEFAULT '{}',
                weight REAL NOT NULL DEFAULT 1.0,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL
            );
            INSERT INTO queries_v3_new (id, name, query_type, instructions, criteria_json, weight, enabled, created_at)
            SELECT id, name, query_type, instructions, criteria_json, weight, enabled, created_at FROM queries;
            DROP TABLE queries;
            ALTER TABLE queries_v3_new RENAME TO queries;
            COMMIT;
            "#,
        )?;
        Ok(())
    }

    fn migrate_feeds_if_needed(&self, conn: &SqliteConn) -> Result<(), String> {
        let cols = conn.query_rows("PRAGMA table_info(feeds)", &[])?;
        let has_tags_json = cols.iter().any(|r| val_str(r, "name") == "tags_json");
        if !has_tags_json {
            conn.execute(
                "ALTER TABLE feeds ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]'",
                &[],
            )?;
        }
        Ok(())
    }

    fn migrate_provider_settings_if_needed(&self, conn: &SqliteConn) -> Result<(), String> {
        let rows = conn.query_rows("SELECT key, value FROM settings", &[])?;
        let mut map = HashMap::new();
        for r in rows {
            map.insert(val_str(&r, "key"), val_str(&r, "value"));
        }

        let raw_provider = map
            .get("ai_provider")
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_else(|| "openrouter".to_string());
        let custom_base = map
            .get("custom_base_url")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let current_api_url = map
            .get("provider_api_url")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();

        // Map legacy 'openai' -> 'openai-decisions', keep any valid Decision provider ID, and normalize removed chat-only IDs
        let effective_provider = if raw_provider == "openai" {
            "openai-decisions".to_string()
        } else if crate::jev_client::is_valid_provider_id(&raw_provider) {
            raw_provider.clone()
        } else if !custom_base.is_empty() {
            "custom".to_string()
        } else {
            "openrouter".to_string()
        };

        if effective_provider != raw_provider {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('ai_provider', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[effective_provider.as_str().into()],
            )?;
        }

        let spec = crate::jev_client::get_provider_spec(&effective_provider);

        // Migrate legacy chat base URLs (e.g. .../api/v1) to the provider's native Decisions/SystemOne URL
        let is_legacy_chat_url = matches!(
            current_api_url.trim_end_matches('/'),
            "" | "https://openrouter.ai/api/v1"
                | "https://nano-gpt.com/api/v1"
                | "https://api.openai.com/v1"
                | "https://api.perplexity.ai"
        );
        if is_legacy_chat_url {
            let next_url = if !custom_base.is_empty()
                && !matches!(
                    custom_base.trim_end_matches('/'),
                    "https://openrouter.ai/api/v1"
                        | "https://nano-gpt.com/api/v1"
                        | "https://api.openai.com/v1"
                        | "https://api.perplexity.ai"
                ) {
                custom_base.as_str()
            } else {
                spec.api_url
            };
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('provider_api_url', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[next_url.into()],
            )?;
        }

        // If an old DB had a non-decision chat model stored (e.g. gpt-4o-mini on nanogpt), reset to spec.default_model
        let current_model = map
            .get("jev_model")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if matches!(
            current_model.as_str(),
            "" | "gpt-4o-mini" | "deepseek-chat" | "sonar"
        ) {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('jev_model', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[spec.default_model.into()],
            )?;
        }

        Ok(())
    }

    fn migrate_entries_if_needed(&self, conn: &SqliteConn) -> Result<(), String> {
        let cols = conn.query_rows("PRAGMA table_info(entries)", &[])?;
        let has_archived_at = cols.iter().any(|r| val_str(r, "name") == "archived_at");
        if !has_archived_at {
            conn.execute("ALTER TABLE entries ADD COLUMN archived_at TEXT", &[])?;
        }
        let has_enriched_ver = cols
            .iter()
            .any(|r| val_str(r, "name") == "abstract_enriched_ver");
        if !has_enriched_ver {
            conn.execute(
                "ALTER TABLE entries ADD COLUMN abstract_enriched_ver INTEGER NOT NULL DEFAULT 0",
                &[],
            )?;
        }
        conn.execute(
            "UPDATE entries SET archived_at = created_at WHERE status = 'archived' AND (archived_at IS NULL OR archived_at = '')",
            &[],
        )?;
        Ok(())
    }

    fn seed_if_empty(&self) -> Result<(), String> {
        let conn = self.connect()?;
        let feed_rows = conn.query_rows("SELECT COUNT(*) AS cnt FROM feeds", &[])?;
        let query_rows = conn.query_rows("SELECT COUNT(*) AS cnt FROM queries", &[])?;
        let feed_count = feed_rows.first().map(|r| val_i64(r, "cnt")).unwrap_or(0);
        let query_count = query_rows.first().map(|r| val_i64(r, "cnt")).unwrap_or(0);
        let now = utc_now_iso();

        if feed_count == 0 {
            let starter_feeds = [
                (
                    "Nature",
                    "https://www.nature.com/nature.rss",
                    "Multidisciplinary",
                    1i64,
                ),
                (
                    "Science",
                    "https://www.science.org/action/showFeed?type=etoc&feed=rss&jc=science",
                    "Multidisciplinary",
                    1i64,
                ),
                (
                    "Nature Communications",
                    "https://www.nature.com/ncomms.rss",
                    "Multidisciplinary",
                    1i64,
                ),
                (
                    "Science Advances",
                    "https://www.science.org/action/showFeed?type=etoc&feed=rss&jc=sciadv",
                    "Multidisciplinary",
                    1i64,
                ),
            ];
            for (title, url, category, enabled) in starter_feeds {
                conn.execute(
                    "INSERT INTO feeds (title, url, category, enabled, created_at) VALUES (?, ?, ?, ?, ?)",
                    &[
                        title.into(),
                        url.into(),
                        category.into(),
                        enabled.into(),
                        now.clone().into(),
                    ],
                )?;
            }
        }

        if query_count == 0 {
            let starter_queries = [
                (
                    "Neuroscience Paper",
                    "noul",
                    "Is the topic of this paper any one of the following: neuroscience, systems neuroscience, computational neuroscience, or network dynamics with neuroscience applications?",
                    json!({
                        "true": "The paper investigates neuroscience, systems neuroscience, computational neuroscience, or neural network dynamics with neuroscience applications.",
                        "false": "The paper is outside neuroscience and has no direct neuroscience application."
                    })
                    .to_string(),
                    2.0f64,
                    1i64,
                ),
                (
                    "Uses fMRI or EEG (Penalty)",
                    "noul",
                    "Does this paper primarily rely on or report functional MRI (fMRI) or electroencephalography (EEG) experiments/data?",
                    json!({
                        "true": "The study uses, analyzes, or focuses on fMRI (functional magnetic resonance imaging) or EEG (electroencephalography) data.",
                        "false": "The study does not involve fMRI or EEG."
                    })
                    .to_string(),
                    -1.0f64,
                    1i64,
                ),
            ];

            for (name, qtype, instructions, criteria_json, weight, enabled) in starter_queries {
                conn.execute(
                    "INSERT INTO queries (name, query_type, instructions, criteria_json, weight, enabled, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    &[
                        name.into(),
                        qtype.into(),
                        instructions.into(),
                        criteria_json.into(),
                        weight.into(),
                        enabled.into(),
                        now.clone().into(),
                    ],
                )?;
            }
        }
        Ok(())
    }

    // --- Settings ---
    pub fn get_settings(&self) -> Result<HashMap<String, String>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows("SELECT key, value FROM settings", &[])?;
        let mut out = HashMap::new();
        for r in rows {
            out.insert(val_str(&r, "key"), val_str(&r, "value"));
        }
        Ok(out)
    }

    pub fn update_settings(
        &self,
        updates: &HashMap<String, String>,
    ) -> Result<HashMap<String, String>, String> {
        let conn = self.connect()?;
        for (k, v) in updates {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                &[k.as_str().into(), v.as_str().into()],
            )?;
        }
        self.get_settings()
    }

    // --- Feeds ---
    pub fn normalize_tags(raw: &[String]) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for item in raw {
            for part in item.split(',') {
                let clean = part.trim();
                if clean.is_empty() {
                    continue;
                }
                let lower = clean.to_lowercase();
                if seen.insert(lower) {
                    out.push(clean.to_string());
                }
            }
        }
        out
    }

    pub fn parse_tags_from_value(val: &Value) -> Option<Vec<String>> {
        if let Some(arr) = val.as_array() {
            let raw: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            Some(Self::normalize_tags(&raw))
        } else {
            val.as_str().map(|s| Self::normalize_tags(&[s.to_string()]))
        }
    }

    fn row_to_feed(row: &HashMap<String, Value>) -> Value {
        let tags_raw = val_str(row, "tags_json");
        let tags: Vec<String> = serde_json::from_str::<Vec<String>>(&tags_raw)
            .map(|v| Self::normalize_tags(&v))
            .unwrap_or_default();

        let mut m = Map::new();
        m.insert("id".to_string(), json!(val_i64(row, "id")));
        m.insert("title".to_string(), json!(val_str(row, "title")));
        m.insert("url".to_string(), json!(val_str(row, "url")));
        m.insert("category".to_string(), json!(val_str(row, "category")));
        m.insert("tags".to_string(), json!(tags));
        m.insert("enabled".to_string(), json!(val_i64(row, "enabled") != 0));
        m.insert(
            "last_fetched_at".to_string(),
            match val_opt_str(row, "last_fetched_at") {
                Some(s) => json!(s),
                None => Value::Null,
            },
        );
        m.insert(
            "last_error".to_string(),
            match val_opt_str(row, "last_error") {
                Some(s) => json!(s),
                None => Value::Null,
            },
        );
        m.insert("created_at".to_string(), json!(val_str(row, "created_at")));
        if row.contains_key("total_entries") {
            m.insert(
                "total_entries".to_string(),
                json!(val_i64(row, "total_entries")),
            );
            m.insert(
                "active_entries".to_string(),
                json!(val_i64(row, "active_entries")),
            );
            m.insert(
                "archived_entries".to_string(),
                json!(val_i64(row, "archived_entries")),
            );
        }
        Value::Object(m)
    }

    pub fn list_feeds(&self) -> Result<Vec<Value>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows(
            r#"
            SELECT f.*,
                   COUNT(e.id) AS total_entries,
                   COALESCE(SUM(CASE WHEN e.status = 'active' THEN 1 ELSE 0 END), 0) AS active_entries,
                   COALESCE(SUM(CASE WHEN e.status = 'archived' THEN 1 ELSE 0 END), 0) AS archived_entries
            FROM feeds f
            LEFT JOIN entries e ON e.feed_id = f.id
            GROUP BY f.id
            ORDER BY LOWER(f.title) ASC, f.id ASC
            "#,
            &[],
        )?;
        Ok(rows.iter().map(Self::row_to_feed).collect())
    }

    pub fn get_feed(&self, feed_id: i64) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows("SELECT * FROM feeds WHERE id = ?", &[feed_id.into()])?;
        Ok(rows.first().map(Self::row_to_feed))
    }

    pub fn get_feed_by_url(&self, url: &str) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows(
            "SELECT * FROM feeds WHERE LOWER(url) = LOWER(?)",
            &[url.trim().into()],
        )?;
        Ok(rows.first().map(Self::row_to_feed))
    }

    pub fn create_feed(
        &self,
        title: &str,
        url: &str,
        category: &str,
        enabled: bool,
    ) -> Result<Value, String> {
        self.create_feed_with_tags(title, url, category, &[], enabled)
    }

    pub fn create_feed_with_tags(
        &self,
        title: &str,
        url: &str,
        category: &str,
        tags: &[String],
        enabled: bool,
    ) -> Result<Value, String> {
        let now = utc_now_iso();
        let cat = if category.trim().is_empty() {
            "General"
        } else {
            category.trim()
        };
        let clean_tags = Self::normalize_tags(tags);
        let tags_json = serde_json::to_string(&clean_tags).unwrap_or_else(|_| "[]".to_string());
        let conn = self.connect()?;
        let feed_id = conn.insert(
            "INSERT INTO feeds (title, url, category, tags_json, enabled, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            &[
                title.trim().into(),
                url.trim().into(),
                cat.into(),
                tags_json.into(),
                (if enabled { 1i64 } else { 0i64 }).into(),
                now.into(),
            ],
        )?;
        let res = self
            .get_feed(feed_id)?
            .ok_or_else(|| "Failed to retrieve created feed".to_string())?;
        write_rolling_toml_snapshot(self);
        Ok(res)
    }

    pub fn update_feed(
        &self,
        feed_id: i64,
        title: Option<&str>,
        url: Option<&str>,
        category: Option<&str>,
        tags: Option<&[String]>,
        enabled: Option<bool>,
    ) -> Result<Option<Value>, String> {
        let existing = match self.get_feed(feed_id)? {
            Some(f) => f,
            None => return Ok(None),
        };
        let new_title = title
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| existing["title"].as_str().unwrap_or("").to_string());
        let new_url = url
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| existing["url"].as_str().unwrap_or("").to_string());
        let new_cat = category
            .map(|s| {
                let t = s.trim();
                if t.is_empty() {
                    "General".to_string()
                } else {
                    t.to_string()
                }
            })
            .unwrap_or_else(|| {
                existing["category"]
                    .as_str()
                    .unwrap_or("General")
                    .to_string()
            });
        let new_tags: Vec<String> = match tags {
            Some(t) => Self::normalize_tags(t),
            None => existing["tags"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default(),
        };
        let new_tags_json = serde_json::to_string(&new_tags).unwrap_or_else(|_| "[]".to_string());
        let new_enabled = enabled
            .map(|b| if b { 1i64 } else { 0i64 })
            .unwrap_or_else(|| {
                existing["enabled"]
                    .as_bool()
                    .map(|b| if b { 1i64 } else { 0i64 })
                    .or_else(|| existing["enabled"].as_i64())
                    .unwrap_or(1)
            });

        let conn = self.connect()?;
        conn.execute(
            "UPDATE feeds SET title = ?, url = ?, category = ?, tags_json = ?, enabled = ? WHERE id = ?",
            &[
                new_title.into(),
                new_url.into(),
                new_cat.into(),
                new_tags_json.into(),
                new_enabled.into(),
                feed_id.into(),
            ],
        )?;
        let res = self.get_feed(feed_id)?;
        write_rolling_toml_snapshot(self);
        Ok(res)
    }

    pub fn upsert_feed(
        &self,
        title: &str,
        url: &str,
        category: Option<&str>,
        tags: Option<&[String]>,
        enabled: Option<bool>,
    ) -> Result<Value, String> {
        if let Some(existing) = self.get_feed_by_url(url)? {
            let feed_id = existing["id"].as_i64().unwrap_or(0);
            let title_opt = if title.trim().is_empty() {
                None
            } else {
                Some(title.trim())
            };
            if let Some(updated) =
                self.update_feed(feed_id, title_opt, Some(url), category, tags, enabled)?
            {
                return Ok(updated);
            }
            return Ok(existing);
        }
        self.create_feed_with_tags(
            title,
            url,
            category.unwrap_or("General"),
            tags.unwrap_or(&[]),
            enabled.unwrap_or(true),
        )
    }

    pub fn mark_feed_fetched(&self, feed_id: i64, error: Option<&str>) -> Result<(), String> {
        let conn = self.connect()?;
        let now = utc_now_iso();
        conn.execute(
            "UPDATE feeds SET last_fetched_at = ?, last_error = ? WHERE id = ?",
            &[now.into(), error.into(), feed_id.into()],
        )?;
        Ok(())
    }

    pub fn mark_feeds_fetched_bulk(
        &self,
        outcomes: &[(i64, Option<String>)],
    ) -> Result<(), String> {
        if outcomes.is_empty() {
            return Ok(());
        }
        let conn = self.connect()?;
        let now = utc_now_iso();
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        for (feed_id, error_opt) in outcomes {
            if let Err(e) = conn.execute(
                "UPDATE feeds SET last_fetched_at = ?, last_error = ? WHERE id = ?",
                &[
                    now.clone().into(),
                    error_opt.as_deref().into(),
                    (*feed_id).into(),
                ],
            ) {
                let _ = conn.execute_batch("ROLLBACK;");
                return Err(e);
            }
        }
        conn.execute_batch("COMMIT;")?;
        Ok(())
    }

    pub fn delete_feed(&self, feed_id: i64) -> Result<bool, String> {
        let conn = self.connect()?;
        let changes = conn.execute("DELETE FROM feeds WHERE id = ?", &[feed_id.into()])?;
        if changes > 0 {
            write_rolling_toml_snapshot(self);
        }
        Ok(changes > 0)
    }

    pub fn delete_feed_by_url(&self, url: &str) -> Result<bool, String> {
        let conn = self.connect()?;
        let changes = conn.execute(
            "DELETE FROM feeds WHERE LOWER(url) = LOWER(?)",
            &[url.trim().into()],
        )?;
        if changes > 0 {
            write_rolling_toml_snapshot(self);
        }
        Ok(changes > 0)
    }

    // --- Jev & Text Queries ---
    fn deserialize_query(row: &HashMap<String, Value>) -> Value {
        let qtype = val_str(row, "query_type");
        let crit_raw = val_str(row, "criteria_json");
        let criteria: Value = serde_json::from_str(&crit_raw).unwrap_or_else(|_| {
            if qtype == "score" {
                json!([])
            } else {
                json!({})
            }
        });
        json!({
            "id": val_i64(row, "id"),
            "name": val_str(row, "name"),
            "query_type": qtype,
            "instructions": val_str(row, "instructions"),
            "criteria_json": crit_raw,
            "criteria": criteria,
            "weight": val_f64(row, "weight", 1.0),
            "enabled": val_i64(row, "enabled") != 0,
            "created_at": val_str(row, "created_at"),
        })
    }

    pub fn list_queries(&self, only_enabled: bool) -> Result<Vec<Value>, String> {
        let conn = self.connect()?;
        let sql = if only_enabled {
            "SELECT * FROM queries WHERE enabled = 1 ORDER BY id ASC"
        } else {
            "SELECT * FROM queries ORDER BY id ASC"
        };
        let rows = conn.query_rows(sql, &[])?;
        Ok(rows.iter().map(Self::deserialize_query).collect())
    }

    pub fn get_query(&self, query_id: i64) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows("SELECT * FROM queries WHERE id = ?", &[query_id.into()])?;
        Ok(rows.first().map(Self::deserialize_query))
    }

    pub fn get_query_by_name(&self, name: &str) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows(
            "SELECT * FROM queries WHERE LOWER(name) = LOWER(?)",
            &[name.trim().into()],
        )?;
        Ok(rows.first().map(Self::deserialize_query))
    }

    fn clean_query_type_and_criteria(
        query_type: &str,
        instructions: &str,
        criteria: &Value,
    ) -> Result<(String, Value), String> {
        let norm_type = normalize_query_type_alias(query_type);
        if !is_valid_query_type(norm_type) {
            return Err(
                "query_type must be 'noul', 'score', 'text_author', or 'text_title_abstract'"
                    .to_string(),
            );
        }
        if instructions.trim().is_empty() {
            return Err("Query instructions / expression cannot be empty.".to_string());
        }
        if is_text_query_type(norm_type) {
            validate_text_query_by_type(norm_type, instructions.trim())?;
            return Ok((norm_type.to_string(), json!({})));
        }
        if norm_type == "score" {
            let arr = criteria.as_array().ok_or_else(|| {
                "A 'score' query requires at least 2 ordered criteria levels.".to_string()
            })?;
            let clean: Vec<Value> = arr
                .iter()
                .filter_map(|v| {
                    let s = match v {
                        Value::String(s) => s.trim().to_string(),
                        other => other.to_string().trim().to_string(),
                    };
                    if s.is_empty() {
                        None
                    } else {
                        Some(Value::String(s))
                    }
                })
                .collect();
            if clean.len() < 2 {
                return Err(
                    "A 'score' query requires at least 2 ordered criteria levels.".to_string(),
                );
            }
            Ok((norm_type.to_string(), Value::Array(clean)))
        } else {
            let mut map = Map::new();
            if let Some(obj) = criteria.as_object() {
                for key in ["true", "false"] {
                    if let Some(val) = obj.get(key) {
                        let s = val.as_str().unwrap_or("").trim();
                        if !s.is_empty() {
                            map.insert(key.to_string(), Value::String(s.to_string()));
                        }
                    }
                }
            }
            Ok((norm_type.to_string(), Value::Object(map)))
        }
    }

    pub fn evaluate_and_save_text_query_for_all_entries(
        &self,
        query: &Value,
    ) -> Result<usize, String> {
        let qid = query.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let qtype = query
            .get("query_type")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if qid <= 0 || !is_text_query_type(qtype) {
            return Ok(0);
        }

        let conn = self.connect()?;
        let entry_rows = conn.query_rows("SELECT * FROM entries", &[])?;
        if entry_rows.is_empty() {
            return Ok(0);
        }

        let now = utc_now_iso();
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<usize, String> {
            let mut count = 0usize;
            for r in &entry_rows {
                let eid = val_i64(r, "id");
                let entry_val = Self::row_to_entry_basic(r);
                let score_data = evaluate_text_query_on_entry(&entry_val, query)?;
                let qname = score_data["query_name_snapshot"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let qweight = score_data["weight_snapshot"].as_f64().unwrap_or(1.0);
                let norm = score_data["normalized_score"].as_f64().unwrap_or(0.0);
                let weighted_snap = score_data["weighted_score_snapshot"]
                    .as_f64()
                    .unwrap_or(0.0);
                let raw_text = score_data["raw_outcome_text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let q_snap = score_data
                    .get("query_snapshot")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let raw_resp = score_data
                    .get("raw_response")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                conn.execute(
                    r#"
                    INSERT INTO entry_scores (
                        entry_id, query_id, query_name_snapshot, query_type_snapshot,
                        weight_snapshot, normalized_score, weighted_score_snapshot,
                        raw_outcome_text, confidence, query_snapshot_json,
                        raw_response_json, evaluated_at
                    )
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1.0, ?, ?, ?)
                    ON CONFLICT(entry_id, query_id) DO UPDATE SET
                        query_name_snapshot = excluded.query_name_snapshot,
                        query_type_snapshot = excluded.query_type_snapshot,
                        weight_snapshot = excluded.weight_snapshot,
                        normalized_score = excluded.normalized_score,
                        weighted_score_snapshot = excluded.weighted_score_snapshot,
                        raw_outcome_text = excluded.raw_outcome_text,
                        confidence = excluded.confidence,
                        query_snapshot_json = excluded.query_snapshot_json,
                        raw_response_json = excluded.raw_response_json,
                        evaluated_at = excluded.evaluated_at
                    "#,
                    &[
                        eid.into(),
                        qid.into(),
                        qname.into(),
                        qtype.into(),
                        qweight.into(),
                        norm.into(),
                        weighted_snap.into(),
                        raw_text.into(),
                        q_snap.to_string().into(),
                        raw_resp.to_string().into(),
                        now.clone().into(),
                    ],
                )?;
                conn.execute(
                    "UPDATE entries SET evaluated_at = COALESCE(evaluated_at, ?) WHERE id = ?",
                    &[now.clone().into(), eid.into()],
                )?;
                count += 1;
            }
            Ok(count)
        })();

        match tx_res {
            Ok(c) => {
                conn.execute_batch("COMMIT;")?;
                Ok(c)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn evaluate_all_text_queries_for_entries(
        &self,
        entry_ids: &[i64],
    ) -> Result<usize, String> {
        if entry_ids.is_empty() {
            return Ok(0);
        }
        let all_queries = self.list_queries(false)?;
        let text_queries: Vec<Value> = all_queries
            .into_iter()
            .filter(|q| {
                q.get("query_type")
                    .and_then(|v| v.as_str())
                    .map(is_text_query_type)
                    .unwrap_or(false)
            })
            .collect();
        if text_queries.is_empty() {
            return Ok(0);
        }

        let conn = self.connect()?;
        let placeholders = std::iter::repeat_n("?", entry_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("SELECT * FROM entries WHERE id IN ({placeholders})");
        let params: Vec<SqlParam> = entry_ids.iter().map(|&id| id.into()).collect();
        let entry_rows = conn.query_rows(&sql, &params)?;
        if entry_rows.is_empty() {
            return Ok(0);
        }

        let now = utc_now_iso();
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<usize, String> {
            let mut entries_scored = 0usize;
            for r in &entry_rows {
                let eid = val_i64(r, "id");
                let entry_val = Self::row_to_entry_basic(r);
                for q in &text_queries {
                    let qid = q.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                    let qtype = q.get("query_type").and_then(|v| v.as_str()).unwrap_or("");
                    if qid <= 0 {
                        continue;
                    }
                    let Ok(score_data) = evaluate_text_query_on_entry(&entry_val, q) else {
                        continue;
                    };
                    let qname = score_data["query_name_snapshot"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let qweight = score_data["weight_snapshot"].as_f64().unwrap_or(1.0);
                    let norm = score_data["normalized_score"].as_f64().unwrap_or(0.0);
                    let weighted_snap = score_data["weighted_score_snapshot"]
                        .as_f64()
                        .unwrap_or(0.0);
                    let raw_text = score_data["raw_outcome_text"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let q_snap = score_data
                        .get("query_snapshot")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let raw_resp = score_data
                        .get("raw_response")
                        .cloned()
                        .unwrap_or_else(|| json!({}));

                    conn.execute(
                        r#"
                        INSERT INTO entry_scores (
                            entry_id, query_id, query_name_snapshot, query_type_snapshot,
                            weight_snapshot, normalized_score, weighted_score_snapshot,
                            raw_outcome_text, confidence, query_snapshot_json,
                            raw_response_json, evaluated_at
                        )
                        VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1.0, ?, ?, ?)
                        ON CONFLICT(entry_id, query_id) DO UPDATE SET
                            query_name_snapshot = excluded.query_name_snapshot,
                            query_type_snapshot = excluded.query_type_snapshot,
                            weight_snapshot = excluded.weight_snapshot,
                            normalized_score = excluded.normalized_score,
                            weighted_score_snapshot = excluded.weighted_score_snapshot,
                            raw_outcome_text = excluded.raw_outcome_text,
                            confidence = excluded.confidence,
                            query_snapshot_json = excluded.query_snapshot_json,
                            raw_response_json = excluded.raw_response_json,
                            evaluated_at = excluded.evaluated_at
                        "#,
                        &[
                            eid.into(),
                            qid.into(),
                            qname.into(),
                            qtype.into(),
                            qweight.into(),
                            norm.into(),
                            weighted_snap.into(),
                            raw_text.into(),
                            q_snap.to_string().into(),
                            raw_resp.to_string().into(),
                            now.clone().into(),
                        ],
                    )?;
                }
                conn.execute(
                    "UPDATE entries SET evaluated_at = COALESCE(evaluated_at, ?) WHERE id = ?",
                    &[now.clone().into(), eid.into()],
                )?;
                entries_scored += 1;
            }
            Ok(entries_scored)
        })();

        match tx_res {
            Ok(c) => {
                conn.execute_batch("COMMIT;")?;
                Ok(c)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn create_query(
        &self,
        name: &str,
        query_type: &str,
        instructions: &str,
        criteria: &Value,
        weight: f64,
        enabled: bool,
    ) -> Result<Value, String> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err("Query name cannot be empty.".to_string());
        }
        let (clean_type, clean_criteria) =
            Self::clean_query_type_and_criteria(query_type, instructions, criteria)?;
        let now = utc_now_iso();
        let conn = self.connect()?;
        let qid = conn.insert(
            "INSERT INTO queries (name, query_type, instructions, criteria_json, weight, enabled, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            &[
                clean_name.into(),
                clean_type.as_str().into(),
                instructions.trim().into(),
                clean_criteria.to_string().into(),
                weight.into(),
                (if enabled { 1i64 } else { 0i64 }).into(),
                now.into(),
            ],
        )?;
        let res = self
            .get_query(qid)?
            .ok_or_else(|| "Failed to retrieve created query".to_string())?;
        if is_text_query_type(&clean_type) {
            let _ = self.evaluate_and_save_text_query_for_all_entries(&res);
        }
        write_rolling_toml_snapshot(self);
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_query(
        &self,
        query_id: i64,
        name: Option<&str>,
        query_type: Option<&str>,
        instructions: Option<&str>,
        criteria: Option<&Value>,
        weight: Option<f64>,
        enabled: Option<bool>,
    ) -> Result<Option<Value>, String> {
        let existing = match self.get_query(query_id)? {
            Some(q) => q,
            None => return Ok(None),
        };
        let new_name = name
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| existing["name"].as_str().unwrap_or("").to_string());
        if new_name.is_empty() {
            return Err("Query name cannot be empty.".to_string());
        }
        let raw_type = query_type.map(|s| s.to_string()).unwrap_or_else(|| {
            existing["query_type"]
                .as_str()
                .unwrap_or("noul")
                .to_string()
        });
        let new_instr = instructions
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| existing["instructions"].as_str().unwrap_or("").to_string());
        let new_weight = weight.unwrap_or_else(|| existing["weight"].as_f64().unwrap_or(1.0));
        let new_enabled = enabled
            .map(|b| if b { 1i64 } else { 0i64 })
            .unwrap_or_else(|| {
                if existing["enabled"].as_bool().unwrap_or(true) {
                    1
                } else {
                    0
                }
            });

        let raw_criteria = criteria.unwrap_or(&existing["criteria"]);
        let (clean_type, clean_criteria) =
            Self::clean_query_type_and_criteria(&raw_type, &new_instr, raw_criteria)?;

        let conn = self.connect()?;
        conn.execute(
            "UPDATE queries SET name = ?, query_type = ?, instructions = ?, criteria_json = ?, weight = ?, enabled = ? WHERE id = ?",
            &[
                new_name.into(),
                clean_type.as_str().into(),
                new_instr.into(),
                clean_criteria.to_string().into(),
                new_weight.into(),
                new_enabled.into(),
                query_id.into(),
            ],
        )?;
        let res = self.get_query(query_id)?;
        if let Some(ref q_obj) = res {
            if is_text_query_type(&clean_type) {
                let _ = self.evaluate_and_save_text_query_for_all_entries(q_obj);
            }
        }
        write_rolling_toml_snapshot(self);
        Ok(res)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_query(
        &self,
        name: Option<&str>,
        query_type: Option<&str>,
        instructions: Option<&str>,
        criteria: Option<&Value>,
        weight: Option<f64>,
        enabled: Option<bool>,
        query_id: Option<i64>,
    ) -> Result<Value, String> {
        let mut existing: Option<Value> = None;
        if let Some(qid) = query_id {
            existing = self.get_query(qid)?;
        }
        if existing.is_none() {
            if let Some(n) = name {
                existing = self.get_query_by_name(n)?;
            }
        }

        if let Some(ex) = existing {
            let qid = ex["id"].as_i64().unwrap_or(0);
            let updated = self.update_query(
                qid,
                name,
                query_type,
                instructions,
                criteria,
                weight,
                enabled,
            )?;
            return updated.ok_or_else(|| format!("Failed to update query id={qid}"));
        }

        let clean_name = name.map(|s| s.trim()).unwrap_or("");
        if clean_name.is_empty() {
            return Err("A query 'name' is required when creating a new query.".to_string());
        }
        let clean_instr = instructions.map(|s| s.trim()).unwrap_or("");
        if clean_instr.is_empty() {
            return Err(format!(
                "Query '{clean_name}' does not exist yet; provide 'instructions' (and 'query_type') to create it."
            ));
        }
        let resolved_type = normalize_query_type_alias(query_type.unwrap_or("noul"));
        let default_crit = if resolved_type == "score" {
            json!([])
        } else {
            json!({})
        };
        let resolved_criteria = criteria.unwrap_or(&default_crit);
        self.create_query(
            clean_name,
            resolved_type,
            clean_instr,
            resolved_criteria,
            weight.unwrap_or(1.0),
            enabled.unwrap_or(true),
        )
    }

    fn remove_query_from_rankings_on_conn(conn: &SqliteConn, query_id: i64) -> Result<(), String> {
        let rows = conn.query_rows("SELECT id, query_ids_json FROM rankings", &[])?;
        for r in rows {
            let rid = val_i64(&r, "id");
            let raw = val_str(&r, "query_ids_json");
            let existing_ids: Vec<i64> = serde_json::from_str(&raw).unwrap_or_default();
            if existing_ids.contains(&query_id) {
                let filtered: Vec<i64> = existing_ids
                    .into_iter()
                    .filter(|&id| id != query_id)
                    .collect();
                let updated_json =
                    serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".to_string());
                conn.execute(
                    "UPDATE rankings SET query_ids_json = ? WHERE id = ?",
                    &[updated_json.into(), rid.into()],
                )?;
            }
        }
        let def_rows = conn.query_rows(
            "SELECT value FROM settings WHERE key = 'default_ranking_query_ids'",
            &[],
        )?;
        if let Some(first) = def_rows.first() {
            let raw = val_str(first, "value");
            let existing_ids: Vec<i64> = serde_json::from_str(&raw).unwrap_or_default();
            if existing_ids.contains(&query_id) {
                let filtered: Vec<i64> = existing_ids
                    .into_iter()
                    .filter(|&id| id != query_id)
                    .collect();
                let updated_json =
                    serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".to_string());
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES ('default_ranking_query_ids', ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    &[updated_json.into()],
                )?;
            }
        }
        Ok(())
    }

    pub fn delete_query(&self, query_id: i64) -> Result<bool, String> {
        let existing_opt = self.get_query(query_id)?;
        let is_text = existing_opt
            .as_ref()
            .and_then(|q| q.get("query_type"))
            .and_then(|v| v.as_str())
            .map(is_text_query_type)
            .unwrap_or(false);

        let conn = self.connect()?;
        let changes = conn.execute("DELETE FROM queries WHERE id = ?", &[query_id.into()])?;
        if changes > 0 {
            if is_text {
                let _ = conn.execute(
                    "DELETE FROM entry_scores WHERE query_id = ?",
                    &[query_id.into()],
                );
            }
            let _ = Self::remove_query_from_rankings_on_conn(&conn, query_id);
            write_rolling_toml_snapshot(self);
        }
        Ok(changes > 0)
    }

    pub fn delete_query_by_name(&self, name: &str) -> Result<bool, String> {
        if let Some(q) = self.get_query_by_name(name)? {
            if let Some(qid) = q.get("id").and_then(|v| v.as_i64()) {
                return self.delete_query(qid);
            }
        }
        Ok(false)
    }

    // --- Multi-Ranking Tabs (Including Customizable Primary/Default Ranking) ---
    pub fn normalize_query_ids(raw: &[i64]) -> Vec<i64> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for &id in raw {
            if id > 0 && seen.insert(id) {
                out.push(id);
            }
        }
        out
    }

    pub(crate) fn read_default_ranking_raw_on_conn(
        conn: &SqliteConn,
    ) -> Result<(String, bool, Vec<i64>), String> {
        let rows = conn.query_rows(
            "SELECT key, value FROM settings WHERE key IN ('default_ranking_name', 'default_ranking_mode', 'default_ranking_query_ids')",
            &[],
        )?;
        let mut name = "Default Ranking".to_string();
        let mut mode = "all".to_string();
        let mut raw_qids = "[]".to_string();
        for r in rows {
            match val_str(&r, "key").as_str() {
                "default_ranking_name" => {
                    let v = val_str(&r, "value");
                    if !v.trim().is_empty() {
                        name = v.trim().to_string();
                    }
                }
                "default_ranking_mode" => {
                    let v = val_str(&r, "value");
                    if !v.trim().is_empty() {
                        mode = v.trim().to_lowercase();
                    }
                }
                "default_ranking_query_ids" => {
                    raw_qids = val_str(&r, "value");
                }
                _ => {}
            }
        }
        let use_all_queries = mode != "subset";
        let subset_ids: Vec<i64> = serde_json::from_str::<Vec<i64>>(&raw_qids)
            .map(|v| Self::normalize_query_ids(&v))
            .unwrap_or_default();
        Ok((name, use_all_queries, subset_ids))
    }

    fn get_default_ranking_on_conn(conn: &SqliteConn) -> Result<Value, String> {
        let (name, use_all_queries, subset_ids) = Self::read_default_ranking_raw_on_conn(conn)?;
        let q_rows = conn.query_rows("SELECT id FROM queries ORDER BY id ASC", &[])?;
        let all_qids: Vec<i64> = q_rows
            .iter()
            .map(|r| val_i64(r, "id"))
            .filter(|&id| id > 0)
            .collect();
        let valid_set: HashSet<i64> = all_qids.iter().copied().collect();
        let effective_qids: Vec<i64> = if use_all_queries {
            all_qids
        } else {
            subset_ids
                .into_iter()
                .filter(|id| valid_set.contains(id))
                .collect()
        };
        Ok(json!({
            "id": "default",
            "is_default": true,
            "name": name,
            "use_all_queries": use_all_queries,
            "query_ids": effective_qids,
        }))
    }

    pub fn get_default_ranking(&self) -> Result<Value, String> {
        let conn = self.connect()?;
        Self::get_default_ranking_on_conn(&conn)
    }

    pub fn is_default_ranking_customized(&self) -> Result<bool, String> {
        let conn = self.connect()?;
        let (name, use_all_queries, _) = Self::read_default_ranking_raw_on_conn(&conn)?;
        Ok(name != "Default Ranking" || !use_all_queries)
    }

    pub fn update_default_ranking(
        &self,
        name: Option<&str>,
        query_ids: Option<&[i64]>,
        use_all_queries: Option<bool>,
    ) -> Result<Value, String> {
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<Value, String> {
            let (cur_name, cur_all, cur_ids) = Self::read_default_ranking_raw_on_conn(&conn)?;
            let next_name = match name {
                Some(n) => {
                    let clean = n.trim();
                    if clean.is_empty() {
                        return Err("Ranking name cannot be empty.".to_string());
                    }
                    let dup_rows = conn.query_rows(
                        "SELECT id FROM rankings WHERE LOWER(name) = LOWER(?)",
                        &[clean.into()],
                    )?;
                    if !dup_rows.is_empty() {
                        return Err(format!("A ranking named '{}' already exists.", clean));
                    }
                    clean.to_string()
                }
                None => cur_name,
            };

            let (next_all, next_ids) = match (use_all_queries, query_ids) {
                (Some(true), _) => (true, Vec::new()),
                (Some(false), Some(ids)) => (false, Self::normalize_query_ids(ids)),
                (Some(false), None) => {
                    if cur_all {
                        let q_rows =
                            conn.query_rows("SELECT id FROM queries ORDER BY id ASC", &[])?;
                        let all_qids: Vec<i64> = q_rows
                            .iter()
                            .map(|r| val_i64(r, "id"))
                            .filter(|&id| id > 0)
                            .collect();
                        (false, all_qids)
                    } else {
                        (false, cur_ids)
                    }
                }
                (None, Some(ids)) => (false, Self::normalize_query_ids(ids)),
                (None, None) => (cur_all, cur_ids),
            };

            let next_mode = if next_all { "all" } else { "subset" };
            let next_ids_json =
                serde_json::to_string(&next_ids).unwrap_or_else(|_| "[]".to_string());

            for (k, v) in [
                ("default_ranking_name", next_name.as_str()),
                ("default_ranking_mode", next_mode),
                ("default_ranking_query_ids", next_ids_json.as_str()),
            ] {
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    &[k.into(), v.into()],
                )?;
            }
            Self::get_default_ranking_on_conn(&conn)
        })();

        match tx_res {
            Ok(res) => {
                conn.execute_batch("COMMIT;")?;
                write_rolling_toml_snapshot(self);
                Ok(res)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn reset_default_ranking(&self) -> Result<Value, String> {
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<Value, String> {
            let dup_rows = conn.query_rows(
                "SELECT id FROM rankings WHERE LOWER(name) = LOWER('Default Ranking')",
                &[],
            )?;
            let reset_name = if dup_rows.is_empty() {
                "Default Ranking"
            } else {
                "Primary Ranking"
            };
            for (k, v) in [
                ("default_ranking_name", reset_name),
                ("default_ranking_mode", "all"),
                ("default_ranking_query_ids", "[]"),
            ] {
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    &[k.into(), v.into()],
                )?;
            }
            Self::get_default_ranking_on_conn(&conn)
        })();

        match tx_res {
            Ok(res) => {
                conn.execute_batch("COMMIT;")?;
                write_rolling_toml_snapshot(self);
                Ok(res)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn delete_default_ranking_promote_next(&self) -> Result<Value, String> {
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<Value, String> {
            let rows = conn.query_rows(
                "SELECT * FROM rankings ORDER BY position ASC, id ASC LIMIT 1",
                &[],
            )?;
            let Some(first) = rows.first() else {
                return Err("At least one ranking tab must remain.".to_string());
            };
            let promoted_id = val_i64(first, "id");
            let promoted_name = val_str(first, "name");
            let promoted_qids_json = val_str(first, "query_ids_json");

            conn.execute("DELETE FROM rankings WHERE id = ?", &[promoted_id.into()])?;
            for (k, v) in [
                ("default_ranking_name", promoted_name.as_str()),
                ("default_ranking_mode", "subset"),
                ("default_ranking_query_ids", promoted_qids_json.as_str()),
            ] {
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    &[k.into(), v.into()],
                )?;
            }
            Self::get_default_ranking_on_conn(&conn)
        })();

        match tx_res {
            Ok(res) => {
                conn.execute_batch("COMMIT;")?;
                write_rolling_toml_snapshot(self);
                Ok(res)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    fn deserialize_ranking(row: &HashMap<String, Value>) -> Value {
        let raw_qids = val_str(row, "query_ids_json");
        let parsed: Vec<i64> = serde_json::from_str::<Vec<i64>>(&raw_qids)
            .map(|v| Self::normalize_query_ids(&v))
            .unwrap_or_default();
        json!({
            "id": val_i64(row, "id"),
            "is_default": false,
            "use_all_queries": false,
            "name": val_str(row, "name"),
            "query_ids": parsed,
            "position": val_i64(row, "position"),
            "created_at": val_str(row, "created_at"),
        })
    }

    fn has_table_on_conn(conn: &SqliteConn, table_name: &str) -> bool {
        conn.query_rows(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ? LIMIT 1",
            &[table_name.into()],
        )
        .map(|r| !r.is_empty())
        .unwrap_or(false)
    }

    pub fn list_rankings(&self) -> Result<Vec<Value>, String> {
        let conn = self.connect()?;
        if !Self::has_table_on_conn(&conn, "rankings") {
            return Ok(Vec::new());
        }
        let rows = conn.query_rows("SELECT * FROM rankings ORDER BY position ASC, id ASC", &[])?;
        Ok(rows.iter().map(Self::deserialize_ranking).collect())
    }

    pub fn get_ranking(&self, ranking_id: i64) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        if !Self::has_table_on_conn(&conn, "rankings") {
            return Ok(None);
        }
        let rows = conn.query_rows("SELECT * FROM rankings WHERE id = ?", &[ranking_id.into()])?;
        Ok(rows.first().map(Self::deserialize_ranking))
    }

    pub fn get_ranking_by_name(&self, name: &str) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        if !Self::has_table_on_conn(&conn, "rankings") {
            return Ok(None);
        }
        let rows = conn.query_rows(
            "SELECT * FROM rankings WHERE LOWER(name) = LOWER(?)",
            &[name.trim().into()],
        )?;
        Ok(rows.first().map(Self::deserialize_ranking))
    }

    pub fn resolve_ranking_spec(
        &self,
        ranking_ref: Option<&str>,
    ) -> Result<ResolvedRankingSpec, String> {
        let conn = self.connect()?;
        let def_rk = Self::get_default_ranking_on_conn(&conn)?;
        let def_name = def_rk["name"]
            .as_str()
            .unwrap_or("Default Ranking")
            .to_string();
        let rk_rows = if Self::has_table_on_conn(&conn, "rankings") {
            conn.query_rows("SELECT * FROM rankings ORDER BY position ASC, id ASC", &[])?
        } else {
            Vec::new()
        };
        let custom_rankings: Vec<Value> = rk_rows.iter().map(Self::deserialize_ranking).collect();
        let q_rows = conn.query_rows("SELECT * FROM queries ORDER BY id ASC", &[])?;
        let all_queries: Vec<Value> = q_rows.iter().map(Self::deserialize_query).collect();
        let queries_by_id: HashMap<i64, &Value> = all_queries
            .iter()
            .filter_map(|q| q["id"].as_i64().map(|id| (id, q)))
            .collect();

        let compact_query = |q: &Value| -> Value {
            json!({
                "id": q["id"],
                "name": q["name"],
                "query_type": q["query_type"],
                "weight": q["weight"],
                "enabled": q["enabled"],
            })
        };

        let mut available_rankings: Vec<Value> = Vec::with_capacity(custom_rankings.len() + 1);
        available_rankings.push(json!({
            "id": "default",
            "name": def_name,
            "is_default": true,
            "use_all_queries": def_rk["use_all_queries"],
            "query_ids": def_rk["query_ids"],
        }));
        for cr in &custom_rankings {
            available_rankings.push(json!({
                "id": cr["id"],
                "name": cr["name"],
                "is_default": false,
                "use_all_queries": false,
                "query_ids": cr["query_ids"],
            }));
        }

        let trimmed = ranking_ref.map(|s| s.trim()).filter(|s| !s.is_empty());
        match trimmed {
            None => {
                let qids: Vec<i64> = def_rk["query_ids"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                    .unwrap_or_default();
                let qs: Vec<Value> = qids
                    .iter()
                    .filter_map(|id| queries_by_id.get(id).map(|q| compact_query(q)))
                    .collect();
                Ok(ResolvedRankingSpec {
                    ranking_id: None,
                    force_all: false,
                    meta: json!({
                        "id": "default",
                        "name": def_name,
                        "is_default": true,
                        "use_all_queries": def_rk["use_all_queries"],
                        "query_ids": qids,
                        "queries": qs,
                    }),
                    available_rankings,
                })
            }
            Some(r_str) if r_str.eq_ignore_ascii_case("default") => self.resolve_ranking_spec(None),
            Some(r_str) if r_str.eq_ignore_ascii_case("all") => {
                let qids: Vec<i64> = all_queries
                    .iter()
                    .filter_map(|q| q["id"].as_i64())
                    .collect();
                let qs: Vec<Value> = all_queries.iter().map(compact_query).collect();
                Ok(ResolvedRankingSpec {
                    ranking_id: None,
                    force_all: true,
                    meta: json!({
                        "id": "all",
                        "name": "All Queries",
                        "is_default": false,
                        "use_all_queries": true,
                        "query_ids": qids,
                        "queries": qs,
                    }),
                    available_rankings,
                })
            }
            Some(r_str) => {
                if let Ok(rid) = r_str.parse::<i64>() {
                    if let Some(found) = custom_rankings
                        .iter()
                        .find(|r| r["id"].as_i64() == Some(rid))
                    {
                        let qids: Vec<i64> = found["query_ids"]
                            .as_array()
                            .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                            .unwrap_or_default();
                        let qs: Vec<Value> = qids
                            .iter()
                            .filter_map(|id| queries_by_id.get(id).map(|q| compact_query(q)))
                            .collect();
                        return Ok(ResolvedRankingSpec {
                            ranking_id: Some(rid),
                            force_all: false,
                            meta: json!({
                                "id": rid,
                                "name": found["name"],
                                "is_default": false,
                                "use_all_queries": false,
                                "query_ids": qids,
                                "queries": qs,
                            }),
                            available_rankings,
                        });
                    }
                }
                if r_str.eq_ignore_ascii_case(&def_name) {
                    return self.resolve_ranking_spec(None);
                }
                if let Some(found) = custom_rankings.iter().find(|r| {
                    r["name"]
                        .as_str()
                        .map(|n| n.eq_ignore_ascii_case(r_str))
                        .unwrap_or(false)
                }) {
                    let rid = found["id"].as_i64().unwrap_or(0);
                    let qids: Vec<i64> = found["query_ids"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                        .unwrap_or_default();
                    let qs: Vec<Value> = qids
                        .iter()
                        .filter_map(|id| queries_by_id.get(id).map(|q| compact_query(q)))
                        .collect();
                    return Ok(ResolvedRankingSpec {
                        ranking_id: Some(rid),
                        force_all: false,
                        meta: json!({
                            "id": rid,
                            "name": found["name"],
                            "is_default": false,
                            "use_all_queries": false,
                            "query_ids": qids,
                            "queries": qs,
                        }),
                        available_rankings,
                    });
                }

                let mut names = vec![format!("'{}' (default)", def_name)];
                for cr in &custom_rankings {
                    if let (Some(n), Some(id)) = (cr["name"].as_str(), cr["id"].as_i64()) {
                        names.push(format!("'{}' (id={})", n, id));
                    }
                }
                names.push("'all'".to_string());
                Err(format!(
                    "Ranking '{}' not found. Available rankings: {}.",
                    r_str,
                    names.join(", ")
                ))
            }
        }
    }

    pub fn create_ranking(&self, name: &str, query_ids: &[i64]) -> Result<Value, String> {
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err("Ranking name cannot be empty.".to_string());
        }
        let conn = self.connect()?;
        let (def_name, _, _) = Self::read_default_ranking_raw_on_conn(&conn)?;
        if clean_name.eq_ignore_ascii_case(&def_name)
            || self.get_ranking_by_name(clean_name)?.is_some()
        {
            return Err(format!("A ranking named '{}' already exists.", clean_name));
        }
        let clean_qids = Self::normalize_query_ids(query_ids);
        let qids_json = serde_json::to_string(&clean_qids).unwrap_or_else(|_| "[]".to_string());
        let now = utc_now_iso();
        let pos_rows = conn.query_rows(
            "SELECT COALESCE(MAX(position), -1) + 1 AS next_pos FROM rankings",
            &[],
        )?;
        let next_pos = pos_rows
            .first()
            .map(|r| val_i64(r, "next_pos"))
            .unwrap_or(0);

        let rid = conn.insert(
            "INSERT INTO rankings (name, query_ids_json, position, created_at) VALUES (?, ?, ?, ?)",
            &[
                clean_name.into(),
                qids_json.into(),
                next_pos.into(),
                now.into(),
            ],
        )?;
        let res = self
            .get_ranking(rid)?
            .ok_or_else(|| "Failed to retrieve created ranking".to_string())?;
        write_rolling_toml_snapshot(self);
        Ok(res)
    }

    pub fn update_ranking(
        &self,
        ranking_id: i64,
        name: Option<&str>,
        query_ids: Option<&[i64]>,
        position: Option<i64>,
    ) -> Result<Option<Value>, String> {
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let tx_res = (|| -> Result<Option<Value>, String> {
            let rows =
                conn.query_rows("SELECT * FROM rankings WHERE id = ?", &[ranking_id.into()])?;
            let Some(first) = rows.first() else {
                return Ok(None);
            };
            let existing = Self::deserialize_ranking(first);
            let (def_name, _, _) = Self::read_default_ranking_raw_on_conn(&conn)?;
            let new_name = match name {
                Some(n) => {
                    let clean = n.trim();
                    if clean.is_empty() {
                        return Err("Ranking name cannot be empty.".to_string());
                    }
                    if clean.eq_ignore_ascii_case(&def_name) {
                        return Err(format!("A ranking named '{}' already exists.", clean));
                    }
                    let dup_rows = conn.query_rows(
                        "SELECT id FROM rankings WHERE LOWER(name) = LOWER(?) AND id != ?",
                        &[clean.into(), ranking_id.into()],
                    )?;
                    if !dup_rows.is_empty() {
                        return Err(format!("A ranking named '{}' already exists.", clean));
                    }
                    clean.to_string()
                }
                None => existing["name"].as_str().unwrap_or("").to_string(),
            };
            let new_qids: Vec<i64> = match query_ids {
                Some(ids) => Self::normalize_query_ids(ids),
                None => existing["query_ids"]
                    .as_array()
                    .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                    .unwrap_or_default(),
            };
            let qids_json = serde_json::to_string(&new_qids).unwrap_or_else(|_| "[]".to_string());
            let new_pos = position.unwrap_or_else(|| existing["position"].as_i64().unwrap_or(0));

            conn.execute(
                "UPDATE rankings SET name = ?, query_ids_json = ?, position = ? WHERE id = ?",
                &[
                    new_name.into(),
                    qids_json.into(),
                    new_pos.into(),
                    ranking_id.into(),
                ],
            )?;
            let updated_rows =
                conn.query_rows("SELECT * FROM rankings WHERE id = ?", &[ranking_id.into()])?;
            Ok(updated_rows.first().map(Self::deserialize_ranking))
        })();

        match tx_res {
            Ok(res) => {
                conn.execute_batch("COMMIT;")?;
                if res.is_some() {
                    write_rolling_toml_snapshot(self);
                }
                Ok(res)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn upsert_ranking(
        &self,
        name: Option<&str>,
        query_ids: Option<&[i64]>,
        ranking_id: Option<i64>,
    ) -> Result<Value, String> {
        let mut existing: Option<Value> = None;
        if let Some(rid) = ranking_id {
            existing = self.get_ranking(rid)?;
        }
        if existing.is_none() {
            if let Some(n) = name {
                existing = self.get_ranking_by_name(n)?;
            }
        }
        if let Some(ex) = existing {
            let rid = ex["id"].as_i64().unwrap_or(0);
            let updated = self.update_ranking(rid, name, query_ids, None)?;
            return updated.ok_or_else(|| format!("Failed to update ranking id={rid}"));
        }
        let clean_name = name.map(|s| s.trim()).unwrap_or("");
        if clean_name.is_empty() {
            return Err("A ranking 'name' is required when creating a new ranking.".to_string());
        }
        self.create_ranking(clean_name, query_ids.unwrap_or(&[]))
    }

    pub fn delete_ranking(&self, ranking_id: i64) -> Result<bool, String> {
        let conn = self.connect()?;
        let changes = conn.execute("DELETE FROM rankings WHERE id = ?", &[ranking_id.into()])?;
        if changes > 0 {
            write_rolling_toml_snapshot(self);
        }
        Ok(changes > 0)
    }

    pub fn delete_ranking_by_name(&self, name: &str) -> Result<bool, String> {
        let conn = self.connect()?;
        let changes = conn.execute(
            "DELETE FROM rankings WHERE LOWER(name) = LOWER(?)",
            &[name.trim().into()],
        )?;
        if changes > 0 {
            write_rolling_toml_snapshot(self);
        }
        Ok(changes > 0)
    }

    // --- Entries & Memory / Deduplication ---
    pub fn get_known_entry_uids(&self) -> Result<HashSet<String>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows("SELECT entry_uid FROM entries", &[])?;
        Ok(rows.iter().map(|r| val_str(r, "entry_uid")).collect())
    }

    pub fn get_known_entry_summaries(&self) -> Result<HashMap<String, String>, String> {
        let conn = self.connect()?;
        let rows = conn.query_rows("SELECT entry_uid, summary FROM entries", &[])?;
        Ok(rows
            .into_iter()
            .map(|r| (val_str(&r, "entry_uid"), val_str(&r, "summary")))
            .collect())
    }

    pub fn get_entries_for_abstract_enrichment(
        &self,
        status: &str,
        feed_id: Option<i64>,
        max_enriched_ver: Option<i64>,
    ) -> Result<Vec<Value>, String> {
        let conn = self.connect()?;
        let mut sql = String::from(
            r#"
            SELECT e.*, COALESCE(f.url, '') AS feed_url
            FROM entries e
            LEFT JOIN feeds f ON f.id = e.feed_id
            WHERE e.status = ?
            "#,
        );
        let mut params: Vec<SqlParam> = vec![status.into()];
        if let Some(fid) = feed_id {
            sql.push_str(" AND e.feed_id = ?");
            params.push(fid.into());
        }
        if let Some(max_ver) = max_enriched_ver {
            sql.push_str(" AND COALESCE(e.abstract_enriched_ver, 0) < ?");
            params.push(max_ver.into());
        }
        sql.push_str(" ORDER BY e.id DESC");
        let rows = conn.query_rows(&sql, &params)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let mut v = Self::row_to_entry_basic(&r);
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("feed_url".to_string(), json!(val_str(&r, "feed_url")));
                }
                v
            })
            .collect())
    }

    pub fn apply_abstract_enrichment_upgrades(
        &self,
        checked_entry_ids: &[i64],
        upgraded_summaries: &[(i64, String)],
        clear_scores_for_upgraded: bool,
        target_version: i64,
    ) -> Result<Vec<Value>, String> {
        if checked_entry_ids.is_empty() && upgraded_summaries.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;

        let tx_res = (|| -> Result<Vec<Value>, String> {
            for &eid in checked_entry_ids {
                conn.execute(
                    "UPDATE entries SET abstract_enriched_ver = ? WHERE id = ?",
                    &[target_version.into(), eid.into()],
                )?;
            }

            let mut updated_entries = Vec::with_capacity(upgraded_summaries.len());
            for (eid, new_summary) in upgraded_summaries {
                conn.execute(
                    "UPDATE entries SET summary = ?, abstract_enriched_ver = ? WHERE id = ?",
                    &[
                        new_summary.as_str().into(),
                        target_version.into(),
                        (*eid).into(),
                    ],
                )?;
                if clear_scores_for_upgraded {
                    conn.execute(
                        "DELETE FROM entry_scores WHERE entry_id = ?",
                        &[(*eid).into()],
                    )?;
                    conn.execute(
                        "UPDATE entries SET evaluated_at = NULL WHERE id = ?",
                        &[(*eid).into()],
                    )?;
                }
                let rows =
                    conn.query_rows("SELECT * FROM entries WHERE id = ?", &[(*eid).into()])?;
                if let Some(r) = rows.first() {
                    updated_entries.push(Self::row_to_entry_basic(r));
                }
            }
            Ok(updated_entries)
        })();

        match tx_res {
            Ok(res) => {
                conn.execute_batch("COMMIT;")?;
                if !res.is_empty() {
                    let upgraded_ids: Vec<i64> = res
                        .iter()
                        .filter_map(|e| e.get("id").and_then(|v| v.as_i64()))
                        .collect();
                    let _ = self.evaluate_all_text_queries_for_entries(&upgraded_ids);
                }
                Ok(res)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    fn row_to_entry_basic(row: &HashMap<String, Value>) -> Value {
        json!({
            "id": val_i64(row, "id"),
            "entry_uid": val_str(row, "entry_uid"),
            "feed_id": row.get("feed_id").cloned().unwrap_or(Value::Null),
            "journal_title": val_str(row, "journal_title"),
            "title": val_str(row, "title"),
            "link": val_str(row, "link"),
            "authors": val_str(row, "authors"),
            "published_at": val_str(row, "published_at"),
            "summary": val_str(row, "summary"),
            "status": val_str(row, "status"),
            "archived_at": row.get("archived_at").cloned().unwrap_or(Value::Null),
            "evaluated_at": row.get("evaluated_at").cloned().unwrap_or(Value::Null),
            "created_at": val_str(row, "created_at"),
        })
    }

    pub fn insert_new_entries(&self, parsed_entries: &[Value]) -> Result<Vec<Value>, String> {
        if parsed_entries.is_empty() {
            return Ok(Vec::new());
        }
        let now = utc_now_iso();
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;

        let tx_res = (|| -> Result<Vec<Value>, String> {
            let existing_rows = conn.query_rows("SELECT entry_uid FROM entries", &[])?;
            let mut existing_uids: HashSet<String> = existing_rows
                .iter()
                .map(|r| val_str(r, "entry_uid"))
                .collect();

            let mut newly_inserted = Vec::new();
            for item in parsed_entries {
                let uid = item["entry_uid"].as_str().unwrap_or("").to_string();
                if uid.is_empty() || existing_uids.contains(&uid) {
                    continue;
                }
                let feed_id_val = item.get("feed_id").and_then(|v| v.as_i64());
                let feed_id_param = match feed_id_val {
                    Some(fid) => SqlParam::Int(fid),
                    None => SqlParam::Null,
                };
                let journal_title = item["journal_title"].as_str().unwrap_or("");
                let title = item["title"].as_str().unwrap_or("Untitled");
                let link = item["link"].as_str().unwrap_or("");
                let authors = item["authors"].as_str().unwrap_or("");
                let published_at = item["published_at"].as_str().unwrap_or("");
                let summary = item["summary"].as_str().unwrap_or("");

                let new_id = conn.insert(
                    r#"
                    INSERT INTO entries (
                        entry_uid, feed_id, journal_title, title, link,
                        authors, published_at, summary, status, abstract_enriched_ver, created_at
                    )
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?)
                    "#,
                    &[
                        uid.clone().into(),
                        feed_id_param,
                        journal_title.into(),
                        title.into(),
                        link.into(),
                        authors.into(),
                        published_at.into(),
                        summary.into(),
                        CURRENT_ENRICHER_VERSION.into(),
                        now.clone().into(),
                    ],
                )?;
                existing_uids.insert(uid.clone());
                newly_inserted.push(json!({
                    "id": new_id,
                    "entry_uid": uid,
                    "feed_id": match feed_id_val {
                        Some(fid) => json!(fid),
                        None => Value::Null,
                    },
                    "journal_title": journal_title,
                    "title": title,
                    "link": link,
                    "authors": authors,
                    "published_at": published_at,
                    "summary": summary,
                    "status": "active",
                    "archived_at": Value::Null,
                    "evaluated_at": Value::Null,
                    "created_at": now,
                }));
            }
            Ok(newly_inserted)
        })();

        match tx_res {
            Ok(inserted) => {
                conn.execute_batch("COMMIT;")?;
                if !inserted.is_empty() {
                    let inserted_ids: Vec<i64> = inserted
                        .iter()
                        .filter_map(|e| e.get("id").and_then(|v| v.as_i64()))
                        .collect();
                    let _ = self.evaluate_all_text_queries_for_entries(&inserted_ids);
                }
                Ok(inserted)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn save_entry_scores(
        &self,
        entry_id: i64,
        scores_by_query_id: &HashMap<i64, Value>,
    ) -> Result<(), String> {
        let now = utc_now_iso();
        let conn = self.connect()?;
        conn.execute_batch("BEGIN IMMEDIATE;")?;

        let tx_res = (|| -> Result<(), String> {
            let query_rows = conn.query_rows("SELECT * FROM queries", &[])?;
            let mut queries_map = HashMap::new();
            for r in &query_rows {
                let q = Self::deserialize_query(r);
                if let Some(id) = q["id"].as_i64() {
                    queries_map.insert(id, q);
                }
            }

            for (&qid, score_data) in scores_by_query_id {
                let q_live = queries_map.get(&qid);
                let qname = score_data
                    .get("query_name_snapshot")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        q_live
                            .and_then(|q| q["name"].as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| format!("Query #{qid}"));

                let qtype = score_data
                    .get("query_type_snapshot")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        q_live
                            .and_then(|q| q["query_type"].as_str())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| "noul".to_string());

                let qweight = score_data
                    .get("weight_snapshot")
                    .and_then(|v| v.as_f64())
                    .or_else(|| q_live.and_then(|q| q["weight"].as_f64()))
                    .unwrap_or(1.0);

                let norm = score_data
                    .get("normalized_score")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);

                let weighted_snap = score_data
                    .get("weighted_score_snapshot")
                    .and_then(|v| v.as_f64())
                    .unwrap_or_else(|| round4(qweight * norm));

                let raw_resp = score_data
                    .get("raw_response")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                let mut conf_val = score_data.get("confidence").and_then(|v| v.as_f64());
                if conf_val.is_none() {
                    if let Some(c) = raw_resp.get("confidence").and_then(|v| v.as_f64()) {
                        conf_val = Some(c);
                    } else if qtype == "noul" {
                        conf_val = Some(norm.max(1.0 - norm));
                    }
                }

                let mut raw_text = score_data
                    .get("raw_outcome_text")
                    .or_else(|| score_data.get("display_value"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                if raw_text.is_empty() {
                    if is_text_query_type(&qtype) {
                        raw_text = if norm >= 0.5 {
                            "Match".to_string()
                        } else {
                            "No match".to_string()
                        };
                    } else if qtype == "noul" {
                        let verdict = if norm >= 0.5 { "Yes" } else { "No" };
                        let c_pct = conf_val.unwrap_or_else(|| norm.max(1.0 - norm)) * 100.0;
                        raw_text =
                            format!("{verdict} ({c_pct:.1}% conf · P(Yes)={:.1}%)", norm * 100.0);
                    } else {
                        let sc = raw_resp
                            .get("score")
                            .and_then(|v| v.as_f64())
                            .unwrap_or_else(|| round4(1.0 + norm * 2.0));
                        let max_l = raw_resp
                            .get("max_level")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(3);
                        let c_str = match conf_val {
                            Some(c) => format!(" · {:.1}% conf", c * 100.0),
                            None => String::new(),
                        };
                        raw_text = format!("{sc} / {max_l} ({:.0}%{c_str})", norm * 100.0);
                    }
                }

                let q_snap = score_data.get("query_snapshot").cloned().unwrap_or_else(|| {
                    json!({
                        "id": qid,
                        "name": qname,
                        "query_type": qtype,
                        "weight": qweight,
                        "instructions": q_live.and_then(|q| q["instructions"].as_str()).unwrap_or(""),
                        "criteria": q_live.map(|q| q["criteria"].clone()).unwrap_or_else(|| json!({})),
                    })
                });

                let conf_param = match conf_val {
                    Some(c) => SqlParam::Float(c),
                    None => SqlParam::Null,
                };

                conn.execute(
                    r#"
                    INSERT INTO entry_scores (
                        entry_id, query_id, query_name_snapshot, query_type_snapshot,
                        weight_snapshot, normalized_score, weighted_score_snapshot,
                        raw_outcome_text, confidence, query_snapshot_json,
                        raw_response_json, evaluated_at
                    )
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(entry_id, query_id) DO UPDATE SET
                        query_name_snapshot = excluded.query_name_snapshot,
                        query_type_snapshot = excluded.query_type_snapshot,
                        weight_snapshot = excluded.weight_snapshot,
                        normalized_score = excluded.normalized_score,
                        weighted_score_snapshot = excluded.weighted_score_snapshot,
                        raw_outcome_text = excluded.raw_outcome_text,
                        confidence = excluded.confidence,
                        query_snapshot_json = excluded.query_snapshot_json,
                        raw_response_json = excluded.raw_response_json,
                        evaluated_at = excluded.evaluated_at
                    "#,
                    &[
                        entry_id.into(),
                        qid.into(),
                        qname.into(),
                        qtype.into(),
                        qweight.into(),
                        norm.into(),
                        weighted_snap.into(),
                        raw_text.into(),
                        conf_param,
                        q_snap.to_string().into(),
                        raw_resp.to_string().into(),
                        now.clone().into(),
                    ],
                )?;
            }

            conn.execute(
                "UPDATE entries SET evaluated_at = ? WHERE id = ?",
                &[now.into(), entry_id.into()],
            )?;
            Ok(())
        })();

        match tx_res {
            Ok(()) => {
                conn.execute_batch("COMMIT;")?;
                Ok(())
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(e)
            }
        }
    }

    pub fn get_unscored_active_entries(
        &self,
        active_query_ids: &[i64],
    ) -> Result<Vec<Value>, String> {
        if active_query_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        let active_rows = conn.query_rows(
            "SELECT * FROM entries WHERE status = 'active' ORDER BY id DESC",
            &[],
        )?;
        if active_rows.is_empty() {
            return Ok(Vec::new());
        }
        let all_queries_map = Self::load_queries_map_on_conn(&conn)?;
        let score_rows = conn.query_rows(
            r#"
            SELECT
                es.entry_id,
                es.query_id,
                es.query_name_snapshot,
                es.query_type_snapshot,
                es.weight_snapshot,
                es.query_snapshot_json
            FROM entry_scores es
            JOIN entries e ON e.id = es.entry_id
            WHERE e.status = 'active'
            "#,
            &[],
        )?;

        let mut scored_map: HashMap<i64, HashSet<i64>> = HashMap::new();
        for r in score_rows {
            let eid = val_i64(&r, "entry_id");
            let qid = val_i64(&r, "query_id");
            let q_live = all_queries_map.get(&qid);
            let q_snap: Value = serde_json::from_str(&val_str(&r, "query_snapshot_json"))
                .unwrap_or_else(|_| json!({}));
            let snap_name = val_str(&r, "query_name_snapshot");
            let snap_type = val_str(&r, "query_type_snapshot");
            let snap_weight = val_f64(&r, "weight_snapshot", 1.0);
            let (_deleted, query_modified, _eff_w, _is_en) =
                Self::resolve_effective_weight_and_enabled(
                    q_live,
                    &q_snap,
                    &snap_name,
                    &snap_type,
                    snap_weight,
                );
            if !query_modified {
                scored_map.entry(eid).or_default().insert(qid);
            }
        }

        let required_set: HashSet<i64> = active_query_ids.iter().copied().collect();
        let mut missing_entries = Vec::new();
        for row in active_rows {
            let eid = val_i64(&row, "id");
            let existing_qids = scored_map.get(&eid);
            let mut missing_qids: Vec<i64> = required_set
                .iter()
                .filter(|qid| existing_qids.map(|s| !s.contains(qid)).unwrap_or(true))
                .copied()
                .collect();
            if !missing_qids.is_empty() {
                missing_qids.sort_unstable();
                let mut val = Self::row_to_entry_basic(&row);
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("missing_query_ids".to_string(), json!(missing_qids));
                }
                missing_entries.push(val);
            }
        }
        Ok(missing_entries)
    }

    pub fn list_entries(
        &self,
        status: &str,
        feed_id: Option<i64>,
        search: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let slice = feed_id.as_ref().map(std::slice::from_ref);
        self.list_entries_filtered(status, slice, search)
    }

    fn load_queries_map_on_conn(conn: &SqliteConn) -> Result<HashMap<i64, Value>, String> {
        let query_rows = conn.query_rows("SELECT * FROM queries", &[])?;
        let mut all_queries_map: HashMap<i64, Value> = HashMap::with_capacity(query_rows.len());
        for r in &query_rows {
            let q = Self::deserialize_query(r);
            if let Some(id) = q["id"].as_i64() {
                all_queries_map.insert(id, q);
            }
        }
        Ok(all_queries_map)
    }

    fn resolve_effective_weight_and_enabled(
        q_live: Option<&Value>,
        q_snap: &Value,
        snap_name: &str,
        snap_type: &str,
        snap_weight: f64,
    ) -> (bool, bool, f64, bool) {
        let query_deleted = q_live.is_none();
        let mut query_modified = false;
        if let Some(ql) = q_live {
            if q_snap.is_object() {
                let live_name = ql["name"].as_str().unwrap_or("");
                let snap_n = q_snap
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(snap_name);
                let live_type = ql["query_type"].as_str().unwrap_or("");
                let snap_t = q_snap
                    .get("query_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or(snap_type);
                let snap_instr = q_snap
                    .get("instructions")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let live_instr = ql["instructions"].as_str().unwrap_or("");
                let crit_diff = match q_snap.get("criteria") {
                    Some(sc) if !sc.is_null() => &ql["criteria"] != sc,
                    _ => false,
                };

                if live_name != snap_n
                    || live_type != snap_t
                    || (!snap_instr.is_empty() && live_instr != snap_instr)
                    || crit_diff
                {
                    query_modified = true;
                }
            }
        }

        let (effective_weight, is_enabled) = if query_deleted || query_modified {
            (snap_weight, true)
        } else if let Some(ql) = q_live {
            (
                ql["weight"].as_f64().unwrap_or(snap_weight),
                ql["enabled"].as_bool().unwrap_or(true),
            )
        } else {
            (snap_weight, true)
        };

        (query_deleted, query_modified, effective_weight, is_enabled)
    }

    fn list_entries_filtered_on_conn(
        conn: &SqliteConn,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
        all_queries_map: &HashMap<i64, Value>,
        allowed_query_ids: Option<&HashSet<i64>>,
    ) -> Result<Vec<Value>, String> {
        let eff_allowed = if status == "active" {
            allowed_query_ids
        } else {
            None
        };
        let mut where_clause = "e.status = ?".to_string();
        let mut params: Vec<SqlParam> = vec![status.into()];
        if let Some(fids) = feed_ids {
            if fids.is_empty() {
                return Ok(Vec::new());
            } else if fids.len() == 1 {
                where_clause.push_str(" AND e.feed_id = ?");
                params.push(fids[0].into());
            } else {
                let placeholders = std::iter::repeat_n("?", fids.len())
                    .collect::<Vec<_>>()
                    .join(",");
                where_clause.push_str(&format!(" AND e.feed_id IN ({placeholders})"));
                for &fid in fids {
                    params.push(fid.into());
                }
            }
        }
        if let Some(s) = search {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                let q_like = format!("%{trimmed}%");
                where_clause.push_str(
                    " AND (e.title LIKE ? OR e.summary LIKE ? OR e.authors LIKE ? OR e.journal_title LIKE ?)",
                );
                params.push(q_like.clone().into());
                params.push(q_like.clone().into());
                params.push(q_like.clone().into());
                params.push(q_like.into());
            }
        }

        let entry_sql = format!("SELECT e.* FROM entries e WHERE {where_clause}");
        let entry_rows = conn.query_rows(&entry_sql, &params)?;
        if entry_rows.is_empty() {
            return Ok(Vec::new());
        }

        let score_cols: HashSet<String> = conn
            .query_rows("PRAGMA table_info(entry_scores)", &[])
            .map(|cols| cols.iter().map(|r| val_str(r, "name")).collect())
            .unwrap_or_default();
        let has_score_snapshots = score_cols.contains("query_name_snapshot")
            && score_cols.contains("query_type_snapshot")
            && score_cols.contains("weight_snapshot")
            && score_cols.contains("weighted_score_snapshot")
            && score_cols.contains("raw_outcome_text")
            && score_cols.contains("confidence")
            && score_cols.contains("query_snapshot_json");

        let score_sql = if has_score_snapshots {
            format!(
                r#"
                SELECT
                    es.entry_id,
                    es.query_id,
                    es.query_name_snapshot,
                    es.query_type_snapshot,
                    es.weight_snapshot,
                    es.normalized_score,
                    es.weighted_score_snapshot,
                    es.raw_outcome_text,
                    es.confidence,
                    es.query_snapshot_json,
                    CASE
                        WHEN es.raw_outcome_text = '' OR es.confidence IS NULL THEN es.raw_response_json
                        ELSE NULL
                    END AS raw_response_json,
                    es.evaluated_at
                FROM entry_scores es
                JOIN entries e ON e.id = es.entry_id
                WHERE {where_clause}
                "#
            )
        } else {
            format!(
                r#"
                SELECT
                    es.entry_id,
                    es.query_id,
                    es.normalized_score,
                    es.raw_response_json,
                    es.evaluated_at
                FROM entry_scores es
                JOIN entries e ON e.id = es.entry_id
                WHERE {where_clause}
                "#
            )
        };
        let score_rows = conn.query_rows(&score_sql, &params)?;

        let mut scores_by_entry: HashMap<i64, Vec<Value>> = HashMap::new();
        for srd in score_rows {
            let entry_id = val_i64(&srd, "entry_id");
            let qid = val_i64(&srd, "query_id");
            let q_live = all_queries_map.get(&qid);

            let raw_resp_opt: Option<Value> = val_opt_str(&srd, "raw_response_json")
                .filter(|s| !s.is_empty())
                .and_then(|s| serde_json::from_str(&s).ok());
            let q_snap: Value = serde_json::from_str(&val_str(&srd, "query_snapshot_json"))
                .unwrap_or_else(|_| json!({}));

            let snap_name = {
                let s = val_str(&srd, "query_name_snapshot");
                if !s.is_empty() {
                    s
                } else if let Some(n) = q_snap.get("name").and_then(|v| v.as_str()) {
                    n.to_string()
                } else if let Some(ql) = q_live {
                    ql["name"].as_str().unwrap_or("").to_string()
                } else {
                    format!("Query #{qid}")
                }
            };

            let snap_type = {
                let s = val_str(&srd, "query_type_snapshot");
                if !s.is_empty() {
                    s
                } else if let Some(t) = q_snap.get("query_type").and_then(|v| v.as_str()) {
                    t.to_string()
                } else if let Some(ql) = q_live {
                    ql["query_type"].as_str().unwrap_or("noul").to_string()
                } else {
                    "noul".to_string()
                }
            };

            let snap_weight = srd
                .get("weight_snapshot")
                .and_then(|v| v.as_f64())
                .or_else(|| q_snap.get("weight").and_then(|v| v.as_f64()))
                .or_else(|| q_live.and_then(|ql| ql["weight"].as_f64()))
                .unwrap_or(1.0);

            let norm_score = val_f64(&srd, "normalized_score", 0.0);
            let mut conf_val = srd.get("confidence").and_then(|v| v.as_f64());
            if conf_val.is_none() {
                if let Some(c) = raw_resp_opt
                    .as_ref()
                    .and_then(|rr| rr.get("confidence"))
                    .and_then(|v| v.as_f64())
                {
                    conf_val = Some(c);
                } else if snap_type == "noul" {
                    conf_val = Some(norm_score.max(1.0 - norm_score));
                }
            }

            let mut raw_outcome = val_str(&srd, "raw_outcome_text");
            if raw_outcome.is_empty() {
                if is_text_query_type(&snap_type) {
                    raw_outcome = if norm_score >= 0.5 {
                        "Match".to_string()
                    } else {
                        "No match".to_string()
                    };
                } else if snap_type == "noul" {
                    let verdict = if norm_score >= 0.5 { "Yes" } else { "No" };
                    let c_pct =
                        conf_val.unwrap_or_else(|| norm_score.max(1.0 - norm_score)) * 100.0;
                    raw_outcome = format!(
                        "{verdict} ({c_pct:.1}% conf · P(Yes)={:.1}%)",
                        norm_score * 100.0
                    );
                } else {
                    let sc = raw_resp_opt
                        .as_ref()
                        .and_then(|rr| rr.get("score"))
                        .and_then(|v| v.as_f64())
                        .unwrap_or_else(|| round4(1.0 + norm_score * 2.0));
                    let max_l = raw_resp_opt
                        .as_ref()
                        .and_then(|rr| rr.get("max_level"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(3);
                    let c_str = match conf_val {
                        Some(c) => format!(" · {:.1}% conf", c * 100.0),
                        None => String::new(),
                    };
                    raw_outcome = format!("{sc} / {max_l} ({:.0}%{c_str})", norm_score * 100.0);
                }
            }

            let (query_deleted, query_modified, effective_weight, is_enabled) =
                Self::resolve_effective_weight_and_enabled(
                    q_live,
                    &q_snap,
                    &snap_name,
                    &snap_type,
                    snap_weight,
                );

            let weighted_contrib = if is_enabled {
                round4(effective_weight * norm_score)
            } else {
                0.0
            };

            let weighted_score_at_run = srd
                .get("weighted_score_snapshot")
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|| round4(snap_weight * norm_score));

            scores_by_entry.entry(entry_id).or_default().push(json!({
                "query_id": qid,
                "query_name": snap_name,
                "query_type": snap_type,
                "weight": effective_weight,
                "weight_at_run": snap_weight,
                "enabled": is_enabled,
                "normalized_score": norm_score,
                "confidence": conf_val.map(round4),
                "raw_outcome_text": raw_outcome,
                "weighted_contribution": weighted_contrib,
                "weighted_score_at_run": weighted_score_at_run,
                "query_modified_since_run": query_modified,
                "query_deleted_since_run": query_deleted,
                "query_snapshot": q_snap,
                "evaluated_at": val_str(&srd, "evaluated_at"),
            }));
        }

        let mut results: Vec<Value> = Vec::with_capacity(entry_rows.len());
        for er in entry_rows {
            let eid = val_i64(&er, "id");
            let mut all_escores = scores_by_entry.remove(&eid).unwrap_or_default();
            all_escores.sort_by_key(|x| x["query_id"].as_i64().unwrap_or(0));

            let escores: Vec<Value> = match eff_allowed {
                Some(allowed) => all_escores
                    .iter()
                    .filter(|x| {
                        x["query_id"]
                            .as_i64()
                            .map(|qid| allowed.contains(&qid))
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect(),
                None => all_escores.clone(),
            };

            let weighted_sum: f64 = escores
                .iter()
                .filter(|item| item["enabled"].as_bool().unwrap_or(false))
                .map(|item| item["weighted_contribution"].as_f64().unwrap_or(0.0))
                .sum();

            let entry_pos_weight: f64 = escores
                .iter()
                .filter(|item| item["enabled"].as_bool().unwrap_or(false))
                .map(|item| item["weight"].as_f64().unwrap_or(0.0))
                .filter(|&w| w > 0.0)
                .sum();

            let entry_abs_weight: f64 = escores
                .iter()
                .filter(|item| item["enabled"].as_bool().unwrap_or(false))
                .map(|item| item["weight"].as_f64().unwrap_or(0.0).abs())
                .sum();

            let denom_weight = if entry_pos_weight > 0.0 {
                entry_pos_weight
            } else {
                entry_abs_weight
            };

            let relevance_pct = if denom_weight > 0.0 {
                (weighted_sum / denom_weight) * 100.0
            } else {
                0.0
            };

            let is_scored = !escores.is_empty();
            let mut d = Self::row_to_entry_basic(&er);
            if let Some(obj) = d.as_object_mut() {
                if eff_allowed.is_some() {
                    obj.insert("all_query_scores".to_string(), json!(all_escores));
                }
                obj.insert("query_scores".to_string(), json!(escores));
                obj.insert("weighted_score".to_string(), json!(round4(weighted_sum)));
                obj.insert(
                    "max_possible_score".to_string(),
                    json!(round4(entry_pos_weight)),
                );
                obj.insert("relevance_pct".to_string(), json!(round1(relevance_pct)));
                obj.insert("is_scored".to_string(), json!(is_scored));
            }
            results.push(d);
        }

        results.sort_by(|a, b| {
            let a_scored = a["is_scored"].as_bool().unwrap_or(false);
            let b_scored = b["is_scored"].as_bool().unwrap_or(false);
            let a_w = a["weighted_score"].as_f64().unwrap_or(0.0);
            let b_w = b["weighted_score"].as_f64().unwrap_or(0.0);
            let a_pub = a["published_at"].as_str().unwrap_or("");
            let b_pub = b["published_at"].as_str().unwrap_or("");
            let a_id = a["id"].as_i64().unwrap_or(0);
            let b_id = b["id"].as_i64().unwrap_or(0);

            b_scored
                .cmp(&a_scored)
                .then_with(|| b_w.partial_cmp(&a_w).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| b_pub.cmp(a_pub))
                .then_with(|| b_id.cmp(&a_id))
        });

        Ok(results)
    }

    pub fn list_entries_filtered(
        &self,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let conn = self.connect()?;
        let all_queries_map = Self::load_queries_map_on_conn(&conn)?;
        Self::list_entries_filtered_on_conn(&conn, status, feed_ids, search, &all_queries_map, None)
    }

    pub fn list_entries_with_ranking(
        &self,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
        ranking_id: Option<i64>,
        explicit_query_ids: Option<&[i64]>,
    ) -> Result<Vec<Value>, String> {
        self.list_entries_with_ranking_opts(
            status,
            feed_ids,
            search,
            ranking_id,
            explicit_query_ids,
            false,
        )
    }

    pub fn list_entries_with_ranking_opts(
        &self,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
        ranking_id: Option<i64>,
        explicit_query_ids: Option<&[i64]>,
        force_all_queries: bool,
    ) -> Result<Vec<Value>, String> {
        let conn = self.connect()?;
        let all_queries_map = Self::load_queries_map_on_conn(&conn)?;
        let allowed_set = Self::resolve_ranking_query_set_on_conn(
            &conn,
            status,
            ranking_id,
            explicit_query_ids,
            force_all_queries,
            &all_queries_map,
        )?;
        Self::list_entries_filtered_on_conn(
            &conn,
            status,
            feed_ids,
            search,
            &all_queries_map,
            allowed_set.as_ref(),
        )
    }

    fn resolve_ranking_query_set_on_conn(
        conn: &SqliteConn,
        status: &str,
        ranking_id: Option<i64>,
        explicit_query_ids: Option<&[i64]>,
        force_all_queries: bool,
        all_queries_map: &HashMap<i64, Value>,
    ) -> Result<Option<HashSet<i64>>, String> {
        if status != "active" {
            return Ok(None);
        }
        if let Some(qids) = explicit_query_ids {
            let set: HashSet<i64> = qids.iter().copied().filter(|&x| x > 0).collect();
            return Ok(Some(set));
        }
        if force_all_queries {
            return Ok(None);
        }
        if let Some(rid) = ranking_id {
            if !Self::has_table_on_conn(conn, "rankings") {
                return Err(format!("Ranking id={rid} not found."));
            }
            let rows = conn.query_rows("SELECT * FROM rankings WHERE id = ?", &[rid.into()])?;
            let Some(first) = rows.first() else {
                return Err(format!("Ranking id={rid} not found."));
            };
            let rk = Self::deserialize_ranking(first);
            let set: HashSet<i64> = rk["query_ids"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_i64()).collect())
                .unwrap_or_default();
            return Ok(Some(set));
        }
        let (_def_name, use_all_queries, subset_ids) =
            Self::read_default_ranking_raw_on_conn(conn)?;
        if use_all_queries {
            Ok(None)
        } else {
            let set: HashSet<i64> = subset_ids
                .into_iter()
                .filter(|id| all_queries_map.contains_key(id))
                .collect();
            Ok(Some(set))
        }
    }

    pub fn compute_feed_relevance_stats_from_entries(entries: &[Value]) -> Map<String, Value> {
        let mut by_feed: HashMap<i64, (usize, Vec<f64>)> = HashMap::new();
        for e in entries {
            if let Some(fid) = e.get("feed_id").and_then(|v| v.as_i64()) {
                let entry_stat = by_feed.entry(fid).or_insert_with(|| (0, Vec::new()));
                entry_stat.0 += 1;
                if e.get("is_scored")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    let pct = e
                        .get("relevance_pct")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0);
                    entry_stat.1.push(pct);
                }
            }
        }

        let mut out = Map::new();
        for (fid, (total, scored_pcts)) in by_feed {
            out.insert(
                fid.to_string(),
                json!({
                    "total": total,
                    "scored_pcts": scored_pcts,
                }),
            );
        }
        out
    }

    fn compute_feed_relevance_stats_on_conn(
        conn: &SqliteConn,
        status: &str,
        all_queries_map: &HashMap<i64, Value>,
        allowed_query_ids: Option<&HashSet<i64>>,
    ) -> Result<Map<String, Value>, String> {
        let eff_allowed = if status == "active" {
            allowed_query_ids
        } else {
            None
        };
        let entry_rows = conn.query_rows(
            "SELECT id, feed_id FROM entries WHERE status = ? AND feed_id IS NOT NULL",
            &[status.into()],
        )?;
        if entry_rows.is_empty() {
            return Ok(Map::new());
        }

        let score_rows = conn.query_rows(
            r#"
            SELECT
                es.entry_id,
                es.query_id,
                es.query_name_snapshot,
                es.query_type_snapshot,
                es.weight_snapshot,
                es.normalized_score,
                es.query_snapshot_json
            FROM entry_scores es
            JOIN entries e ON e.id = es.entry_id
            WHERE e.status = ? AND e.feed_id IS NOT NULL
            "#,
            &[status.into()],
        )?;

        // Accumulate (has_any_score, weighted_sum, pos_weight, abs_weight) per entry_id
        let mut acc_by_entry: HashMap<i64, (bool, f64, f64, f64)> = HashMap::new();
        for srd in score_rows {
            let entry_id = val_i64(&srd, "entry_id");
            let qid = val_i64(&srd, "query_id");
            if let Some(allowed) = eff_allowed {
                if !allowed.contains(&qid) {
                    continue;
                }
            }
            let q_live = all_queries_map.get(&qid);
            let q_snap: Value = serde_json::from_str(&val_str(&srd, "query_snapshot_json"))
                .unwrap_or_else(|_| json!({}));

            let snap_name = {
                let s = val_str(&srd, "query_name_snapshot");
                if !s.is_empty() {
                    s
                } else if let Some(n) = q_snap.get("name").and_then(|v| v.as_str()) {
                    n.to_string()
                } else if let Some(ql) = q_live {
                    ql["name"].as_str().unwrap_or("").to_string()
                } else {
                    String::new()
                }
            };
            let snap_type = {
                let s = val_str(&srd, "query_type_snapshot");
                if !s.is_empty() {
                    s
                } else if let Some(t) = q_snap.get("query_type").and_then(|v| v.as_str()) {
                    t.to_string()
                } else if let Some(ql) = q_live {
                    ql["query_type"].as_str().unwrap_or("noul").to_string()
                } else {
                    "noul".to_string()
                }
            };
            let snap_weight = srd
                .get("weight_snapshot")
                .and_then(|v| v.as_f64())
                .or_else(|| q_snap.get("weight").and_then(|v| v.as_f64()))
                .or_else(|| q_live.and_then(|ql| ql["weight"].as_f64()))
                .unwrap_or(1.0);
            let norm_score = val_f64(&srd, "normalized_score", 0.0);

            let (_deleted, _modified, effective_weight, is_enabled) =
                Self::resolve_effective_weight_and_enabled(
                    q_live,
                    &q_snap,
                    &snap_name,
                    &snap_type,
                    snap_weight,
                );

            let acc = acc_by_entry
                .entry(entry_id)
                .or_insert((true, 0.0, 0.0, 0.0));
            acc.0 = true;
            if is_enabled {
                acc.1 += round4(effective_weight * norm_score);
                if effective_weight > 0.0 {
                    acc.2 += effective_weight;
                }
                acc.3 += effective_weight.abs();
            }
        }

        let mut by_feed: HashMap<i64, (usize, Vec<f64>)> = HashMap::new();
        for er in entry_rows {
            let eid = val_i64(&er, "id");
            let Some(fid) = er.get("feed_id").and_then(|v| v.as_i64()) else {
                continue;
            };
            let entry_stat = by_feed.entry(fid).or_insert_with(|| (0, Vec::new()));
            entry_stat.0 += 1;
            if let Some(&(is_scored, weighted_sum, pos_w, abs_w)) = acc_by_entry.get(&eid) {
                if is_scored {
                    let denom = if pos_w > 0.0 { pos_w } else { abs_w };
                    let pct = if denom > 0.0 {
                        round1((weighted_sum / denom) * 100.0)
                    } else {
                        0.0
                    };
                    entry_stat.1.push(pct);
                }
            }
        }

        let mut out = Map::new();
        for (fid, (total, scored_pcts)) in by_feed {
            out.insert(
                fid.to_string(),
                json!({
                    "total": total,
                    "scored_pcts": scored_pcts,
                }),
            );
        }
        Ok(out)
    }

    pub fn get_feed_relevance_stats(&self, status: &str) -> Result<Map<String, Value>, String> {
        let conn = self.connect()?;
        let all_queries_map = Self::load_queries_map_on_conn(&conn)?;
        Self::compute_feed_relevance_stats_on_conn(&conn, status, &all_queries_map, None)
    }

    #[allow(clippy::type_complexity)]
    pub fn list_entries_page_bundle(
        &self,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
    ) -> Result<(Vec<Value>, Value, Map<String, Value>), String> {
        self.list_entries_page_bundle_with_ranking(status, feed_ids, search, None, None)
    }

    #[allow(clippy::type_complexity)]
    pub fn list_entries_page_bundle_with_ranking(
        &self,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
        ranking_id: Option<i64>,
        explicit_query_ids: Option<&[i64]>,
    ) -> Result<(Vec<Value>, Value, Map<String, Value>), String> {
        self.list_entries_page_bundle_with_ranking_opts(
            status,
            feed_ids,
            search,
            ranking_id,
            explicit_query_ids,
            false,
        )
    }

    #[allow(clippy::type_complexity)]
    pub fn list_entries_page_bundle_with_ranking_opts(
        &self,
        status: &str,
        feed_ids: Option<&[i64]>,
        search: Option<&str>,
        ranking_id: Option<i64>,
        explicit_query_ids: Option<&[i64]>,
        force_all_queries: bool,
    ) -> Result<(Vec<Value>, Value, Map<String, Value>), String> {
        let conn = self.connect()?;
        let all_queries_map = Self::load_queries_map_on_conn(&conn)?;
        let allowed_set = Self::resolve_ranking_query_set_on_conn(
            &conn,
            status,
            ranking_id,
            explicit_query_ids,
            force_all_queries,
            &all_queries_map,
        )?;
        let entries = Self::list_entries_filtered_on_conn(
            &conn,
            status,
            feed_ids,
            search,
            &all_queries_map,
            allowed_set.as_ref(),
        )?;
        let counts = Self::query_counts_on_conn(&conn)?;
        let is_unfiltered =
            feed_ids.is_none() && search.map(|s| s.trim().is_empty()).unwrap_or(true);
        let feed_stats = if is_unfiltered {
            Self::compute_feed_relevance_stats_from_entries(&entries)
        } else {
            Self::compute_feed_relevance_stats_on_conn(
                &conn,
                status,
                &all_queries_map,
                allowed_set.as_ref(),
            )?
        };
        Ok((entries, counts, feed_stats))
    }

    pub fn set_entry_status(&self, entry_id: i64, status: &str) -> Result<Option<Value>, String> {
        Ok(self
            .set_entry_status_with_counts(entry_id, status)?
            .map(|(entry, _counts)| entry))
    }

    pub fn set_entry_status_with_counts(
        &self,
        entry_id: i64,
        status: &str,
    ) -> Result<Option<(Value, Value)>, String> {
        if status != "active" && status != "archived" {
            return Err("status must be 'active' or 'archived'".to_string());
        }
        let archived_at: Option<String> = if status == "archived" {
            Some(utc_now_iso())
        } else {
            None
        };
        let conn = self.connect()?;
        let changes = conn.execute(
            "UPDATE entries SET status = ?, archived_at = ? WHERE id = ?",
            &[status.into(), archived_at.into(), entry_id.into()],
        )?;
        if changes == 0 {
            return Ok(None);
        }
        let rows = conn.query_rows("SELECT * FROM entries WHERE id = ?", &[entry_id.into()])?;
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        let counts = Self::query_counts_on_conn(&conn)?;
        Ok(Some((Self::row_to_entry_basic(first), counts)))
    }

    pub fn archive_entries_bulk(&self, entry_ids: &[i64]) -> Result<usize, String> {
        Ok(self.archive_entries_bulk_with_counts(entry_ids)?.0)
    }

    pub fn archive_entries_bulk_with_counts(
        &self,
        entry_ids: &[i64],
    ) -> Result<(usize, Value), String> {
        let conn = self.connect()?;
        if entry_ids.is_empty() {
            let counts = Self::query_counts_on_conn(&conn)?;
            return Ok((0, counts));
        }
        let now = utc_now_iso();
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let mut total_changes = 0usize;
        for chunk in entry_ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "UPDATE entries SET status = 'archived', archived_at = ? WHERE id IN ({placeholders}) AND status = 'active'"
            );
            let mut params: Vec<SqlParam> = Vec::with_capacity(chunk.len() + 1);
            params.push(now.clone().into());
            for &id in chunk {
                params.push(id.into());
            }
            match conn.execute(&sql, &params) {
                Ok(c) => total_changes += c,
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK;");
                    return Err(e);
                }
            }
        }
        conn.execute_batch("COMMIT;")?;
        let counts = Self::query_counts_on_conn(&conn)?;
        Ok((total_changes, counts))
    }

    pub fn unarchive_entries_bulk_with_counts(
        &self,
        entry_ids: &[i64],
    ) -> Result<(usize, Value), String> {
        let conn = self.connect()?;
        if entry_ids.is_empty() {
            let counts = Self::query_counts_on_conn(&conn)?;
            return Ok((0, counts));
        }
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let mut total_changes = 0usize;
        for chunk in entry_ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "UPDATE entries SET status = 'active', archived_at = NULL WHERE id IN ({placeholders}) AND status = 'archived'"
            );
            let params: Vec<SqlParam> = chunk.iter().map(|&id| id.into()).collect();
            match conn.execute(&sql, &params) {
                Ok(c) => total_changes += c,
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK;");
                    return Err(e);
                }
            }
        }
        conn.execute_batch("COMMIT;")?;
        let counts = Self::query_counts_on_conn(&conn)?;
        Ok((total_changes, counts))
    }

    /// Resolves flexible entry identifiers (numeric `id`, `#id`, `id:123`, full `entry_uid`,
    /// or unambiguous >=6-char hex `entry_uid` prefix) against `entries`.
    pub fn resolve_entry_identifiers(
        &self,
        raw_refs: &[String],
        status_filter: Option<&str>,
    ) -> Result<ResolvedEntrySelection, String> {
        let tokens: Vec<String> = raw_refs
            .iter()
            .flat_map(|s| s.split(','))
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect();

        if tokens.is_empty() {
            return Ok(ResolvedEntrySelection {
                matched_ids: Vec::new(),
                matched_entries: Vec::new(),
                not_found: Vec::new(),
            });
        }

        let conn = self.connect()?;
        let rows = match status_filter {
            Some(st) => conn.query_rows(
                "SELECT * FROM entries WHERE status = ? ORDER BY id ASC",
                &[st.into()],
            )?,
            None => conn.query_rows("SELECT * FROM entries ORDER BY id ASC", &[])?,
        };

        let all_entries: Vec<Value> = rows.iter().map(Self::row_to_entry_basic).collect();
        let by_id: HashMap<i64, usize> = all_entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| e["id"].as_i64().map(|id| (id, idx)))
            .collect();
        let by_uid: HashMap<String, usize> = all_entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| {
                e["entry_uid"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| (s.to_ascii_lowercase(), idx))
            })
            .collect();

        let mut seen_ids = HashSet::new();
        let mut matched_ids = Vec::new();
        let mut matched_entries = Vec::new();
        let mut not_found = Vec::new();

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum RefKind {
            Auto,
            ExplicitId,
            ExplicitUid,
        }

        let match_uid_or_prefix = |lower: &str, raw_tok: &str| -> Result<Option<usize>, String> {
            if let Some(&idx) = by_uid.get(lower) {
                return Ok(Some(idx));
            }
            if lower.len() >= 6 && lower.chars().all(|c| c.is_ascii_hexdigit()) {
                let prefix_matches: Vec<usize> = all_entries
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, e)| {
                        let uid = e["entry_uid"].as_str().unwrap_or("").to_ascii_lowercase();
                        if uid.starts_with(lower) {
                            Some(idx)
                        } else {
                            None
                        }
                    })
                    .collect();
                if prefix_matches.len() == 1 {
                    return Ok(Some(prefix_matches[0]));
                } else if prefix_matches.len() > 1 {
                    let sample: Vec<String> = prefix_matches
                        .iter()
                        .take(4)
                        .map(|&i| {
                            format!(
                                "id={} ({})",
                                all_entries[i]["id"],
                                all_entries[i]["entry_uid"].as_str().unwrap_or("")
                            )
                        })
                        .collect();
                    return Err(format!(
                        "Ambiguous entry UID prefix '{}': matches {} entries ({}). Pass the numeric id or full entry_uid.",
                        raw_tok,
                        prefix_matches.len(),
                        sample.join(", ")
                    ));
                }
            }
            Ok(None)
        };

        for raw_tok in tokens {
            let (kind, stripped) = if let Some(rest) = raw_tok
                .strip_prefix("id:")
                .or_else(|| raw_tok.strip_prefix("ID:"))
                .or_else(|| raw_tok.strip_prefix('#'))
            {
                (RefKind::ExplicitId, rest.trim())
            } else if let Some(rest) = raw_tok
                .strip_prefix("uid:")
                .or_else(|| raw_tok.strip_prefix("UID:"))
            {
                (RefKind::ExplicitUid, rest.trim())
            } else {
                (RefKind::Auto, raw_tok.as_str())
            };

            let resolved_idx: Option<usize> = match kind {
                RefKind::ExplicitId => {
                    if !stripped.is_empty() && stripped.chars().all(|c| c.is_ascii_digit()) {
                        stripped
                            .parse::<i64>()
                            .ok()
                            .filter(|&n| n > 0)
                            .and_then(|num_id| by_id.get(&num_id).copied())
                    } else {
                        None
                    }
                }
                RefKind::ExplicitUid => {
                    let lower = stripped.to_ascii_lowercase();
                    match_uid_or_prefix(&lower, &raw_tok)?
                }
                RefKind::Auto => {
                    // Canonical SQLite positive primary keys never start with '0'; tokens like "000042"
                    // are always hex UID prefixes rather than integer ID 42.
                    let id_match = if !stripped.is_empty()
                        && !stripped.starts_with('0')
                        && stripped.chars().all(|c| c.is_ascii_digit())
                    {
                        stripped
                            .parse::<i64>()
                            .ok()
                            .and_then(|num_id| by_id.get(&num_id).copied())
                    } else {
                        None
                    };

                    if let Some(id_idx) = id_match {
                        if stripped.len() >= 6 {
                            let lower = stripped.to_ascii_lowercase();
                            if let Some(uid_idx) = match_uid_or_prefix(&lower, &raw_tok)? {
                                if uid_idx != id_idx {
                                    return Err(format!(
                                        "Ambiguous identifier '{}': matches numeric entry id={} AND entry_uid '{}' (id={}). Disambiguate with 'id:{}' or 'uid:{}'.",
                                        raw_tok,
                                        all_entries[id_idx]["id"],
                                        all_entries[uid_idx]["entry_uid"].as_str().unwrap_or(""),
                                        all_entries[uid_idx]["id"],
                                        stripped,
                                        stripped
                                    ));
                                }
                            }
                        }
                        Some(id_idx)
                    } else {
                        let lower = stripped.to_ascii_lowercase();
                        match_uid_or_prefix(&lower, &raw_tok)?
                    }
                }
            };

            match resolved_idx {
                Some(idx) => {
                    let entry = &all_entries[idx];
                    let eid = entry["id"].as_i64().unwrap_or(0);
                    if eid > 0 && seen_ids.insert(eid) {
                        matched_ids.push(eid);
                        matched_entries.push(entry.clone());
                    }
                }
                None => {
                    not_found.push(raw_tok);
                }
            }
        }

        Ok(ResolvedEntrySelection {
            matched_ids,
            matched_entries,
            not_found,
        })
    }

    pub fn prune_old_archived_entries(
        &self,
        days: i64,
        now: Option<DateTime<Utc>>,
    ) -> Result<usize, String> {
        let ref_now = now.unwrap_or_else(Utc::now);
        let cutoff = ref_now - Duration::days(days);
        let cutoff_iso = cutoff.format("%Y-%m-%dT%H:%M:%S+00:00").to_string();

        let conn = self.connect()?;
        let rows = conn.query_rows(
            "SELECT id, archived_at, created_at FROM entries WHERE status = 'archived'",
            &[],
        )?;

        let mut deleted_ids: Vec<i64> = Vec::new();
        for r in rows {
            let ts_str = val_opt_str(&r, "archived_at")
                .filter(|s| !s.trim().is_empty())
                .or_else(|| val_opt_str(&r, "created_at"))
                .unwrap_or_default();
            let trimmed = ts_str.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.replace('Z', "+00:00");
            if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
                if dt.with_timezone(&Utc) < cutoff {
                    deleted_ids.push(val_i64(&r, "id"));
                }
            } else if trimmed < cutoff_iso.as_str() {
                deleted_ids.push(val_i64(&r, "id"));
            }
        }

        if deleted_ids.is_empty() {
            return Ok(0);
        }

        let placeholders = std::iter::repeat_n("?", deleted_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql =
            format!("DELETE FROM entries WHERE status = 'archived' AND id IN ({placeholders})");
        let params: Vec<SqlParam> = deleted_ids.into_iter().map(|id| id.into()).collect();
        conn.execute(&sql, &params)
    }

    pub fn reset_all_entries(&self) -> Result<usize, String> {
        let conn = self.connect()?;
        let deleted_count = conn.execute("DELETE FROM entries", &[])?;
        conn.execute("DELETE FROM entry_scores", &[])?;
        conn.execute(
            "UPDATE feeds SET last_fetched_at = NULL, last_error = NULL",
            &[],
        )?;
        Ok(deleted_count)
    }

    fn query_counts_on_conn(conn: &SqliteConn) -> Result<Value, String> {
        let has_rankings = Self::has_table_on_conn(conn, "rankings");
        let sql = if has_rankings {
            r#"
            SELECT
                (SELECT COUNT(*) FROM entries WHERE status = 'active') AS active_c,
                (SELECT COUNT(*) FROM entries WHERE status = 'archived') AS archived_c,
                (SELECT COUNT(*) FROM feeds) AS feeds_c,
                (SELECT COUNT(*) FROM queries) AS queries_c,
                (SELECT COUNT(*) FROM rankings) AS rankings_c
            "#
        } else {
            r#"
            SELECT
                (SELECT COUNT(*) FROM entries WHERE status = 'active') AS active_c,
                (SELECT COUNT(*) FROM entries WHERE status = 'archived') AS archived_c,
                (SELECT COUNT(*) FROM feeds) AS feeds_c,
                (SELECT COUNT(*) FROM queries) AS queries_c,
                0 AS rankings_c
            "#
        };
        let rows = conn.query_rows(sql, &[])?;
        let first = rows.first();
        let active_c = first.map(|r| val_i64(r, "active_c")).unwrap_or(0);
        let archived_c = first.map(|r| val_i64(r, "archived_c")).unwrap_or(0);
        let feeds_c = first.map(|r| val_i64(r, "feeds_c")).unwrap_or(0);
        let queries_c = first.map(|r| val_i64(r, "queries_c")).unwrap_or(0);
        let rankings_c = first.map(|r| val_i64(r, "rankings_c")).unwrap_or(0);

        Ok(json!({
            "active_entries": active_c,
            "archived_entries": archived_c,
            "total_remembered_entries": active_c + archived_c,
            "feeds": feeds_c,
            "queries": queries_c,
            "rankings": rankings_c,
        }))
    }

    pub fn get_counts(&self) -> Result<Value, String> {
        let conn = self.connect()?;
        Self::query_counts_on_conn(&conn)
    }

    pub fn update_entry_timestamps_for_test(
        &self,
        entry_id: i64,
        archived_at: Option<&str>,
        created_at: &str,
    ) -> Result<(), String> {
        let conn = self.connect()?;
        if let Some(arch) = archived_at {
            conn.execute(
                "UPDATE entries SET archived_at = ?1, created_at = ?2 WHERE id = ?3",
                &[
                    SqlParam::Text(arch.to_string()),
                    SqlParam::Text(created_at.to_string()),
                    SqlParam::Int(entry_id),
                ],
            )?;
        } else {
            conn.execute(
                "UPDATE entries SET created_at = ?1 WHERE id = ?2",
                &[
                    SqlParam::Text(created_at.to_string()),
                    SqlParam::Int(entry_id),
                ],
            )?;
        }
        Ok(())
    }
}
