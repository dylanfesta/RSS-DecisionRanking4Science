pub mod abstract_enricher;
pub mod agent_cli;
pub mod config_toml;
pub mod crypto_store;
pub mod database;
pub mod http_client;
pub mod jev_client;
pub mod password_popup;
pub mod rss_service;
pub mod skills_provisioner;
pub mod sqlite_conn;
pub mod text_query;
pub mod version_manager;

use crate::abstract_enricher::{
    count_entries_needing_enrichment, enrich_entries_missing_abstracts,
    enrich_entries_missing_abstracts_with_progress, EnricherEndpoints,
};
use crate::config_toml::{
    apply_toml_import, export_to_toml_with_counts, preview_toml_import, ImportApplyOptions,
};
use crate::crypto_store::{CryptoError, CryptoStore};
use crate::database::{Database, CURRENT_ENRICHER_VERSION, DEFAULT_ARCHIVE_RETENTION_DAYS};
use crate::jev_client::{
    build_jev_http_client, evaluate_entry_queries_with_client, fetch_provider_models,
    get_provider_spec, list_providers_json, normalize_wire_format, resolve_active_provider_config,
    test_single_query_with_provider,
};
use crate::rss_service::fetch_and_parse_feed;
use crate::skills_provisioner::{expand_tilde, WorkspaceManager};
use crate::text_query::{
    is_jev_query_type, is_text_query_type, normalize_query_type_alias, test_single_text_query,
};
use crate::version_manager::APP_VERSION;
use axum::{
    body::Bytes,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::any,
    Router,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
#[cfg(any(test, all(feature = "desktop", not(test))))]
use std::time::Duration;
use std::time::SystemTime;
#[cfg(all(feature = "desktop", not(test)))]
use tauri::Emitter;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub type UiEventCallback = Arc<dyn Fn(&str, Value) + Send + Sync>;

const EMBEDDED_INDEX_HTML: &str = include_str!("../../src/index.html");
const EMBEDDED_STYLES_CSS: &str = include_str!("../../src/styles.css");
const EMBEDDED_APP_JS: &str = include_str!("../../src/app.js");

const MAX_CONCURRENT_FEED_FETCHES: usize = 6;
const MAX_CONCURRENT_CLOUD_JEV_EVALS: usize = 4;

#[derive(Debug, Clone, Serialize, Default)]
pub struct FeedRefreshProgress {
    pub active: bool,
    pub cancelled: bool,
    pub phase: String,
    pub feeds_total: usize,
    pub feeds_completed: usize,
    pub new_entries_found: usize,
    pub skipped_known: usize,
    pub abstracts_total: usize,
    pub abstracts_completed: usize,
    pub abstracts_enriched: usize,
    pub jev_total: usize,
    pub jev_completed: usize,
    pub overall_completed_units: usize,
    pub overall_total_units: usize,
    pub current_item_title: String,
    pub message: String,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub crypto: CryptoStore,
    pub workspace: WorkspaceManager,
    pub enricher_endpoints: EnricherEndpoints,
    pub ui_event_emitter: Arc<RwLock<Option<UiEventCallback>>>,
    pub internal_mutation_depth: Arc<AtomicUsize>,
    pub last_internal_db_sig: Arc<Mutex<Option<(SystemTime, u64)>>>,
    pub refresh_in_progress: Arc<AtomicBool>,
    pub refresh_cancel: Arc<AtomicBool>,
    pub refresh_progress: Arc<RwLock<FeedRefreshProgress>>,
}

pub struct InternalMutationGuard {
    state: AppState,
}

impl Drop for InternalMutationGuard {
    fn drop(&mut self) {
        self.state.record_internal_db_signature();
        self.state
            .internal_mutation_depth
            .fetch_sub(1, Ordering::Release);
    }
}

pub struct RefreshRunGuard {
    state: AppState,
}

impl Drop for RefreshRunGuard {
    fn drop(&mut self) {
        self.state.record_internal_db_signature();
        if let Ok(mut g) = self.state.refresh_progress.write() {
            g.active = false;
        }
        self.state
            .refresh_in_progress
            .store(false, Ordering::Release);
    }
}

impl AppState {
    pub fn resolve_workspace_inspect_only(cli_data_dir: Option<PathBuf>) -> WorkspaceManager {
        let clean_cli_dir = cli_data_dir
            .map(|p| PathBuf::from(p.to_string_lossy().trim()))
            .filter(|p| !p.as_os_str().is_empty());
        #[cfg(not(test))]
        {
            WorkspaceManager::new_inspect_only(clean_cli_dir)
        }
        #[cfg(test)]
        {
            match clean_cli_dir {
                Some(d) => WorkspaceManager::new_for_dir_inspect_only(d),
                None => WorkspaceManager::new_inspect_only(None),
            }
        }
    }

    pub fn new(cli_data_dir: Option<PathBuf>, seed_defaults: bool) -> Result<Self, String> {
        let clean_cli_dir = cli_data_dir
            .map(|p| PathBuf::from(p.to_string_lossy().trim()))
            .filter(|p| !p.as_os_str().is_empty());
        #[cfg(not(test))]
        let workspace = WorkspaceManager::new(clean_cli_dir);
        #[cfg(test)]
        let workspace = match clean_cli_dir {
            Some(d) => WorkspaceManager::new_for_dir(d),
            None => WorkspaceManager::new(None),
        };
        let db_path = workspace.get_db_path();
        let db = Database::new(&db_path, seed_defaults)?;
        Self::from_components(db, workspace)
    }

    /// Initializes `AppState` for read-only CLI commands: tries full read-write initialization first
    /// when the data folder is writable (or does not exist yet on a writable filesystem), and
    /// falls back to `Database::open_readonly` when the folder or database is mounted read-only.
    pub fn new_readonly_tolerant(
        cli_data_dir: Option<PathBuf>,
        seed_defaults: bool,
    ) -> Result<Self, String> {
        let ws_inspect = Self::resolve_workspace_inspect_only(cli_data_dir.clone());
        let data_dir = ws_inspect.get_data_dir();
        let db_path = ws_inspect.get_db_path();
        let status = ws_inspect.get_status();
        let dir_writable_or_creatable =
            crate::skills_provisioner::can_create_or_write_directory(&data_dir);
        let db_exists = status["db_exists"].as_bool().unwrap_or(false);
        let db_writable = status["db_writable"].as_bool().unwrap_or(false);

        if dir_writable_or_creatable && (!db_exists || db_writable) {
            match Self::new(cli_data_dir, seed_defaults) {
                Ok(st) => return Ok(st),
                Err(rw_err) => {
                    if db_exists {
                        if let Ok(ro_db) = Database::open_readonly(&db_path) {
                            return Self::from_components(ro_db, ws_inspect);
                        }
                    }
                    return Err(rw_err);
                }
            }
        }

        if db_exists {
            let ro_db = Database::open_readonly(&db_path)?;
            return Self::from_components(ro_db, ws_inspect);
        }

        // Neither writable directory nor existing readable DB — return an explicit read-only diagnostic
        // naming the resolved database path and filesystem/sandbox condition.
        Err(format!(
            "Cannot open SQLite database at '{}' for reading [{}].",
            db_path.display(),
            crate::sqlite_conn::describe_db_path_condition(&db_path)
        ))
    }

    fn from_components(db: Database, workspace: WorkspaceManager) -> Result<Self, String> {
        let db_path = workspace.get_db_path();
        let crypto = CryptoStore::new(workspace.get_secrets_path());
        let initial_sig = db_files_signature(&db_path);
        Ok(Self {
            db,
            crypto,
            workspace,
            enricher_endpoints: EnricherEndpoints::default(),
            ui_event_emitter: Arc::new(RwLock::new(None)),
            internal_mutation_depth: Arc::new(AtomicUsize::new(0)),
            last_internal_db_sig: Arc::new(Mutex::new(initial_sig)),
            refresh_in_progress: Arc::new(AtomicBool::new(false)),
            refresh_cancel: Arc::new(AtomicBool::new(false)),
            refresh_progress: Arc::new(RwLock::new(FeedRefreshProgress {
                phase: "idle".to_string(),
                ..Default::default()
            })),
        })
    }

    pub fn set_ui_event_emitter<F>(&self, emitter: F)
    where
        F: Fn(&str, Value) + Send + Sync + 'static,
    {
        if let Ok(mut g) = self.ui_event_emitter.write() {
            *g = Some(Arc::new(emitter));
        }
    }

    pub fn emit_ui_event(&self, event_name: &str, payload: Value) {
        let cb_opt = self.ui_event_emitter.read().ok().and_then(|g| g.clone());
        if let Some(cb) = cb_opt {
            cb(event_name, payload);
        }
    }

    pub fn record_internal_db_signature(&self) {
        let sig = db_files_signature(&self.db.get_db_path());
        if let Ok(mut g) = self.last_internal_db_sig.lock() {
            *g = sig;
        }
    }

    pub fn begin_internal_mutation(&self) -> InternalMutationGuard {
        self.internal_mutation_depth.fetch_add(1, Ordering::AcqRel);
        InternalMutationGuard {
            state: self.clone(),
        }
    }

    pub fn try_begin_refresh(&self) -> Option<RefreshRunGuard> {
        if self
            .refresh_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.refresh_cancel.store(false, Ordering::Release);
            Some(RefreshRunGuard {
                state: self.clone(),
            })
        } else {
            None
        }
    }

    pub fn is_refreshing_feeds(&self) -> bool {
        self.refresh_in_progress.load(Ordering::Acquire)
    }

    pub fn get_refresh_progress(&self) -> FeedRefreshProgress {
        self.refresh_progress
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn emit_refresh_progress(&self, progress: FeedRefreshProgress) {
        if let Ok(mut g) = self.refresh_progress.write() {
            *g = progress.clone();
        }
        if let Ok(payload) = serde_json::to_value(&progress) {
            self.emit_ui_event("feed-refresh-progress", payload);
        }
    }

    pub fn should_emit_external_fs_update(
        &self,
        current_sig: Option<(SystemTime, u64)>,
        last_sig: &mut Option<(SystemTime, u64)>,
    ) -> bool {
        if self.internal_mutation_depth.load(Ordering::Acquire) > 0
            || self.refresh_in_progress.load(Ordering::Acquire)
        {
            *last_sig = current_sig;
            return false;
        }
        if current_sig == *last_sig {
            return false;
        }
        *last_sig = current_sig;
        let internal_sig = self.last_internal_db_sig.lock().ok().and_then(|g| *g);
        current_sig != internal_sig
    }

    pub async fn preview_feed(
        &self,
        url: &str,
        feed_id: Option<i64>,
        feed_title_override: Option<&str>,
        max_entries: usize,
        enrich_abstracts: bool,
    ) -> Result<Value, String> {
        let mut parsed =
            fetch_and_parse_feed_with_context(url, feed_id, feed_title_override, max_entries)
                .await?;
        let known_summaries = self.db.get_known_entry_summaries().unwrap_or_default();
        if let Some(entries) = parsed.get_mut("entries").and_then(|v| v.as_array_mut()) {
            let mut unseen_indices: Vec<usize> = Vec::new();
            let mut unseen_batch: Vec<Value> = Vec::new();
            for (idx, entry) in entries.iter_mut().enumerate() {
                let uid = entry
                    .get("entry_uid")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let seen = known_summaries.contains_key(&uid);
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("already_seen".to_string(), Value::Bool(seen));
                    if let Some(stored_sum) = known_summaries.get(&uid) {
                        let cur_len = obj
                            .get("summary")
                            .and_then(|v| v.as_str())
                            .map(|s| s.len())
                            .unwrap_or(0);
                        if stored_sum.len() > cur_len {
                            obj.insert("summary".to_string(), Value::String(stored_sum.clone()));
                        }
                    }
                }
                if !seen && enrich_abstracts {
                    unseen_indices.push(idx);
                    unseen_batch.push(entry.clone());
                }
            }
            if !unseen_batch.is_empty() {
                enrich_entries_missing_abstracts(&mut unseen_batch, &self.enricher_endpoints).await;
                for (pos, orig_idx) in unseen_indices.into_iter().enumerate() {
                    if let Some(new_sum) = unseen_batch[pos].get("summary").and_then(|v| v.as_str())
                    {
                        if let Some(obj) = entries[orig_idx].as_object_mut() {
                            obj.insert("summary".to_string(), Value::String(new_sum.to_string()));
                        }
                    }
                }
            }
        }
        Ok(parsed)
    }

    pub async fn enrich_stored_entries(
        &self,
        status: &str,
        feed_id: Option<i64>,
    ) -> Result<Value, String> {
        let mut batch = self
            .db
            .get_entries_for_abstract_enrichment(status, feed_id, None)?;
        let orig_map: Vec<(i64, String)> = batch
            .iter()
            .map(|e| {
                (
                    e.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                    e.get("summary")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect();
        let checked_candidates = count_entries_needing_enrichment(&batch, &self.enricher_endpoints);
        let enriched_count =
            enrich_entries_missing_abstracts(&mut batch, &self.enricher_endpoints).await;
        let mut upgraded_pairs: Vec<(i64, String)> = Vec::new();
        let mut checked_ids: Vec<i64> = Vec::with_capacity(orig_map.len());
        for (item, (eid, orig_sum)) in batch.iter().zip(orig_map.iter()) {
            if *eid > 0 {
                checked_ids.push(*eid);
            }
            let new_sum = item
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if *eid > 0 && !new_sum.is_empty() && new_sum != *orig_sum {
                upgraded_pairs.push((*eid, new_sum));
            }
        }
        self.db.apply_abstract_enrichment_upgrades(
            &checked_ids,
            &upgraded_pairs,
            false,
            CURRENT_ENRICHER_VERSION,
        )?;
        let updated_ids: Vec<i64> = upgraded_pairs.iter().map(|(id, _)| *id).collect();
        Ok(json!({
            "checked_candidates": checked_candidates,
            "candidates_checked": checked_candidates,
            "enriched_count": enriched_count,
            "updated_entry_ids": updated_ids,
        }))
    }

    pub async fn refresh_feeds(
        &self,
        req_feed_id: Option<i64>,
        evaluate_unscored_active: bool,
        skip_fetching: bool,
        skip_jev_scoring: bool,
    ) -> Result<Value, (u16, String)> {
        let _refresh_guard = self
            .try_begin_refresh()
            .ok_or_else(|| (409, "A feed update is already in progress.".to_string()))?;

        let target_feeds: Vec<Value> = if skip_fetching {
            Vec::new()
        } else {
            let all_feeds = self.db.list_feeds().map_err(|e| (400, e))?;
            if let Some(fid) = req_feed_id {
                all_feeds
                    .into_iter()
                    .filter(|f| f.get("id").and_then(|v| v.as_i64()) == Some(fid))
                    .collect()
            } else {
                all_feeds
                    .into_iter()
                    .filter(|f| f.get("enabled").and_then(json_as_bool).unwrap_or(false))
                    .collect()
            }
        };

        if target_feeds.is_empty() && !evaluate_unscored_active {
            return Err((400, "No enabled RSS feeds to update.".to_string()));
        }

        let settings = self.db.get_settings().map_err(|e| (400, e))?;
        let max_per_feed = settings
            .get("max_entries_per_feed")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(25);
        let provider_cfg = resolve_active_provider_config(&settings);

        let feeds_total = target_feeds.len();
        let mut prog = FeedRefreshProgress {
            active: true,
            cancelled: false,
            phase: "fetching_feeds".to_string(),
            feeds_total,
            feeds_completed: 0,
            message: if feeds_total > 0 {
                format!("Checking {} RSS feed(s) for new papers…", feeds_total)
            } else {
                "Checking unscored active papers…".to_string()
            },
            ..Default::default()
        };
        self.emit_refresh_progress(prog.clone());

        // Stage 1: Fetch enabled RSS feeds concurrently
        let mut feed_errors: Vec<Value> = Vec::new();
        let mut feed_fetch_outcomes: Vec<(i64, Option<String>)> = Vec::with_capacity(feeds_total);
        let mut ordered_feed_entries: Vec<(usize, Vec<Value>)> = Vec::with_capacity(feeds_total);

        if feeds_total > 0 {
            let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_FEED_FETCHES));
            let mut join_set = JoinSet::new();

            for (order_idx, f) in target_feeds.iter().enumerate() {
                let fid = f.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                let furl = f
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let ftitle = f
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let sem_cl = Arc::clone(&sem);
                join_set.spawn(async move {
                    let _permit = sem_cl.acquire_owned().await.ok();
                    let res =
                        fetch_and_parse_feed(&furl, Some(fid), Some(&ftitle), max_per_feed).await;
                    (order_idx, fid, ftitle, res)
                });
            }

            while let Some(joined) = join_set.join_next().await {
                if self.refresh_cancel.load(Ordering::Relaxed) {
                    join_set.abort_all();
                    prog.cancelled = true;
                    break;
                }
                if let Ok((order_idx, fid, ftitle, res)) = joined {
                    prog.feeds_completed += 1;
                    prog.current_item_title = ftitle.clone();
                    prog.message = format!(
                        "Fetched {} of {} RSS feed(s)…",
                        prog.feeds_completed, feeds_total
                    );
                    self.emit_refresh_progress(prog.clone());

                    match res {
                        Ok(parsed) => {
                            feed_fetch_outcomes.push((fid, None));
                            let entries_vec = parsed
                                .get("entries")
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            ordered_feed_entries.push((order_idx, entries_vec));
                        }
                        Err(err_msg) => {
                            feed_fetch_outcomes.push((fid, Some(err_msg.clone())));
                            feed_errors.push(json!({
                                "feed_id": fid,
                                "title": ftitle,
                                "error": err_msg,
                            }));
                        }
                    }
                }
            }

            let _ = self.db.mark_feeds_fetched_bulk(&feed_fetch_outcomes);
            ordered_feed_entries.sort_by_key(|(idx, _)| *idx);
        }

        let mut all_parsed_entries: Vec<Value> = Vec::new();
        for (_idx, batch) in ordered_feed_entries {
            all_parsed_entries.extend(batch);
        }

        let total_parsed = all_parsed_entries.len();
        let mut seen_uids = self.db.get_known_entry_uids().map_err(|e| (400, e))?;
        let mut unseen_entries: Vec<Value> = Vec::new();
        for item in all_parsed_entries {
            let uid = item
                .get("entry_uid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if uid.is_empty() || seen_uids.contains(&uid) {
                continue;
            }
            seen_uids.insert(uid);
            unseen_entries.push(item);
        }

        let enabled_queries = self.db.list_queries(true).map_err(|e| (400, e))?;
        let enabled_jev_queries: Vec<Value> = if skip_jev_scoring {
            Vec::new()
        } else {
            enabled_queries
                .iter()
                .filter(|q| {
                    q.get("query_type")
                        .and_then(|v| v.as_str())
                        .map(is_jev_query_type)
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        };
        let enabled_text_queries: Vec<Value> = enabled_queries
            .iter()
            .filter(|q| {
                q.get("query_type")
                    .and_then(|v| v.as_str())
                    .map(is_text_query_type)
                    .unwrap_or(false)
            })
            .cloned()
            .collect();

        let api_key = self
            .crypto
            .get_api_key_for_provider(&provider_cfg.provider_id);
        let effective_key = if let Some(ref k) = api_key {
            Some(k.clone())
        } else if !provider_cfg.requires_key {
            Some(String::new())
        } else {
            None
        };

        let mut text_unscored_evaluated = 0usize;
        if evaluate_unscored_active && !enabled_text_queries.is_empty() {
            let text_qids: Vec<i64> = enabled_text_queries
                .iter()
                .filter_map(|q| q.get("id").and_then(|v| v.as_i64()))
                .collect();
            let missing_text_entries = self
                .db
                .get_unscored_active_entries(&text_qids)
                .map_err(|e| (400, e))?;
            let missing_eids: Vec<i64> = missing_text_entries
                .iter()
                .filter_map(|e| e.get("id").and_then(|v| v.as_i64()))
                .collect();
            if !missing_eids.is_empty() {
                text_unscored_evaluated = self
                    .db
                    .evaluate_all_text_queries_for_entries(&missing_eids)
                    .unwrap_or(0);
            }
        }

        let mut pre_existing_unscored: Vec<(Value, Vec<Value>)> = Vec::new();
        if evaluate_unscored_active && !enabled_jev_queries.is_empty() {
            let q_map: HashMap<i64, Value> = enabled_jev_queries
                .iter()
                .filter_map(|q| {
                    q.get("id")
                        .and_then(|v| v.as_i64())
                        .map(|id| (id, q.clone()))
                })
                .collect();
            let q_ids: Vec<i64> = q_map.keys().copied().collect();
            let unscored_active = self
                .db
                .get_unscored_active_entries(&q_ids)
                .map_err(|e| (400, e))?;
            for entry in unscored_active {
                let missing_qs: Vec<Value> = entry
                    .get("missing_query_ids")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_i64().and_then(|qid| q_map.get(&qid).cloned()))
                            .collect()
                    })
                    .unwrap_or_default();
                if !missing_qs.is_empty() {
                    pre_existing_unscored.push((entry, missing_qs));
                }
            }
        }

        let discovered_new_count = unseen_entries.len();
        let skipped_prelim = total_parsed.saturating_sub(discovered_new_count);

        let legacy_active_all = self
            .db
            .get_entries_for_abstract_enrichment(
                "active",
                req_feed_id,
                Some(CURRENT_ENRICHER_VERSION),
            )
            .map_err(|e| (400, e))?;
        let all_legacy_checked_ids: Vec<i64> = legacy_active_all
            .iter()
            .filter_map(|e| e.get("id").and_then(|v| v.as_i64()))
            .collect();
        let legacy_candidates: Vec<Value> = legacy_active_all
            .into_iter()
            .filter(|e| {
                count_entries_needing_enrichment(std::slice::from_ref(e), &self.enricher_endpoints)
                    > 0
            })
            .collect();
        let legacy_orig_summaries: Vec<(i64, String)> = legacy_candidates
            .iter()
            .map(|e| {
                (
                    e.get("id").and_then(|v| v.as_i64()).unwrap_or(0),
                    e.get("summary")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect();

        let unseen_len = unseen_entries.len();
        let mut combined_enrichment_batch = unseen_entries;
        combined_enrichment_batch.extend(legacy_candidates);

        let abstracts_total = if self.refresh_cancel.load(Ordering::Relaxed) {
            0
        } else {
            count_entries_needing_enrichment(&combined_enrichment_batch, &self.enricher_endpoints)
        };
        let planned_jev_total = if !enabled_jev_queries.is_empty() && effective_key.is_some() {
            discovered_new_count + pre_existing_unscored.len()
        } else {
            0
        };
        let overall_total_units = abstracts_total + planned_jev_total;

        prog.new_entries_found = discovered_new_count;
        prog.skipped_known = skipped_prelim;
        prog.abstracts_total = abstracts_total;
        prog.jev_total = planned_jev_total;
        prog.overall_total_units = overall_total_units;
        prog.overall_completed_units = 0;

        // Stage 2: Check & enrich missing/short/standfirst abstracts with live progress
        let mut abstracts_enriched = 0usize;
        if abstracts_total > 0 && !self.refresh_cancel.load(Ordering::Relaxed) {
            prog.phase = "enriching_abstracts".to_string();
            prog.current_item_title.clear();
            prog.message = format!("Checking & enriching abstracts (0 / {})…", abstracts_total);
            self.emit_refresh_progress(prog.clone());

            let state_for_cb = self.clone();
            let mut cb_prog = prog.clone();
            abstracts_enriched = enrich_entries_missing_abstracts_with_progress(
                &mut combined_enrichment_batch,
                &self.enricher_endpoints,
                Some(&self.refresh_cancel),
                move |done, total, enriched, title| {
                    cb_prog.abstracts_completed = done;
                    cb_prog.abstracts_enriched = enriched;
                    cb_prog.overall_completed_units = done;
                    cb_prog.current_item_title = title.to_string();
                    cb_prog.message =
                        format!("Checking & enriching abstracts ({} / {})…", done, total);
                    state_for_cb.emit_refresh_progress(cb_prog.clone());
                },
            )
            .await;

            prog.abstracts_completed = self.get_refresh_progress().abstracts_completed;
            prog.abstracts_enriched = abstracts_enriched;
            prog.overall_completed_units = prog.abstracts_completed;
        }

        let enriched_legacy_slice = combined_enrichment_batch.split_off(unseen_len);
        let unseen_entries = combined_enrichment_batch;

        let mut upgraded_legacy_pairs: Vec<(i64, String)> = Vec::new();
        for (item, (eid, orig_sum)) in enriched_legacy_slice
            .iter()
            .zip(legacy_orig_summaries.iter())
        {
            let new_sum = item
                .get("summary")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if *eid > 0 && !new_sum.is_empty() && new_sum != *orig_sum {
                upgraded_legacy_pairs.push((*eid, new_sum));
            }
        }

        let repaired_existing_entries = if !self.refresh_cancel.load(Ordering::Relaxed)
            && (!all_legacy_checked_ids.is_empty() || !upgraded_legacy_pairs.is_empty())
        {
            let clear_stale_scores = !enabled_jev_queries.is_empty() && effective_key.is_none();
            self.db
                .apply_abstract_enrichment_upgrades(
                    &all_legacy_checked_ids,
                    &upgraded_legacy_pairs,
                    clear_stale_scores,
                    CURRENT_ENRICHER_VERSION,
                )
                .map_err(|e| (400, e))?
        } else {
            Vec::new()
        };

        // Stage 3: Persist new entries in a single SQLite transaction
        let newly_inserted =
            if self.refresh_cancel.load(Ordering::Relaxed) && discovered_new_count == 0 {
                Vec::new()
            } else {
                prog.phase = "saving_entries".to_string();
                self.db
                    .insert_new_entries(&unseen_entries)
                    .map_err(|e| (400, e))?
            };
        let skipped_known = total_parsed.saturating_sub(newly_inserted.len());
        prog.new_entries_found = newly_inserted.len();
        prog.skipped_known = skipped_known;

        let mut entries_to_evaluate: Vec<(Value, Vec<Value>)> = Vec::new();
        if !enabled_jev_queries.is_empty() {
            let mut queued_ids: std::collections::HashSet<i64> = std::collections::HashSet::new();
            for entry in &newly_inserted {
                if let Some(eid) = entry.get("id").and_then(|v| v.as_i64()) {
                    queued_ids.insert(eid);
                }
                entries_to_evaluate.push((entry.clone(), enabled_jev_queries.clone()));
            }
            for entry in &repaired_existing_entries {
                let eid = entry.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                if eid > 0 && queued_ids.insert(eid) {
                    entries_to_evaluate.push((entry.clone(), enabled_jev_queries.clone()));
                }
            }
            for (entry, missing_qs) in pre_existing_unscored {
                let eid = entry.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                if !queued_ids.contains(&eid) {
                    entries_to_evaluate.push((entry, missing_qs));
                }
            }
        }

        let mut evaluated_count =
            if enabled_jev_queries.is_empty() && !enabled_text_queries.is_empty() {
                newly_inserted.len() + repaired_existing_entries.len() + text_unscored_evaluated
            } else {
                0usize
            };
        let mut evaluation_errors: Vec<Value> = Vec::new();

        // Stage 4: Concurrent Jev ranking with pooled HTTP client & live progress
        if !entries_to_evaluate.is_empty()
            && !enabled_jev_queries.is_empty()
            && !self.refresh_cancel.load(Ordering::Relaxed)
        {
            if let Some(ref key_str) = effective_key {
                let actual_jev_total = entries_to_evaluate.len();
                prog.jev_total = actual_jev_total;
                prog.overall_total_units = prog.abstracts_completed + actual_jev_total;
                prog.phase = "scoring_jev".to_string();
                prog.current_item_title.clear();
                prog.message = format!("Ranking papers with Jev (0 / {})…", actual_jev_total);
                self.emit_refresh_progress(prog.clone());

                let jev_client = build_jev_http_client(&provider_cfg).map_err(|e| (400, e))?;
                let jev_concurrency = if provider_cfg.provider_id == "local-decider" {
                    1usize
                } else {
                    MAX_CONCURRENT_CLOUD_JEV_EVALS
                };
                let sem = Arc::new(Semaphore::new(jev_concurrency));
                let shared_cfg = Arc::new(provider_cfg.clone());
                let shared_key = Arc::new(key_str.clone());
                let mut join_set = JoinSet::new();

                for (entry_obj, qs) in entries_to_evaluate {
                    if self.refresh_cancel.load(Ordering::Relaxed) {
                        prog.cancelled = true;
                        break;
                    }
                    let sem_cl = Arc::clone(&sem);
                    let cli = jev_client.clone();
                    let cfg_cl = Arc::clone(&shared_cfg);
                    let key_cl = Arc::clone(&shared_key);
                    let cancel_cl = Arc::clone(&self.refresh_cancel);
                    join_set.spawn(async move {
                        let Ok(_permit) = sem_cl.acquire_owned().await else {
                            return None;
                        };
                        if cancel_cl.load(Ordering::Relaxed) {
                            return None;
                        }
                        let eid = entry_obj.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                        let etitle = entry_obj
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let res = evaluate_entry_queries_with_client(
                            &cli, &entry_obj, &qs, &key_cl, &cfg_cl,
                        )
                        .await;
                        Some((eid, etitle, res))
                    });
                }

                while let Some(joined) = join_set.join_next().await {
                    if self.refresh_cancel.load(Ordering::Relaxed) {
                        prog.cancelled = true;
                        join_set.abort_all();
                        break;
                    }
                    let Ok(Some((eid, etitle, eval_res))) = joined else {
                        continue;
                    };
                    match eval_res {
                        Ok(scores) => {
                            if let Err(e) = self.db.save_entry_scores(eid, &scores) {
                                evaluation_errors.push(json!({
                                    "entry_id": eid,
                                    "title": etitle.clone(),
                                    "error": e,
                                }));
                            } else {
                                evaluated_count += 1;
                            }
                        }
                        Err(e) => {
                            evaluation_errors.push(json!({
                                "entry_id": eid,
                                "title": etitle.clone(),
                                "error": e,
                            }));
                        }
                    }
                    prog.jev_completed += 1;
                    prog.overall_completed_units = prog.abstracts_completed + prog.jev_completed;
                    prog.current_item_title = etitle;
                    prog.message = format!(
                        "Ranking papers with Jev ({} / {})…",
                        prog.jev_completed, actual_jev_total
                    );
                    self.emit_refresh_progress(prog.clone());
                }
            } else {
                evaluation_errors.push(json!({
                    "entry_id": Value::Null,
                    "title": "API Key Locked",
                    "error": format!(
                        "Fetched {} new entries, but the {} API key is locked. Unlock your API key and click 'Score Unscored Active' to rank them.",
                        newly_inserted.len(),
                        provider_cfg.provider_name
                    ),
                }));
            }
        }

        let was_cancelled = self.refresh_cancel.load(Ordering::Relaxed);
        prog.cancelled = was_cancelled;
        prog.active = false;
        prog.phase = "done".to_string();
        if !was_cancelled {
            prog.overall_completed_units = prog.overall_total_units;
        }
        prog.current_item_title.clear();
        prog.message = if was_cancelled {
            format!(
                "Update cancelled ({} new saved, {} ranked).",
                newly_inserted.len(),
                evaluated_count
            )
        } else {
            format!(
                "Complete: {} new entries, {} ranked by Jev.",
                newly_inserted.len(),
                evaluated_count
            )
        };
        self.emit_refresh_progress(prog);

        let counts = self.db.get_counts().map_err(|e| (400, e))?;
        Ok(json!({
            "feeds_fetched": feeds_total,
            "feed_errors": feed_errors,
            "total_parsed": total_parsed,
            "skipped_known": skipped_known,
            "newly_inserted": newly_inserted.len(),
            "abstracts_enriched": abstracts_enriched,
            "entries_evaluated": evaluated_count,
            "evaluation_errors": evaluation_errors,
            "cancelled": was_cancelled,
            "counts": counts,
        }))
    }
}

fn parse_query_params(query_str: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query_str.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        map.insert(url_decode(k), url_decode(v));
    }
    map
}

fn url_decode(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let raw = input.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'+' {
            bytes.push(b' ');
            i += 1;
        } else if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex_str) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
            bytes.push(raw[i]);
            i += 1;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

fn json_as_bool(v: &Value) -> Option<bool> {
    if let Some(b) = v.as_bool() {
        Some(b)
    } else if let Some(n) = v.as_i64() {
        Some(n != 0)
    } else if let Some(s) = v.as_str() {
        match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    } else {
        None
    }
}

fn build_auth_status_json(state: &AppState) -> Value {
    let settings = state.db.get_settings().unwrap_or_default();
    let active_prov = resolve_active_provider_config(&settings);
    let masked_for_active = state
        .crypto
        .get_masked_key_for_provider(&active_prov.provider_id);
    let is_unlocked_for_active = if active_prov.requires_key {
        masked_for_active.is_some()
    } else {
        true
    };
    json!({
        "has_saved_key": state.crypto.has_saved_key(),
        "is_unlocked": is_unlocked_for_active,
        "any_unlocked": state.crypto.is_unlocked(),
        "masked_key": masked_for_active,
        "unlocked_providers": state.crypto.list_unlocked_providers(),
        "active_provider_id": active_prov.provider_id,
        "active_provider_name": active_prov.provider_name,
        "requires_key": active_prov.requires_key,
        "portal_url": active_prov.portal_url,
        "active_provider": active_prov,
    })
}

pub async fn dispatch_api_request(
    state: &AppState,
    method: &str,
    full_path: &str,
    body: Option<Value>,
) -> Result<Value, (u16, String)> {
    let method_upper = method.trim().to_uppercase();
    let (path, query_str) = match full_path.split_once('?') {
        Some((p, q)) => (p, q),
        None => (full_path, ""),
    };
    let query_params = parse_query_params(query_str);
    let body_obj = body.unwrap_or_else(|| json!({}));

    // --- Auth / Encryption Endpoints ---
    if path == "/api/auth/status" && method_upper == "GET" {
        return Ok(build_auth_status_json(state));
    }

    if path == "/api/auth/setup" && method_upper == "POST" {
        let api_key = body_obj
            .get("api_key")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let password = body_obj
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let provider_id = body_obj
            .get("provider_id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut updates = HashMap::new();
        if let Some(ref pid) = provider_id {
            let spec = get_provider_spec(pid);
            updates.insert("ai_provider".to_string(), spec.id.to_string());
            if body_obj.get("provider_api_url").is_none()
                && body_obj.get("custom_base_url").is_none()
            {
                updates.insert("provider_api_url".to_string(), spec.api_url.to_string());
            }
            if body_obj.get("provider_wire_format").is_none() {
                updates.insert(
                    "provider_wire_format".to_string(),
                    spec.wire_format.to_string(),
                );
            }
            if body_obj.get("jev_model").is_none() {
                updates.insert("jev_model".to_string(), spec.default_model.to_string());
            }
        }
        if let Some(wf) = body_obj
            .get("provider_wire_format")
            .and_then(|v| v.as_str())
        {
            if !wf.trim().is_empty() {
                updates.insert(
                    "provider_wire_format".to_string(),
                    normalize_wire_format(wf).to_string(),
                );
            }
        }
        if let Some(m) = body_obj.get("jev_model").and_then(|v| v.as_str()) {
            if !m.trim().is_empty() {
                updates.insert("jev_model".to_string(), m.trim().to_string());
            }
        }
        if let Some(api_u) = body_obj
            .get("provider_api_url")
            .or_else(|| body_obj.get("custom_base_url"))
            .and_then(|v| v.as_str())
        {
            let clean = api_u.trim();
            if !clean.is_empty() {
                if !clean.starts_with("http://") && !clean.starts_with("https://") {
                    return Err((
                        400,
                        "Provider Decisions API URL must start with http:// or https://."
                            .to_string(),
                    ));
                }
                updates.insert("provider_api_url".to_string(), clean.to_string());
            }
        }
        if let Some(pu) = body_obj.get("custom_portal_url").and_then(|v| v.as_str()) {
            updates.insert("custom_portal_url".to_string(), pu.trim().to_string());
        }
        if let Some(cn) = body_obj
            .get("custom_provider_name")
            .and_then(|v| v.as_str())
        {
            updates.insert("custom_provider_name".to_string(), cn.trim().to_string());
        }
        if !updates.is_empty() {
            let _ = state.db.update_settings(&updates);
        }

        let settings = state.db.get_settings().unwrap_or_default();
        let active_prov = resolve_active_provider_config(&settings);
        let eff_pid = provider_id.as_deref().unwrap_or(&active_prov.provider_id);

        if !api_key.trim().is_empty() || active_prov.requires_key {
            state
                .crypto
                .save_api_key_for_provider(Some(eff_pid), api_key, password)
                .map_err(|e| (400, e.to_string()))?;
        }
        return Ok(build_auth_status_json(state));
    }

    if path == "/api/auth/unlock" && method_upper == "POST" {
        let password = body_obj
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        match state.crypto.unlock_api_key(password) {
            Ok(_) => return Ok(build_auth_status_json(state)),
            Err(CryptoError::NotFound(m)) => return Err((404, m)),
            Err(CryptoError::DecryptionError(m)) => return Err((401, m)),
            Err(e) => return Err((400, e.to_string())),
        }
    }

    if path == "/api/auth/lock" && method_upper == "POST" {
        state.crypto.lock();
        return Ok(build_auth_status_json(state));
    }

    if path == "/api/auth/key" && method_upper == "DELETE" {
        state.crypto.delete_saved_key();
        return Ok(build_auth_status_json(state));
    }

    // --- Workspace / AI Skills Folder Endpoints ---
    if path == "/api/workspace" && method_upper == "GET" {
        let mut ws = state.workspace.get_status();
        if let Some(obj) = ws.as_object_mut() {
            obj.insert(
                "upgrade_report".to_string(),
                serde_json::to_value(state.db.get_last_upgrade_report())
                    .unwrap_or_else(|_| json!({})),
            );
        }
        return Ok(ws);
    }

    if path == "/api/workspace" && method_upper == "PUT" {
        let data_dir = body_obj
            .get("data_dir")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let new_dir = state
            .workspace
            .set_data_dir(data_dir)
            .map_err(|e| (400, e))?;
        state
            .db
            .set_db_path(state.workspace.get_db_path(), true)
            .map_err(|e| (400, e))?;
        state.crypto.set_secret_path(new_dir.join("secrets.enc"));
        let mut ws = state.workspace.get_status();
        if let Some(obj) = ws.as_object_mut() {
            obj.insert(
                "upgrade_report".to_string(),
                serde_json::to_value(state.db.get_last_upgrade_report())
                    .unwrap_or_else(|_| json!({})),
            );
        }
        return Ok(ws);
    }

    if path == "/api/workspace/resync" && method_upper == "POST" {
        return state.workspace.provision_workspace().map_err(|e| (400, e));
    }

    if path == "/api/workspace/open" && method_upper == "POST" {
        state
            .workspace
            .open_in_file_manager()
            .map_err(|e| (400, e))?;
        return Ok(json!({ "opened": true }));
    }

    if path == "/api/open-url" && method_upper == "POST" {
        let url = body_obj
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if url.is_empty() || (!url.starts_with("http://") && !url.starts_with("https://")) {
            return Err((400, "A valid http(s) URL is required.".to_string()));
        }
        open::that(url).map_err(|e| (400, format!("Failed to open URL: {}", e)))?;
        return Ok(json!({ "opened": true }));
    }

    // --- Providers & Settings Endpoints ---
    if path == "/api/providers" && method_upper == "GET" {
        let settings = state.db.get_settings().map_err(|e| (400, e))?;
        let active_provider = resolve_active_provider_config(&settings);
        return Ok(json!({
            "providers": list_providers_json(),
            "active_provider": active_provider,
            "settings": settings,
        }));
    }

    if path == "/api/providers/models" && method_upper == "POST" {
        let mut settings = state.db.get_settings().map_err(|e| (400, e))?;
        if let Some(pid) = body_obj.get("provider_id").and_then(|v| v.as_str()) {
            if !pid.trim().is_empty() {
                settings.insert("ai_provider".to_string(), pid.trim().to_lowercase());
            }
        }
        if let Some(bu) = body_obj
            .get("provider_api_url")
            .or_else(|| body_obj.get("custom_base_url"))
            .and_then(|v| v.as_str())
        {
            if !bu.trim().is_empty() {
                settings.insert("provider_api_url".to_string(), bu.trim().to_string());
            }
        }
        let cfg = resolve_active_provider_config(&settings);
        let api_key = state.crypto.get_api_key_for_provider(&cfg.provider_id);
        let (models, source) = fetch_provider_models(&cfg, api_key.as_deref())
            .await
            .map_err(|e| (400, e))?;
        return Ok(json!({
            "provider_id": cfg.provider_id,
            "models": models,
            "source": source,
        }));
    }

    if path == "/api/settings" && method_upper == "GET" {
        let pruned_archived = state
            .db
            .prune_old_archived_entries(DEFAULT_ARCHIVE_RETENTION_DAYS, None)
            .unwrap_or(0);
        let settings = state.db.get_settings().map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        let active_provider = resolve_active_provider_config(&settings);
        return Ok(json!({
            "app_version": APP_VERSION,
            "upgrade_report": state.db.get_last_upgrade_report(),
            "settings": settings,
            "counts": counts,
            "pruned_archived": pruned_archived,
            "providers": list_providers_json(),
            "active_provider": active_provider,
        }));
    }

    if path == "/api/settings" && method_upper == "PUT" {
        let mut updates = HashMap::new();
        if let Some(p) = body_obj.get("ai_provider").and_then(|v| v.as_str()) {
            if !p.trim().is_empty() {
                let spec = get_provider_spec(p);
                updates.insert("ai_provider".to_string(), spec.id.to_string());
                if body_obj.get("provider_wire_format").is_none() {
                    updates.insert(
                        "provider_wire_format".to_string(),
                        spec.wire_format.to_string(),
                    );
                }
            }
        }
        if let Some(wf) = body_obj
            .get("provider_wire_format")
            .and_then(|v| v.as_str())
        {
            if !wf.trim().is_empty() {
                updates.insert(
                    "provider_wire_format".to_string(),
                    normalize_wire_format(wf).to_string(),
                );
            }
        }
        if let Some(m) = body_obj.get("jev_model").and_then(|v| v.as_str()) {
            let clean = m.trim();
            if clean.is_empty() {
                return Err((400, "Jev model name cannot be empty.".to_string()));
            }
            updates.insert("jev_model".to_string(), clean.to_string());
        }
        if let Some(api_u) = body_obj
            .get("provider_api_url")
            .or_else(|| body_obj.get("custom_base_url"))
            .and_then(|v| v.as_str())
        {
            let clean = api_u.trim();
            if !clean.is_empty() {
                if !clean.starts_with("http://") && !clean.starts_with("https://") {
                    return Err((
                        400,
                        "Provider Decisions API URL must start with http:// or https://."
                            .to_string(),
                    ));
                }
                updates.insert("provider_api_url".to_string(), clean.to_string());
            }
        }
        if let Some(cn) = body_obj
            .get("custom_provider_name")
            .and_then(|v| v.as_str())
        {
            updates.insert("custom_provider_name".to_string(), cn.trim().to_string());
        }
        if let Some(pu) = body_obj.get("custom_portal_url").and_then(|v| v.as_str()) {
            updates.insert("custom_portal_url".to_string(), pu.trim().to_string());
        }
        if let Some(max_e) = body_obj.get("max_entries_per_feed") {
            let parsed = max_e
                .as_i64()
                .or_else(|| max_e.as_str().and_then(|s| s.parse::<i64>().ok()))
                .unwrap_or(25)
                .clamp(1, 200);
            updates.insert("max_entries_per_feed".to_string(), parsed.to_string());
        }
        let settings = state.db.update_settings(&updates).map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        let active_provider = resolve_active_provider_config(&settings);
        return Ok(json!({
            "settings": settings,
            "counts": counts,
            "providers": list_providers_json(),
            "active_provider": active_provider,
        }));
    }

    // --- Feeds Endpoints ---
    if path == "/api/feeds" && method_upper == "GET" {
        let feeds = state.db.list_feeds().map_err(|e| (400, e))?;
        return Ok(json!({ "feeds": feeds }));
    }

    if path == "/api/feeds" && method_upper == "POST" {
        let title = body_obj.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let url = body_obj.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let category = body_obj
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or("General");
        let tags = body_obj
            .get("tags")
            .and_then(Database::parse_tags_from_value)
            .unwrap_or_default();
        let enabled = body_obj
            .get("enabled")
            .and_then(json_as_bool)
            .unwrap_or(true);

        if title.trim().is_empty() || url.trim().len() < 4 {
            return Err((
                400,
                "Could not create feed: title and valid url are required.".to_string(),
            ));
        }
        let feed = state
            .db
            .create_feed_with_tags(title, url, category, &tags, enabled)
            .map_err(|e| (400, format!("Could not create feed: {}", e)))?;
        return Ok(json!({ "feed": feed }));
    }

    if path == "/api/feeds/test" && method_upper == "POST" {
        let mut target_url = body_obj
            .get("url")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let feed_id = body_obj.get("feed_id").and_then(|v| v.as_i64());
        let max_entries = body_obj
            .get("max_entries")
            .and_then(|v| v.as_u64())
            .unwrap_or(20) as usize;
        let mut feed_title_override: Option<String> = None;

        if let Some(fid) = feed_id {
            if target_url.as_deref().unwrap_or("").trim().is_empty() {
                let feed_obj = state
                    .db
                    .get_feed(fid)
                    .map_err(|e| (400, e))?
                    .ok_or_else(|| (404, "Feed not found.".to_string()))?;
                target_url = feed_obj
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                feed_title_override = feed_obj
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
            }
        }

        let url_str = target_url.unwrap_or_default();
        if url_str.trim().is_empty() {
            return Err((400, "A feed URL or feed_id is required.".to_string()));
        }

        let parsed = state
            .preview_feed(
                &url_str,
                feed_id,
                feed_title_override.as_deref(),
                max_entries,
                true,
            )
            .await
            .map_err(|e| (400, format!("RSS fetch/parse failed: {}", e)))?;
        return Ok(parsed);
    }

    if path == "/api/feeds/refresh/progress" && method_upper == "GET" {
        let prog = state.get_refresh_progress();
        return Ok(serde_json::to_value(prog).unwrap_or_else(|_| json!({})));
    }

    if path == "/api/feeds/refresh/cancel" && method_upper == "POST" {
        state.refresh_cancel.store(true, Ordering::SeqCst);
        let mut prog = state.get_refresh_progress();
        if prog.active {
            prog.cancelled = true;
            prog.message = "Cancelling after in-flight requests finish…".to_string();
            state.emit_refresh_progress(prog);
        }
        return Ok(json!({
            "cancelling": true,
            "active": state.is_refreshing_feeds(),
        }));
    }

    if path == "/api/feeds/refresh" && method_upper == "POST" {
        let req_feed_id = body_obj.get("feed_id").and_then(|v| v.as_i64());
        let evaluate_unscored_active = body_obj
            .get("evaluate_unscored_active")
            .and_then(json_as_bool)
            .unwrap_or(false);
        let skip_fetching = body_obj
            .get("skip_fetching")
            .and_then(json_as_bool)
            .unwrap_or(false);
        let skip_scoring = body_obj
            .get("skip_scoring")
            .and_then(json_as_bool)
            .unwrap_or(false);
        return state
            .refresh_feeds(
                req_feed_id,
                evaluate_unscored_active,
                skip_fetching,
                skip_scoring,
            )
            .await;
    }

    if let Some(rest) = path.strip_prefix("/api/feeds/") {
        if let Ok(feed_id) = rest.parse::<i64>() {
            if method_upper == "PUT" {
                let title = body_obj.get("title").and_then(|v| v.as_str());
                let url = body_obj.get("url").and_then(|v| v.as_str());
                let category = body_obj.get("category").and_then(|v| v.as_str());
                let tags = body_obj
                    .get("tags")
                    .and_then(Database::parse_tags_from_value);
                let enabled = body_obj.get("enabled").and_then(json_as_bool);
                let updated = state
                    .db
                    .update_feed(feed_id, title, url, category, tags.as_deref(), enabled)
                    .map_err(|e| (400, format!("Could not update feed: {}", e)))?;
                match updated {
                    Some(f) => return Ok(json!({ "feed": f })),
                    None => return Err((404, "Feed not found.".to_string())),
                }
            } else if method_upper == "DELETE" {
                let ok = state.db.delete_feed(feed_id).map_err(|e| (400, e))?;
                if !ok {
                    return Err((404, "Feed not found.".to_string()));
                }
                return Ok(json!({ "deleted": true }));
            }
        }
    }

    // --- Jev Queries Endpoints ---
    if path == "/api/queries" && method_upper == "GET" {
        let queries = state.db.list_queries(false).map_err(|e| (400, e))?;
        return Ok(json!({ "queries": queries }));
    }

    if path == "/api/queries" && method_upper == "POST" {
        let name = body_obj.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let query_type = body_obj
            .get("query_type")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let instructions = body_obj
            .get("instructions")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let criteria = body_obj
            .get("criteria")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let weight = body_obj
            .get("weight")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        let enabled = body_obj
            .get("enabled")
            .and_then(json_as_bool)
            .unwrap_or(true);

        let query = state
            .db
            .create_query(name, query_type, instructions, &criteria, weight, enabled)
            .map_err(|e| (400, e))?;
        return Ok(json!({ "query": query }));
    }

    if path == "/api/queries/test" && method_upper == "POST" {
        let entry_payload = body_obj
            .get("entry")
            .cloned()
            .ok_or_else(|| (400, "Missing entry payload.".to_string()))?;

        let query_obj = if let Some(qid) = body_obj.get("query_id").and_then(|v| v.as_i64()) {
            state
                .db
                .get_query(qid)
                .map_err(|e| (400, e))?
                .ok_or_else(|| (404, "Selected query not found.".to_string()))?
        } else if let Some(cq) = body_obj.get("custom_query") {
            if cq.is_object() {
                cq.clone()
            } else {
                return Err((400, "Provide either query_id or custom_query.".to_string()));
            }
        } else {
            return Err((400, "Provide either query_id or custom_query.".to_string()));
        };

        let raw_qtype = query_obj
            .get("query_type")
            .and_then(|v| v.as_str())
            .unwrap_or("noul");
        let norm_qtype = normalize_query_type_alias(raw_qtype);
        if is_text_query_type(norm_qtype) {
            let mut normalized_q = query_obj.clone();
            if let Some(obj) = normalized_q.as_object_mut() {
                obj.insert(
                    "query_type".to_string(),
                    Value::String(norm_qtype.to_string()),
                );
            }
            let res =
                test_single_text_query(&entry_payload, &normalized_q).map_err(|e| (400, e))?;
            return Ok(res);
        }

        let settings = state.db.get_settings().map_err(|e| (400, e))?;
        let provider_cfg = resolve_active_provider_config(&settings);
        let api_key_opt = state
            .crypto
            .get_api_key_for_provider(&provider_cfg.provider_id);

        let api_key = if let Some(k) = api_key_opt {
            k
        } else if !provider_cfg.requires_key {
            String::new()
        } else {
            return Err((
                401,
                format!(
                    "{} API key is locked or not configured. Please unlock it first.",
                    provider_cfg.provider_name
                ),
            ));
        };

        let result =
            test_single_query_with_provider(&entry_payload, &query_obj, &api_key, &provider_cfg)
                .await
                .map_err(|e| (400, e))?;
        return Ok(result);
    }

    if let Some(rest) = path.strip_prefix("/api/queries/") {
        if let Ok(query_id) = rest.parse::<i64>() {
            if method_upper == "PUT" {
                let name = body_obj.get("name").and_then(|v| v.as_str());
                let query_type = body_obj.get("query_type").and_then(|v| v.as_str());
                let instructions = body_obj.get("instructions").and_then(|v| v.as_str());
                let criteria = body_obj.get("criteria");
                let weight = body_obj.get("weight").and_then(|v| v.as_f64());
                let enabled = body_obj.get("enabled").and_then(json_as_bool);

                let updated = state
                    .db
                    .update_query(
                        query_id,
                        name,
                        query_type,
                        instructions,
                        criteria,
                        weight,
                        enabled,
                    )
                    .map_err(|e| (400, e))?;
                match updated {
                    Some(q) => return Ok(json!({ "query": q })),
                    None => return Err((404, "Query not found.".to_string())),
                }
            } else if method_upper == "DELETE" {
                let ok = state.db.delete_query(query_id).map_err(|e| (400, e))?;
                if !ok {
                    return Err((404, "Query not found.".to_string()));
                }
                return Ok(json!({ "deleted": true }));
            }
        }
    }

    // --- Multi-Ranking Tabs Endpoints ---
    if path == "/api/rankings" && method_upper == "GET" {
        let default_ranking = state.db.get_default_ranking().map_err(|e| (400, e))?;
        let rankings = state.db.list_rankings().map_err(|e| (400, e))?;
        return Ok(json!({
            "default_ranking": default_ranking,
            "rankings": rankings,
        }));
    }

    if path == "/api/rankings" && method_upper == "POST" {
        let name = body_obj.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let query_ids: Vec<i64> = body_obj
            .get("query_ids")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect())
            .unwrap_or_default();
        let ranking = state
            .db
            .create_ranking(name, &query_ids)
            .map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        return Ok(json!({ "ranking": ranking, "counts": counts }));
    }

    if path == "/api/rankings/default" {
        if method_upper == "PUT" {
            if body_obj
                .get("reset")
                .and_then(json_as_bool)
                .unwrap_or(false)
            {
                let rk = state.db.reset_default_ranking().map_err(|e| (400, e))?;
                return Ok(json!({ "ranking": rk, "default_ranking": rk }));
            }
            let name = body_obj.get("name").and_then(|v| v.as_str());
            let query_ids: Option<Vec<i64>> = body_obj
                .get("query_ids")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect());
            let use_all_queries = body_obj.get("use_all_queries").and_then(json_as_bool);
            let rk = state
                .db
                .update_default_ranking(name, query_ids.as_deref(), use_all_queries)
                .map_err(|e| (400, e))?;
            return Ok(json!({ "ranking": rk, "default_ranking": rk }));
        } else if method_upper == "DELETE" {
            let promoted = state
                .db
                .delete_default_ranking_promote_next()
                .map_err(|e| (400, e))?;
            let rankings = state.db.list_rankings().map_err(|e| (400, e))?;
            let counts = state.db.get_counts().map_err(|e| (400, e))?;
            return Ok(json!({
                "deleted": true,
                "default_ranking": promoted,
                "rankings": rankings,
                "counts": counts,
            }));
        }
    }

    if let Some(rest) = path.strip_prefix("/api/rankings/") {
        if let Ok(ranking_id) = rest.parse::<i64>() {
            if method_upper == "PUT" {
                let name = body_obj.get("name").and_then(|v| v.as_str());
                let query_ids: Option<Vec<i64>> = body_obj
                    .get("query_ids")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect());
                let position = body_obj.get("position").and_then(|v| v.as_i64());
                let updated = state
                    .db
                    .update_ranking(ranking_id, name, query_ids.as_deref(), position)
                    .map_err(|e| (400, e))?;
                match updated {
                    Some(r) => return Ok(json!({ "ranking": r })),
                    None => return Err((404, "Ranking not found.".to_string())),
                }
            } else if method_upper == "DELETE" {
                let ok = state.db.delete_ranking(ranking_id).map_err(|e| (400, e))?;
                if !ok {
                    return Err((404, "Ranking not found.".to_string()));
                }
                let counts = state.db.get_counts().map_err(|e| (400, e))?;
                return Ok(json!({ "deleted": true, "counts": counts }));
            }
        }
    }

    // --- Entries Endpoints ---
    if path == "/api/entries" && method_upper == "GET" {
        let status = query_params
            .get("status")
            .map(|s| s.as_str())
            .unwrap_or("active");
        if status != "active" && status != "archived" {
            return Err((400, "Invalid status parameter.".to_string()));
        }
        if status == "archived" {
            let _ = state
                .db
                .prune_old_archived_entries(DEFAULT_ARCHIVE_RETENTION_DAYS, None);
        }
        let feed_ids: Option<Vec<i64>> = if let Some(fids_raw) = query_params.get("feed_ids") {
            let trimmed = fids_raw.trim();
            if trimmed == "none" {
                Some(Vec::new())
            } else if trimmed.is_empty() {
                None
            } else {
                let parsed: Vec<i64> = trimmed
                    .split(',')
                    .filter_map(|part| part.trim().parse::<i64>().ok())
                    .collect();
                Some(parsed)
            }
        } else {
            query_params
                .get("feed_id")
                .and_then(|s| s.parse::<i64>().ok())
                .map(|fid| vec![fid])
        };
        let search = query_params
            .get("search")
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty());

        let raw_ranking_param = query_params
            .get("ranking_id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let force_all_queries = raw_ranking_param
            .map(|s| s.eq_ignore_ascii_case("all"))
            .unwrap_or(false);
        let ranking_id: Option<i64> = match raw_ranking_param {
            None => None,
            Some(s) if s.eq_ignore_ascii_case("all") || s.eq_ignore_ascii_case("default") => None,
            Some(s) => Some(
                s.parse::<i64>()
                    .map_err(|_| (400, format!("Invalid ranking_id '{s}'.")))?,
            ),
        };

        let explicit_query_ids: Option<Vec<i64>> =
            if let Some(qids_raw) = query_params.get("query_ids") {
                let trimmed = qids_raw.trim();
                if trimmed == "none" {
                    Some(Vec::new())
                } else if trimmed.is_empty() {
                    None
                } else {
                    let parsed: Vec<i64> = trimmed
                        .split(',')
                        .filter_map(|part| part.trim().parse::<i64>().ok())
                        .collect();
                    Some(parsed)
                }
            } else {
                None
            };

        let (entries, counts, feed_stats) = state
            .db
            .list_entries_page_bundle_with_ranking_opts(
                status,
                feed_ids.as_deref(),
                search,
                ranking_id,
                explicit_query_ids.as_deref(),
                force_all_queries,
            )
            .map_err(|e| (400, e))?;
        return Ok(json!({
            "entries": entries,
            "counts": counts,
            "feed_stats": feed_stats,
        }));
    }

    if path == "/api/entries/archive-bulk" && method_upper == "POST" {
        let entry_ids: Vec<i64> = body_obj
            .get("entry_ids")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect())
            .unwrap_or_default();
        let (count, counts) = state
            .db
            .archive_entries_bulk_with_counts(&entry_ids)
            .map_err(|e| (400, e))?;
        return Ok(json!({
            "archived_count": count,
            "counts": counts,
        }));
    }

    if path == "/api/entries/reset-all" && method_upper == "POST" {
        let deleted_count = state.db.reset_all_entries().map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        return Ok(json!({
            "deleted_count": deleted_count,
            "counts": counts,
        }));
    }

    if path == "/api/entries/enrich-abstracts" && method_upper == "POST" {
        let status = body_obj
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("active");
        let feed_id = body_obj.get("feed_id").and_then(|v| v.as_i64());
        return state
            .enrich_stored_entries(status, feed_id)
            .await
            .map_err(|e| (400, e));
    }

    if let Some(rest) = path.strip_prefix("/api/entries/") {
        if let Some(id_str) = rest.strip_suffix("/archive") {
            if method_upper == "POST" {
                if let Ok(entry_id) = id_str.parse::<i64>() {
                    let updated = state
                        .db
                        .set_entry_status_with_counts(entry_id, "archived")
                        .map_err(|e| (400, e))?;
                    match updated {
                        Some((entry, counts)) => {
                            return Ok(json!({ "entry": entry, "counts": counts }));
                        }
                        None => return Err((404, "Entry not found.".to_string())),
                    }
                }
            }
        } else if let Some(id_str) = rest.strip_suffix("/unarchive") {
            if method_upper == "POST" {
                if let Ok(entry_id) = id_str.parse::<i64>() {
                    let updated = state
                        .db
                        .set_entry_status_with_counts(entry_id, "active")
                        .map_err(|e| (400, e))?;
                    match updated {
                        Some((entry, counts)) => {
                            return Ok(json!({ "entry": entry, "counts": counts }));
                        }
                        None => return Err((404, "Entry not found.".to_string())),
                    }
                }
            }
        }
    }

    // --- Agent-Friendly Idempotent Endpoints ---
    if path == "/api/agent/feeds" && method_upper == "POST" {
        let url = body_obj
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if url.len() < 4 {
            return Err((400, "Feed URL is required.".to_string()));
        }
        let mut resolved_title = body_obj
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let category = body_obj.get("category").and_then(|v| v.as_str());
        let tags = body_obj
            .get("tags")
            .and_then(Database::parse_tags_from_value);
        let enabled = body_obj.get("enabled").and_then(json_as_bool);
        let validate_first = body_obj
            .get("validate_first")
            .and_then(json_as_bool)
            .unwrap_or(false);

        let mut preview_info: Option<Value> = None;
        if validate_first || resolved_title.is_empty() {
            match fetch_and_parse_feed(&url, None, None, 5).await {
                Ok(p) => {
                    if resolved_title.is_empty() {
                        resolved_title = p
                            .get("feed_title")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(&url)
                            .to_string();
                    }
                    preview_info = Some(p);
                }
                Err(e) => {
                    if validate_first {
                        return Err((400, format!("RSS validation failed: {}", e)));
                    }
                    resolved_title = url.clone();
                }
            }
        }

        let feed = state
            .db
            .upsert_feed(&resolved_title, &url, category, tags.as_deref(), enabled)
            .map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        let mut out = json!({
            "feed": feed,
            "counts": counts,
        });
        if let Some(p) = preview_info {
            out["validation"] = json!({
                "detected_title": p.get("feed_title").cloned().unwrap_or(Value::Null),
                "entry_count": p.get("entry_count").cloned().unwrap_or(Value::Null),
            });
        }
        return Ok(out);
    }

    if path == "/api/agent/queries" && method_upper == "POST" {
        let query_id = body_obj.get("id").and_then(|v| v.as_i64());
        let name = body_obj.get("name").and_then(|v| v.as_str());
        let query_type = body_obj.get("query_type").and_then(|v| v.as_str());
        let instructions = body_obj.get("instructions").and_then(|v| v.as_str());
        let criteria = body_obj.get("criteria");
        let weight = body_obj.get("weight").and_then(|v| v.as_f64());
        let enabled = body_obj.get("enabled").and_then(json_as_bool);

        let query = state
            .db
            .upsert_query(
                name,
                query_type,
                instructions,
                criteria,
                weight,
                enabled,
                query_id,
            )
            .map_err(|e| (400, e))?;
        let top_active = state
            .db
            .list_entries("active", None, None)
            .map_err(|e| (400, e))?;
        let preview: Vec<Value> = top_active
            .into_iter()
            .take(5)
            .map(|e| {
                json!({
                    "id": e.get("id").cloned().unwrap_or(Value::Null),
                    "title": e.get("title").cloned().unwrap_or(Value::Null),
                    "weighted_score": e.get("weighted_score").cloned().unwrap_or(Value::Null),
                    "relevance_pct": e.get("relevance_pct").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        return Ok(json!({
            "query": query,
            "top_active_entries_preview": preview,
        }));
    }

    if path == "/api/agent/rankings" && method_upper == "POST" {
        let id_is_default = body_obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().eq_ignore_ascii_case("default"))
            .unwrap_or(false)
            || body_obj
                .get("is_default")
                .or_else(|| body_obj.get("default"))
                .and_then(json_as_bool)
                .unwrap_or(false);
        let ranking_id = body_obj.get("id").and_then(|v| v.as_i64());
        let name = body_obj.get("name").and_then(|v| v.as_str());
        let new_name = body_obj
            .get("new_name")
            .or_else(|| body_obj.get("rename"))
            .and_then(|v| v.as_str());
        let use_all_queries = body_obj
            .get("use_all_queries")
            .or_else(|| body_obj.get("all_queries"))
            .and_then(json_as_bool);
        let mut resolved_qids: Option<Vec<i64>> = body_obj
            .get("query_ids")
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_i64()).collect());

        if resolved_qids.is_none() {
            if let Some(names_arr) = body_obj
                .get("queries")
                .or_else(|| body_obj.get("rules"))
                .and_then(|v| v.as_array())
            {
                let all_qs = state.db.list_queries(false).map_err(|e| (400, e))?;
                let mut ids = Vec::new();
                for item in names_arr {
                    if let Some(qid) = item.as_i64() {
                        ids.push(qid);
                    } else if let Some(qname) = item.as_str() {
                        let t = qname.trim();
                        if let Some(found) = all_qs.iter().find(|q| {
                            q.get("name")
                                .and_then(|v| v.as_str())
                                .map(|n| n.eq_ignore_ascii_case(t))
                                .unwrap_or(false)
                        }) {
                            if let Some(qid) = found.get("id").and_then(|v| v.as_i64()) {
                                ids.push(qid);
                            }
                        } else {
                            return Err((400, format!("Query '{}' not found.", t)));
                        }
                    }
                }
                resolved_qids = Some(ids);
            }
        }

        let def_rk = state.db.get_default_ranking().map_err(|e| (400, e))?;
        let def_name = def_rk["name"].as_str().unwrap_or("Default Ranking");
        let matches_default_name = ranking_id.is_none()
            && name
                .map(|n| n.trim().eq_ignore_ascii_case(def_name))
                .unwrap_or(false);

        if id_is_default || matches_default_name {
            let target_name = new_name.or(name);
            let ranking = state
                .db
                .update_default_ranking(target_name, resolved_qids.as_deref(), use_all_queries)
                .map_err(|e| (400, e))?;
            let counts = state.db.get_counts().map_err(|e| (400, e))?;
            return Ok(json!({
                "ranking": ranking,
                "default_ranking": ranking,
                "counts": counts,
            }));
        }

        let mut target_id = ranking_id;
        if target_id.is_none() {
            if let Some(n) = name {
                if let Some(ex) = state.db.get_ranking_by_name(n).map_err(|e| (400, e))? {
                    target_id = ex.get("id").and_then(|v| v.as_i64());
                }
            }
        }
        let effective_name = new_name.or(name);
        let ranking = state
            .db
            .upsert_ranking(effective_name, resolved_qids.as_deref(), target_id)
            .map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        return Ok(json!({ "ranking": ranking, "counts": counts }));
    }

    if path == "/api/agent/entries" && method_upper == "GET" {
        let agent = crate::agent_cli::AgentAPI::from_state(state.clone());
        let fmt_raw = query_params
            .get("format")
            .map(|s| s.as_str())
            .unwrap_or("json");
        let norm_fmt = crate::agent_cli::validate_output_format(fmt_raw).map_err(|e| (400, e))?;
        let ranking = query_params
            .get("ranking")
            .or_else(|| query_params.get("ranking_id"))
            .cloned();

        let mut bundle = if let Some(ids_raw) = query_params
            .get("ids")
            .or_else(|| query_params.get("id"))
            .filter(|s| !s.trim().is_empty())
        {
            agent
                .get_entries_by_refs(
                    std::slice::from_ref(ids_raw),
                    ranking.as_deref(),
                    norm_fmt == "full-json",
                )
                .map_err(|e| (400, e))?
        } else {
            let status = query_params
                .get("status")
                .cloned()
                .unwrap_or_else(|| "active".to_string());
            let feed_ids = if let Some(fids_raw) = query_params.get("feed_ids") {
                let parsed: Vec<i64> = fids_raw
                    .split(',')
                    .filter_map(|p| p.trim().parse::<i64>().ok())
                    .collect();
                if parsed.is_empty() {
                    None
                } else {
                    Some(parsed)
                }
            } else {
                query_params
                    .get("feed_id")
                    .and_then(|s| s.parse::<i64>().ok())
                    .map(|fid| vec![fid])
            };
            let search = query_params
                .get("search")
                .cloned()
                .filter(|s| !s.trim().is_empty());
            let min_score = query_params
                .get("min_score")
                .and_then(|s| s.parse::<f64>().ok());
            let min_relevance = query_params
                .get("min_relevance")
                .and_then(|s| s.parse::<f64>().ok());
            let offset = query_params
                .get("offset")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let limit = query_params
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok());
            let opts = crate::agent_cli::EntryListOptions {
                status,
                ranking,
                feed_ids,
                search,
                min_score,
                min_relevance,
                scored_only: query_params
                    .get("scored_only")
                    .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
                    .unwrap_or(false),
                unscored_only: query_params
                    .get("unscored_only")
                    .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
                    .unwrap_or(false),
                offset,
                limit,
                include_snapshots: norm_fmt == "full-json",
            };
            agent.retrieve_ranked_bundle(&opts).map_err(|e| (400, e))?
        };

        if norm_fmt == "markdown" {
            let md = crate::agent_cli::format_agent_bundle_as_markdown(&bundle, None);
            if let Some(obj) = bundle.as_object_mut() {
                obj.insert("format".to_string(), json!("markdown"));
                obj.insert("markdown".to_string(), json!(md));
            }
        } else if norm_fmt == "jsonl" {
            let jsonl = crate::agent_cli::format_agent_bundle_as_jsonl(&bundle);
            if let Some(obj) = bundle.as_object_mut() {
                obj.insert("format".to_string(), json!("jsonl"));
                obj.insert("jsonl".to_string(), json!(jsonl));
            }
        }
        return Ok(bundle);
    }

    if path == "/api/agent/entries/archive" && method_upper == "POST" {
        let agent = crate::agent_cli::AgentAPI::from_state(state.clone());
        let parse_ref_vec = |key: &str| -> Vec<String> {
            match body_obj.get(key) {
                Some(Value::Array(arr)) => arr
                    .iter()
                    .filter_map(|x| {
                        if let Some(i) = x.as_i64() {
                            Some(i.to_string())
                        } else {
                            x.as_str().map(|s| s.to_string())
                        }
                    })
                    .collect(),
                Some(Value::String(s)) => vec![s.clone()],
                Some(Value::Number(n)) => vec![n.to_string()],
                _ => Vec::new(),
            }
        };
        let mut ids = parse_ref_vec("ids");
        if ids.is_empty() {
            ids = parse_ref_vec("id");
        }
        if ids.is_empty() {
            ids = parse_ref_vec("entry_ids");
        }
        let mut except = parse_ref_vec("except");
        if except.is_empty() {
            except = parse_ref_vec("keep");
        }
        let req = crate::agent_cli::ArchiveRequest {
            ids,
            all: body_obj.get("all").and_then(json_as_bool).unwrap_or(false),
            except,
            below_score: body_obj.get("below_score").and_then(|v| v.as_f64()),
            below_relevance: body_obj.get("below_relevance").and_then(|v| v.as_f64()),
            ranking: body_obj
                .get("ranking")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            feed_id: body_obj.get("feed_id").and_then(|v| v.as_i64()),
            dry_run: body_obj
                .get("dry_run")
                .and_then(json_as_bool)
                .unwrap_or(false),
        };
        return agent.archive_entries(&req).map_err(|e| (400, e));
    }

    if path == "/api/agent/entries/unarchive" && method_upper == "POST" {
        let agent = crate::agent_cli::AgentAPI::from_state(state.clone());
        let ids: Vec<String> = match body_obj
            .get("ids")
            .or_else(|| body_obj.get("id"))
            .or_else(|| body_obj.get("entry_ids"))
        {
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(|x| {
                    if let Some(i) = x.as_i64() {
                        Some(i.to_string())
                    } else {
                        x.as_str().map(|s| s.to_string())
                    }
                })
                .collect(),
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Number(n)) => vec![n.to_string()],
            _ => Vec::new(),
        };
        return agent.unarchive_entries(&ids).map_err(|e| (400, e));
    }

    // --- TOML Config Export / Import Endpoints ---
    if path == "/api/config/export" && method_upper == "GET" {
        let (toml_text, feeds_count, rules_count, rankings_count) =
            export_to_toml_with_counts(&state.db).map_err(|e| (400, e))?;
        let default_path = state
            .workspace
            .get_data_dir()
            .join("rss_ranking_config.toml");
        return Ok(json!({
            "toml": toml_text,
            "feeds_count": feeds_count,
            "rules_count": rules_count,
            "rankings_count": rankings_count,
            "suggested_filename": "rss_ranking_config.toml",
            "default_export_path": default_path.to_string_lossy(),
        }));
    }

    if path == "/api/config/export-file" && method_upper == "POST" {
        let raw_path = body_obj
            .get("path")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let target_path = match raw_path {
            Some(p) => expand_tilde(p),
            None => state
                .workspace
                .get_data_dir()
                .join("rss_ranking_config.toml"),
        };
        if let Some(parent) = target_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| (400, format!("Failed to create parent folder: {}", e)))?;
            }
        }
        let (toml_text, feeds_count, rules_count, rankings_count) =
            export_to_toml_with_counts(&state.db).map_err(|e| (400, e))?;
        std::fs::write(&target_path, &toml_text).map_err(|e| {
            (
                400,
                format!("Failed to write '{}': {}", target_path.display(), e),
            )
        })?;
        return Ok(json!({
            "exported": true,
            "path": target_path.to_string_lossy(),
            "feeds_count": feeds_count,
            "rules_count": rules_count,
            "rankings_count": rankings_count,
        }));
    }

    if path == "/api/config/import/preview" && method_upper == "POST" {
        let raw_toml = if let Some(t) = body_obj.get("toml").and_then(|v| v.as_str()) {
            t.to_string()
        } else if let Some(p) = body_obj.get("path").and_then(|v| v.as_str()) {
            let resolved = expand_tilde(p.trim());
            std::fs::read_to_string(&resolved).map_err(|e| {
                (
                    400,
                    format!("Failed to read '{}': {}", resolved.display(), e),
                )
            })?
        } else {
            return Err((
                400,
                "Provide either 'toml' text or a 'path' to preview.".to_string(),
            ));
        };
        let preview = preview_toml_import(&state.db, &raw_toml).map_err(|e| (400, e))?;
        return Ok(serde_json::to_value(preview).unwrap_or_else(|_| json!({})));
    }

    if path == "/api/config/import/apply" && method_upper == "POST" {
        let raw_toml = if let Some(t) = body_obj.get("toml").and_then(|v| v.as_str()) {
            t.to_string()
        } else if let Some(p) = body_obj.get("path").and_then(|v| v.as_str()) {
            let resolved = expand_tilde(p.trim());
            std::fs::read_to_string(&resolved).map_err(|e| {
                (
                    400,
                    format!("Failed to read '{}': {}", resolved.display(), e),
                )
            })?
        } else {
            return Err((
                400,
                "Provide either 'toml' text or a 'path' to import.".to_string(),
            ));
        };

        let override_all = body_obj
            .get("override_all")
            .and_then(json_as_bool)
            .unwrap_or(false);
        let override_feed_urls = body_obj
            .get("override_feed_urls")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_lowercase()))
                    .collect()
            })
            .unwrap_or_default();
        let override_rule_names = body_obj
            .get("override_rule_names")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_lowercase()))
                    .collect()
            })
            .unwrap_or_default();

        let override_ranking_names = body_obj
            .get("override_ranking_names")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_lowercase()))
                    .collect()
            })
            .unwrap_or_default();

        let opts = ImportApplyOptions {
            override_all,
            override_feed_urls,
            override_rule_names,
            override_ranking_names,
        };

        let summary = apply_toml_import(&state.db, &raw_toml, &opts).map_err(|e| (400, e))?;
        let counts = state.db.get_counts().map_err(|e| (400, e))?;
        let mut out = serde_json::to_value(summary).unwrap_or_else(|_| json!({}));
        if let Some(obj) = out.as_object_mut() {
            obj.insert("counts".to_string(), counts);
        }
        return Ok(out);
    }

    Err((
        404,
        format!("Endpoint not found: {} {}", method_upper, path),
    ))
}

async fn fetch_and_parse_feed_with_context(
    url: &str,
    feed_id: Option<i64>,
    feed_title_override: Option<&str>,
    max_entries: usize,
) -> Result<Value, String> {
    fetch_and_parse_feed(url, feed_id, feed_title_override, max_entries).await
}

#[cfg(all(feature = "desktop", not(test)))]
#[tauri::command]
async fn api_dispatch(
    state: tauri::State<'_, AppState>,
    method: String,
    path: String,
    body: Option<Value>,
) -> Result<Value, String> {
    let is_mutation = !method.trim().eq_ignore_ascii_case("GET");
    let _mutation_guard = if is_mutation {
        Some(state.begin_internal_mutation())
    } else {
        None
    };
    match dispatch_api_request(&state, &method, &path, body).await {
        Ok(val) => Ok(val),
        Err((_code, detail)) => Err(detail),
    }
}

#[derive(Clone)]
pub struct HttpServerState {
    pub app_state: AppState,
}

pub fn build_axum_router(app_state: AppState) -> Router {
    let shared = Arc::new(HttpServerState { app_state });
    Router::new()
        .route("/", any(handle_index))
        .route("/styles.css", any(handle_static))
        .route("/app.js", any(handle_static))
        .route("/static/{*file}", any(handle_static))
        .route("/api/{*rest}", any(handle_api))
        .with_state(shared)
}

async fn handle_index(State(st): State<Arc<HttpServerState>>) -> impl IntoResponse {
    let _ = st
        .app_state
        .db
        .prune_old_archived_entries(DEFAULT_ARCHIVE_RETENTION_DAYS, None);
    Html(EMBEDDED_INDEX_HTML)
}

async fn handle_static(req: Request) -> Response {
    let path = req.uri().path();
    if path.ends_with("styles.css") {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
            EMBEDDED_STYLES_CSS,
        )
            .into_response()
    } else if path.ends_with("app.js") {
        (
            StatusCode::OK,
            [(
                header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            )],
            EMBEDDED_APP_JS,
        )
            .into_response()
    } else {
        (StatusCode::NOT_FOUND, "Not found").into_response()
    }
}

async fn handle_api(
    State(st): State<Arc<HttpServerState>>,
    method: Method,
    req: Request,
) -> Response {
    let uri = req.uri().clone();
    let full_path = match uri.query() {
        Some(q) => format!("{}?{}", uri.path(), q),
        None => uri.path().to_string(),
    };
    let body_bytes: Bytes = axum::body::to_bytes(req.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let body_val: Option<Value> = if body_bytes.is_empty() {
        None
    } else {
        serde_json::from_slice(&body_bytes).ok()
    };

    let is_mutation = method != Method::GET;
    let mutation_guard = if is_mutation {
        Some(st.app_state.begin_internal_mutation())
    } else {
        None
    };

    let result = dispatch_api_request(&st.app_state, method.as_str(), &full_path, body_val).await;
    drop(mutation_guard);

    match result {
        Ok(val) => {
            let is_cancel_route = uri.path() == "/api/feeds/refresh/cancel";
            if is_mutation && !is_cancel_route && !st.app_state.is_refreshing_feeds() {
                st.app_state
                    .emit_ui_event("db-updated", json!({ "source": "http" }));
            }
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                serde_json::to_string(&val).unwrap_or_else(|_| "{}".to_string()),
            )
                .into_response()
        }
        Err((code, detail)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
            (
                status,
                [(header::CONTENT_TYPE, "application/json")],
                serde_json::to_string(&json!({ "detail": detail }))
                    .unwrap_or_else(|_| "{}".to_string()),
            )
                .into_response()
        }
    }
}

fn db_files_signature(db_path: &std::path::Path) -> Option<(SystemTime, u64)> {
    let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
    let mut latest_mtime = SystemTime::UNIX_EPOCH;
    let mut total_len = 0u64;
    let mut found = false;

    for p in [db_path, wal_path.as_path()] {
        if let Ok(meta) = std::fs::metadata(p) {
            found = true;
            total_len = total_len.wrapping_add(meta.len());
            if let Ok(m) = meta.modified() {
                if m > latest_mtime {
                    latest_mtime = m;
                }
            }
        }
    }
    if found {
        Some((latest_mtime, total_len))
    } else {
        None
    }
}

#[cfg(all(feature = "desktop", not(test)))]
pub fn run_tauri_app(cli_data_dir: Option<PathBuf>) {
    let app_state = AppState::new(cli_data_dir, true).expect("Failed to initialize AppState");

    tauri::Builder::default()
        .manage(app_state.clone())
        .invoke_handler(tauri::generate_handler![api_dispatch])
        .setup(move |app| {
            let emit_handle = app.handle().clone();
            app_state.set_ui_event_emitter(move |event_name, payload| {
                let _ = emit_handle.emit(event_name, payload);
            });
            let http_state = app_state.clone();
            let watch_state = app_state.clone();

            // 1. Start loopback HTTP server on 127.0.0.1:8765 so agent HTTP calls & browser access work
            tauri::async_runtime::spawn(async move {
                let router = build_axum_router(http_state);
                if let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:8765").await {
                    let _ = axum::serve(listener, router).await;
                }
            });

            // 2. Watch SQLite DB + WAL modification timestamps so external CLI skills (`./smart-rss ...`) update the UI live
            tauri::async_runtime::spawn(async move {
                let mut last_sig = db_files_signature(&watch_state.db.get_db_path());
                loop {
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    let current_sig = db_files_signature(&watch_state.db.get_db_path());
                    if watch_state.should_emit_external_fs_update(current_sig, &mut last_sig) {
                        watch_state.emit_ui_event("db-updated", json!({ "source": "fs-watcher" }));
                    }
                }
            });

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_cli::{execute_cli_resource, AgentAPI, CliArgs};
    use crate::jev_client::{
        build_question_spec, evaluate_entry_queries_with_provider, normalize_jev_answer,
    };
    use crate::rss_service::parse_feed_content;
    use chrono::{Duration as ChronoDuration, Utc};
    use clap::Parser;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(1);

    fn create_temp_dir(prefix: &str) -> PathBuf {
        let idx = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "smart_rss_tauri_test_{}_{}_{}",
            prefix,
            std::process::id(),
            idx
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const SAMPLE_RSS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>Journal of Quantum Biology</title>
    <description>Latest research articles</description>
    <item>
      <guid>doi:10.1000/jqb.2026.001</guid>
      <title>Single-Cell Quantum Coherence in Photosynthetic Complexes</title>
      <link>https://example.org/articles/001</link>
      <author>Alice Smith, Bob Jones</author>
      <pubDate>Tue, 10 Nov 2026 08:00:00 GMT</pubDate>
      <description><![CDATA[<p>We demonstrate <b>quantum coherence</b> using novel computational modeling.</p>]]></description>
    </item>
    <item>
      <guid>doi:10.1000/jqb.2026.002</guid>
      <title>Author Correction: Editorial Guidelines</title>
      <link>https://example.org/articles/002</link>
      <author>Editorial Board</author>
      <pubDate>Tue, 10 Nov 2026 07:00:00 GMT</pubDate>
      <description>Erratum regarding formatting rules.</description>
    </item>
  </channel>
</rss>
"#;

    #[test]
    fn test_crypto_store_roundtrip_and_wrong_password() {
        let base_path = create_temp_dir("crypto");
        let secret_file = base_path.join("secrets.enc");
        let store = CryptoStore::new(&secret_file);
        assert!(!store.has_saved_key());
        assert!(!store.is_unlocked());

        store
            .save_api_key(
                "sk-or-v1-test-secret-key-12345",
                "correct-horse-battery-staple",
            )
            .unwrap();
        assert!(store.has_saved_key());
        assert!(store.is_unlocked());
        assert_eq!(
            store.get_api_key().as_deref(),
            Some("sk-or-v1-test-secret-key-12345")
        );

        // Lock clears RAM
        store.lock();
        assert!(!store.is_unlocked());
        assert!(store.get_api_key().is_none());

        // Wrong password fails
        let err = store.unlock_api_key("wrong-password");
        assert!(matches!(err, Err(CryptoError::DecryptionError(_))));
        assert!(!store.is_unlocked());

        // Right password unlocks
        let unlocked = store
            .unlock_api_key("correct-horse-battery-staple")
            .unwrap();
        assert_eq!(unlocked, "sk-or-v1-test-secret-key-12345");
        assert!(store.is_unlocked());
        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_rss_parsing_and_cleaning() {
        let parsed = parse_feed_content(
            SAMPLE_RSS_XML.as_bytes(),
            "https://example.org/rss.xml",
            Some(1),
            None,
            50,
        )
        .unwrap();
        assert_eq!(parsed["feed_title"], "Journal of Quantum Biology");
        assert_eq!(parsed["entry_count"], 2);
        let first = &parsed["entries"][0];
        assert_eq!(
            first["title"],
            "Single-Cell Quantum Coherence in Photosynthetic Complexes"
        );
        assert_eq!(
            first["summary"],
            "We demonstrate quantum coherence using novel computational modeling."
        );

        // Well-formed HTML sign-in page must be rejected
        let html_signin =
            "<html><head><title>Sign In</title></head><body><h1>Please log in</h1></body></html>";
        let err = parse_feed_content(
            html_signin.as_bytes(),
            "https://example.org/login",
            None,
            None,
            50,
        );
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("HTML webpage"));
    }

    #[test]
    fn test_database_memory_skips_active_and_archived_entries() {
        let base_path = create_temp_dir("db_mem");
        let db = Database::new(base_path.join("test.db"), false).unwrap();
        let feed = db
            .create_feed(
                "Quantum Bio",
                "https://example.org/rss.xml",
                "Biology",
                true,
            )
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();

        let parsed = parse_feed_content(
            SAMPLE_RSS_XML.as_bytes(),
            feed["url"].as_str().unwrap(),
            Some(fid),
            feed["title"].as_str(),
            50,
        )
        .unwrap();
        let entries_arr = parsed["entries"].as_array().unwrap();

        // First insert: both entries are new
        let inserted_1 = db.insert_new_entries(entries_arr).unwrap();
        assert_eq!(inserted_1.len(), 2);

        // Archive the second entry
        let entry_2_id = inserted_1[1]["id"].as_i64().unwrap();
        db.set_entry_status(entry_2_id, "archived").unwrap();

        let counts = db.get_counts().unwrap();
        assert_eq!(counts["active_entries"], 1);
        assert_eq!(counts["archived_entries"], 1);
        assert_eq!(counts["total_remembered_entries"], 2);

        // Second insert with same feed entries + 1 brand new entry
        let mut combined = entries_arr.clone();
        combined.push(json!({
            "entry_uid": "brand_new_uid_003",
            "feed_id": fid,
            "journal_title": feed["title"],
            "title": "Brand New Paper on Protein Folding",
            "link": "https://example.org/articles/003",
            "authors": "Carol Dan",
            "published_at": "2026-11-10 09:00 UTC",
            "summary": "Deep learning for protein structures.",
        }));
        let inserted_2 = db.insert_new_entries(&combined).unwrap();
        assert_eq!(inserted_2.len(), 1);
        assert_eq!(inserted_2[0]["entry_uid"], "brand_new_uid_003");
        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_jev_normalization_and_weighted_ranking_recalculation() {
        let base_path = create_temp_dir("rank");
        let db = Database::new(base_path.join("rank.db"), false).unwrap();
        let q_noul = db
            .create_query(
                "Is Original Research",
                "noul",
                "Is this original research?",
                &json!({"true": "Original study", "false": "Correction or editorial"}),
                1.0,
                true,
            )
            .unwrap();
        let q_score = db
            .create_query(
                "ML Depth",
                "score",
                "Rate machine learning depth",
                &json!(["None", "Moderate", "Deep"]),
                2.0,
                true,
            )
            .unwrap();

        let spec_noul = build_question_spec(&q_noul).unwrap();
        assert_eq!(spec_noul["type"], "noul");
        let spec_score = build_question_spec(&q_score).unwrap();
        assert_eq!(spec_score["type"], "score");
        assert_eq!(spec_score["criteria"].as_array().unwrap().len(), 3);

        let norm_noul_a = normalize_jev_answer(&q_noul, &json!({"noul": 0.90})).unwrap();
        assert!((norm_noul_a["normalized_score"].as_f64().unwrap() - 0.90).abs() < 1e-6);

        let norm_score_a = normalize_jev_answer(
            &q_score,
            &json!({"probabilities": [0.1, 0.2, 0.7], "score": 2.6, "confidence": 0.92}),
        )
        .unwrap();
        assert!((norm_score_a["normalized_score"].as_f64().unwrap() - 0.80).abs() < 1e-6);

        let entries = db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "paper_a",
                    "feed_id": Value::Null,
                    "journal_title": "Nature",
                    "title": "Paper A (High ML, High Original)",
                    "link": "",
                    "authors": "",
                    "published_at": "",
                    "summary": "",
                }),
                json!({
                    "entry_uid": "paper_b",
                    "feed_id": Value::Null,
                    "journal_title": "Science",
                    "title": "Paper B (Perfect Original, Low ML)",
                    "link": "",
                    "authors": "",
                    "published_at": "",
                    "summary": "",
                }),
            ])
            .unwrap();
        let id_a = entries[0]["id"].as_i64().unwrap();
        let id_b = entries[1]["id"].as_i64().unwrap();
        let q_noul_id = q_noul["id"].as_i64().unwrap();
        let q_score_id = q_score["id"].as_i64().unwrap();

        let mut scores_a = HashMap::new();
        scores_a.insert(
            q_noul_id,
            json!({"normalized_score": 0.80, "raw_response": {"noul": 0.80}}),
        );
        scores_a.insert(
            q_score_id,
            json!({"normalized_score": 0.90, "raw_response": {"score": 2.8}}),
        );
        db.save_entry_scores(id_a, &scores_a).unwrap();

        let mut scores_b = HashMap::new();
        scores_b.insert(
            q_noul_id,
            json!({"normalized_score": 1.00, "raw_response": {"noul": 1.00}}),
        );
        scores_b.insert(
            q_score_id,
            json!({"normalized_score": 0.20, "raw_response": {"score": 1.4}}),
        );
        db.save_entry_scores(id_b, &scores_b).unwrap();

        let ranked = db.list_entries("active", None, None).unwrap();
        assert_eq!(ranked[0]["id"].as_i64().unwrap(), id_a);
        assert!((ranked[0]["weighted_score"].as_f64().unwrap() - 2.60).abs() < 1e-6);
        assert_eq!(ranked[1]["id"].as_i64().unwrap(), id_b);
        assert!((ranked[1]["weighted_score"].as_f64().unwrap() - 1.40).abs() < 1e-6);

        // Change weights dynamically
        db.update_query(q_noul_id, None, None, None, None, Some(10.0), None)
            .unwrap();
        db.update_query(q_score_id, None, None, None, None, Some(0.1), None)
            .unwrap();

        let reranked = db.list_entries("active", None, None).unwrap();
        assert_eq!(reranked[0]["id"].as_i64().unwrap(), id_b);
        assert!((reranked[0]["weighted_score"].as_f64().unwrap() - 10.02).abs() < 1e-6);
        assert_eq!(reranked[1]["id"].as_i64().unwrap(), id_a);
        assert!((reranked[1]["weighted_score"].as_f64().unwrap() - 8.09).abs() < 1e-6);

        // Negative-weight penalty query
        let q_penalty = db
            .create_query(
                "Uses fMRI or EEG (Penalty)",
                "noul",
                "Does this paper use fMRI or EEG?",
                &json!({"true": "Uses fMRI or EEG", "false": "Does not use fMRI or EEG"}),
                -1.0,
                true,
            )
            .unwrap();
        let q_pen_id = q_penalty["id"].as_i64().unwrap();
        let mut pen_map = HashMap::new();
        pen_map.insert(
            q_pen_id,
            json!({"normalized_score": 0.95, "raw_response": {"noul": 0.95}}),
        );
        db.save_entry_scores(id_b, &pen_map).unwrap();

        let penalized = db.list_entries("active", None, None).unwrap();
        assert!((penalized[0]["weighted_score"].as_f64().unwrap() - 9.07).abs() < 1e-6);
        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_api_endpoints_end_to_end() {
        let base_path = create_temp_dir("api_e2e");
        let state = AppState::new(Some(base_path.join("app_data")), true).unwrap();

        // 1. Check initial auth status
        let r_status = dispatch_api_request(&state, "GET", "/api/auth/status", None)
            .await
            .unwrap();
        assert_eq!(r_status["has_saved_key"], false);
        assert_eq!(r_status["is_unlocked"], false);

        // 2. Setup encrypted API key
        let r_setup = dispatch_api_request(
            &state,
            "POST",
            "/api/auth/setup",
            Some(json!({
                "api_key": "sk-or-v1-demo-9999",
                "password": "fedora-password"
            })),
        )
        .await
        .unwrap();
        assert_eq!(r_setup["is_unlocked"], true);

        // 3. Lock & Unlock
        dispatch_api_request(&state, "POST", "/api/auth/lock", None)
            .await
            .unwrap();
        let r_locked = dispatch_api_request(&state, "GET", "/api/auth/status", None)
            .await
            .unwrap();
        assert_eq!(r_locked["is_unlocked"], false);

        let r_bad = dispatch_api_request(
            &state,
            "POST",
            "/api/auth/unlock",
            Some(json!({"password": "wrong"})),
        )
        .await;
        assert_eq!(r_bad.unwrap_err().0, 401);

        let r_good = dispatch_api_request(
            &state,
            "POST",
            "/api/auth/unlock",
            Some(json!({"password": "fedora-password"})),
        )
        .await
        .unwrap();
        assert_eq!(r_good["is_unlocked"], true);

        // 4. Feeds & Queries seeded
        let r_feeds = dispatch_api_request(&state, "GET", "/api/feeds", None)
            .await
            .unwrap();
        assert!(r_feeds["feeds"].as_array().unwrap().len() >= 3);

        let r_queries = dispatch_api_request(&state, "GET", "/api/queries", None)
            .await
            .unwrap();
        assert!(r_queries["queries"].as_array().unwrap().len() >= 2);

        // 5. Test HTTP Agent API endpoints (/api/agent/feeds & /api/agent/queries)
        let r_agent_feed = dispatch_api_request(
            &state,
            "POST",
            "/api/agent/feeds",
            Some(json!({
                "url": "https://www.nature.com/neuro.rss",
                "title": "Nature Neuroscience",
                "category": "Neuroscience",
                "enabled": true,
                "validate_first": false
            })),
        )
        .await
        .unwrap();
        assert_eq!(r_agent_feed["feed"]["title"], "Nature Neuroscience");

        let r_agent_query = dispatch_api_request(
            &state,
            "POST",
            "/api/agent/queries",
            Some(json!({
                "name": "Uses fMRI or EEG (Penalty)",
                "weight": -2.5
            })),
        )
        .await
        .unwrap();
        assert!((r_agent_query["query"]["weight"].as_f64().unwrap() - (-2.5)).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_agent_cli_and_programmatic_api() {
        let base_path = create_temp_dir("agent_cli");
        let agent_dir = base_path.join("agent_data");
        let api = AgentAPI::new(Some(agent_dir.clone()), true).unwrap();

        let f_res = api
            .upsert_feed(
                "https://www.cell.com/neuron/current.rss",
                Some("Neuron"),
                Some("Neuroscience"),
                Some(&["peer-reviewed".to_string(), "neuroscience".to_string()]),
                Some(true),
                false,
            )
            .await
            .unwrap();
        assert_eq!(f_res["feed"]["title"], "Neuron");
        assert_eq!(
            f_res["feed"]["tags"],
            json!(["peer-reviewed", "neuroscience"])
        );

        let f_res2 = api
            .upsert_feed(
                "https://www.cell.com/neuron/current.rss",
                Some("Neuron (Cell Press)"),
                Some("Neuroscience"),
                None,
                Some(true),
                false,
            )
            .await
            .unwrap();
        assert_eq!(f_res2["feed"]["id"], f_res["feed"]["id"]);
        assert_eq!(f_res2["feed"]["title"], "Neuron (Cell Press)");
        // Existing tags preserved when None passed
        assert_eq!(
            f_res2["feed"]["tags"],
            json!(["peer-reviewed", "neuroscience"])
        );

        // CLI commands (`queries set`, `queries weight`, `feeds list`, `entries list`)
        let args1 = CliArgs::try_parse_from([
            "smart-rss",
            "queries",
            "set",
            "--name",
            "Single-Cell Omics",
            "--type",
            "noul",
            "--weight",
            "2.0",
            "--instructions",
            "Does this paper use single-cell sequencing?",
            "--true-desc",
            "Uses single-cell sequencing",
            "--false-desc",
            "No single-cell data",
        ])
        .unwrap();
        execute_cli_resource(args1.resource.unwrap(), Some(agent_dir.clone()))
            .await
            .unwrap();

        let args2 = CliArgs::try_parse_from([
            "smart-rss",
            "queries",
            "weight",
            "--name",
            "Uses fMRI or EEG (Penalty)",
            "--weight",
            "-1.5",
        ])
        .unwrap();
        execute_cli_resource(args2.resource.unwrap(), Some(agent_dir.clone()))
            .await
            .unwrap();

        let q_updated = api
            .db
            .get_query_by_name("Uses fMRI or EEG (Penalty)")
            .unwrap()
            .unwrap();
        assert!((q_updated["weight"].as_f64().unwrap() - (-1.5)).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_historical_query_snapshot_preserved_when_query_modified_or_deleted() {
        let base_path = create_temp_dir("snapshot");
        let db = Database::new(base_path.join("snapshot.db"), false).unwrap();
        let q1 = db
            .create_query(
                "Original Query Name",
                "noul",
                "Original instructions at test time",
                &json!({"true": "Original True", "false": "Original False"}),
                2.0,
                true,
            )
            .unwrap();
        let q1_id = q1["id"].as_i64().unwrap();

        let entries = db
            .insert_new_entries(&[json!({
                "entry_uid": "snap_entry_1",
                "feed_id": Value::Null,
                "journal_title": "Neuron",
                "title": "Synaptic Plasticity in Cortical Circuits",
                "link": "",
                "authors": "",
                "published_at": "",
                "summary": "",
            })])
            .unwrap();
        let eid = entries[0]["id"].as_i64().unwrap();

        let norm_res =
            normalize_jev_answer(&q1, &json!({"noul": 0.92, "confidence": 0.95})).unwrap();
        let mut score_map = HashMap::new();
        score_map.insert(q1_id, norm_res);
        db.save_entry_scores(eid, &score_map).unwrap();

        // Modify query's name, instructions, and weight
        db.update_query(
            q1_id,
            Some("Completely Different Query Name"),
            None,
            Some("Modified instructions after evaluation"),
            None,
            Some(-5.0),
            None,
        )
        .unwrap();

        let listed_after_edit = db.list_entries("active", None, None).unwrap();
        let qs_edit = &listed_after_edit[0]["query_scores"][0];
        assert_eq!(qs_edit["query_name"], "Original Query Name");
        assert_eq!(qs_edit["query_modified_since_run"], true);
        assert!((qs_edit["confidence"].as_f64().unwrap() - 0.95).abs() < 1e-6);
        assert!(qs_edit["raw_outcome_text"]
            .as_str()
            .unwrap()
            .contains("95.0% conf"));
        assert!((qs_edit["weighted_contribution"].as_f64().unwrap() - 1.84).abs() < 1e-6);

        // Delete the query altogether — entry must STILL keep its historical score breakdown!
        db.delete_query(q1_id).unwrap();
        let listed_after_delete = db.list_entries("active", None, None).unwrap();
        let qs_del = &listed_after_delete[0]["query_scores"][0];
        assert_eq!(qs_del["query_name"], "Original Query Name");
        assert_eq!(qs_del["query_deleted_since_run"], true);
        assert!((qs_del["weighted_contribution"].as_f64().unwrap() - 1.84).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_auto_prune_archived_entries_older_than_one_month() {
        let base_path = create_temp_dir("prune");
        let db_file = base_path.join("prune.db");
        let db = Database::new(&db_file, false).unwrap();

        let entries = db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "old_archived_1",
                    "feed_id": Value::Null,
                    "journal_title": "Nature",
                    "title": "Archived 35 Days Ago",
                    "link": "",
                    "authors": "",
                    "published_at": "",
                    "summary": "",
                }),
                json!({
                    "entry_uid": "recent_archived_2",
                    "feed_id": Value::Null,
                    "journal_title": "Nature",
                    "title": "Archived 10 Days Ago",
                    "link": "",
                    "authors": "",
                    "published_at": "",
                    "summary": "",
                }),
                json!({
                    "entry_uid": "old_active_3",
                    "feed_id": Value::Null,
                    "journal_title": "Nature",
                    "title": "Active Entry 45 Days Old (Must Not Be Removed)",
                    "link": "",
                    "authors": "",
                    "published_at": "",
                    "summary": "",
                }),
            ])
            .unwrap();

        let old_arch_id = entries[0]["id"].as_i64().unwrap();
        let recent_arch_id = entries[1]["id"].as_i64().unwrap();
        let old_active_id = entries[2]["id"].as_i64().unwrap();

        db.set_entry_status(old_arch_id, "archived").unwrap();
        db.set_entry_status(recent_arch_id, "archived").unwrap();

        let now = Utc::now();
        let ts_35_days_ago = (now - ChronoDuration::days(35))
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string();
        let ts_10_days_ago = (now - ChronoDuration::days(10))
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string();
        let ts_45_days_ago = (now - ChronoDuration::days(45))
            .format("%Y-%m-%dT%H:%M:%S+00:00")
            .to_string();

        db.update_entry_timestamps_for_test(old_arch_id, Some(&ts_35_days_ago), &ts_35_days_ago)
            .unwrap();
        db.update_entry_timestamps_for_test(recent_arch_id, Some(&ts_10_days_ago), &ts_10_days_ago)
            .unwrap();
        db.update_entry_timestamps_for_test(old_active_id, None, &ts_45_days_ago)
            .unwrap();

        let db_reopened = Database::new(&db_file, false).unwrap();
        let counts = db_reopened.get_counts().unwrap();
        assert_eq!(counts["archived_entries"], 1);
        assert_eq!(counts["active_entries"], 1);

        let remaining_archived = db_reopened.list_entries("archived", None, None).unwrap();
        assert_eq!(remaining_archived.len(), 1);
        assert_eq!(
            remaining_archived[0]["id"].as_i64().unwrap(),
            recent_arch_id
        );

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_reset_all_entries_clears_active_and_archived_memory() {
        let base_path = create_temp_dir("reset");
        let db = Database::new(base_path.join("reset.db"), false).unwrap();
        let feed = db
            .create_feed(
                "Quantum Bio",
                "https://example.org/rss.xml",
                "Biology",
                true,
            )
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();

        let parsed = parse_feed_content(
            SAMPLE_RSS_XML.as_bytes(),
            feed["url"].as_str().unwrap(),
            Some(fid),
            feed["title"].as_str(),
            50,
        )
        .unwrap();
        let entries_arr = parsed["entries"].as_array().unwrap();

        let inserted_1 = db.insert_new_entries(entries_arr).unwrap();
        assert_eq!(inserted_1.len(), 2);
        db.set_entry_status(inserted_1[1]["id"].as_i64().unwrap(), "archived")
            .unwrap();
        db.mark_feed_fetched(fid, None).unwrap();

        let counts_before = db.get_counts().unwrap();
        assert_eq!(counts_before["active_entries"], 1);
        assert_eq!(counts_before["archived_entries"], 1);
        assert_eq!(counts_before["total_remembered_entries"], 2);

        let deleted_count = db.reset_all_entries().unwrap();
        assert_eq!(deleted_count, 2);

        let counts_after = db.get_counts().unwrap();
        assert_eq!(counts_after["active_entries"], 0);
        assert_eq!(counts_after["archived_entries"], 0);
        assert_eq!(counts_after["total_remembered_entries"], 0);
        assert_eq!(db.get_known_entry_uids().unwrap().len(), 0);

        let updated_feed = db.get_feed(fid).unwrap().unwrap();
        assert!(updated_feed["last_fetched_at"].is_null());

        let inserted_again = db.insert_new_entries(entries_arr).unwrap();
        assert_eq!(inserted_again.len(), 2);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_workspace_skills_provisioning_and_folder_switch() {
        let base_path = create_temp_dir("workspace_skills");
        let folder_a = base_path.join("folder_a");
        let folder_b = base_path.join("folder_b");

        let state = AppState::new(Some(folder_a.clone()), true).unwrap();
        let ws_status = dispatch_api_request(&state, "GET", "/api/workspace", None)
            .await
            .unwrap();
        assert_eq!(ws_status["data_dir"], folder_a.to_string_lossy().as_ref());
        assert_eq!(ws_status["skills_provisioned"], true);
        for slug in [
            "refresh-and-rank",
            "retrieve-ranked-items",
            "archive-items",
            "manage-rss-feeds",
            "manage-text-queries",
            "manage-decision-queries",
            "import-export-config",
        ] {
            assert!(
                folder_a
                    .join(format!(".agents/skills/{slug}/SKILL.md"))
                    .exists(),
                "Missing skill {slug} in folder_a"
            );
        }
        assert!(folder_a.join("AGENTS.md").exists());
        assert!(folder_a.join("GEMINI.md").exists());
        assert!(folder_a.join("CLAUDE.md").exists());
        assert!(folder_a.join("rss-dr4s").exists());
        assert!(folder_a.join("rss_ranking.db").exists());

        // Switch folder to folder_b via PUT /api/workspace
        let switched = dispatch_api_request(
            &state,
            "PUT",
            "/api/workspace",
            Some(json!({ "data_dir": folder_b.to_string_lossy() })),
        )
        .await
        .unwrap();
        assert_eq!(switched["data_dir"], folder_b.to_string_lossy().as_ref());
        assert_eq!(switched["skills_provisioned"], true);
        for slug in [
            "refresh-and-rank",
            "retrieve-ranked-items",
            "archive-items",
            "manage-rss-feeds",
            "manage-text-queries",
            "manage-decision-queries",
            "import-export-config",
        ] {
            assert!(
                folder_b
                    .join(format!(".agents/skills/{slug}/SKILL.md"))
                    .exists(),
                "Missing skill {slug} in folder_b"
            );
        }
        assert!(folder_b.join("rss-dr4s").exists());
        assert!(folder_b.join("rss_ranking.db").exists());
        assert_eq!(state.db.get_db_path(), folder_b.join("rss_ranking.db"));
        assert!(!folder_b.join("smart_rss.db").exists());

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_jev_provider_url_and_model_configuration_and_migration() {
        let base_path = create_temp_dir("providers_test");
        let data_dir = base_path.join("prov_data");
        let state = AppState::new(Some(data_dir.clone()), true).unwrap();

        let r_provs = dispatch_api_request(&state, "GET", "/api/providers", None)
            .await
            .unwrap();
        let prov_list = r_provs["providers"].as_array().unwrap();
        assert_eq!(prov_list.len(), 9);
        for expected_id in [
            "openrouter",
            "nanogpt",
            "ofox",
            "typesafe",
            "perplexity",
            "openai-decisions",
            "local-decider",
            "litellm",
            "custom",
        ] {
            assert!(
                prov_list.iter().any(|p| p["id"] == expected_id),
                "Missing provider preset {}",
                expected_id
            );
        }
        assert_eq!(
            r_provs["active_provider"]["api_url"],
            "https://openrouter.ai/api/alpha/decisions"
        );
        assert_eq!(r_provs["active_provider"]["model"], "typesafe/jev-1.14");
        assert_eq!(r_provs["active_provider"]["wire_format"], "systemone");

        // Save OpenRouter key and NanoGPT key under the same master password
        dispatch_api_request(
            &state,
            "POST",
            "/api/auth/setup",
            Some(json!({
                "provider_id": "openrouter",
                "provider_api_url": "https://openrouter.ai/api/alpha/decisions",
                "jev_model": "typesafe/jev-1.15-preview",
                "api_key": "sk-or-v1-openrouter-key-1111",
                "password": "master-password"
            })),
        )
        .await
        .unwrap();

        dispatch_api_request(
            &state,
            "POST",
            "/api/auth/setup",
            Some(json!({
                "provider_id": "nanogpt",
                "api_key": "nk-nanogpt-key-2222",
                "password": "master-password"
            })),
        )
        .await
        .unwrap();

        let r_after_nanogpt = dispatch_api_request(&state, "GET", "/api/settings", None)
            .await
            .unwrap();
        assert_eq!(r_after_nanogpt["active_provider"]["provider_id"], "nanogpt");
        assert_eq!(
            r_after_nanogpt["active_provider"]["api_url"],
            "https://api.nano-gpt.com/api/v1/systemone"
        );
        assert_eq!(
            r_after_nanogpt["active_provider"]["model"],
            "typesafe/jev-1.14"
        );

        // Lock & unlock and verify BOTH OpenRouter and NanoGPT keys are preserved in encrypted store
        dispatch_api_request(&state, "POST", "/api/auth/lock", None)
            .await
            .unwrap();
        dispatch_api_request(
            &state,
            "POST",
            "/api/auth/unlock",
            Some(json!({ "password": "master-password" })),
        )
        .await
        .unwrap();

        assert_eq!(
            state
                .crypto
                .get_api_key_for_provider("openrouter")
                .as_deref(),
            Some("sk-or-v1-openrouter-key-1111")
        );
        assert_eq!(
            state.crypto.get_api_key_for_provider("nanogpt").as_deref(),
            Some("nk-nanogpt-key-2222")
        );

        // Verify TypeSafe Direct preserves 'jev-latest' without rewriting to 'typesafe/jev-1.14'
        let r_typesafe = dispatch_api_request(
            &state,
            "PUT",
            "/api/settings",
            Some(json!({
                "ai_provider": "typesafe",
                "provider_api_url": "https://api.typesafe.ai/v1/systemone",
                "jev_model": "jev-latest"
            })),
        )
        .await
        .unwrap();
        assert_eq!(r_typesafe["active_provider"]["model"], "jev-latest");

        // Verify OpenAI Decisions switches wire_format to openai_decisions
        let r_openai = dispatch_api_request(
            &state,
            "PUT",
            "/api/settings",
            Some(json!({
                "ai_provider": "openai-decisions",
                "provider_api_url": "https://api.openai.com/v1/decisions",
                "jev_model": "gpt-6-luna"
            })),
        )
        .await
        .unwrap();
        assert_eq!(
            r_openai["active_provider"]["wire_format"],
            "openai_decisions"
        );
        assert_eq!(r_openai["active_provider"]["model"], "gpt-6-luna");

        // Verify legacy DB settings (e.g. old nanogpt chat URL + gpt-4o-mini) migrate cleanly on reopen
        let mut legacy = HashMap::new();
        legacy.insert("ai_provider".to_string(), "nanogpt".to_string());
        legacy.insert(
            "provider_api_url".to_string(),
            "https://nano-gpt.com/api/v1".to_string(),
        );
        legacy.insert("jev_model".to_string(), "gpt-4o-mini".to_string());
        state.db.update_settings(&legacy).unwrap();

        let reopened = Database::new(data_dir.join("rss_ranking.db"), false).unwrap();
        let migrated_settings = reopened.get_settings().unwrap();
        let resolved = resolve_active_provider_config(&migrated_settings);
        assert_eq!(resolved.provider_id, "nanogpt");
        assert_eq!(
            resolved.api_url,
            "https://api.nano-gpt.com/api/v1/systemone"
        );
        assert_eq!(resolved.model, "typesafe/jev-1.14");

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_wire_format_compatibility_across_nanogpt_typesafe_perplexity_and_openai_decisions(
    ) {
        use axum::{routing::post, Json};

        // Start a local mock server implementing both SystemOne (NanoGPT / TypeSafe / Perplexity) and OpenAI /v1/decisions
        let mock_app = Router::new()
            .route(
                "/api/v1/systemone",
                post(|Json(body): Json<Value>| async move {
                    // Verify TypeSafe / NanoGPT SystemOne request shape
                    assert!(body.get("state").unwrap().is_object());
                    let model = body["model"].as_str().unwrap_or("");
                    let qs = body["questions"].as_object().unwrap();
                    let mut answers = serde_json::Map::new();
                    for (k, q) in qs {
                        if q["type"] == "noul" {
                            answers.insert(
                                k.clone(),
                                json!({ "type": "noul", "noul": 0.88, "confidence": 0.92 }),
                            );
                        } else {
                            // TypeSafe /v1/systemone returns index-keyed probabilities + object legend
                            answers.insert(
                                k.clone(),
                                json!({
                                    "type": "score",
                                    "score": 1.75,
                                    "confidence": 0.85,
                                    "legend": { "0": "None", "1": "Moderate", "2": "Deep" },
                                    "probabilities": { "0": 0.05, "1": 0.15, "2": 0.80 }
                                }),
                            );
                        }
                    }
                    Json(json!({ "model": model, "answers": answers }))
                }),
            )
            .route(
                "/perplexity/v1/decisions",
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(body["model"], "pplx-decider-latest");
                    let qs = body["questions"].as_object().unwrap();
                    let mut answers = serde_json::Map::new();
                    for (k, q) in qs {
                        if q["type"] == "noul" {
                            answers.insert(k.clone(), json!({ "type": "noul", "noul": 0.75 }));
                        } else {
                            // Perplexity returns label-keyed probabilities + expected_score
                            answers.insert(
                                k.clone(),
                                json!({
                                    "type": "score",
                                    "expected_score": 2.30,
                                    "probabilities": {
                                        "None": 0.10,
                                        "Moderate": 0.50,
                                        "Deep": 0.40
                                    }
                                }),
                            );
                        }
                    }
                    Json(json!({ "model": "pplx-decider-latest", "answers": answers }))
                }),
            )
            .route(
                "/openai/v1/decisions",
                post(|Json(body): Json<Value>| async move {
                    // Verify OpenAI /v1/decisions wire format: string input + questions array with predicate & levels
                    assert_eq!(body["model"], "gpt-6-luna");
                    assert!(body["input"]
                        .as_str()
                        .unwrap()
                        .contains("Title: Cortical Dynamics"));
                    let qs = body["questions"].as_array().unwrap();
                    let mut answers_arr = Vec::new();
                    for q in qs {
                        let name = q["name"].as_str().unwrap();
                        if q["type"] == "predicate" {
                            answers_arr.push(json!({
                                "type": "predicate",
                                "name": name,
                                "probability": 0.91,
                                "confidence": 0.94
                            }));
                        } else {
                            assert_eq!(q["levels"].as_array().unwrap().len(), 3);
                            answers_arr.push(json!({
                                "type": "score",
                                "name": name,
                                "score": 1.65,
                                "confidence": 0.89,
                                "probabilities": [
                                    { "level": "level_1", "probability": 0.05 },
                                    { "level": "level_2", "probability": 0.25 },
                                    { "level": "level_3", "probability": 0.70 }
                                ]
                            }));
                        }
                    }
                    Json(json!({ "model": "gpt-6-luna", "answers": answers_arr }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let sample_entry = json!({
            "journal_title": "Neuron",
            "title": "Cortical Dynamics",
            "authors": "A. Researcher",
            "published_at": "2026-11-19",
            "summary": "Computational modeling of cortical circuits.",
            "link": "https://example.org/p1"
        });
        let queries = vec![
            json!({
                "id": 10,
                "name": "Is Neuroscience",
                "query_type": "noul",
                "instructions": "Is this neuroscience?",
                "criteria": { "true": "Neuroscience", "false": "Other" },
                "weight": 2.0,
                "enabled": true
            }),
            json!({
                "id": 20,
                "name": "Model Depth",
                "query_type": "score",
                "instructions": "Rate modeling depth.",
                "criteria": ["None", "Moderate", "Deep"],
                "weight": 1.0,
                "enabled": true
            }),
        ];

        // 1. Test TypeSafe / NanoGPT SystemOne endpoint (with 'jev-latest' preserved + object legend normalized to array)
        let cfg_systemone = crate::jev_client::ActiveProviderConfig {
            provider_id: "typesafe".to_string(),
            provider_name: "TypeSafe AI".to_string(),
            api_url: format!("http://{}/api/v1/systemone", addr),
            portal_url: String::new(),
            wire_format: "systemone".to_string(),
            model: "jev-latest".to_string(),
            requires_key: true,
        };
        let res_sys = evaluate_entry_queries_with_provider(
            &sample_entry,
            &queries,
            "ts-test-key",
            &cfg_systemone,
        )
        .await
        .unwrap();
        assert!((res_sys[&10]["normalized_score"].as_f64().unwrap() - 0.88).abs() < 1e-4);
        // Expected idx = 0*0.05 + 1*0.15 + 2*0.80 = 1.75 -> norm = 1.75 / 2 = 0.875
        assert!((res_sys[&20]["normalized_score"].as_f64().unwrap() - 0.875).abs() < 1e-4);
        assert!(res_sys[&20]["raw_response"]["legend"].is_array());

        // 2. Test Perplexity /v1/decisions endpoint (label-keyed probabilities + expected_score)
        let cfg_pplx = crate::jev_client::ActiveProviderConfig {
            provider_id: "perplexity".to_string(),
            provider_name: "Perplexity Decisions".to_string(),
            api_url: format!("http://{}/perplexity/v1/decisions", addr),
            portal_url: String::new(),
            wire_format: "systemone".to_string(),
            model: "pplx-decider-latest".to_string(),
            requires_key: true,
        };
        let res_pplx = evaluate_entry_queries_with_provider(
            &sample_entry,
            &queries,
            "pplx-test-key",
            &cfg_pplx,
        )
        .await
        .unwrap();
        assert!((res_pplx[&10]["normalized_score"].as_f64().unwrap() - 0.75).abs() < 1e-4);
        // Expected idx = 0*0.10 + 1*0.50 + 2*0.40 = 1.30 -> norm = 1.30 / 2 = 0.65
        assert!((res_pplx[&20]["normalized_score"].as_f64().unwrap() - 0.65).abs() < 1e-4);

        // 3. Test OpenAI /v1/decisions endpoint (gpt-6-luna predicate + {level, probability} array)
        let cfg_openai = crate::jev_client::ActiveProviderConfig {
            provider_id: "openai-decisions".to_string(),
            provider_name: "OpenAI Decisions".to_string(),
            api_url: format!("http://{}/openai/v1/decisions", addr),
            portal_url: String::new(),
            wire_format: "openai_decisions".to_string(),
            model: "gpt-6-luna".to_string(),
            requires_key: true,
        };
        let res_oai = evaluate_entry_queries_with_provider(
            &sample_entry,
            &queries,
            "sk-openai-test",
            &cfg_openai,
        )
        .await
        .unwrap();
        assert!((res_oai[&10]["normalized_score"].as_f64().unwrap() - 0.91).abs() < 1e-4);
        // Expected idx = 0*0.05 + 1*0.25 + 2*0.70 = 1.65 -> norm = 1.65 / 2 = 0.825
        assert!((res_oai[&20]["normalized_score"].as_f64().unwrap() - 0.825).abs() < 1e-4);
    }

    #[tokio::test]
    async fn test_feed_tags_crud_and_toml_export_import_conflict_resolution() {
        let base_path = create_temp_dir("toml_roundtrip");
        let state_src = AppState::new(Some(base_path.join("src_data")), false).unwrap();

        // 1. Create feeds with tags (including comma-separated & duplicate cleanup)
        let f1 = dispatch_api_request(
            &state_src,
            "POST",
            "/api/feeds",
            Some(json!({
                "title": "Nature Neuroscience",
                "url": "https://www.nature.com/neuro.rss",
                "category": "Neuroscience",
                "tags": ["neuroscience", "peer-reviewed", "Neuroscience"],
                "enabled": true
            })),
        )
        .await
        .unwrap();
        assert_eq!(f1["feed"]["tags"], json!(["neuroscience", "peer-reviewed"]));

        let f2 = dispatch_api_request(
            &state_src,
            "POST",
            "/api/feeds",
            Some(json!({
                "title": "arXiv q-bio.NC",
                "url": "https://rss.arxiv.org/rss/q-bio.NC",
                "category": "Preprints",
                "tags": "preprint, computational, theory",
                "enabled": false
            })),
        )
        .await
        .unwrap();
        assert_eq!(
            f2["feed"]["tags"],
            json!(["preprint", "computational", "theory"])
        );

        // Update feed tags via PUT
        let f1_id = f1["feed"]["id"].as_i64().unwrap();
        let f1_upd = dispatch_api_request(
            &state_src,
            "PUT",
            &format!("/api/feeds/{}", f1_id),
            Some(json!({
                "tags": ["neuroscience", "systems", "peer-reviewed"]
            })),
        )
        .await
        .unwrap();
        assert_eq!(
            f1_upd["feed"]["tags"],
            json!(["neuroscience", "systems", "peer-reviewed"])
        );

        // Create both noul and score filter rules
        dispatch_api_request(
            &state_src,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "Neuroscience Core",
                "query_type": "noul",
                "instructions": "Is this paper about systems or computational neuroscience?",
                "criteria": {
                    "true": "Directly investigates neuroscience.",
                    "false": "Unrelated to neuroscience."
                },
                "weight": 2.5,
                "enabled": true
            })),
        )
        .await
        .unwrap();

        dispatch_api_request(
            &state_src,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "Modeling Depth",
                "query_type": "score",
                "instructions": "Rate the depth of computational modeling.",
                "criteria": ["None", "Minor statistical tool", "Primary computational model"],
                "weight": 1.5,
                "enabled": true
            })),
        )
        .await
        .unwrap();

        // 2. Export TOML via HTTP API and verify readability
        let exported = dispatch_api_request(&state_src, "GET", "/api/config/export", None)
            .await
            .unwrap();
        let toml_text = exported["toml"].as_str().unwrap().to_string();
        assert_eq!(exported["feeds_count"], 2);
        assert_eq!(exported["rules_count"], 2);
        assert!(toml_text.contains("[[feeds]]"));
        assert!(toml_text.contains("[[rules]]"));
        assert!(toml_text.contains("tags = [\"neuroscience\", \"systems\", \"peer-reviewed\"]"));
        assert!(toml_text.contains("true_description = "));
        assert!(toml_text.contains("levels = ["));

        // Also test direct file export endpoint
        let export_file = base_path.join("exported.toml");
        let export_file_res = dispatch_api_request(
            &state_src,
            "POST",
            "/api/config/export-file",
            Some(json!({ "path": export_file.to_string_lossy() })),
        )
        .await
        .unwrap();
        assert_eq!(export_file_res["exported"], true);
        assert!(export_file.exists());

        // 3. Import into a fresh DB (zero conflicts)
        let state_dst = AppState::new(Some(base_path.join("dst_data")), false).unwrap();
        let preview_fresh = dispatch_api_request(
            &state_dst,
            "POST",
            "/api/config/import/preview",
            Some(json!({ "toml": toml_text })),
        )
        .await
        .unwrap();
        assert_eq!(preview_fresh["has_conflicts"], false);
        assert_eq!(preview_fresh["new_feeds"].as_array().unwrap().len(), 2);
        assert_eq!(preview_fresh["new_rules"].as_array().unwrap().len(), 2);

        let applied_fresh = dispatch_api_request(
            &state_dst,
            "POST",
            "/api/config/import/apply",
            Some(json!({ "toml": toml_text })),
        )
        .await
        .unwrap();
        assert_eq!(applied_fresh["feeds_added"], 2);
        assert_eq!(applied_fresh["rules_added"], 2);
        assert_eq!(applied_fresh["feeds_overridden"], 0);
        assert_eq!(applied_fresh["rules_overridden"], 0);

        let dst_feeds = state_dst.db.list_feeds().unwrap();
        assert_eq!(dst_feeds.len(), 2);
        let neuro_feed = dst_feeds
            .iter()
            .find(|f| f["url"] == "https://www.nature.com/neuro.rss")
            .unwrap();
        assert_eq!(
            neuro_feed["tags"],
            json!(["neuroscience", "systems", "peer-reviewed"])
        );

        // 4. Import modified TOML with conflicts -> selective override (Yes on feed, No on rule)
        let incoming_toml = r#"
version = 1

[[feeds]]
name = "Nature Neuroscience (Updated)"
url = "https://www.nature.com/neuro.rss"
category = "Systems Neuroscience"
tags = ["neuro", "updated"]
enabled = true

[[feeds]]
name = "Neuron"
url = "https://www.cell.com/neuron/current.rss"
category = "Neuroscience"
tags = ["cell-press", "neuro"]
enabled = true

[[rules]]
name = "Neuroscience Core"
type = "noul"
weight = 5.0
enabled = true
instructions = "Updated instructions"
true_description = "Updated true"
false_description = "Updated false"

[[rules]]
name = "Avoid Reviews"
type = "noul"
weight = -1.5
enabled = true
instructions = "Is this paper a review article?"
"#;

        let preview_conf = dispatch_api_request(
            &state_dst,
            "POST",
            "/api/config/import/preview",
            Some(json!({ "toml": incoming_toml })),
        )
        .await
        .unwrap();
        assert_eq!(preview_conf["has_conflicts"], true);
        assert_eq!(preview_conf["conflict_count"], 2);
        assert_eq!(
            preview_conf["conflicting_feeds"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            preview_conf["conflicting_rules"].as_array().unwrap().len(),
            1
        );
        assert_eq!(preview_conf["new_feeds"].as_array().unwrap().len(), 1);
        assert_eq!(preview_conf["new_rules"].as_array().unwrap().len(), 1);

        // Selective apply: override the conflicting feed (Yes), skip the conflicting rule (No)
        let selective_res = dispatch_api_request(
            &state_dst,
            "POST",
            "/api/config/import/apply",
            Some(json!({
                "toml": incoming_toml,
                "override_all": false,
                "override_feed_urls": ["https://www.nature.com/neuro.rss"],
                "override_rule_names": []
            })),
        )
        .await
        .unwrap();
        assert_eq!(selective_res["feeds_added"], 1);
        assert_eq!(selective_res["feeds_overridden"], 1);
        assert_eq!(selective_res["feeds_skipped"], 0);
        assert_eq!(selective_res["rules_added"], 1);
        assert_eq!(selective_res["rules_overridden"], 0);
        assert_eq!(selective_res["rules_skipped"], 1);

        let neuro_after = state_dst
            .db
            .get_feed_by_url("https://www.nature.com/neuro.rss")
            .unwrap()
            .unwrap();
        assert_eq!(neuro_after["title"], "Nature Neuroscience (Updated)");
        assert_eq!(neuro_after["tags"], json!(["neuro", "updated"]));

        // Rule was skipped -> keeps original weight 2.5
        let rule_after = state_dst
            .db
            .get_query_by_name("Neuroscience Core")
            .unwrap()
            .unwrap();
        assert!((rule_after["weight"].as_f64().unwrap() - 2.5).abs() < 1e-6);

        // 5. Override All
        let override_all_res = dispatch_api_request(
            &state_dst,
            "POST",
            "/api/config/import/apply",
            Some(json!({
                "toml": incoming_toml,
                "override_all": true
            })),
        )
        .await
        .unwrap();
        assert_eq!(override_all_res["rules_overridden"], 2);
        let rule_overridden = state_dst
            .db
            .get_query_by_name("Neuroscience Core")
            .unwrap()
            .unwrap();
        assert!((rule_overridden["weight"].as_f64().unwrap() - 5.0).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_agent_cli_config_export_import_and_providers() {
        let base_path = create_temp_dir("cli_config_test");
        let dir_a = base_path.join("dir_a");
        let dir_b = base_path.join("dir_b");
        let toml_file = base_path.join("shared_config.toml");

        // 1. CLI providers set --api-url & --model
        let prov_args = CliArgs::try_parse_from([
            "smart-rss",
            "providers",
            "set",
            "--provider",
            "custom",
            "--api-url",
            "https://jev.example.org/api/alpha/decisions",
            "--model",
            "typesafe/jev-custom-9",
        ])
        .unwrap();
        let prov_out = execute_cli_resource(prov_args.resource.unwrap(), Some(dir_a.clone()))
            .await
            .unwrap();
        assert_eq!(
            prov_out["active_provider"]["api_url"],
            "https://jev.example.org/api/alpha/decisions"
        );
        assert_eq!(
            prov_out["active_provider"]["model"],
            "typesafe/jev-custom-9"
        );

        // 2. CLI feeds add with --tags
        let add_args = CliArgs::try_parse_from([
            "smart-rss",
            "feeds",
            "add",
            "--url",
            "https://www.nature.com/nmeth.rss",
            "--title",
            "Nature Methods",
            "--category",
            "Methods",
            "--tags",
            "methods",
            "imaging",
        ])
        .unwrap();
        let add_out = execute_cli_resource(add_args.resource.unwrap(), Some(dir_a.clone()))
            .await
            .unwrap();
        assert_eq!(add_out["feed"]["tags"], json!(["methods", "imaging"]));

        // 3. CLI config export --file
        let exp_args = CliArgs::try_parse_from([
            "smart-rss",
            "config",
            "export",
            "--file",
            toml_file.to_str().unwrap(),
        ])
        .unwrap();
        let exp_out = execute_cli_resource(exp_args.resource.unwrap(), Some(dir_a.clone()))
            .await
            .unwrap();
        assert_eq!(exp_out["exported"], true);
        assert!(toml_file.exists());

        // 4. CLI config import --dry-run into dir_b (seeded defaults cause conflicts with starter feeds/rules)
        let dry_args = CliArgs::try_parse_from([
            "smart-rss",
            "config",
            "import",
            "--file",
            toml_file.to_str().unwrap(),
            "--dry-run",
        ])
        .unwrap();
        let dry_out = execute_cli_resource(dry_args.resource.unwrap(), Some(dir_b.clone()))
            .await
            .unwrap();
        assert_eq!(dry_out["dry_run"], true);
        assert_eq!(dry_out["preview"]["has_conflicts"], true);

        // 5. CLI config import --on-conflict skip-existing (adds Nature Methods without overriding starter feeds)
        let skip_args = CliArgs::try_parse_from([
            "smart-rss",
            "config",
            "import",
            "--file",
            toml_file.to_str().unwrap(),
            "--on-conflict",
            "skip-existing",
        ])
        .unwrap();
        let skip_out = execute_cli_resource(skip_args.resource.unwrap(), Some(dir_b.clone()))
            .await
            .unwrap();
        assert_eq!(skip_out["applied"], true);
        assert_eq!(skip_out["summary"]["feeds_added"], 1);
        assert!(skip_out["summary"]["feeds_skipped"].as_u64().unwrap() >= 4);

        // 6. CLI config import --on-conflict override-all
        let all_args = CliArgs::try_parse_from([
            "smart-rss",
            "config",
            "import",
            "--file",
            toml_file.to_str().unwrap(),
            "--on-conflict",
            "override-all",
        ])
        .unwrap();
        let all_out = execute_cli_resource(all_args.resource.unwrap(), Some(dir_b.clone()))
            .await
            .unwrap();
        assert_eq!(all_out["applied"], true);
        assert!(all_out["summary"]["feeds_overridden"].as_u64().unwrap() >= 5);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_initial_seeded_feeds_enabled_on_first_refresh() {
        let base_path = create_temp_dir("first_refresh_test");
        let state = AppState::new(Some(base_path.join("fresh_data")), true).unwrap();

        // Verify newly seeded starter feeds have `enabled == true`
        let r_feeds = dispatch_api_request(&state, "GET", "/api/feeds", None)
            .await
            .unwrap();
        let feeds_arr = r_feeds["feeds"].as_array().unwrap();
        assert_eq!(feeds_arr.len(), 4);
        for f in feeds_arr {
            assert_eq!(f["enabled"], true);
        }

        // Write a local RSS XML file and point an enabled feed at it to test /api/feeds/refresh end-to-end
        let rss_file = base_path.join("sample_feed.xml");
        std::fs::write(&rss_file, SAMPLE_RSS_XML).unwrap();

        // Disable the 4 internet feeds and add our local enabled feed (both bool `true` and int `1` supported)
        for f in feeds_arr {
            let fid = f["id"].as_i64().unwrap();
            dispatch_api_request(
                &state,
                "PUT",
                &format!("/api/feeds/{}", fid),
                Some(json!({ "enabled": false })),
            )
            .await
            .unwrap();
        }

        let created = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds",
            Some(json!({
                "title": "Local Test Journal",
                "url": format!("file://{}", rss_file.to_string_lossy()),
                "category": "Test",
                "enabled": 1
            })),
        )
        .await
        .unwrap();
        assert_eq!(created["feed"]["enabled"], true);

        let refresh_res = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": false })),
        )
        .await
        .unwrap();

        assert_eq!(refresh_res["feeds_fetched"], 1);
        assert_eq!(refresh_res["newly_inserted"], 2);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_multi_feed_ids_filtering_and_select_none() {
        let base_path = create_temp_dir("multi_feed_filter");
        let state = AppState::new(Some(base_path.join("data")), true).unwrap();

        let f1 = state
            .db
            .create_feed("Journal Alpha", "https://example.org/a.rss", "Neuro", true)
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let f2 = state
            .db
            .create_feed("Journal Beta", "https://example.org/b.rss", "Physics", true)
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let f3 = state
            .db
            .create_feed("Journal Gamma", "https://example.org/c.rss", "AI", true)
            .unwrap()["id"]
            .as_i64()
            .unwrap();

        let entries_payload = json!([
            {
                "entry_uid": "uid-alpha-1",
                "feed_id": f1,
                "journal_title": "Journal Alpha",
                "title": "Alpha Paper 1",
                "link": "https://example.org/a1",
                "authors": "Alice",
                "published_at": "2026-11-18",
                "summary": "Alpha abstract"
            },
            {
                "entry_uid": "uid-beta-1",
                "feed_id": f2,
                "journal_title": "Journal Beta",
                "title": "Beta Paper 1",
                "link": "https://example.org/b1",
                "authors": "Bob",
                "published_at": "2026-11-18",
                "summary": "Beta abstract"
            },
            {
                "entry_uid": "uid-gamma-1",
                "feed_id": f3,
                "journal_title": "Journal Gamma",
                "title": "Gamma Paper 1",
                "link": "https://example.org/c1",
                "authors": "Carol",
                "published_at": "2026-11-18",
                "summary": "Gamma abstract"
            }
        ]);
        let inserted = state
            .db
            .insert_new_entries(entries_payload.as_array().unwrap())
            .unwrap();
        let entry_a1_id = inserted[0]["id"].as_i64().unwrap();
        let q = state
            .db
            .create_query("Test Q", "noul", "Is it good?", &json!({}), 1.0, true)
            .unwrap();
        let qid = q["id"].as_i64().unwrap();
        let mut sc = HashMap::new();
        sc.insert(
            qid,
            json!({"normalized_score": 0.85, "raw_response": {"noul": 0.85}}),
        );
        state.db.save_entry_scores(entry_a1_id, &sc).unwrap();

        // 1. All entries (no feed_ids param) + feed_stats
        let res_all = dispatch_api_request(&state, "GET", "/api/entries?status=active", None)
            .await
            .unwrap();
        assert_eq!(res_all["entries"].as_array().unwrap().len(), 3);
        let f1_key = f1.to_string();
        assert_eq!(res_all["feed_stats"][&f1_key]["total"], 1);
        assert_eq!(
            res_all["feed_stats"][&f1_key]["scored_pcts"]
                .as_array()
                .unwrap()[0]
                .as_f64()
                .unwrap(),
            85.0
        );

        // 2. Multiple selected journals (f1 and f3)
        let res_subset = dispatch_api_request(
            &state,
            "GET",
            &format!("/api/entries?status=active&feed_ids={f1},{f3}"),
            None,
        )
        .await
        .unwrap();
        let subset_entries = res_subset["entries"].as_array().unwrap();
        assert_eq!(subset_entries.len(), 2);
        let titles: Vec<&str> = subset_entries
            .iter()
            .filter_map(|e| e["title"].as_str())
            .collect();
        assert!(titles.contains(&"Alpha Paper 1"));
        assert!(titles.contains(&"Gamma Paper 1"));
        assert!(!titles.contains(&"Beta Paper 1"));

        // 3. Select none (feed_ids=none)
        let res_none = dispatch_api_request(
            &state,
            "GET",
            "/api/entries?status=active&feed_ids=none",
            None,
        )
        .await
        .unwrap();
        assert_eq!(res_none["entries"].as_array().unwrap().len(), 0);

        // 4. Backwards compatibility with single feed_id
        let res_single = dispatch_api_request(
            &state,
            "GET",
            &format!("/api/entries?status=active&feed_id={f2}"),
            None,
        )
        .await
        .unwrap();
        let single_entries = res_single["entries"].as_array().unwrap();
        assert_eq!(single_entries.len(), 1);
        assert_eq!(single_entries[0]["title"], "Beta Paper 1");

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_missing_abstract_waterfall_enrichment_and_jev_scoring() {
        use axum::{
            extract::{Path as AxumPath, Query as AxumQuery},
            routing::{get, post},
            Json,
        };
        use std::sync::Mutex;

        let api_hits: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let jev_seen_abstracts: Arc<Mutex<HashMap<String, String>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let crossref_full_jats = "<jats:title>Abstract</jats:title><jats:p>\
            Synaptic consolidation across sleep-wake cycles depends on coordinated neuron-astrocyte signaling in the neocortex. \
            Here we use two-photon calcium imaging and single-nucleus RNA sequencing across 48,000 cortical cells in freely sleeping mice. \
            We show that astrocytic cAMP transients gate dendritic spine remodeling during non-REM slow oscillations. \
            Pharmacological or optogenetic suppression of astrocytic GPCR pathways selectively abolishes long-term memory retention without altering baseline sleep architecture.\
            </jats:p>";

        let openalex_full_text = "Abstract: Cortical predictive coding models propose that feedback projections carry top-down expectations to sensory areas. \
            By recording simultaneously from visual and prefrontal populations in primates, we isolate layer-specific prediction error signals across hierarchical stages. \
            Causal inactivation of deep-layer feedback selectively attenuates context-dependent surprise responses while sparing feedforward tuning. \
            These results establish an anatomical and physiological substrate for hierarchical Bayesian inference in primate cortex.";

        // Build inverted index from `openalex_full_text`
        let mut inverted_map = serde_json::Map::new();
        for (idx, word) in openalex_full_text.split_whitespace().enumerate() {
            inverted_map
                .entry(word.to_string())
                .and_modify(|v| {
                    if let Some(arr) = v.as_array_mut() {
                        arr.push(json!(idx));
                    }
                })
                .or_insert_with(|| json!([idx]));
        }

        let europepmc_full_text = "High-pressure hydride superconductors offer a route toward high-temperature quantum transport under modest magnetic fields. \
            Using synchrotron X-ray diffraction and electrical transport in diamond anvil cells up to 165 GPa, we synthesize a clathrate lanthanum-yttrium hydride phase. \
            Zero-resistance transitions and isotopic shifts confirm phonon-mediated pairing above 240 K across multiple thermal cycles. \
            First-principles anharmonic lattice dynamics quantitatively reproduce the observed critical temperature and upper critical field.";

        let hits_cr_doi = Arc::clone(&api_hits);
        let cr_jats_clone = crossref_full_jats.to_string();
        let hits_cr_search = Arc::clone(&api_hits);
        let hits_oa_doi = Arc::clone(&api_hits);
        let oa_inv_clone = Value::Object(inverted_map);
        let hits_epmc = Arc::clone(&api_hits);
        let epmc_text_clone = europepmc_full_text.to_string();
        let hits_s2 = Arc::clone(&api_hits);
        let jev_abs_clone = Arc::clone(&jev_seen_abstracts);

        let feed_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:prism="http://prismstandard.org/namespaces/basic/2.0/">
  <channel>
    <title>Frontiers of Multidisciplinary Science</title>
    <description>Mixed abstract completeness feed</description>
    <item>
      <guid>doi:10.1038/s41586-026-99000-0</guid>
      <prism:doi>10.1038/s41586-026-99000-0</prism:doi>
      <title>Paper 1 Already Has a Full Paragraph Abstract</title>
      <link>https://www.nature.com/articles/s41586-026-99000-0</link>
      <description>Topological quantum error correction requires fault-tolerant logical gates with low spatial overhead across planar qubit arrays. Building on recent demonstrations (Kim et al., 2025; e.g. surface code thresholds above 0.8%), we implement transversal Clifford operations on a 72-qubit superconducting processor. Logical state tomography confirms exponential suppression of logical error rates with code distance across 50 syndrome extraction rounds. These results demonstrate scalable fault-tolerant quantum memory below threshold.</description>
    </item>
    <item>
      <guid>https://www.nature.com/articles/s41586-026-99001-1</guid>
      <title>Astrocytic cAMP Transients Gate Cortical Memory Consolidation</title>
      <link>https://www.nature.com/articles/s41586-026-99001-1</link>
      <description>Nature, Published online: 20 November 2026; doi:10.1038/s41586-026-99001-1
Two-photon imaging reveals how astrocytes regulate spine remodeling during sleep.</description>
    </item>
    <item>
      <guid>cell-pii-S0896-6273-26-00999-1</guid>
      <title>Layer-Specific Prediction Error Signals Across Primate Cortex</title>
      <link>https://www.cell.com/neuron/fulltext/S0896-6273(26)00999-1</link>
      <description>Feedback projections carry top-down expectations in sensory hierarchies. Here we examine their laminar specificity in primates.</description>
    </item>
    <item>
      <guid>doi:10.1126/science.adq7777</guid>
      <title>Anharmonic Pairing in Clathrate Lanthanum-Yttrium Hydrides</title>
      <link>https://www.science.org/doi/10.1126/science.adq7777?af=R</link>
      <description></description>
    </item>
  </channel>
</rss>"#;

        let mock_router = Router::new()
            .route(
                "/feed.rss",
                get(move || async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/rss+xml")],
                        feed_xml,
                    )
                }),
            )
            .route(
                "/crossref/works/{*doi}",
                get(move |AxumPath(doi): AxumPath<String>| {
                    let hits = Arc::clone(&hits_cr_doi);
                    let jats = cr_jats_clone.clone();
                    async move {
                        hits.lock().unwrap().push(format!("crossref_doi:{doi}"));
                        if doi == "10.1038/s41586-026-99001-1" {
                            (
                                StatusCode::OK,
                                Json(json!({ "message": { "DOI": doi, "abstract": jats } })),
                            )
                                .into_response()
                        } else {
                            (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
                        }
                    }
                }),
            )
            .route(
                "/crossref/works",
                get(move |AxumQuery(params): AxumQuery<HashMap<String, String>>| {
                    let hits = Arc::clone(&hits_cr_search);
                    async move {
                        let qtitle = params.get("query.title").cloned().unwrap_or_default();
                        hits.lock()
                            .unwrap()
                            .push(format!("crossref_title:{qtitle}"));
                        if qtitle.contains("Layer-Specific Prediction Error Signals") {
                            // Simulates Elsevier/Cell Press: Crossref resolves DOI on exact title match, but has no abstract
                            Json(json!({
                                "message": {
                                    "items": [{
                                        "DOI": "10.1016/j.neuron.2026.11.099",
                                        "title": ["Layer-Specific Prediction Error Signals Across Primate Cortex"]
                                    }]
                                }
                            }))
                        } else {
                            Json(json!({ "message": { "items": [] } }))
                        }
                    }
                }),
            )
            .route(
                "/openalex/works/{*doi_path}",
                get(move |AxumPath(doi_path): AxumPath<String>| {
                    let hits = Arc::clone(&hits_oa_doi);
                    let inv = oa_inv_clone.clone();
                    async move {
                        hits.lock()
                            .unwrap()
                            .push(format!("openalex_doi:{doi_path}"));
                        if doi_path.ends_with("10.1016/j.neuron.2026.11.099") {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "id": "https://openalex.org/W999",
                                    "doi": "https://doi.org/10.1016/j.neuron.2026.11.099",
                                    "title": "Layer-Specific Prediction Error Signals Across Primate Cortex",
                                    "abstract_inverted_index": inv
                                })),
                            )
                                .into_response()
                        } else {
                            (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
                        }
                    }
                }),
            )
            .route(
                "/europepmc/search",
                get(move |AxumQuery(params): AxumQuery<HashMap<String, String>>| {
                    let hits = Arc::clone(&hits_epmc);
                    let txt = epmc_text_clone.clone();
                    async move {
                        let q = params.get("query").cloned().unwrap_or_default();
                        hits.lock().unwrap().push(format!("europepmc:{q}"));
                        if q.contains("10.1126/science.adq7777") {
                            Json(json!({
                                "resultList": {
                                    "result": [{
                                        "doi": "10.1126/science.adq7777",
                                        "title": "Anharmonic Pairing in Clathrate Lanthanum-Yttrium Hydrides",
                                        "abstractText": txt
                                    }]
                                }
                            }))
                        } else {
                            Json(json!({ "resultList": { "result": [] } }))
                        }
                    }
                }),
            )
            .route(
                "/s2/paper/{*paper_id}",
                get(move |AxumPath(paper_id): AxumPath<String>| {
                    let hits = Arc::clone(&hits_s2);
                    async move {
                        hits.lock().unwrap().push(format!("s2:{paper_id}"));
                        (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
                    }
                }),
            )
            .route(
                "/jev/v1/decisions",
                post(move |Json(body): Json<Value>| {
                    let seen_abs = Arc::clone(&jev_abs_clone);
                    async move {
                        let title = body["state"]["title"].as_str().unwrap_or("").to_string();
                        let abs = body["state"]["abstract"].as_str().unwrap_or("").to_string();
                        seen_abs.lock().unwrap().insert(title, abs);
                        let qs = body["questions"].as_object().unwrap();
                        let mut answers = serde_json::Map::new();
                        for k in qs.keys() {
                            answers.insert(
                                k.clone(),
                                json!({ "type": "noul", "noul": 0.85, "confidence": 0.90 }),
                            );
                        }
                        Json(json!({ "model": "pplx-decider-flash", "answers": answers }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_router).await;
        });

        let base_path = create_temp_dir("abstract_waterfall");
        let mut state = AppState::new(Some(base_path.join("data")), false).unwrap();
        state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/arxiv", addr),
            crossref_api_url: format!("http://{}/crossref", addr),
            openalex_api_url: format!("http://{}/openalex", addr),
            pubmed_api_url: format!("http://{}/pubmed", addr),
            europepmc_api_url: format!("http://{}/europepmc", addr),
            semanticscholar_api_url: format!("http://{}/s2", addr),
            allow_local_or_example_urls: true,
        };

        // Configure keyless local-decider pointing to our mock Jev server + 1 active query
        dispatch_api_request(
            &state,
            "PUT",
            "/api/settings",
            Some(json!({
                "ai_provider": "local-decider",
                "provider_api_url": format!("http://{}/jev/v1/decisions", addr),
                "jev_model": "pplx-decider-flash"
            })),
        )
        .await
        .unwrap();

        state
            .db
            .create_query(
                "Systems & Quantum Science",
                "noul",
                "Is this original experimental or theoretical science?",
                &json!({"true": "Original science", "false": "Not original"}),
                1.0,
                true,
            )
            .unwrap();

        state
            .db
            .create_feed(
                "Frontiers Mock",
                &format!("http://{}/feed.rss", addr),
                "Science",
                true,
            )
            .unwrap();

        // 1. First refresh: fetches 4 entries, enriches only the 3 missing/short abstracts, and scores all 4 with Jev
        let refresh_1 = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": false })),
        )
        .await
        .unwrap();
        assert_eq!(refresh_1["newly_inserted"], 4);
        assert_eq!(refresh_1["entries_evaluated"], 4);

        let recorded_hits = api_hits.lock().unwrap().clone();
        // Paper 1 (10.1038/s41586-026-99000-0) already had a full paragraph -> ZERO external API calls
        assert!(!recorded_hits
            .iter()
            .any(|h| h.contains("s41586-026-99000-0")));
        // Paper 2 (10.1038/s41586-026-99001-1) resolved on Crossref -> did NOT hit OpenAlex/EuropePMC/S2
        assert!(recorded_hits
            .iter()
            .any(|h| h == "crossref_doi:10.1038/s41586-026-99001-1"));
        assert!(!recorded_hits
            .iter()
            .any(|h| h.contains("openalex") && h.contains("s41586-026-99001-1")));
        // Paper 3 resolved DOI via Crossref title match -> fetched full abstract from OpenAlex -> did NOT hit EuropePMC/S2
        assert!(recorded_hits
            .iter()
            .any(|h| h.starts_with("crossref_title:Layer-Specific Prediction Error Signals")));
        assert!(recorded_hits
            .iter()
            .any(|h| h.contains("openalex_doi:") && h.contains("10.1016/j.neuron.2026.11.099")));
        assert!(!recorded_hits
            .iter()
            .any(|h| h.starts_with("europepmc:") && h.contains("10.1016/j.neuron.2026.11.099")));
        // Paper 4 fell through Crossref + OpenAlex -> resolved on Europe PMC -> did NOT hit S2
        assert!(recorded_hits
            .iter()
            .any(|h| h.starts_with("europepmc:") && h.contains("10.1126/science.adq7777")));
        assert!(!recorded_hits
            .iter()
            .any(|h| h.contains("s2:") && h.contains("10.1126/science.adq7777")));

        // Verify stored entries in SQLite AND the exact abstracts sent to Jev
        let stored = state.db.list_entries("active", None, None).unwrap();
        assert_eq!(stored.len(), 4);
        let jev_map = jev_seen_abstracts.lock().unwrap().clone();

        let p2 = stored
            .iter()
            .find(|e| e["title"] == "Astrocytic cAMP Transients Gate Cortical Memory Consolidation")
            .unwrap();
        assert!(p2["summary"]
            .as_str()
            .unwrap()
            .contains("48,000 cortical cells"));
        assert!(!p2["summary"].as_str().unwrap().starts_with("Abstract"));
        assert_eq!(
            jev_map["Astrocytic cAMP Transients Gate Cortical Memory Consolidation"],
            p2["summary"].as_str().unwrap()
        );

        let p3 = stored
            .iter()
            .find(|e| e["title"] == "Layer-Specific Prediction Error Signals Across Primate Cortex")
            .unwrap();
        assert!(p3["summary"]
            .as_str()
            .unwrap()
            .contains("hierarchical Bayesian inference in primate cortex"));
        assert_eq!(
            jev_map["Layer-Specific Prediction Error Signals Across Primate Cortex"],
            p3["summary"].as_str().unwrap()
        );

        let p4 = stored
            .iter()
            .find(|e| e["title"] == "Anharmonic Pairing in Clathrate Lanthanum-Yttrium Hydrides")
            .unwrap();
        assert!(p4["summary"]
            .as_str()
            .unwrap()
            .contains("diamond anvil cells up to 165 GPa"));

        // 2. Second refresh: all 4 entries are remembered in SQLite -> 0 new scholarly API calls!
        api_hits.lock().unwrap().clear();
        let refresh_2 = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": false })),
        )
        .await
        .unwrap();
        assert_eq!(refresh_2["newly_inserted"], 0);
        assert_eq!(refresh_2["skipped_known"], 4);
        assert!(api_hits.lock().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_versioned_backups_and_automatic_toml_fallback_recovery() {
        use crate::sqlite_conn::SqliteConn;
        use crate::version_manager::list_version_backups;

        let base_path = create_temp_dir("version_upgrade_recovery");
        let data_dir = base_path.join("RSS-DecisionRanking4Science");
        std::fs::create_dir_all(&data_dir).unwrap();
        let db_path = data_dir.join("rss_ranking.db");
        let secrets_path = data_dir.join("secrets.enc");

        // Save an encrypted key in secrets.enc as an Alpha 1 tester would have
        let crypto = CryptoStore::new(&secrets_path);
        crypto
            .save_api_key_for_provider(Some("nanogpt"), "nk-alpha1-secret-777", "tester-pass")
            .unwrap();

        // Simulate a legacy pre-versioning v0.1.0 database (no `app_version` in settings, no `tags_json` on feeds)
        {
            let raw_conn = SqliteConn::open(&db_path).unwrap();
            raw_conn
                .execute_batch(
                    r#"
                    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                    INSERT INTO settings (key, value) VALUES ('ai_provider', 'nanogpt');
                    INSERT INTO settings (key, value) VALUES ('jev_model', 'surogate/rune-26b-a4b');

                    CREATE TABLE feeds (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        title TEXT NOT NULL,
                        url TEXT NOT NULL UNIQUE,
                        category TEXT NOT NULL DEFAULT 'General',
                        enabled INTEGER NOT NULL DEFAULT 1,
                        last_fetched_at TEXT,
                        last_error TEXT,
                        created_at TEXT NOT NULL
                    );
                    INSERT INTO feeds (title, url, category, enabled, created_at)
                    VALUES ('Neuron', 'https://www.cell.com/neuron/current.rss', 'Neuroscience', 1, '2026-11-01T00:00:00+00:00');
                    INSERT INTO feeds (title, url, category, enabled, created_at)
                    VALUES ('PRX Quantum', 'https://feeds.aps.org/rss/recent/prxquantum.xml', 'Physics', 1, '2026-11-01T00:00:00+00:00');

                    CREATE TABLE queries (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        name TEXT NOT NULL,
                        query_type TEXT NOT NULL,
                        instructions TEXT NOT NULL,
                        criteria_json TEXT NOT NULL DEFAULT '{}',
                        weight REAL NOT NULL DEFAULT 1.0,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        created_at TEXT NOT NULL
                    );
                    INSERT INTO queries (name, query_type, instructions, criteria_json, weight, enabled, created_at)
                    VALUES ('Circuit Modeling', 'score', 'Rate circuit modeling depth.', '["None","Minor","Core"]', 2.5, 1, '2026-11-01T00:00:00+00:00');
                    INSERT INTO queries (name, query_type, instructions, criteria_json, weight, enabled, created_at)
                    VALUES ('Avoid Errata', 'noul', 'Is this an erratum?', '{"true":"Erratum","false":"Research"}', -3.0, 1, '2026-11-01T00:00:00+00:00');
                    "#,
                )
                .unwrap();
        }

        // 1. Tester installs and launches v0.2.0-alpha.1 on existing ~/RSS-DecisionRanking4Science (never manually exported TOML!)
        let db_v2 = Database::new_with_version(&db_path, "0.2.0-alpha.1", true).unwrap();
        let rep_v2 = db_v2.get_last_upgrade_report();
        assert!(rep_v2.upgraded);
        assert!(!rep_v2.recovered_from_toml);
        assert_eq!(rep_v2.previous_version.as_deref(), Some("0.1.0"));
        assert_eq!(rep_v2.feeds_preserved, 2);
        assert_eq!(rep_v2.rules_preserved, 2);

        // Verify ~/RSS-DecisionRanking4Science/backups/v0.1.0/ contains DB + secrets.enc + auto-exported TOML + manifest
        let v010_backup = data_dir.join("backups").join("v0.1.0");
        assert!(v010_backup.join("rss_ranking.db").exists());
        assert!(v010_backup.join("secrets.enc").exists());
        assert!(v010_backup.join("rss_ranking_config.toml").exists());
        assert!(v010_backup.join("backup_manifest.json").exists());
        assert!(data_dir
            .join("backups")
            .join("latest_feeds_and_rules.toml")
            .exists());

        // Add a tagged feed in v0.2.0-alpha.1 to verify rolling TOML backup stays current
        db_v2
            .create_feed_with_tags(
                "Nature Methods",
                "https://www.nature.com/nmeth.rss",
                "Methods",
                &["imaging".to_string(), "omics".to_string()],
                true,
            )
            .unwrap();

        // Re-opening under the SAME version (0.2.0-alpha.1) must NOT create redundant backups
        drop(db_v2);
        let db_v2_reopen = Database::new_with_version(&db_path, "0.2.0-alpha.1", true).unwrap();
        assert!(!db_v2_reopen.get_last_upgrade_report().upgraded);
        assert_eq!(list_version_backups(&data_dir).len(), 1);
        drop(db_v2_reopen);

        // 2. Simulate an incompatible schema breakage in smart_rss.db (e.g. `entries` replaced with incompatible columns)
        {
            let raw_conn = SqliteConn::open(&db_path).unwrap();
            raw_conn
                .execute_batch("DROP TABLE entries; CREATE TABLE entries (broken_col INTEGER);")
                .unwrap();
        }

        // Tester launches v0.3.0-alpha.1 -> init_schema_and_verify detects incompatible `entries` table,
        // backs up v0.2.0-alpha.1, and automatically restores all 3 feeds (with tags!), 2 rules, and settings from TOML!
        let db_v3 = Database::new_with_version(&db_path, "0.3.0-alpha.1", true).unwrap();
        let rep_v3 = db_v3.get_last_upgrade_report();
        assert!(rep_v3.upgraded);
        assert!(rep_v3.recovered_from_toml);
        assert_eq!(rep_v3.feeds_preserved, 3);
        assert_eq!(rep_v3.rules_preserved, 2);

        let feeds_v3 = db_v3.list_feeds().unwrap();
        assert_eq!(feeds_v3.len(), 3);
        let nmeth = feeds_v3
            .iter()
            .find(|f| f["url"] == "https://www.nature.com/nmeth.rss")
            .unwrap();
        assert_eq!(nmeth["tags"], json!(["imaging", "omics"]));

        let queries_v3 = db_v3.list_queries(false).unwrap();
        assert_eq!(queries_v3.len(), 2);
        let settings_v3 = db_v3.get_settings().unwrap();
        assert_eq!(
            settings_v3.get("ai_provider").map(|s| s.as_str()),
            Some("nanogpt")
        );
        assert_eq!(
            settings_v3.get("jev_model").map(|s| s.as_str()),
            Some("surogate/rune-26b-a4b")
        );
        assert_eq!(
            settings_v3.get("app_version").map(|s| s.as_str()),
            Some("0.3.0-alpha.1")
        );
        drop(db_v3);

        // 3. Even total file corruption of `smart_rss.db` recovers all feeds & rules from rolling TOML backup!
        std::fs::write(&db_path, b"not a valid sqlite file at all").unwrap();
        let db_recovered = Database::new_with_version(&db_path, "0.3.0-alpha.1", true).unwrap();
        assert!(db_recovered.get_last_upgrade_report().recovered_from_toml);
        assert_eq!(db_recovered.list_feeds().unwrap().len(), 3);
        assert_eq!(db_recovered.list_queries(false).unwrap().len(), 2);

        // Encrypted API key in secrets.enc is still intact and unlockable
        let crypto_after = CryptoStore::new(&secrets_path);
        crypto_after.unlock_api_key("tester-pass").unwrap();
        assert_eq!(
            crypto_after.get_api_key_for_provider("nanogpt").as_deref(),
            Some("nk-alpha1-secret-777")
        );

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_archive_and_bulk_archive_single_pass_stats_and_counts() {
        let base_path = create_temp_dir("single_pass_stats");
        let db = Database::new(base_path.join("smart_rss.db"), false).unwrap();

        let f1 = db
            .create_feed("Journal Alpha", "https://example.org/a.rss", "Neuro", true)
            .unwrap();
        let f2 = db
            .create_feed("Journal Beta", "https://example.org/b.rss", "Physics", true)
            .unwrap();
        let fid1 = f1["id"].as_i64().unwrap();
        let fid2 = f2["id"].as_i64().unwrap();

        let q1 = db
            .create_query(
                "Core Relevance",
                "noul",
                "Is this relevant?",
                &json!({"true": "Yes", "false": "No"}),
                2.0,
                true,
            )
            .unwrap();
        let qid1 = q1["id"].as_i64().unwrap();

        let inserted = db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "u_a1",
                    "feed_id": fid1,
                    "journal_title": "Journal Alpha",
                    "title": "Alpha Paper One",
                    "link": "https://example.org/a1",
                    "authors": "A. One",
                    "published_at": "2026-11-28 10:00 UTC",
                    "summary": "Full abstract text for paper one."
                }),
                json!({
                    "entry_uid": "u_a2",
                    "feed_id": fid1,
                    "journal_title": "Journal Alpha",
                    "title": "Alpha Paper Two",
                    "link": "https://example.org/a2",
                    "authors": "A. Two",
                    "published_at": "2026-11-28 09:00 UTC",
                    "summary": "Full abstract text for paper two."
                }),
                json!({
                    "entry_uid": "u_b1",
                    "feed_id": fid2,
                    "journal_title": "Journal Beta",
                    "title": "Beta Paper One",
                    "link": "https://example.org/b1",
                    "authors": "B. One",
                    "published_at": "2026-11-28 08:00 UTC",
                    "summary": "Full abstract text for beta paper."
                }),
            ])
            .unwrap();

        let id1 = inserted[0]["id"].as_i64().unwrap();
        let id2 = inserted[1]["id"].as_i64().unwrap();
        let id3 = inserted[2]["id"].as_i64().unwrap();

        let mut s1 = HashMap::new();
        s1.insert(qid1, json!({"normalized_score": 0.90}));
        db.save_entry_scores(id1, &s1).unwrap();

        let mut s2 = HashMap::new();
        s2.insert(qid1, json!({"normalized_score": 0.20}));
        db.save_entry_scores(id2, &s2).unwrap();

        // Unfiltered bundle computes stats in memory; filtered bundle computes stats via SQL — both must match!
        let (all_entries, counts_all, stats_unfiltered) =
            db.list_entries_page_bundle("active", None, None).unwrap();
        assert_eq!(all_entries.len(), 3);
        assert_eq!(counts_all["active_entries"], 3);
        assert_eq!(counts_all["archived_entries"], 0);

        let (filtered_entries, _counts_filt, stats_filtered) = db
            .list_entries_page_bundle("active", Some(&[fid1]), Some("One"))
            .unwrap();
        assert_eq!(filtered_entries.len(), 1);
        assert_eq!(stats_unfiltered, stats_filtered);
        assert_eq!(stats_unfiltered[&fid1.to_string()]["total"], 2);
        assert_eq!(stats_unfiltered[&fid2.to_string()]["total"], 1);

        // Single-entry archive with counts on one connection
        let (arch_entry, counts_after_one) = db
            .set_entry_status_with_counts(id2, "archived")
            .unwrap()
            .unwrap();
        assert_eq!(arch_entry["status"], "archived");
        assert_eq!(counts_after_one["active_entries"], 2);
        assert_eq!(counts_after_one["archived_entries"], 1);

        // Bulk archive with counts on one connection
        let (bulk_cnt, counts_after_bulk) =
            db.archive_entries_bulk_with_counts(&[id1, id3]).unwrap();
        assert_eq!(bulk_cnt, 2);
        assert_eq!(counts_after_bulk["active_entries"], 0);
        assert_eq!(counts_after_bulk["archived_entries"], 3);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_internal_mutation_suppresses_self_watcher_signature() {
        let base_path = create_temp_dir("watcher_echo_guard");
        let state = AppState::new(Some(base_path.join("data")), true).unwrap();
        let db_path = state.db.get_db_path();

        let mut watcher_last_sig = db_files_signature(&db_path);
        assert!(!state
            .should_emit_external_fs_update(db_files_signature(&db_path), &mut watcher_last_sig));

        // 1. Internal UI mutation (wrapped with begin_internal_mutation) MUST NOT trigger fs-watcher echo
        {
            let _guard = state.begin_internal_mutation();
            state
                .db
                .insert_new_entries(&[json!({
                    "entry_uid": "internal_write_1",
                    "title": "Internal Paper",
                    "summary": "Written via UI IPC"
                })])
                .unwrap();
        }
        let sig_after_internal = db_files_signature(&db_path);
        assert!(
            !state.should_emit_external_fs_update(sig_after_internal, &mut watcher_last_sig),
            "Internal mutation must not emit a self-triggered db-updated watcher event"
        );

        // 2. External CLI mutation (separate Database handle without internal guard) MUST trigger fs-watcher!
        std::thread::sleep(Duration::from_millis(15));
        let external_db = Database::new(&db_path, false).unwrap();
        external_db
            .insert_new_entries(&[json!({
                "entry_uid": "external_cli_write_2",
                "title": "External CLI Paper",
                "summary": "Written via ./smart-rss CLI"
            })])
            .unwrap();
        let sig_after_external = db_files_signature(&db_path);
        assert!(
            state.should_emit_external_fs_update(sig_after_external, &mut watcher_last_sig),
            "External CLI write must emit db-updated for live sync"
        );

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_feed_refresh_concurrent_progress_and_cancellation() {
        use axum::{
            extract::Path as AxumPath,
            http::StatusCode,
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };

        let feed_a_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Feed Alpha</title>
  <item>
    <guid>doi:10.1038/s41586-026-77701-1</guid>
    <title>Cortical Attractor Dynamics in Working Memory</title>
    <link>https://www.nature.com/articles/s41586-026-77701-1</link>
    <description>Short teaser sentence needing enrichment.</description>
  </item>
  <item>
    <guid>doi:10.1038/s41586-026-77702-2</guid>
    <title>Topological Superconductivity in Moire Bilayers</title>
    <link>https://www.nature.com/articles/s41586-026-77702-2</link>
    <description>Understanding topological pairing across correlated two-dimensional moire heterostructures remains a central goal of condensed matter physics. Here we perform millikelvin scanning tunneling spectroscopy and nonlocal transport measurements across twisted transition-metal dichalcogenide bilayers. We observe zero-bias conductance peaks localized at domain boundaries alongside quantized thermal Hall plateaus that persist up to 1.8 Kelvin. Together these measurements establish an experimental platform for gate-tunable topological superconductivity.</description>
  </item>
</channel></rss>"#;

        let feed_b_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Feed Beta</title>
  <item>
    <guid>doi:10.1126/science.adq8888</guid>
    <title>Cryo-EM Atlas of Synaptic Vesicle Fusion Intermediates</title>
    <link>https://www.science.org/doi/abs/10.1126/science.adq8888</link>
    <description>Understanding millisecond neurotransmitter release requires resolving transient membrane intermediates during synaptic vesicle exocytosis. Using time-resolved cryo-electron tomography coupled with optogenetic stimulation of intact hippocampal boutons, we capture six distinct SNARE-complex conformations spanning docking, hemifusion, and pore dilation. Subtomogram averaging at 3.4 angstrom resolution reveals how synaptotagmin C2B loops remodel local lipid curvature immediately prior to fusion pore opening. These structures unify kinetic and structural models of regulated exocytosis.</description>
  </item>
</channel></rss>"#;

        let crossref_full_abstract = "<jats:p>Persistent neural activity and synaptic facilitation jointly support working memory across prefrontal circuits. By recording simultaneously from 6,500 neurons across primate dorsolateral prefrontal cortex during variable-delay spatial tasks, we show that population trajectories settle onto low-dimensional ring attractors stabilized by short-term synaptic plasticity. Targeted optogenetic perturbations shift behavioral reports predictably along the attractor manifold while preserving trial-to-trial precision. Our findings reconcile attractor and activity-silent theories of working memory.</jats:p>";

        let mock_app = Router::new()
            .route("/feed-a.rss", get(move || async move { feed_a_xml }))
            .route("/feed-b.rss", get(move || async move { feed_b_xml }))
            .route(
                "/crossref/works/{*doi}",
                get(move |AxumPath(doi): AxumPath<String>| async move {
                    if doi == "10.1038/s41586-026-77701-1" {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "message": {
                                    "DOI": doi,
                                    "abstract": crossref_full_abstract
                                }
                            })),
                        )
                            .into_response()
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
                    }
                }),
            )
            .route(
                "/jev/v1/decisions",
                post(|Json(body): Json<Value>| async move {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    let qs = body["questions"].as_object().unwrap();
                    let mut answers = serde_json::Map::new();
                    for k in qs.keys() {
                        answers.insert(
                            k.clone(),
                            json!({ "type": "noul", "noul": 0.88, "confidence": 0.92 }),
                        );
                    }
                    Json(json!({ "model": "typesafe/jev-1.14", "answers": answers }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let base_path = create_temp_dir("refresh_progress");
        let mut state = AppState::new(Some(base_path.join("data")), false).unwrap();
        state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused", addr),
            crossref_api_url: format!("http://{}/crossref", addr),
            openalex_api_url: format!("http://{}/unused", addr),
            pubmed_api_url: format!("http://{}/unused", addr),
            europepmc_api_url: format!("http://{}/unused", addr),
            semanticscholar_api_url: format!("http://{}/unused", addr),
            allow_local_or_example_urls: true,
        };

        dispatch_api_request(
            &state,
            "PUT",
            "/api/settings",
            Some(json!({
                "ai_provider": "custom",
                "provider_api_url": format!("http://{}/jev/v1/decisions", addr),
                "jev_model": "typesafe/jev-1.14"
            })),
        )
        .await
        .unwrap();

        state
            .db
            .create_query(
                "Neuro & Biophysics",
                "noul",
                "Is this neuroscience or biophysics?",
                &json!({"true": "Yes", "false": "No"}),
                1.5,
                true,
            )
            .unwrap();

        state
            .db
            .create_feed(
                "Feed Alpha",
                &format!("http://{}/feed-a.rss", addr),
                "Neuro",
                true,
            )
            .unwrap();
        state
            .db
            .create_feed(
                "Feed Beta",
                &format!("http://{}/feed-b.rss", addr),
                "Bio",
                true,
            )
            .unwrap();

        let res = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": false })),
        )
        .await
        .unwrap();

        assert_eq!(res["feeds_fetched"], 2);
        assert_eq!(res["newly_inserted"], 3);
        assert_eq!(res["abstracts_enriched"], 1);
        assert_eq!(res["entries_evaluated"], 3);
        assert_eq!(res["cancelled"], false);

        // Progress endpoint reflects completed run
        let final_prog = dispatch_api_request(&state, "GET", "/api/feeds/refresh/progress", None)
            .await
            .unwrap();
        assert_eq!(final_prog["active"], false);
        assert_eq!(final_prog["phase"], "done");
        assert_eq!(final_prog["feeds_total"], 2);
        assert_eq!(final_prog["feeds_completed"], 2);
        assert_eq!(final_prog["new_entries_found"], 3);
        assert_eq!(final_prog["abstracts_total"], 1);
        assert_eq!(final_prog["abstracts_completed"], 1);
        assert_eq!(final_prog["abstracts_enriched"], 1);
        assert_eq!(final_prog["jev_total"], 3);
        assert_eq!(final_prog["jev_completed"], 3);
        assert_eq!(final_prog["overall_completed_units"], 4);
        assert_eq!(final_prog["overall_total_units"], 4);

        // Verify cancel endpoint sets cancellation flag cleanly
        let cancel_res = dispatch_api_request(&state, "POST", "/api/feeds/refresh/cancel", None)
            .await
            .unwrap();
        assert_eq!(cancel_res["cancelling"], true);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_rdf_multi_dc_creator_and_legacy_standfirst_auto_repair_on_refresh() {
        use axum::{
            http::{header, StatusCode},
            response::IntoResponse,
            routing::{get, post},
            Json, Router,
        };

        // 1. Verify Nature RDF RSS 1.0 with 4 <dc:creator> tags parses all 4 authors
        let nature_rdf = r#"<?xml version="1.0" encoding="UTF-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
         xmlns="http://purl.org/rss/1.0/"
         xmlns:content="http://purl.org/rss/1.0/modules/content/"
         xmlns:dc="http://purl.org/dc/elements/1.1/"
         xmlns:prism="http://prismstandard.org/namespaces/basic/2.0/">
  <channel rdf:about="https://www.nature.com/nrn.rss">
    <title>Nature Reviews Neuroscience</title>
    <description>Nature Reviews Neuroscience</description>
  </channel>
  <item rdf:about="https://www.nature.com/articles/s41583-026-01100-x">
    <title><![CDATA[The what, how and where of statistical learning: a neurocognitive synthesis]]></title>
    <link>https://www.nature.com/articles/s41583-026-01100-x</link>
    <content:encoded><![CDATA[<p>Nature Reviews Neuroscience, Published online: 25 November 2026; <a href="https://www.nature.com/articles/s41583-026-01100-x">doi:10.1038/s41583-026-01100-x</a></p>The capacity to learn regularities in the environment, known as statistical learning, underpins many cognitive abilities. Focusing on three well-established sequential statistical learning tasks, in this Review, Doe et al. consider how statistical learning may be most usefully defined and review the evidence for the involvement of specific learning processes and neural circuits.]]></content:encoded>
    <dc:creator>Jane M. Doe</dc:creator>
    <dc:creator>Elena Rossi</dc:creator>
    <dc:creator>Sofia Müller</dc:creator>
    <dc:creator>Mario Bianchi</dc:creator>
    <dc:date>2026-11-25</dc:date>
    <prism:doi>10.1038/s41583-026-01100-x</prism:doi>
  </item>
</rdf:RDF>"#;

        let parsed = parse_feed_content(
            nature_rdf.as_bytes(),
            "https://www.nature.com/nrn.rss",
            Some(1),
            None,
            10,
        )
        .unwrap();
        assert_eq!(
            parsed["entries"][0]["authors"],
            "Jane M. Doe, Elena Rossi, Sofia Müller, Mario Bianchi"
        );

        // 2. Simulate an existing pre-upgrade DB entry (`abstract_enriched_ver = 0`) stuck with the Nature standfirst
        //    and verify `/api/feeds/refresh` repairs its abstract from HTML AND re-scores it with Jev!
        let article_html = r#"<!DOCTYPE html><html><body>
          <div id="Abs1-content"><p>The ability to learn environmental regularities — statistical learning — is crucial for language, cognition and behaviour. Despite decades of research, fundamental questions remain about what statistical learning is, how the mind supports it and where in the brain it is implemented. We address these questions with a framework based on Marr’s levels of analysis. At the ‘what’ level, we suggest that statistical learning is best defined in terms of its goal: to learn latent structure in the input across repeated exposures.</p></div>
        </body></html>"#;

        let last_jev_abstract = Arc::new(Mutex::new(String::new()));
        let last_jev_clone = Arc::clone(&last_jev_abstract);

        let mock_app = Router::new()
            .route(
                "/empty.rss",
                get(|| async {
                    r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>Empty</title></channel></rss>"#
                }),
            )
            .route(
                "/articles/s41583-026-01100-x",
                get(move || async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        article_html,
                    )
                        .into_response()
                }),
            )
            .route(
                "/unused/{*any}",
                get(|| async { (StatusCode::NOT_FOUND, Json(json!({}))) }),
            )
            .route(
                "/jev/v1/decisions",
                post(move |Json(body): Json<Value>| {
                    let seen = Arc::clone(&last_jev_clone);
                    async move {
                        let abs = body["state"]["abstract"].as_str().unwrap_or("").to_string();
                        *seen.lock().unwrap() = abs;
                        let qs = body["questions"].as_object().unwrap();
                        let mut answers = serde_json::Map::new();
                        for k in qs.keys() {
                            answers.insert(
                                k.clone(),
                                json!({ "type": "noul", "noul": 0.94, "confidence": 0.96 }),
                            );
                        }
                        Json(json!({ "model": "pplx-decider-flash", "answers": answers }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let base_path = create_temp_dir("legacy_standfirst_repair");
        let mut state = AppState::new(Some(base_path.join("data")), false).unwrap();
        state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused/arxiv", addr),
            crossref_api_url: format!("http://{}/unused/crossref", addr),
            openalex_api_url: format!("http://{}/unused/openalex", addr),
            pubmed_api_url: format!("http://{}/unused/pubmed", addr),
            europepmc_api_url: format!("http://{}/unused/epmc", addr),
            semanticscholar_api_url: format!("http://{}/unused/s2", addr),
            allow_local_or_example_urls: true,
        };

        dispatch_api_request(
            &state,
            "PUT",
            "/api/settings",
            Some(json!({
                "ai_provider": "local-decider",
                "provider_api_url": format!("http://{}/jev/v1/decisions", addr),
                "jev_model": "pplx-decider-flash"
            })),
        )
        .await
        .unwrap();

        let q = state
            .db
            .create_query(
                "Computational Framework",
                "noul",
                "Does this present a computational framework?",
                &json!({"true": "Yes", "false": "No"}),
                2.0,
                true,
            )
            .unwrap();
        let qid = q["id"].as_i64().unwrap();

        let feed = state
            .db
            .create_feed(
                "Nature Reviews Neuroscience",
                &format!("http://{}/empty.rss", addr),
                "Neuroscience",
                true,
            )
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();

        let inserted = state
            .db
            .insert_new_entries(&[json!({
                "entry_uid": "nrn_stat_learning",
                "feed_id": fid,
                "journal_title": "Nature Reviews Neuroscience",
                "title": "The what, how and where of statistical learning: a neurocognitive synthesis",
                "link": format!("http://{}/articles/s41583-026-01100-x", addr),
                "authors": "Jane M. Doe, Elena Rossi, Sofia Müller, Mario Bianchi",
                "published_at": "2026-11-25",
                "summary": "Nature Reviews Neuroscience, Published online: 25 November 2026; doi:10.1038/s41583-026-01100-x\nThe capacity to learn regularities in the environment, known as statistical learning, underpins many cognitive abilities. Focusing on three well-established sequential statistical learning tasks, in this Review, Doe et al. consider how statistical learning may be most usefully defined and review the evidence for the involvement of specific learning processes and neural circuits."
            })])
            .unwrap();
        let eid = inserted[0]["id"].as_i64().unwrap();

        // Simulate pre-v2 DB state (`abstract_enriched_ver = 0`) + stale low Jev score (0.10)
        {
            let conn = state.db.connect().unwrap();
            conn.execute(
                "UPDATE entries SET abstract_enriched_ver = 0 WHERE id = ?",
                &[eid.into()],
            )
            .unwrap();
        }
        let mut stale_scores = HashMap::new();
        stale_scores.insert(qid, json!({"normalized_score": 0.10}));
        state.db.save_entry_scores(eid, &stale_scores).unwrap();

        let refresh_res = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": false })),
        )
        .await
        .unwrap();

        assert_eq!(refresh_res["abstracts_enriched"], 1);
        assert_eq!(refresh_res["entries_evaluated"], 1);

        let entries_after = state.db.list_entries("active", None, None).unwrap();
        assert!(entries_after[0]["summary"]
            .as_str()
            .unwrap()
            .contains("Marr’s levels of analysis"));
        assert!((entries_after[0]["relevance_pct"].as_f64().unwrap() - 94.0).abs() < 0.2);
        assert!(last_jev_abstract
            .lock()
            .unwrap()
            .contains("Marr’s levels of analysis"));

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[test]
    fn test_legacy_db_queries_check_constraint_migrates_for_text_queries() {
        let base_path = create_temp_dir("legacy_queries_check_migration");
        let db_path = base_path.join("smart_rss.db");

        // Build a pre-v0.1.0-alpha.8 SQLite schema where `queries` had `CHECK (query_type IN ('noul', 'score'))`
        {
            let raw_db = Database::new(&db_path, false).unwrap();
            let conn = raw_db.connect().unwrap();
            conn.execute_batch(
                r#"
                DROP TABLE queries;
                CREATE TABLE queries (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT NOT NULL UNIQUE,
                    query_type TEXT NOT NULL CHECK (query_type IN ('noul', 'score')),
                    instructions TEXT NOT NULL,
                    criteria_json TEXT NOT NULL DEFAULT '{}',
                    weight REAL NOT NULL DEFAULT 1.0,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    created_at TEXT NOT NULL
                );
                INSERT INTO queries (id, name, query_type, instructions, criteria_json, weight, enabled, created_at)
                VALUES (1, 'Legacy Jev Query', 'noul', 'Is this neuroscience?', '{}', 2.0, 1, '2026-01-01T00:00:00Z');
                INSERT INTO entries (id, entry_uid, title, authors, summary, status, evaluated_at, created_at)
                VALUES (1, 'uid_legacy_1', 'Spiking Neurons in Macaque Cortex', 'Jane Doe, Sofia Müller', 'Synaptic plasticity study.', 'active', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                INSERT INTO entry_scores (entry_id, query_id, query_name_snapshot, query_type_snapshot, weight_snapshot, normalized_score, weighted_score_snapshot, raw_outcome_text, confidence, query_snapshot_json, raw_response_json, evaluated_at)
                VALUES (1, 1, 'Legacy Jev Query', 'noul', 2.0, 0.9, 1.8, 'Yes (90.0% conf)', 0.9, '{"id":1,"name":"Legacy Jev Query","query_type":"noul","weight":2.0,"instructions":"Is this neuroscience?","criteria":{}}', '{}', '2026-01-01T00:00:00Z');
                "#,
            )
            .unwrap();
        }

        // Opening Database must migrate `queries` cleanly without losing ID=1 or existing entry_scores
        let db = Database::new(&db_path, false).unwrap();
        let existing_qs = db.list_queries(false).unwrap();
        assert_eq!(existing_qs.len(), 1);
        assert_eq!(existing_qs[0]["id"], 1);
        assert_eq!(existing_qs[0]["name"], "Legacy Jev Query");

        // Creating both new text query types must succeed AND auto-score existing Entry 1
        let q_author = db
            .create_query("Doe Lab", "text_author", "J Doe", &json!({}), 1.5, true)
            .unwrap();
        let q_ta = db
            .create_query(
                "Spiking Plasticity",
                "text_title_abstract",
                "neur* AND \"synaptic plasticity\"",
                &json!({}),
                1.0,
                true,
            )
            .unwrap();
        assert_eq!(q_author["query_type"], "text_author");
        assert_eq!(q_ta["query_type"], "text_title_abstract");

        let entries = db.list_entries("active", None, None).unwrap();
        assert_eq!(entries.len(), 1);
        let q_scores = entries[0]["query_scores"].as_array().unwrap();
        assert_eq!(q_scores.len(), 3);
        // Total weighted score = 1.8 (Jev) + 1.5 (J Doe) + 1.0 (neur* AND "synaptic plasticity") = 4.3
        assert!((entries[0]["weighted_score"].as_f64().unwrap() - 4.3).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_text_queries_author_and_title_abstract_zero_ai_calls_and_locked_key() {
        use axum::{routing::get, Json};
        let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0"><channel><title>Journal of Systems Neuroscience</title>
          <item>
            <guid>paper_live_1</guid>
            <title>Recurrent neural dynamics and spike-timing plasticity</title>
            <author>J. M. Doe, Sofia Müller</author>
            <description>We model recurrent spiking networks with Hebbian synaptic plasticity.</description>
          </item>
          <item>
            <guid>paper_live_2</guid>
            <title>Cerebral aneurysm hemodynamics measured with clinical fMRI</title>
            <author>Claire Martin, Mario Rossi</author>
            <description>Clinical vascular fMRI and EEG cohort study without neural circuit modeling.</description>
          </item>
        </channel></rss>"#;

        let mock_app = Router::new()
            .route("/feed.rss", get(move || async move { rss_xml }))
            .route(
                "/unused/{*any}",
                get(|| async { (StatusCode::NOT_FOUND, Json(json!({}))) }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let base_path = create_temp_dir("text_queries_zero_ai");
        let mut state = AppState::new(Some(base_path.join("data")), false).unwrap();
        state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused/arxiv", addr),
            crossref_api_url: format!("http://{}/unused/crossref", addr),
            openalex_api_url: format!("http://{}/unused/openalex", addr),
            pubmed_api_url: format!("http://{}/unused/pubmed", addr),
            europepmc_api_url: format!("http://{}/unused/epmc", addr),
            semanticscholar_api_url: format!("http://{}/unused/s2", addr),
            allow_local_or_example_urls: true,
        };

        // Keep OpenRouter selected with NO API key configured / locked!
        let auth_status = dispatch_api_request(&state, "GET", "/api/auth/status", None)
            .await
            .unwrap();
        assert_eq!(auth_status["is_unlocked"], false);
        assert_eq!(auth_status["requires_key"], true);

        // Pre-seed active & archived entries to verify retroactive scoring and edge cases
        let feed_res = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds",
            Some(json!({
                "title": "Journal of Systems Neuroscience",
                "url": format!("http://{}/feed.rss", addr),
                "category": "Neuroscience",
                "enabled": true
            })),
        )
        .await
        .unwrap();
        let fid = feed_res["feed"]["id"].as_i64().unwrap();

        let seeded = state
            .db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "seed_1",
                    "feed_id": fid,
                    "journal_title": "Neuron",
                    "title": "Neurons and cortical computation",
                    "authors": "Jane Doe, Sofia Mu\u{0308}ller", // NFD combining diaeresis!
                    "published_at": "2026-11-10",
                    "summary": "Analysis of neural population codes."
                }),
                json!({
                    "entry_uid": "seed_2",
                    "feed_id": fid,
                    "journal_title": "Neuron",
                    "title": "Author Correction: Synaptic scaling",
                    "authors": "Claire Martin, Julia Doe",
                    "published_at": "2026-11-11",
                    "summary": "Erratum for figure 2."
                }),
                json!({
                    "entry_uid": "seed_arch",
                    "feed_id": fid,
                    "journal_title": "Hippocampus",
                    "title": "Place cells in spatial navigation",
                    "authors": "Doe, J., O’Connor, S., Éva Kovács, Or Levy",
                    "published_at": "2026-11-01",
                    "summary": "Hippocampal theta rhythms."
                }),
            ])
            .unwrap();
        let seed_arch_id = seeded[2]["id"].as_i64().unwrap();
        state.db.set_entry_status(seed_arch_id, "archived").unwrap();

        // 1. Invalid text query expressions must fail validation with HTTP 400
        for bad_payload in [
            json!({ "name": "Bad1", "query_type": "text_title_abstract", "instructions": "neur* AND (", "weight": 1.0 }),
            json!({ "name": "Bad2", "query_type": "text_author", "instructions": "   ", "weight": 1.0 }),
            json!({ "name": "Bad3", "query_type": "text_author", "instructions": "OR Doe", "weight": 1.0 }),
        ] {
            let err = dispatch_api_request(&state, "POST", "/api/queries", Some(bad_payload))
                .await
                .unwrap_err();
            assert_eq!(err.0, 400);
        }

        // 2. Create Author & Title/Abstract queries (positive & negative weights)
        let q_jane = dispatch_api_request(
            &state,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "Jane Doe Exact",
                "query_type": "text_author",
                "instructions": "Jane Doe",
                "weight": 2.0
            })),
        )
        .await
        .unwrap()["query"]
            .clone();

        let q_muller_or_kovacs = dispatch_api_request(
            &state,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "Muller or Kovacs",
                "query_type": "text_author",
                "instructions": "Sofia AND Muller OR Kovacs",
                "weight": 1.5
            })),
        )
        .await
        .unwrap()["query"]
            .clone();

        // Cross-author false-positive guard: "C Doe" must NOT match "Claire Martin, Julia Doe" or "Claire Martin, Jane Doe"
        let q_c_doe = dispatch_api_request(
            &state,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "C Doe Guard",
                "query_type": "text_author",
                "instructions": "C Doe",
                "weight": 5.0
            })),
        )
        .await
        .unwrap()["query"]
            .clone();

        let q_ta_boost = dispatch_api_request(
            &state,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "Neural Spiking Keyword",
                "query_type": "text_title_abstract",
                "instructions": "neur* AND NOT (fmri OR eeg)",
                "weight": 2.5
            })),
        )
        .await
        .unwrap()["query"]
            .clone();

        let q_errata_pen = dispatch_api_request(
            &state,
            "POST",
            "/api/queries",
            Some(json!({
                "name": "Erratum Penalty",
                "query_type": "text_title_abstract",
                "instructions": "\"author correction\" OR erratum",
                "weight": -3.0
            })),
        )
        .await
        .unwrap()["query"]
            .clone();

        // Verify pre-seeded entries (active AND archived) were scored immediately with 0 API calls!
        let active_before_refresh =
            dispatch_api_request(&state, "GET", "/api/entries?status=active", None)
                .await
                .unwrap();
        let act_arr = active_before_refresh["entries"].as_array().unwrap();
        assert_eq!(act_arr.len(), 2);
        // seed_1 matches Jane Doe (+2.0) + Sofia Muller (+1.5, NFD!) + neur* (+2.5) + C Doe (0) + Erratum (0) = 6.0
        assert_eq!(act_arr[0]["entry_uid"], "seed_1");
        assert!((act_arr[0]["weighted_score"].as_f64().unwrap() - 6.0).abs() < 1e-4);
        // seed_2 has Claire Martin + Julia Doe -> Jane Doe=0, C Doe=0 (no cross-author mix!), Erratum Penalty=-3.0!
        assert_eq!(act_arr[1]["entry_uid"], "seed_2");
        assert!((act_arr[1]["weighted_score"].as_f64().unwrap() - (-3.0)).abs() < 1e-4);

        let arch_before = dispatch_api_request(&state, "GET", "/api/entries?status=archived", None)
            .await
            .unwrap();
        let arch_arr = arch_before["entries"].as_array().unwrap();
        assert_eq!(arch_arr.len(), 1);
        // seed_arch has Doe, J., O'Connor, S., Éva Kovács, Or Levy -> Jane Doe (+2.0 via J.) + Muller or Kovacs (+1.5) = 3.5
        assert!((arch_arr[0]["weighted_score"].as_f64().unwrap() - 3.5).abs() < 1e-4);

        // 3. Test Individual Query Tester (`/api/queries/test`) while API key is LOCKED!
        let tester_res = dispatch_api_request(
            &state,
            "POST",
            "/api/queries/test",
            Some(json!({
                "query_id": q_muller_or_kovacs["id"],
                "entry": {
                    "title": "Test",
                    "authors": "Sofia Müller, J Doe",
                    "summary": ""
                }
            })),
        )
        .await
        .unwrap();
        assert_eq!(tester_res["provider_id"], "local-text");
        assert_eq!(tester_res["normalized_score"], 1.0);
        assert!(tester_res["display_value"]
            .as_str()
            .unwrap()
            .contains("Sofia Müller"));

        // 4. Refresh RSS feed while API key is LOCKED (only text queries enabled -> must succeed with 0 errors!)
        let refresh_res = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": false })),
        )
        .await
        .unwrap();
        assert_eq!(refresh_res["newly_inserted"], 2);
        assert_eq!(
            refresh_res["evaluation_errors"].as_array().unwrap().len(),
            0
        );

        let all_active = state.db.list_entries("active", None, None).unwrap();
        assert_eq!(all_active.len(), 4);
        let live_1 = all_active
            .iter()
            .find(|e| {
                e["title"]
                    .as_str()
                    .unwrap()
                    .contains("Recurrent neural dynamics")
            })
            .unwrap();
        let live_2 = all_active
            .iter()
            .find(|e| e["title"].as_str().unwrap().contains("aneurysm"))
            .unwrap();
        // live_1 ("J. M. Doe, Sofia Müller"): Jane Doe (+2.0 via symmetric initial match!) + Sofia Muller (+1.5) + neur* (+2.5) = 6.0
        assert!((live_1["weighted_score"].as_f64().unwrap() - 6.0).abs() < 1e-4);
        // live_2 ("aneurysm ... clinical fMRI"): `aneurysm` must NOT match `neur*`, so score = 0.0!
        assert!((live_2["weighted_score"].as_f64().unwrap() - 0.0).abs() < 1e-4);

        // 5. Modify `q_jane` from "Jane Doe" to "J Doe" -> must immediately re-score seed_2 ("Julia Doe") from -3.0 to -1.0!
        dispatch_api_request(
            &state,
            "PUT",
            &format!("/api/queries/{}", q_jane["id"].as_i64().unwrap()),
            Some(json!({ "instructions": "J Doe" })),
        )
        .await
        .unwrap();

        let all_active_after_edit = state.db.list_entries("active", None, None).unwrap();
        let seed_2_after_edit = all_active_after_edit
            .iter()
            .find(|e| e["entry_uid"] == "seed_2")
            .unwrap();
        // Now "J Doe" (+2.0) matches "Julia Doe", combined with Erratum (-3.0) => -1.0!
        assert!((seed_2_after_edit["weighted_score"].as_f64().unwrap() - (-1.0)).abs() < 1e-4);

        // Delete text query `q_c_doe` and `q_errata_pen` -> text query scores are removed cleanly
        dispatch_api_request(
            &state,
            "DELETE",
            &format!("/api/queries/{}", q_c_doe["id"].as_i64().unwrap()),
            None,
        )
        .await
        .unwrap();
        dispatch_api_request(
            &state,
            "DELETE",
            &format!("/api/queries/{}", q_errata_pen["id"].as_i64().unwrap()),
            None,
        )
        .await
        .unwrap();
        let _ = q_ta_boost;

        let all_active_after_del = state.db.list_entries("active", None, None).unwrap();
        let seed_2_after = all_active_after_del
            .iter()
            .find(|e| e["entry_uid"] == "seed_2")
            .unwrap();
        // Erratum (-3.0) deleted, and "J Doe" (+2.0) matches "Julia Doe"!
        assert!((seed_2_after["weighted_score"].as_f64().unwrap() - 2.0).abs() < 1e-4);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_multi_ranking_tabs_on_the_fly_archived_behavior_cli_and_toml() {
        use axum::{
            routing::{get, post},
            Json,
        };
        let jev_calls = Arc::new(Mutex::new(0usize));
        let jev_calls_cl = Arc::clone(&jev_calls);

        let mock_app = Router::new()
            .route(
                "/empty.rss",
                get(|| async {
                    r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>Empty</title></channel></rss>"#
                }),
            )
            .route(
                "/unused/{*any}",
                get(|| async { (StatusCode::NOT_FOUND, Json(json!({}))) }),
            )
            .route(
                "/jev/v1/decisions",
                post(move |Json(body): Json<Value>| {
                    let counter = Arc::clone(&jev_calls_cl);
                    async move {
                        *counter.lock().unwrap() += 1;
                        let title = body["state"]["title"].as_str().unwrap_or("");
                        let qs = body["questions"].as_object().unwrap();
                        let mut answers = serde_json::Map::new();
                        for (k, q) in qs {
                            let instr = q["instructions"].as_str().unwrap_or("");
                            if q["type"] == "noul" {
                                let p = if instr.contains("primate") {
                                    if title.contains("Macaque") {
                                        0.95
                                    } else {
                                        0.05
                                    }
                                } else {
                                    // Neuroscience core (if modified later with "UPDATED", return 0.50)
                                    if instr.contains("UPDATED") {
                                        0.50
                                    } else {
                                        0.90
                                    }
                                };
                                answers.insert(
                                    k.clone(),
                                    json!({ "type": "noul", "noul": p, "confidence": 0.92 }),
                                );
                            } else {
                                // Spiking network models rubric (3 levels -> 0..2)
                                let probs = if title.contains("Spiking") {
                                    vec![0.0, 0.0, 1.0] // norm = 1.0
                                } else {
                                    vec![1.0, 0.0, 0.0] // norm = 0.0
                                };
                                answers.insert(
                                    k.clone(),
                                    json!({
                                        "type": "score",
                                        "score": if title.contains("Spiking") { 2.0 } else { 0.0 },
                                        "confidence": 0.90,
                                        "legend": ["None", "Basic", "Spiking Model"],
                                        "probabilities": probs
                                    }),
                                );
                            }
                        }
                        Json(json!({ "model": "jev-test", "answers": answers }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let base_path = create_temp_dir("multi_ranking_full");
        let data_dir = base_path.join("data");
        let mut state = AppState::new(Some(data_dir.clone()), false).unwrap();
        state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused/arxiv", addr),
            crossref_api_url: format!("http://{}/unused/crossref", addr),
            openalex_api_url: format!("http://{}/unused/openalex", addr),
            pubmed_api_url: format!("http://{}/unused/pubmed", addr),
            europepmc_api_url: format!("http://{}/unused/epmc", addr),
            semanticscholar_api_url: format!("http://{}/unused/s2", addr),
            allow_local_or_example_urls: true,
        };

        dispatch_api_request(
            &state,
            "PUT",
            "/api/settings",
            Some(json!({
                "ai_provider": "local-decider",
                "provider_api_url": format!("http://{}/jev/v1/decisions", addr),
                "jev_model": "jev-test"
            })),
        )
        .await
        .unwrap();

        let feed = state
            .db
            .create_feed(
                "Neuro Journal",
                &format!("http://{}/empty.rss", addr),
                "Neuroscience",
                true,
            )
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();

        // Create 4 queries (2 Jev + 2 Text)
        let q_neuro = state
            .db
            .create_query(
                "Neuroscience Core",
                "noul",
                "Is this neuroscience?",
                &json!({}),
                1.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let q_primate = state
            .db
            .create_query(
                "Primate Experiments",
                "noul",
                "Does this involve primate recordings?",
                &json!({}),
                3.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let q_spiking = state
            .db
            .create_query(
                "Spiking Network Models",
                "score",
                "Rate spiking network modeling depth.",
                &json!(["None", "Basic", "Spiking Model"]),
                3.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let q_plasticity = state
            .db
            .create_query(
                "Plasticity Keywords",
                "text_title_abstract",
                "plasticity OR stdp",
                &json!({}),
                2.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();

        // Insert 3 papers
        let inserted = state
            .db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "p_primate",
                    "feed_id": fid,
                    "journal_title": "Neuron",
                    "title": "Macaque prefrontal decision recordings",
                    "authors": "A. Researcher",
                    "published_at": "2026-11-20",
                    "summary": "Electrophysiology in behaving monkeys."
                }),
                json!({
                    "entry_uid": "p_spiking",
                    "feed_id": fid,
                    "journal_title": "Neural Computation",
                    "title": "Spiking network dynamics with STDP synaptic plasticity",
                    "authors": "Jane Doe",
                    "published_at": "2026-11-21",
                    "summary": "Recurrent spiking networks and Hebbian plasticity."
                }),
                json!({
                    "entry_uid": "p_general",
                    "feed_id": fid,
                    "journal_title": "J Neurosci",
                    "title": "Glial metabolism in mouse retina",
                    "authors": "B. Scientist",
                    "published_at": "2026-11-22",
                    "summary": "Metabolic imaging in rodent retina."
                }),
            ])
            .unwrap();
        let id_spiking = inserted[1]["id"].as_i64().unwrap();

        // Score unscored active entries ONCE
        let refresh_1 = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": true })),
        )
        .await
        .unwrap();
        assert_eq!(refresh_1["entries_evaluated"], 3);
        assert_eq!(*jev_calls.lock().unwrap(), 3);

        // Create two custom Multi-Ranking tabs via API — ZERO new Jev calls!
        let rk1 = dispatch_api_request(
            &state,
            "POST",
            "/api/rankings",
            Some(json!({
                "name": "Neuro & Primate",
                "query_ids": [q_neuro, q_primate]
            })),
        )
        .await
        .unwrap()["ranking"]
            .clone();
        let rk1_id = rk1["id"].as_i64().unwrap();

        let rk2 = dispatch_api_request(
            &state,
            "POST",
            "/api/rankings",
            Some(json!({
                "name": "Spiking & Plasticity",
                "query_ids": [q_spiking, q_plasticity]
            })),
        )
        .await
        .unwrap()["ranking"]
            .clone();
        let rk2_id = rk2["id"].as_i64().unwrap();

        // Duplicate ranking name must return HTTP 400
        assert_eq!(
            dispatch_api_request(
                &state,
                "POST",
                "/api/rankings",
                Some(json!({ "name": "Neuro & Primate", "query_ids": [q_neuro] })),
            )
            .await
            .unwrap_err()
            .0,
            400
        );

        // Verify Jev call count did NOT increase!
        assert_eq!(*jev_calls.lock().unwrap(), 3);

        // Verify Ranking Tab 1 ("Neuro & Primate") puts `p_primate` #1!
        let tab1_res = dispatch_api_request(
            &state,
            "GET",
            &format!("/api/entries?status=active&ranking_id={rk1_id}"),
            None,
        )
        .await
        .unwrap();
        let tab1_entries = tab1_res["entries"].as_array().unwrap();
        assert_eq!(tab1_entries[0]["entry_uid"], "p_primate");
        assert_eq!(tab1_entries[0]["query_scores"].as_array().unwrap().len(), 2);
        assert_eq!(
            tab1_entries[0]["all_query_scores"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
        // p_primate on Tab 1: 1.0*0.90 + 3.0*0.95 = 0.90 + 2.85 = 3.75 / 4.0
        assert!((tab1_entries[0]["weighted_score"].as_f64().unwrap() - 3.75).abs() < 1e-3);

        // Verify Ranking Tab 2 ("Spiking & Plasticity") puts `p_spiking` #1!
        let tab2_res = dispatch_api_request(
            &state,
            "GET",
            &format!("/api/entries?status=active&ranking_id={rk2_id}"),
            None,
        )
        .await
        .unwrap();
        let tab2_entries = tab2_res["entries"].as_array().unwrap();
        assert_eq!(tab2_entries[0]["entry_uid"], "p_spiking");
        // p_spiking on Tab 2: 3.0*1.0 + 2.0*1.0 = 5.0 / 5.0 (100%)
        assert!((tab2_entries[0]["weighted_score"].as_f64().unwrap() - 5.0).abs() < 1e-3);
        assert!((tab2_entries[0]["relevance_pct"].as_f64().unwrap() - 100.0).abs() < 0.2);
        // p_primate on Tab 2 has 0.0!
        let primate_on_tab2 = tab2_entries
            .iter()
            .find(|e| e["entry_uid"] == "p_primate")
            .unwrap();
        assert!((primate_on_tab2["weighted_score"].as_f64().unwrap() - 0.0).abs() < 1e-3);

        // Modify Ranking Tab 1 to empty subset `[]`, then to `[q_plasticity]` — recalculates on the fly!
        dispatch_api_request(
            &state,
            "PUT",
            &format!("/api/rankings/{rk1_id}"),
            Some(json!({ "query_ids": [] })),
        )
        .await
        .unwrap();
        let empty_subset_res = dispatch_api_request(
            &state,
            "GET",
            &format!("/api/entries?status=active&ranking_id={rk1_id}"),
            None,
        )
        .await
        .unwrap();
        assert_eq!(empty_subset_res["entries"][0]["is_scored"], false);
        assert_eq!(
            empty_subset_res["entries"][0]["all_query_scores"]
                .as_array()
                .unwrap()
                .len(),
            4
        );

        dispatch_api_request(
            &state,
            "PUT",
            &format!("/api/rankings/{rk1_id}"),
            Some(json!({ "query_ids": [q_neuro, q_primate] })),
        )
        .await
        .unwrap();
        assert_eq!(*jev_calls.lock().unwrap(), 3);

        // Archive `p_spiking`: must disappear from All Queries, Tab 1, AND Tab 2, while retaining all 4 scores in Archive!
        dispatch_api_request(
            &state,
            "POST",
            &format!("/api/entries/{id_spiking}/archive"),
            None,
        )
        .await
        .unwrap();

        for url in [
            "/api/entries?status=active".to_string(),
            format!("/api/entries?status=active&ranking_id={rk1_id}"),
            format!("/api/entries?status=active&ranking_id={rk2_id}"),
        ] {
            let r = dispatch_api_request(&state, "GET", &url, None)
                .await
                .unwrap();
            let ids: Vec<i64> = r["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_i64().unwrap())
                .collect();
            assert!(!ids.contains(&id_spiking));
            assert_eq!(ids.len(), 2);
        }

        // Archived view ignores ranking_id and preserves scores for all 4 queries!
        let arch_res = dispatch_api_request(
            &state,
            "GET",
            &format!("/api/entries?status=archived&ranking_id={rk1_id}"),
            None,
        )
        .await
        .unwrap();
        let arch_entries = arch_res["entries"].as_array().unwrap();
        assert_eq!(arch_entries.len(), 1);
        assert_eq!(arch_entries[0]["entry_uid"], "p_spiking");
        assert_eq!(arch_entries[0]["query_scores"].as_array().unwrap().len(), 4);

        // Modify Jev query `q_neuro` instructions -> snapshot preserved (`query_modified_since_run: true`),
        // then `evaluate_unscored_active: true` re-evaluates the 2 active entries!
        dispatch_api_request(
            &state,
            "PUT",
            &format!("/api/queries/{q_neuro}"),
            Some(json!({ "instructions": "Is this neuroscience? UPDATED" })),
        )
        .await
        .unwrap();
        let before_rescore = state.db.list_entries("active", None, None).unwrap();
        let q_neuro_row = before_rescore[0]["query_scores"]
            .as_array()
            .unwrap()
            .iter()
            .find(|qs| qs["query_id"] == q_neuro)
            .unwrap();
        assert_eq!(q_neuro_row["query_modified_since_run"], true);

        let refresh_modified = dispatch_api_request(
            &state,
            "POST",
            "/api/feeds/refresh",
            Some(json!({ "evaluate_unscored_active": true })),
        )
        .await
        .unwrap();
        assert_eq!(refresh_modified["entries_evaluated"], 2);
        assert_eq!(*jev_calls.lock().unwrap(), 5);
        let after_rescore = state.db.list_entries("active", None, None).unwrap();
        let q_neuro_after = after_rescore[0]["query_scores"]
            .as_array()
            .unwrap()
            .iter()
            .find(|qs| qs["query_id"] == q_neuro)
            .unwrap();
        assert_eq!(q_neuro_after["query_modified_since_run"], false);
        assert!((q_neuro_after["normalized_score"].as_f64().unwrap() - 0.50).abs() < 1e-4);

        // Test AgentAPI CLI layer for rankings & entries --ranking
        let agent = crate::agent_cli::AgentAPI::new(Some(data_dir.clone()), false).unwrap();
        let cli_rk = agent
            .upsert_ranking(
                "CLI Custom Tab",
                &[
                    "Neuroscience Core".to_string(),
                    "Plasticity Keywords".to_string(),
                ],
                None,
            )
            .unwrap();
        assert_eq!(cli_rk["ranking"]["name"], "CLI Custom Tab");
        assert_eq!(agent.list_rankings().unwrap().len(), 3);
        let cli_entries = agent
            .list_entries_for_ranking("active", None, None, Some("CLI Custom Tab"), 10)
            .unwrap();
        assert_eq!(cli_entries.len(), 2);
        agent.remove_ranking(None, Some("CLI Custom Tab")).unwrap();
        assert_eq!(agent.list_rankings().unwrap().len(), 2);

        // Test TOML Export & Import roundtrip (including text queries, rankings_count & [[rankings]])
        let export_res = dispatch_api_request(&state, "GET", "/api/config/export", None)
            .await
            .unwrap();
        assert_eq!(export_res["rankings_count"], 2);
        let toml_text = export_res["toml"].as_str().unwrap().to_string();
        assert!(toml_text.contains("[[rankings]]"));
        assert!(toml_text.contains("text_title_abstract"));

        let export_file_path = base_path.join("exported_cfg.toml");
        let export_file_res = dispatch_api_request(
            &state,
            "POST",
            "/api/config/export-file",
            Some(json!({ "path": export_file_path.to_string_lossy() })),
        )
        .await
        .unwrap();
        assert_eq!(export_file_res["rankings_count"], 2);

        // Previewing import against existing state must detect ranking conflicts and populate `existing.rules`
        let preview_conflict_res = dispatch_api_request(
            &state,
            "POST",
            "/api/config/import/preview",
            Some(json!({ "toml": toml_text })),
        )
        .await
        .unwrap();
        assert_eq!(
            preview_conflict_res["conflicting_rankings"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            preview_conflict_res["conflicting_rankings"][0]["existing"]["rules"],
            json!(["Neuroscience Core", "Primate Experiments"])
        );

        // Adding `true`/`false` criteria to a noul query that previously had empty `{}` criteria marks it modified
        dispatch_api_request(
            &state,
            "PUT",
            &format!("/api/queries/{q_primate}"),
            Some(json!({
                "criteria": {
                    "true": "Invasive primate recordings",
                    "false": "Non-primate study"
                }
            })),
        )
        .await
        .unwrap();
        let after_crit_edit = state.db.list_entries("active", None, None).unwrap();
        let q_primate_row = after_crit_edit[0]["query_scores"]
            .as_array()
            .unwrap()
            .iter()
            .find(|qs| qs["query_id"] == q_primate)
            .unwrap();
        assert_eq!(q_primate_row["query_modified_since_run"], true);

        let fresh_dir = base_path.join("fresh_import_data");
        let fresh_state = AppState::new(Some(fresh_dir), false).unwrap();
        let import_res = dispatch_api_request(
            &fresh_state,
            "POST",
            "/api/config/import/apply",
            Some(json!({ "toml": toml_text, "override_all": true })),
        )
        .await
        .unwrap();
        assert_eq!(import_res["rules_added"], 4);
        assert_eq!(import_res["rankings_added"], 2);
        let imported_rankings = fresh_state.db.list_rankings().unwrap();
        assert_eq!(imported_rankings.len(), 2);
        assert_eq!(
            imported_rankings[0]["query_ids"].as_array().unwrap().len(),
            2
        );

        // Partial/selective TOML import where [[rankings]] references kept + overridden + new + unknown rules
        let mixed_toml = r#"
version = 1

[[rules]]
name = "Neuroscience Core"
type = "noul"
weight = 9.0
enabled = true
instructions = "Should be skipped/kept"

[[rules]]
name = "Plasticity Keywords"
type = "text_title_abstract"
weight = 4.5
enabled = true
instructions = "plasticity OR hebbian"

[[rules]]
name = "Author Watchlist"
type = "text_author"
weight = 2.0
enabled = true
instructions = "Jane Doe OR Sofia Muller"

[[rankings]]
name = "Spiking & Plasticity"
rules = ["Neuroscience Core", "Plasticity Keywords", "Author Watchlist", "Ghost Missing Rule"]
"#;
        let mixed_apply = dispatch_api_request(
            &fresh_state,
            "POST",
            "/api/config/import/apply",
            Some(json!({
                "toml": mixed_toml,
                "override_all": false,
                "override_rule_names": ["plasticity keywords"],
                "override_ranking_names": ["spiking & plasticity"]
            })),
        )
        .await
        .unwrap();
        assert_eq!(mixed_apply["rules_added"], 1);
        assert_eq!(mixed_apply["rules_overridden"], 1);
        assert_eq!(mixed_apply["rules_skipped"], 1);
        assert_eq!(mixed_apply["rankings_overridden"], 1);
        let fresh_queries = fresh_state.db.list_queries(false).unwrap();
        let kept_neuro = fresh_queries
            .iter()
            .find(|q| q["name"] == "Neuroscience Core")
            .unwrap();
        assert!((kept_neuro["weight"].as_f64().unwrap() - 1.0).abs() < 1e-4);
        let ov_plast = fresh_queries
            .iter()
            .find(|q| q["name"] == "Plasticity Keywords")
            .unwrap();
        assert!((ov_plast["weight"].as_f64().unwrap() - 4.5).abs() < 1e-4);
        let new_auth = fresh_queries
            .iter()
            .find(|q| q["name"] == "Author Watchlist")
            .unwrap();
        let fresh_rks = fresh_state.db.list_rankings().unwrap();
        let ov_rk = fresh_rks
            .iter()
            .find(|r| r["name"] == "Spiking & Plasticity")
            .unwrap();
        assert_eq!(
            ov_rk["query_ids"],
            json!([
                kept_neuro["id"].as_i64().unwrap(),
                ov_plast["id"].as_i64().unwrap(),
                new_auth["id"].as_i64().unwrap()
            ])
        );

        // Verify embedded Axum router serves /, /styles.css, and /app.js with 200 OK
        let app_router = build_axum_router(fresh_state.clone());
        let app_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app_addr = app_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(app_listener, app_router).await;
        });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for (asset_path, expected_ct) in [
            ("/", "text/html"),
            ("/styles.css", "text/css"),
            ("/app.js", "application/javascript"),
        ] {
            let resp = http
                .get(format!("http://{}{}", app_addr, asset_path))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), reqwest::StatusCode::OK);
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap();
            assert!(
                ct.contains(expected_ct),
                "Unexpected Content-Type '{ct}' for {asset_path}"
            );
        }

        // Deleting a query cleans its ID from rankings automatically
        dispatch_api_request(&state, "DELETE", &format!("/api/queries/{q_primate}"), None)
            .await
            .unwrap();
        let rk1_after_del = state.db.get_ranking(rk1_id).unwrap().unwrap();
        assert_eq!(rk1_after_del["query_ids"], json!([q_neuro]));

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_customizable_default_ranking_rename_subset_cli_toml_and_promotion() {
        let base_path = create_temp_dir("default_ranking_custom");
        let data_dir = base_path.join("data");
        let state = AppState::new(Some(data_dir.clone()), false).unwrap();

        let feed = state
            .db
            .create_feed(
                "Journal of Neuroscience",
                "https://example.org/jneuro.rss",
                "Neuroscience",
                true,
            )
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();

        let q_author = state
            .db
            .create_query(
                "Collaborator Authors",
                "text_author",
                "Jane Doe OR Sofia Muller",
                &json!({}),
                2.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let q_plasticity = state
            .db
            .create_query(
                "Plasticity Keywords",
                "text_title_abstract",
                "plasticity OR stdp",
                &json!({}),
                3.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();

        state
            .db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "e_author_only",
                    "feed_id": fid,
                    "journal_title": "J Neurosci",
                    "title": "Cortical sensory encoding in mice",
                    "authors": "Jane Doe, Mario Rossi",
                    "published_at": "2026-11-20",
                    "summary": "Sensory gain control without synaptic changes."
                }),
                json!({
                    "entry_uid": "e_plasticity_only",
                    "feed_id": fid,
                    "journal_title": "J Neurosci",
                    "title": "Hebbian STDP synaptic plasticity in recurrent circuits",
                    "authors": "Claire Martin, Elena Rossi",
                    "published_at": "2026-11-21",
                    "summary": "Spike-timing-dependent plasticity rules."
                }),
            ])
            .unwrap();

        // 1. Initial GET /api/rankings exposes `default_ranking` with all queries included
        let init_rks = dispatch_api_request(&state, "GET", "/api/rankings", None)
            .await
            .unwrap();
        assert_eq!(init_rks["default_ranking"]["name"], "Default Ranking");
        assert_eq!(init_rks["default_ranking"]["use_all_queries"], true);
        assert_eq!(
            init_rks["default_ranking"]["query_ids"],
            json!([q_author, q_plasticity])
        );

        // Initially `e_plasticity_only` (3.0) ranks above `e_author_only` (2.0) on Default Ranking
        let init_entries = dispatch_api_request(&state, "GET", "/api/entries?status=active", None)
            .await
            .unwrap();
        assert_eq!(init_entries["entries"][0]["entry_uid"], "e_plasticity_only");

        // Deleting sole ranking tab must return 400
        assert_eq!(
            dispatch_api_request(&state, "DELETE", "/api/rankings/default", None)
                .await
                .unwrap_err()
                .0,
            400
        );

        // 2. Customize Default Ranking: rename to "Author Priority" and select only `[q_author]`
        let upd_def = dispatch_api_request(
            &state,
            "PUT",
            "/api/rankings/default",
            Some(json!({
                "name": "Author Priority",
                "query_ids": [q_author],
                "use_all_queries": false
            })),
        )
        .await
        .unwrap();
        assert_eq!(upd_def["ranking"]["name"], "Author Priority");
        assert_eq!(upd_def["ranking"]["use_all_queries"], false);
        assert_eq!(upd_def["ranking"]["query_ids"], json!([q_author]));

        // Creating a custom ranking with the same name as the renamed primary ranking must fail with 400
        assert_eq!(
            dispatch_api_request(
                &state,
                "POST",
                "/api/rankings",
                Some(json!({ "name": "author priority", "query_ids": [q_plasticity] })),
            )
            .await
            .unwrap_err()
            .0,
            400
        );

        // Both `/api/entries?status=active` and `ranking_id=default` now rank `e_author_only` #1
        // while still returning `all_query_scores` (length 2) for instant client-side tab switching!
        for url in [
            "/api/entries?status=active",
            "/api/entries?status=active&ranking_id=default",
        ] {
            let res = dispatch_api_request(&state, "GET", url, None)
                .await
                .unwrap();
            assert_eq!(res["entries"][0]["entry_uid"], "e_author_only");
            assert_eq!(
                res["entries"][0]["query_scores"].as_array().unwrap().len(),
                1
            );
            assert_eq!(
                res["entries"][0]["all_query_scores"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }

        // `ranking_id=all` still returns raw unfiltered all-queries ordering (`e_plasticity_only` #1)
        let raw_all = dispatch_api_request(
            &state,
            "GET",
            "/api/entries?status=active&ranking_id=all",
            None,
        )
        .await
        .unwrap();
        assert_eq!(raw_all["entries"][0]["entry_uid"], "e_plasticity_only");

        // 3. TOML export & import preserves customized primary ranking (`default = true`)
        let exp = dispatch_api_request(&state, "GET", "/api/config/export", None)
            .await
            .unwrap();
        assert_eq!(exp["rankings_count"], 1);
        let toml_str = exp["toml"].as_str().unwrap().to_string();
        assert!(toml_str.contains("default = true"));
        assert!(toml_str.contains("name = \"Author Priority\""));

        let imported_dir = base_path.join("imported_data");
        let imported_state = AppState::new(Some(imported_dir), false).unwrap();
        let imp_res = dispatch_api_request(
            &imported_state,
            "POST",
            "/api/config/import/apply",
            Some(json!({ "toml": toml_str, "override_all": false })),
        )
        .await
        .unwrap();
        assert_eq!(imp_res["rankings_added"], 1);
        let imp_def = imported_state.db.get_default_ranking().unwrap();
        assert_eq!(imp_def["name"], "Author Priority");
        assert_eq!(imp_def["use_all_queries"], false);
        assert_eq!(imp_def["query_ids"].as_array().unwrap().len(), 1);

        // 4. Create a second tab ("Plasticity Tab"), then delete the primary tab -> promotes "Plasticity Tab"!
        dispatch_api_request(
            &state,
            "POST",
            "/api/rankings",
            Some(json!({
                "name": "Plasticity Tab",
                "query_ids": [q_plasticity]
            })),
        )
        .await
        .unwrap();

        let del_def = dispatch_api_request(&state, "DELETE", "/api/rankings/default", None)
            .await
            .unwrap();
        assert_eq!(del_def["default_ranking"]["name"], "Plasticity Tab");
        assert_eq!(
            del_def["default_ranking"]["query_ids"],
            json!([q_plasticity])
        );
        assert_eq!(del_def["rankings"].as_array().unwrap().len(), 0);

        // 5. Reset primary ranking via CLI (`rankings reset-default`) & verify new queries auto-include!
        let parsed_cli = CliArgs::parse_from([
            "smart-rss",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "rankings",
            "reset-default",
        ]);
        let cli_reset = execute_cli_resource(parsed_cli.resource.unwrap(), parsed_cli.data_dir)
            .await
            .unwrap();
        assert_eq!(cli_reset["default_ranking"]["name"], "Default Ranking");
        assert_eq!(cli_reset["default_ranking"]["use_all_queries"], true);

        let q_new = state
            .db
            .create_query(
                "Extra Author",
                "text_author",
                "Otto Muller",
                &json!({}),
                1.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let after_new_q = state.db.get_default_ranking().unwrap();
        assert_eq!(
            after_new_q["query_ids"],
            json!([q_author, q_plasticity, q_new])
        );

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_headless_agent_refresh_popup_retrieve_formats_and_archive_workflow() {
        use crate::agent_cli::{EntryListOptions, RefreshCliOptions};
        use crate::password_popup::PopupOutcome;
        use axum::{
            http::HeaderMap,
            routing::{get, post},
            Json,
        };

        let jev_calls = Arc::new(Mutex::new(0usize));
        let seen_auth_headers = Arc::new(Mutex::new(Vec::<String>::new()));

        let rss_feed_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>Nature Cortical Computation</title>
    <description>Neuroscience research</description>
    <item>
      <guid>doi:10.1000/ncc.2026.101</guid>
      <title>Dendritic Plateau Potentials Gate Cortical Synaptic Plasticity</title>
      <link>https://example.org/ncc/101</link>
      <author>Jane M. Doe, Mario Rossi</author>
      <pubDate>Thu, 03 Dec 2026 09:00:00 GMT</pubDate>
      <description>Cortical pyramidal neurons integrate thousands of excitatory inputs across basal and apical dendrites. Here we show that dendritic plateau potentials gate rapid synaptic plasticity during single-trial learning in behaving rodents, establishing a circuit mechanism for credit assignment across cortical layers.</description>
    </item>
    <item>
      <guid>doi:10.1000/ncc.2026.102</guid>
      <title>Recurrent Attractor Dynamics in Prefrontal Working Memory</title>
      <link>https://example.org/ncc/102</link>
      <author>Claire Martin, Alan Turing</author>
      <pubDate>Thu, 03 Dec 2026 08:30:00 GMT</pubDate>
      <description>Working memory relies on persistent and dynamic population activity across prefrontal circuits. Using large-scale electrophysiological recordings and recurrent neural network modeling, we demonstrate low-dimensional attractor manifolds that resist distractors over multi-second delays.</description>
    </item>
    <item>
      <guid>doi:10.1000/ncc.2026.103</guid>
      <title>Hepatic Lipid Metabolism Under Caloric Restriction</title>
      <link>https://example.org/ncc/103</link>
      <author>Sofia Müller, Otto Schmidt</author>
      <pubDate>Thu, 03 Dec 2026 08:00:00 GMT</pubDate>
      <description>Hepatic lipid droplets remodel extensively during prolonged fasting in mammals. Quantitative lipidomics and transcriptomic profiling reveal peroxisomal beta-oxidation enzymes that regulate systemic ketogenesis without central nervous system involvement in isolated hepatocyte cultures.</description>
    </item>
    <item>
      <guid>doi:10.1000/ncc.2026.104</guid>
      <title>Resting-State Whole-Brain fMRI Connectivity in Healthy Adults</title>
      <link>https://example.org/ncc/104</link>
      <author>Bob Jones</author>
      <pubDate>Thu, 03 Dec 2026 07:30:00 GMT</pubDate>
      <description>We analyzed resting-state BOLD functional MRI scans from four hundred healthy human volunteers to characterize macroscale default-mode network parcellations across cortical and subcortical regions using standard seed-based correlation matrices and group independent component analysis.</description>
    </item>
  </channel>
</rss>"#;

        let jev_calls_srv = Arc::clone(&jev_calls);
        let auth_srv = Arc::clone(&seen_auth_headers);
        let mock_app = Router::new()
            .route(
                "/ncc.rss",
                get(move || async move {
                    (
                        [(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")],
                        rss_feed_xml,
                    )
                }),
            )
            .route(
                "/jev/decisions",
                post(move |headers: HeaderMap, Json(body): Json<Value>| {
                    let calls = Arc::clone(&jev_calls_srv);
                    let auths = Arc::clone(&auth_srv);
                    async move {
                        *calls.lock().unwrap() += 1;
                        if let Some(hv) = headers.get(header::AUTHORIZATION) {
                            if let Ok(s) = hv.to_str() {
                                auths.lock().unwrap().push(s.to_string());
                            }
                        }
                        let ctx = body["context"].as_str().unwrap_or("");
                        let mut answers = serde_json::Map::new();
                        if let Some(qs) = body["questions"].as_object() {
                            for (k, qspec) in qs {
                                let instr = qspec["instructions"].as_str().unwrap_or("");
                                let p = if instr.contains("fMRI") {
                                    if ctx.contains("functional MRI") || ctx.contains("fMRI") {
                                        0.96
                                    } else {
                                        0.02
                                    }
                                } else if ctx.contains("Dendritic") {
                                    0.98
                                } else if ctx.contains("Prefrontal") {
                                    0.90
                                } else if ctx.contains("fMRI") {
                                    0.60
                                } else {
                                    0.05
                                };
                                answers.insert(
                                    k.clone(),
                                    json!({ "type": "noul", "noul": p, "confidence": 0.95 }),
                                );
                            }
                        }
                        Json(json!({ "model": "typesafe/jev-1.14", "answers": answers }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let base_path = create_temp_dir("headless_agent_e2e");
        let data_dir = base_path.join("workspace");
        let mut setup_state = AppState::new(Some(data_dir.clone()), false).unwrap();
        setup_state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused/arxiv", addr),
            crossref_api_url: format!("http://{}/unused/crossref", addr),
            openalex_api_url: format!("http://{}/unused/openalex", addr),
            pubmed_api_url: format!("http://{}/unused/pubmed", addr),
            europepmc_api_url: format!("http://{}/unused/epmc", addr),
            semanticscholar_api_url: format!("http://{}/unused/s2", addr),
            allow_local_or_example_urls: true,
        };

        // Save OpenRouter API key encrypted with passphrase containing spaces, then lock!
        dispatch_api_request(
            &setup_state,
            "POST",
            "/api/auth/setup",
            Some(json!({
                "provider_id": "openrouter",
                "provider_api_url": format!("http://{}/jev/decisions", addr),
                "jev_model": "typesafe/jev-1.14",
                "api_key": "sk-or-v1-headless-secret-7777",
                "password": "correct horse battery"
            })),
        )
        .await
        .unwrap();
        setup_state.crypto.lock();
        assert!(!setup_state.crypto.is_unlocked());

        let feed = setup_state
            .db
            .create_feed(
                "Nature Cortical Computation",
                &format!("http://{}/ncc.rss", addr),
                "Neuroscience",
                true,
            )
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();

        let q_neuro = setup_state
            .db
            .create_query(
                "Systems & Circuit Neuroscience",
                "noul",
                "Is this paper about circuit or computational neuroscience?",
                &json!({"true": "Circuit/computational neuro", "false": "Other"}),
                2.0,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let _q_fmri_pen = setup_state
            .db
            .create_query(
                "fMRI Penalty",
                "noul",
                "Does this paper primarily rely on fMRI?",
                &json!({"true": "Uses fMRI", "false": "No fMRI"}),
                -1.5,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let q_collab = setup_state
            .db
            .create_query(
                "Collaborator Watchlist",
                "text_author",
                "Jane Doe OR Sofia Muller",
                &json!({}),
                2.5,
                true,
            )
            .unwrap()["id"]
            .as_i64()
            .unwrap();

        setup_state
            .db
            .create_ranking("Collaborators Only", &[q_collab])
            .unwrap();
        drop(setup_state);

        // Create fresh headless AgentAPI (simulating CLI invocation when desktop app is CLOSED)
        let mut agent = AgentAPI::new(Some(data_dir.clone()), false).unwrap();
        agent.state.enricher_endpoints.allow_local_or_example_urls = true;
        assert!(!agent.state.crypto.is_unlocked());

        // 1. Invalid ranking name fails BEFORE invoking password popup!
        let popup_calls_bad_rk = Arc::new(AtomicUsize::new(0));
        let pc_clone = Arc::clone(&popup_calls_bad_rk);
        let bad_rk_err = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    list_options: EntryListOptions {
                        ranking: Some("Nonexistent Tab".to_string()),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Some(&move |_att, _title, _prompt| {
                    pc_clone.fetch_add(1, Ordering::SeqCst);
                    PopupOutcome::Submitted("correct horse battery".to_string())
                }),
            )
            .await
            .unwrap_err();
        assert!(bad_rk_err.contains("Available rankings:"));
        assert_eq!(popup_calls_bad_rk.load(Ordering::SeqCst), 0);

        // 2. User cancels password popup -> immediate clean cancellation, 0 feeds/Jev calls
        let cancel_calls = Arc::new(AtomicUsize::new(0));
        let cc_clone = Arc::clone(&cancel_calls);
        let cancel_err = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&move |_att, _title, _prompt| {
                    cc_clone.fetch_add(1, Ordering::SeqCst);
                    PopupOutcome::Cancelled
                }),
            )
            .await
            .unwrap_err();
        assert!(cancel_err.contains("cancelled by user"));
        assert_eq!(cancel_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*jev_calls.lock().unwrap(), 0);
        assert_eq!(agent.db.get_counts().unwrap()["active_entries"], 0);

        // 3. Three invalid attempts (empty, wrong1, wrong2) -> fails cleanly after 3 attempts
        let fail3_calls = Arc::new(AtomicUsize::new(0));
        let f3_clone = Arc::clone(&fail3_calls);
        let fail3_err = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&move |att, _title, prompt| {
                    f3_clone.fetch_add(1, Ordering::SeqCst);
                    match att {
                        1 => PopupOutcome::Submitted(String::new()),
                        2 => {
                            assert!(prompt.contains("Password cannot be empty"));
                            PopupOutcome::Submitted("wrong-pass-1".to_string())
                        }
                        _ => {
                            assert!(prompt.contains("Incorrect password"));
                            PopupOutcome::Submitted("wrong-pass-2".to_string())
                        }
                    }
                }),
            )
            .await
            .unwrap_err();
        assert!(fail3_err.contains("Incorrect password (failed after 3 attempts)"));
        assert_eq!(fail3_calls.load(Ordering::SeqCst), 3);
        assert_eq!(*jev_calls.lock().unwrap(), 0);

        // 4. `--no-popup` fails immediately without prompting
        let no_popup_err = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    no_popup: true,
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap_err();
        assert!(no_popup_err.contains("--no-popup"));

        // 5. Typo on attempt 1 -> right passphrase on attempt 2 -> unlocks, refreshes, ranks, re-locks, and returns FULL list!
        let ok_calls = Arc::new(AtomicUsize::new(0));
        let ok_clone = Arc::clone(&ok_calls);
        let refreshed_bundle = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&move |att, _title, _prompt| {
                    ok_clone.fetch_add(1, Ordering::SeqCst);
                    if att == 1 {
                        PopupOutcome::Submitted("typo".to_string())
                    } else {
                        PopupOutcome::Submitted("correct horse battery".to_string())
                    }
                }),
            )
            .await
            .unwrap();
        assert_eq!(ok_calls.load(Ordering::SeqCst), 2);
        // Crypto must be re-locked immediately after headless refresh completes!
        assert!(!agent.state.crypto.is_unlocked());
        assert_eq!(*jev_calls.lock().unwrap(), 4);
        assert!(seen_auth_headers
            .lock()
            .unwrap()
            .iter()
            .all(|h| h == "Bearer sk-or-v1-headless-secret-7777"));

        assert_eq!(refreshed_bundle["refresh"]["newly_inserted"], 4);
        assert_eq!(refreshed_bundle["refresh"]["entries_evaluated"], 4);
        assert_eq!(refreshed_bundle["total_matching"], 4);
        assert_eq!(refreshed_bundle["returned_count"], 4);
        let ref_entries = refreshed_bundle["entries"].as_array().unwrap();
        assert_eq!(ref_entries.len(), 4);
        // #1 must be Dendritic Plateau Potentials (Jane M. Doe + neuro 0.98)
        assert_eq!(ref_entries[0]["rank"], 1);
        assert!(ref_entries[0]["title"]
            .as_str()
            .unwrap()
            .contains("Dendritic Plateau"));
        assert!(ref_entries[0]["summary"]
            .as_str()
            .unwrap()
            .contains("credit assignment across cortical layers"));
        // Compact agent JSON omits redundant `query_snapshot` and `all_query_scores`
        assert!(ref_entries[0]["query_scores"][0]
            .get("query_snapshot")
            .is_none());
        assert!(ref_entries[0].get("all_query_scores").is_none());

        let id_dendritic = ref_entries[0]["id"].as_i64().unwrap();
        let uid_dendritic = ref_entries[0]["entry_uid"].as_str().unwrap().to_string();
        let id_attractor = ref_entries
            .iter()
            .find(|e| e["title"].as_str().unwrap().contains("Attractor"))
            .unwrap()["id"]
            .as_i64()
            .unwrap();
        let id_hepatic = ref_entries
            .iter()
            .find(|e| e["title"].as_str().unwrap().contains("Hepatic"))
            .unwrap()["id"]
            .as_i64()
            .unwrap();

        // 6. Opening UI afterwards (`AppState::new` + `GET /api/entries?status=active`) sees the exact updated ranked list!
        let ui_state = AppState::new(Some(data_dir.clone()), false).unwrap();
        let ui_res = dispatch_api_request(&ui_state, "GET", "/api/entries?status=active", None)
            .await
            .unwrap();
        assert_eq!(ui_res["entries"].as_array().unwrap().len(), 4);
        assert_eq!(ui_res["entries"][0]["id"], id_dendritic);

        // 7. CLI `entries list` formats: Markdown, JSON (custom ranking), JSONL, full-json, and --output file
        let md_cli =
            CliArgs::try_parse_from(["rss-dr4s", "entries", "list", "--format", "markdown"])
                .unwrap();
        let md_out = execute_cli_resource(md_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        let md_text = md_out["__raw_stdout__"].as_str().unwrap();
        assert!(md_text.contains("# Ranked Papers — Default Ranking (4 of 4 active"));
        assert!(md_text.contains(&format!(
            "## #1 · [ID: {id_dendritic} | UID: {uid_dendritic}]"
        )));
        assert!(md_text.contains("Available Rankings:"));
        assert!(md_text.contains("credit assignment across cortical layers"));

        // Custom ranking tab ("Collaborators Only") elevates Sofia Müller's Hepatic paper to top 2 (tied +2.5 with Jane Doe) with 0 new Jev calls!
        let collab_cli = CliArgs::try_parse_from([
            "rss-dr4s",
            "entries",
            "list",
            "--ranking",
            "Collaborators Only",
            "--min-score",
            "1.0",
        ])
        .unwrap();
        let collab_out = execute_cli_resource(collab_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        assert_eq!(collab_out["ranking"]["name"], "Collaborators Only");
        assert_eq!(collab_out["returned_count"], 2);
        let collab_ids: Vec<i64> = collab_out["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect();
        assert!(collab_ids.contains(&id_dendritic));
        assert!(collab_ids.contains(&id_hepatic));
        assert!(!collab_ids.contains(&id_attractor));
        assert_eq!(*jev_calls.lock().unwrap(), 4);

        // JSONL format
        let jsonl_cli =
            CliArgs::try_parse_from(["rss-dr4s", "entries", "list", "--format", "jsonl"]).unwrap();
        let jsonl_out = execute_cli_resource(jsonl_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        let jsonl_lines: Vec<&str> = jsonl_out["__raw_stdout__"]
            .as_str()
            .unwrap()
            .lines()
            .collect();
        assert_eq!(jsonl_lines.len(), 5);
        let meta_line: Value = serde_json::from_str(jsonl_lines[0]).unwrap();
        assert_eq!(meta_line["type"], "meta");

        // File output (`--output`)
        let digest_file = base_path.join("agent_digest.md");
        let file_cli = CliArgs::try_parse_from([
            "rss-dr4s",
            "entries",
            "list",
            "--format",
            "markdown",
            "--output",
            digest_file.to_str().unwrap(),
        ])
        .unwrap();
        let file_out = execute_cli_resource(file_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        assert_eq!(file_out["written"], true);
        assert!(std::fs::read_to_string(&digest_file)
            .unwrap()
            .contains("Dendritic Plateau Potentials"));

        // `entries get` by numeric ID + 8-char UID prefix
        let short_uid = &uid_dendritic[..8];
        let get_cli = CliArgs::try_parse_from([
            "rss-dr4s",
            "entries",
            "get",
            "--ids",
            short_uid,
            &id_attractor.to_string(),
        ])
        .unwrap();
        let get_out = execute_cli_resource(get_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        assert_eq!(get_out["returned_count"], 2);

        // 8. Edge cases on `entries archive` & `entries unarchive`
        // (a) No flags -> error
        let empty_arch = CliArgs::try_parse_from(["rss-dr4s", "entries", "archive"]).unwrap();
        assert!(
            execute_cli_resource(empty_arch.resource.unwrap(), Some(data_dir.clone()))
                .await
                .is_err()
        );

        // (b) Combining --ids and --all -> error
        let conflict_arch =
            CliArgs::try_parse_from(["rss-dr4s", "entries", "archive", "--ids", "1", "--all"])
                .unwrap();
        assert!(
            execute_cli_resource(conflict_arch.resource.unwrap(), Some(data_dir.clone()))
                .await
                .is_err()
        );

        // (c) Unknown --except ID aborts BEFORE archiving anything!
        let bad_except = CliArgs::try_parse_from([
            "rss-dr4s", "entries", "archive", "--all", "--except", "999999",
        ])
        .unwrap();
        let bad_except_err =
            execute_cli_resource(bad_except.resource.unwrap(), Some(data_dir.clone()))
                .await
                .unwrap_err();
        assert!(bad_except_err.contains("Refusing to bulk-archive"));
        assert_eq!(ui_state.db.get_counts().unwrap()["active_entries"], 4);

        // (d) Ambiguous 6-char hex UID prefix rejected safely; 8-char unambiguous prefix succeeds!
        // Disable text queries temporarily so an unscored entry stays `is_scored == false` for threshold test too
        ui_state
            .db
            .update_query(q_collab, None, None, None, None, None, Some(false))
            .unwrap();
        // Insert two entries with colliding 6-char prefix `deadbe...` (note: delete text score so we also test unscored protection)
        let colliding = ui_state
            .db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "deadbe11000000000000000000000001",
                    "feed_id": fid,
                    "journal_title": "Test",
                    "title": "Colliding Prefix One",
                    "authors": "X. One",
                    "published_at": "2026-12-03",
                    "summary": "Unscored test paper one."
                }),
                json!({
                    "entry_uid": "deadbe22000000000000000000000002",
                    "feed_id": fid,
                    "journal_title": "Test",
                    "title": "Colliding Prefix Two",
                    "authors": "Y. Two",
                    "published_at": "2026-12-03",
                    "summary": "Unscored test paper two."
                }),
            ])
            .unwrap();
        let col1_id = colliding[0]["id"].as_i64().unwrap();
        let col2_id = colliding[1]["id"].as_i64().unwrap();

        let ambig_cli =
            CliArgs::try_parse_from(["rss-dr4s", "entries", "archive", "--ids", "deadbe"]).unwrap();
        let ambig_err = execute_cli_resource(ambig_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap_err();
        assert!(ambig_err.contains("Ambiguous entry UID prefix"));

        // Archive `deadbe11` by 8-char prefix -> succeeds and archives ONLY col1_id!
        let unambig_cli =
            CliArgs::try_parse_from(["rss-dr4s", "entries", "archive", "--ids", "deadbe11"])
                .unwrap();
        let unambig_res =
            execute_cli_resource(unambig_cli.resource.unwrap(), Some(data_dir.clone()))
                .await
                .unwrap();
        assert_eq!(unambig_res["archived_count"], 1);
        assert_eq!(unambig_res["archived_ids"], json!([col1_id]));

        // Make `col2_id` completely unscored under a Decision-only ranking (`[q_neuro]`) and verify `--below-score` NEVER archives unscored entries!
        ui_state
            .db
            .create_ranking("Neuro Decision Only", &[q_neuro])
            .unwrap();
        let dry_thresh = CliArgs::try_parse_from([
            "rss-dr4s",
            "entries",
            "archive",
            "--below-score",
            "1.5",
            "--ranking",
            "Neuro Decision Only",
            "--dry-run",
        ])
        .unwrap();
        let dry_res = execute_cli_resource(dry_thresh.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        let would_ids: Vec<i64> = dry_res["would_archive_ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        // `col2_id` is unscored in "Neuro Decision Only", so it must NOT be archived by `--below-score`!
        assert!(!would_ids.contains(&col2_id));
        assert!(would_ids.contains(&id_hepatic));

        // (e) Archive everything EXCEPT the two cortical neuroscience papers (`id_dendritic` by UID, `id_attractor` by `#id`)!
        let keep_two = CliArgs::try_parse_from([
            "rss-dr4s",
            "archive",
            "--all",
            "--except",
            &uid_dendritic,
            &format!("#{id_attractor}"),
        ])
        .unwrap();
        let keep_res = execute_cli_resource(keep_two.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        assert_eq!(keep_res["archived_count"], 3);
        assert_eq!(keep_res["kept_active_count"], 2);

        // Verify UI `/api/entries?status=active` now has ONLY those 2 keepers!
        let ui_after_triage =
            dispatch_api_request(&ui_state, "GET", "/api/entries?status=active", None)
                .await
                .unwrap();
        let remaining_ids: Vec<i64> = ui_after_triage["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect();
        assert_eq!(remaining_ids, vec![id_dendritic, id_attractor]);

        // (f) Unarchive `id_hepatic` via CLI `entries unarchive` AND test `/api/agent/entries/*` HTTP endpoints!
        let unarch_cli = CliArgs::try_parse_from([
            "rss-dr4s",
            "entries",
            "unarchive",
            "--ids",
            &id_hepatic.to_string(),
        ])
        .unwrap();
        let unarch_res = execute_cli_resource(unarch_cli.resource.unwrap(), Some(data_dir.clone()))
            .await
            .unwrap();
        assert_eq!(unarch_res["unarchived_count"], 1);
        assert_eq!(unarch_res["counts"]["active_entries"], 3);

        let http_agent_list = dispatch_api_request(
            &ui_state,
            "GET",
            "/api/agent/entries?status=active&format=markdown",
            None,
        )
        .await
        .unwrap();
        assert_eq!(http_agent_list["returned_count"], 3);
        assert!(http_agent_list["markdown"]
            .as_str()
            .unwrap()
            .contains("Hepatic Lipid Metabolism"));

        let http_agent_arch = dispatch_api_request(
            &ui_state,
            "POST",
            "/api/agent/entries/archive",
            Some(json!({ "ids": [id_hepatic] })),
        )
        .await
        .unwrap();
        assert_eq!(http_agent_arch["archived_count"], 1);

        let http_agent_unarch = dispatch_api_request(
            &ui_state,
            "POST",
            "/api/agent/entries/unarchive",
            Some(json!({ "ids": [id_hepatic] })),
        )
        .await
        .unwrap();
        assert_eq!(http_agent_unarch["unarchived_count"], 1);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_refresh_skips_password_popup_when_only_text_queries_or_skip_scoring_or_stdin() {
        use crate::agent_cli::RefreshCliOptions;
        use axum::routing::{get, post};
        use axum::Json;

        let mock_app = Router::new()
            .route(
                "/feed.rss",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")],
                        SAMPLE_RSS_XML,
                    )
                }),
            )
            .route(
                "/jev/decisions",
                post(|Json(body): Json<Value>| async move {
                    let mut answers = serde_json::Map::new();
                    if let Some(qs) = body["questions"].as_object() {
                        for k in qs.keys() {
                            answers.insert(
                                k.clone(),
                                json!({ "type": "noul", "noul": 0.85, "confidence": 0.90 }),
                            );
                        }
                    }
                    Json(json!({ "model": "typesafe/jev-1.14", "answers": answers }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let base_path = create_temp_dir("text_only_no_popup");
        let data_dir = base_path.join("data");
        let mut agent = AgentAPI::new(Some(data_dir.clone()), false).unwrap();
        agent.state.enricher_endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused/arxiv", addr),
            crossref_api_url: format!("http://{}/unused/crossref", addr),
            openalex_api_url: format!("http://{}/unused/openalex", addr),
            pubmed_api_url: format!("http://{}/unused/pubmed", addr),
            europepmc_api_url: format!("http://{}/unused/epmc", addr),
            semanticscholar_api_url: format!("http://{}/unused/s2", addr),
            allow_local_or_example_urls: false,
        };

        agent
            .db
            .create_feed(
                "Quantum Bio",
                &format!("http://{}/feed.rss", addr),
                "Biology",
                true,
            )
            .unwrap();
        agent
            .db
            .create_query(
                "Quantum Keyword",
                "text_title_abstract",
                "quantum",
                &json!({}),
                2.0,
                true,
            )
            .unwrap();

        // 1. Only local text queries enabled and NO secrets.enc saved -> MUST NOT invoke popup!
        let res_text_only = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&|_att, _title, _prompt| {
                    panic!("Password popup must NOT be called when only text queries are enabled!");
                }),
            )
            .await
            .unwrap();
        assert_eq!(res_text_only["refresh"]["newly_inserted"], 2);
        assert_eq!(res_text_only["returned_count"], 2);
        assert_eq!(res_text_only["entries"][0]["weighted_score"], 2.0);

        // 2. Add a Decision query + encrypted key (locked), then test `--skip-scoring` -> 0 popup calls!
        let mut updates = HashMap::new();
        updates.insert("ai_provider".to_string(), "openrouter".to_string());
        updates.insert(
            "provider_api_url".to_string(),
            format!("http://{}/jev/decisions", addr),
        );
        agent.db.update_settings(&updates).unwrap();
        agent
            .state
            .crypto
            .save_api_key_for_provider(Some("openrouter"), "sk-test-key-1234", "stdin-pass")
            .unwrap();
        agent.state.crypto.lock();
        agent
            .db
            .create_query(
                "Original Study",
                "noul",
                "Is this original research?",
                &json!({}),
                1.0,
                true,
            )
            .unwrap();

        let res_skip = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    skip_scoring: true,
                    ..Default::default()
                },
                Some(&|_att, _title, _prompt| {
                    panic!("Password popup must NOT be called when --skip-scoring is set!");
                }),
            )
            .await
            .unwrap();
        assert_eq!(res_skip["returned_count"], 2);

        // 3. Score unscored active papers (`score_only: true`) using `password_stdin` -> 0 popup calls, scores both papers!
        let res_stdin = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    score_only: true,
                    password_stdin: Some("stdin-pass\r\n".to_string()),
                    ..Default::default()
                },
                Some(&|_att, _title, _prompt| {
                    panic!("Password popup must NOT be called when --password-stdin is provided!");
                }),
            )
            .await
            .unwrap();
        assert_eq!(res_stdin["refresh"]["feeds_fetched"], 0);
        assert_eq!(res_stdin["refresh"]["entries_evaluated"], 2);
        assert!(!agent.state.crypto.is_unlocked());

        // 4. Re-running `score_only: true` when ALL active papers are ALREADY scored -> 0 popup calls!
        let res_already_scored = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    score_only: true,
                    ..Default::default()
                },
                Some(&|_att, _title, _prompt| {
                    panic!(
                        "Password popup must NOT be called when 0 entries need Decision scoring!"
                    );
                }),
            )
            .await
            .unwrap();
        assert_eq!(res_already_scored["refresh"]["entries_evaluated"], 0);
        assert_eq!(res_already_scored["returned_count"], 2);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_open_desktop_app_delegation_live_ui_sync_locked_fallback_and_busy_guard() {
        use crate::agent_cli::RefreshCliOptions;
        use crate::password_popup::PopupOutcome;
        use axum::routing::{get, post};
        use axum::Json;

        let feed_wave = Arc::new(AtomicUsize::new(1));
        let fw_cl = Arc::clone(&feed_wave);
        let mock_upstream = Router::new()
            .route(
                "/feed.rss",
                get(move || {
                    let wave = fw_cl.load(Ordering::SeqCst);
                    async move {
                        let xml = if wave == 1 {
                            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Neuro Feed</title>
  <item>
    <guid>doi:10.1000/deleg.001</guid>
    <title>Wave One Cortical Paper</title>
    <link>https://example.org/deleg/001</link>
    <author>Alice Smith</author>
    <pubDate>Thu, 04 Dec 2026 09:00:00 GMT</pubDate>
    <description>Detailed cortical circuits and synaptic plasticity experiments across layers in vivo with robust quantitative modeling and electrophysiology.</description>
  </item>
</channel></rss>"#
                        } else {
                            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Neuro Feed</title>
  <item>
    <guid>doi:10.1000/deleg.001</guid>
    <title>Wave One Cortical Paper</title>
    <link>https://example.org/deleg/001</link>
    <author>Alice Smith</author>
    <pubDate>Thu, 04 Dec 2026 09:00:00 GMT</pubDate>
    <description>Detailed cortical circuits and synaptic plasticity experiments across layers in vivo with robust quantitative modeling and electrophysiology.</description>
  </item>
  <item>
    <guid>doi:10.1000/deleg.002</guid>
    <title>Wave Two Dendritic Paper</title>
    <link>https://example.org/deleg/002</link>
    <author>Bob Jones</author>
    <pubDate>Thu, 04 Dec 2026 10:00:00 GMT</pubDate>
    <description>Detailed dendritic plateau potentials and spiking network plasticity mechanisms in behaving animals with theoretical analysis.</description>
  </item>
</channel></rss>"#
                        };
                        (
                            [(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")],
                            xml,
                        )
                    }
                }),
            )
            .route(
                "/jev/decisions",
                post(|Json(body): Json<Value>| async move {
                    let mut answers = serde_json::Map::new();
                    if let Some(qs) = body["questions"].as_object() {
                        for k in qs.keys() {
                            answers.insert(
                                k.clone(),
                                json!({ "type": "noul", "noul": 0.92, "confidence": 0.95 }),
                            );
                        }
                    }
                    Json(json!({ "model": "typesafe/jev-1.14", "answers": answers }))
                }),
            );

        let up_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(up_listener, mock_upstream).await;
        });

        let base_path = create_temp_dir("open_app_delegation");
        let data_dir = base_path.join("shared_data");
        let mut open_ui_state = AppState::new(Some(data_dir.clone()), false).unwrap();
        let unused_enricher = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused/arxiv", up_addr),
            crossref_api_url: format!("http://{}/unused/crossref", up_addr),
            openalex_api_url: format!("http://{}/unused/openalex", up_addr),
            pubmed_api_url: format!("http://{}/unused/pubmed", up_addr),
            europepmc_api_url: format!("http://{}/unused/epmc", up_addr),
            semanticscholar_api_url: format!("http://{}/unused/s2", up_addr),
            allow_local_or_example_urls: false,
        };
        open_ui_state.enricher_endpoints = unused_enricher.clone();

        let ui_events: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let ui_events_cl = Arc::clone(&ui_events);
        open_ui_state.set_ui_event_emitter(move |ev, payload| {
            ui_events_cl.lock().unwrap().push((ev.to_string(), payload));
        });

        open_ui_state
            .db
            .create_feed(
                "Neuro Feed",
                &format!("http://{}/feed.rss", up_addr),
                "Neuroscience",
                true,
            )
            .unwrap();
        open_ui_state
            .db
            .create_query(
                "Cortical Focus",
                "noul",
                "Is this cortical neuroscience?",
                &json!({}),
                2.0,
                true,
            )
            .unwrap();
        let mut settings_upd = HashMap::new();
        settings_upd.insert("ai_provider".to_string(), "openrouter".to_string());
        settings_upd.insert(
            "provider_api_url".to_string(),
            format!("http://{}/jev/decisions", up_addr),
        );
        open_ui_state.db.update_settings(&settings_upd).unwrap();
        open_ui_state
            .crypto
            .save_api_key_for_provider(Some("openrouter"), "sk-deleg-key-9999", "ui-pass")
            .unwrap();
        open_ui_state.crypto.lock();

        // Start simulated open desktop HTTP server
        let app_router = build_axum_router(open_ui_state.clone());
        let app_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app_addr = app_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(app_listener, app_router).await;
        });

        let mut agent = AgentAPI::new(Some(data_dir.clone()), false).unwrap();
        agent.state.enricher_endpoints = unused_enricher.clone();
        agent.delegate_base_url = Some(format!("http://{}", app_addr));

        // (a) Open desktop app mid-refresh (`active: true`) -> CLI aborts cleanly with 0 popups!
        {
            let _guard = open_ui_state.try_begin_refresh().unwrap();
            open_ui_state.emit_refresh_progress(FeedRefreshProgress {
                active: true,
                phase: "fetching_feeds".to_string(),
                message: "Busy...".to_string(),
                ..Default::default()
            });
            let busy_err = agent
                .refresh_and_rank(
                    &RefreshCliOptions::default(),
                    Some(&|_att, _t, _p| panic!("Must not prompt when open app is busy!")),
                )
                .await
                .unwrap_err();
            assert!(busy_err.contains("currently in progress in the open desktop application"));
        }

        // (b) Open desktop app is LOCKED -> falls back to local CLI password popup, unlocks ephemerally,
        //     leaves open_ui_state locked, and triggers external FS watcher signature change!
        let mut watcher_last_sig = db_files_signature(&open_ui_state.db.get_db_path());
        let popup_count = Arc::new(AtomicUsize::new(0));
        let pc_cl = Arc::clone(&popup_count);
        let locked_fallback_res = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&move |_att, _t, _p| {
                    pc_cl.fetch_add(1, Ordering::SeqCst);
                    PopupOutcome::Submitted("ui-pass".to_string())
                }),
            )
            .await
            .unwrap();
        assert_eq!(popup_count.load(Ordering::SeqCst), 1);
        assert_eq!(locked_fallback_res["refresh"]["newly_inserted"], 1);
        assert_eq!(locked_fallback_res["refresh"]["entries_evaluated"], 1);
        assert!(!agent.state.crypto.is_unlocked());
        assert!(!open_ui_state.crypto.is_unlocked());
        let new_sig = db_files_signature(&open_ui_state.db.get_db_path());
        assert!(open_ui_state.should_emit_external_fs_update(new_sig, &mut watcher_last_sig));

        // (c) Open desktop app is UNLOCKED -> delegates over HTTP with ZERO password popups AND emits `db-updated` to UI!
        open_ui_state.crypto.unlock_api_key("ui-pass").unwrap();
        feed_wave.store(2, Ordering::SeqCst);
        ui_events.lock().unwrap().clear();

        let delegated_res = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&|_att, _t, _p| {
                    panic!(
                        "Must NOT prompt for password when open desktop app is already unlocked!"
                    );
                }),
            )
            .await
            .unwrap();
        assert_eq!(delegated_res["refresh"]["newly_inserted"], 1);
        assert_eq!(delegated_res["refresh"]["entries_evaluated"], 1);
        assert_eq!(delegated_res["returned_count"], 2);
        let saw_db_updated = ui_events
            .lock()
            .unwrap()
            .iter()
            .any(|(ev, payload)| ev == "db-updated" && payload["source"] == "http");
        assert!(
            saw_db_updated,
            "Delegated POST /api/feeds/refresh MUST emit db-updated so the open desktop UI live-syncs!"
        );

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[tokio::test]
    async fn test_entry_identifier_disambiguation_leading_zeros_and_refresh_edge_guards() {
        use crate::agent_cli::RefreshCliOptions;

        let base_path = create_temp_dir("id_disambig_and_guards");
        let data_dir = base_path.join("data");
        let agent = AgentAPI::new(Some(data_dir.clone()), false).unwrap();

        // Verify idempotent workspace provisioning: mtime of AGENTS.md does not change on second init,
        // while a deleted skill file is restored automatically!
        let agents_md_path = data_dir.join("AGENTS.md");
        let archive_skill_path = data_dir.join(".agents/skills/archive-items/SKILL.md");
        assert!(agents_md_path.exists());
        assert!(archive_skill_path.exists());
        std::thread::sleep(Duration::from_millis(20));
        let mtime_before = std::fs::metadata(&agents_md_path)
            .unwrap()
            .modified()
            .unwrap();
        std::fs::remove_file(&archive_skill_path).unwrap();
        let _reopened = WorkspaceManager::new_for_dir(&data_dir);
        let mtime_after = std::fs::metadata(&agents_md_path)
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "Unchanged AGENTS.md must not be rewritten on every CLI startup"
        );
        assert!(
            archive_skill_path.exists(),
            "Missing skill file must be restored automatically on startup"
        );

        // Refresh edge guard 1: 0 enabled feeds and 0 unscored active entries -> error BEFORE password popup
        agent
            .db
            .create_query("Rule", "noul", "Is this relevant?", &json!({}), 1.0, true)
            .unwrap();
        agent
            .state
            .crypto
            .save_api_key("sk-guard-key-1234", "guard-pass")
            .unwrap();
        agent.state.crypto.lock();

        let no_feeds_err = agent
            .refresh_and_rank(
                &RefreshCliOptions::default(),
                Some(&|_att, _t, _p| panic!("Must not prompt when 0 enabled feeds exist!")),
            )
            .await
            .unwrap_err();
        assert!(no_feeds_err.contains("No enabled RSS feeds"));

        // Refresh edge guard 2: Non-existent `--feed-id 9999` -> error BEFORE password popup
        let feed = agent
            .db
            .create_feed("Test Journal", "https://example.org/rss", "General", true)
            .unwrap();
        let fid = feed["id"].as_i64().unwrap();
        let bad_fid_err = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    feed_id: Some(9999),
                    ..Default::default()
                },
                Some(&|_att, _t, _p| panic!("Must not prompt when --feed-id does not exist!")),
            )
            .await
            .unwrap_err();
        assert!(bad_fid_err.contains("Feed ID 9999 not found"));

        // Insert entries testing tricky numeric vs hex UID collisions
        let inserted = agent
            .db
            .insert_new_entries(&[
                json!({
                    "entry_uid": "aaaa0000000000000000000000000001",
                    "feed_id": fid,
                    "journal_title": "J1",
                    "title": "Paper ID One",
                    "authors": "A. First",
                    "published_at": "2026-12-01",
                    "summary": "First paper."
                }),
                json!({
                    "entry_uid": "000001abcdef00000000000000000002",
                    "feed_id": fid,
                    "journal_title": "J1",
                    "title": "Paper With Leading-Zero Hex Prefix 000001",
                    "authors": "B. Second",
                    "published_at": "2026-12-02",
                    "summary": "Second paper whose hex UID starts with 000001."
                }),
                json!({
                    "entry_uid": "123456abcdef00000000000000000003",
                    "feed_id": fid,
                    "journal_title": "J1",
                    "title": "Paper With All-Digit Hex Prefix 123456",
                    "authors": "C. Third",
                    "published_at": "2026-12-03",
                    "summary": "Third paper whose hex UID starts with 123456."
                }),
            ])
            .unwrap();
        let id1 = inserted[0]["id"].as_i64().unwrap();
        let id2 = inserted[1]["id"].as_i64().unwrap();
        let id3 = inserted[2]["id"].as_i64().unwrap();
        assert_eq!(id1, 1);

        // 1. Leading-zero hex prefix "000001" MUST resolve to id2 (entry_uid = "000001..."), NOT integer id=1!
        let sel_leading_zero = agent
            .db
            .resolve_entry_identifiers(&["000001".to_string()], None)
            .unwrap();
        assert_eq!(sel_leading_zero.matched_ids, vec![id2]);

        // 2. Explicit `id:123456` or `#123456` MUST NOT fall through to hex prefix "123456..." (id3)!
        let sel_explicit_id = agent
            .db
            .resolve_entry_identifiers(&["id:123456".to_string(), "#123456".to_string()], None)
            .unwrap();
        assert!(sel_explicit_id.matched_ids.is_empty());
        assert_eq!(sel_explicit_id.not_found.len(), 2);

        // 3. Insert an entry with explicit integer id = 123456 to create a true cross-kind collision with id3 ("123456abcdef...")!
        {
            let conn = agent.db.connect().unwrap();
            conn.execute(
                "INSERT INTO entries (id, entry_uid, feed_id, journal_title, title, link, authors, published_at, summary, status, created_at) VALUES (123456, 'ffff0000000000000000000000123456', ?1, 'J1', 'Paper Numeric 123456', '', 'D. Fourth', '2026-12-04', 'Summary', 'active', '2026-12-04T00:00:00+00:00')",
                &[crate::sqlite_conn::SqlParam::Int(fid)],
            )
            .unwrap();
        }
        // Unprefixed "123456" now collides between id=123456 and uid="123456abcdef..." -> must error with disambiguation hint!
        let col_err = agent
            .db
            .resolve_entry_identifiers(&["123456".to_string()], None)
            .unwrap_err();
        assert!(col_err.contains("Disambiguate with 'id:123456' or 'uid:123456'"));

        // Explicit `id:123456` resolves strictly to 123456; explicit `uid:123456` resolves strictly to id3!
        assert_eq!(
            agent
                .db
                .resolve_entry_identifiers(&["id:123456".to_string()], None)
                .unwrap()
                .matched_ids,
            vec![123456]
        );
        assert_eq!(
            agent
                .db
                .resolve_entry_identifiers(&["uid:123456".to_string()], None)
                .unwrap()
                .matched_ids,
            vec![id3]
        );

        // 4. Archive `id2` via HTTP singular `{"id": id2}`, then `entries get` with `[id2, 888888]` in Markdown & JSONL
        let arch_http = dispatch_api_request(
            &agent.state,
            "POST",
            "/api/agent/entries/archive",
            Some(json!({ "id": id2 })),
        )
        .await
        .unwrap();
        assert_eq!(arch_http["archived_ids"], json!([id2]));

        let get_md_http = dispatch_api_request(
            &agent.state,
            "GET",
            &format!("/api/agent/entries?ids={id2},888888&format=markdown"),
            None,
        )
        .await
        .unwrap();
        let md_str = get_md_http["markdown"].as_str().unwrap();
        assert!(md_str.contains("[ARCHIVED]"));
        assert!(md_str.contains("Not Found Warning:") && md_str.contains("`888888`"));

        let get_jsonl_http = dispatch_api_request(
            &agent.state,
            "GET",
            &format!("/api/agent/entries?ids={id2},888888&format=jsonl"),
            None,
        )
        .await
        .unwrap();
        let first_jsonl: Value = serde_json::from_str(
            get_jsonl_http["jsonl"]
                .as_str()
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(first_jsonl["not_found"], json!(["888888"]));

        // Invalid format rejected with 400
        let bad_fmt =
            dispatch_api_request(&agent.state, "GET", "/api/agent/entries?format=xml", None)
                .await
                .unwrap_err();
        assert_eq!(bad_fmt.0, 400);

        let _ = std::fs::remove_dir_all(&base_path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_readonly_sandbox_mount_and_missing_unwritable_diagnostics() {
        use std::os::unix::fs::PermissionsExt;

        let base_path = create_temp_dir("readonly_sandbox_hardening");
        let data_dir = base_path.join("RSS-DecisionRanking4Science");
        let export_out_dir = base_path.join("writable_out");
        std::fs::create_dir_all(&export_out_dir).unwrap();

        // 1. Seed a real WAL database with feeds, rules, custom ranking, active + old-archived entries
        let (id_active, id_archived) = {
            let api = AgentAPI::new(Some(data_dir.clone()), false).unwrap();
            let f = api
                .db
                .create_feed_with_tags(
                    "Nature Neuroscience",
                    "https://www.nature.com/neuro.rss",
                    "Neuroscience",
                    &["neuro".to_string()],
                    true,
                )
                .unwrap();
            let fid = f["id"].as_i64().unwrap();
            let q = api
                .db
                .create_query(
                    "Plasticity Keyword",
                    "text_title_abstract",
                    "plasticity",
                    &json!({}),
                    2.0,
                    true,
                )
                .unwrap();
            let qid = q["id"].as_i64().unwrap();
            api.db.create_ranking("Plasticity Tab", &[qid]).unwrap();

            let inserted = api
                .db
                .insert_new_entries(&[
                    json!({
                        "entry_uid": "a1111111111111111111111111111111",
                        "feed_id": fid,
                        "journal_title": "Nature Neuroscience",
                        "title": "Synaptic plasticity in cortical circuits",
                        "link": "https://example.org/p1",
                        "authors": "J. Doe",
                        "published_at": "2026-12-01",
                        "summary": "Investigates synaptic plasticity."
                    }),
                    json!({
                        "entry_uid": "b2222222222222222222222222222222",
                        "feed_id": fid,
                        "journal_title": "Nature Neuroscience",
                        "title": "Old archived paper older than 30 days",
                        "link": "https://example.org/p2",
                        "authors": "M. Roe",
                        "published_at": "2026-09-01",
                        "summary": "Archived months ago."
                    }),
                ])
                .unwrap();
            let id_act = inserted[0]["id"].as_i64().unwrap();
            let id_arch = inserted[1]["id"].as_i64().unwrap();
            api.db.set_entry_status(id_arch, "archived").unwrap();
            api.db
                .update_entry_timestamps_for_test(
                    id_arch,
                    Some("2026-09-01T00:00:00+00:00"),
                    "2026-09-01T00:00:00+00:00",
                )
                .unwrap();
            (id_act, id_arch)
        };

        let db_path = data_dir.join("rss_ranking.db");
        assert!(db_path.is_file());

        // Helper to lock/unlock permissions recursively for cleanup & sub-cases
        let set_tree_readonly = |dir: &std::path::Path, ro: bool| {
            if ro {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for ent in rd.flatten() {
                        let p = ent.path();
                        if p.is_file() {
                            let _ = std::fs::set_permissions(
                                &p,
                                std::fs::Permissions::from_mode(0o444),
                            );
                        }
                    }
                }
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555));
            } else {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for ent in rd.flatten() {
                        let p = ent.path();
                        if p.is_file() {
                            let _ = std::fs::set_permissions(
                                &p,
                                std::fs::Permissions::from_mode(0o644),
                            );
                        }
                    }
                }
            }
        };

        // --- Sub-case A: Cleanly closed WAL DB (no -wal/-shm) on read-only 0555 directory ---
        set_tree_readonly(&data_dir, true);

        // A1. `workspace status` succeeds without opening SQLite and reports exact read/write flags
        let ws_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "workspace",
            "status",
        ]);
        let ws_res = execute_cli_resource(ws_cli.resource.unwrap(), ws_cli.data_dir)
            .await
            .unwrap();
        assert_eq!(ws_res["db_path"], db_path.to_string_lossy().as_ref());
        assert_eq!(ws_res["data_dir_exists"], true);
        assert_eq!(ws_res["data_dir_writable"], false);
        assert_eq!(ws_res["db_exists"], true);
        assert_eq!(ws_res["db_readable"], true);
        assert_eq!(ws_res["db_writable"], false);

        // A2. Read-only CLI commands ALL succeed on the read-only WAL database!
        let list_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "entries",
            "list",
            "--ranking",
            "Plasticity Tab",
            "--format",
            "markdown",
        ]);
        let list_res = execute_cli_resource(list_cli.resource.unwrap(), list_cli.data_dir)
            .await
            .unwrap();
        assert_eq!(list_res["returned_count"], 1);
        assert!(list_res["__raw_stdout__"]
            .as_str()
            .unwrap()
            .contains("Synaptic plasticity in cortical circuits"));

        // `entries list --status archived` also succeeds (prune_old_archived_entries fails gracefully in RO mode)
        let arch_list_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "entries",
            "list",
            "--status",
            "archived",
        ]);
        let arch_list_res =
            execute_cli_resource(arch_list_cli.resource.unwrap(), arch_list_cli.data_dir)
                .await
                .unwrap();
        assert_eq!(arch_list_res["returned_count"], 1);

        // `entries get` succeeds
        let get_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "entries",
            "get",
            "--ids",
            &id_active.to_string(),
            &id_archived.to_string(),
        ]);
        let get_res = execute_cli_resource(get_cli.resource.unwrap(), get_cli.data_dir)
            .await
            .unwrap();
        assert_eq!(get_res["returned_count"], 2);

        // `feeds list`, `queries list`, `rankings list`, `providers list` succeed
        for subcmd in [
            vec!["feeds", "list"],
            vec!["queries", "list"],
            vec!["rankings", "list"],
            vec!["providers", "list"],
            vec!["entries", "archive", "--all", "--dry-run"],
            vec!["config", "export", "--stdout"],
        ] {
            let mut argv = vec!["rss-dr4s", "--data-dir", data_dir.to_str().unwrap()];
            argv.extend(subcmd.iter().copied());
            let parsed = CliArgs::parse_from(argv);
            let out = execute_cli_resource(parsed.resource.unwrap(), parsed.data_dir)
                .await
                .unwrap_or_else(|e| panic!("Read-only subcommand {subcmd:?} failed: {e}"));
            assert!(out.is_object());
        }

        // `config export --file <writable_path>` and `config import --dry-run` succeed
        let exported_toml = export_out_dir.join("exported.toml");
        let exp_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "config",
            "export",
            "--file",
            exported_toml.to_str().unwrap(),
        ]);
        execute_cli_resource(exp_cli.resource.unwrap(), exp_cli.data_dir)
            .await
            .unwrap();
        assert!(exported_toml.is_file());

        let imp_dry_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "config",
            "import",
            "--file",
            exported_toml.to_str().unwrap(),
            "--dry-run",
        ]);
        let imp_dry_res = execute_cli_resource(imp_dry_cli.resource.unwrap(), imp_dry_cli.data_dir)
            .await
            .unwrap();
        assert_eq!(imp_dry_res["dry_run"], true);

        // A3. Mutating command (`refresh`) on read-only mount fails with clear path + sandbox diagnostics
        //     and NEVER deletes or corrupts `rss_ranking.db`!
        let ref_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "refresh",
            "--format",
            "markdown",
        ]);
        let ref_err = execute_cli_resource(ref_cli.resource.unwrap(), ref_cli.data_dir)
            .await
            .unwrap_err();
        assert!(
            ref_err.contains(db_path.to_str().unwrap()),
            "Error must identify exact db_path, got: {ref_err}"
        );
        assert!(
            ref_err.to_lowercase().contains("read-only"),
            "Error must explain read-only condition, got: {ref_err}"
        );
        assert!(db_path.is_file(), "Read-only DB must remain untouched!");

        // --- Sub-case B: Uncheckpointed `-wal` WITHOUT `-shm` on read-only 0555 directory ---
        set_tree_readonly(&data_dir, false);
        {
            let raw_conn = crate::sqlite_conn::SqliteConn::open(&db_path).unwrap();
            raw_conn
                .execute_batch("PRAGMA wal_autocheckpoint=0;")
                .unwrap();
            raw_conn
                .execute(
                    "INSERT INTO entries (entry_uid, journal_title, title, status, created_at) VALUES ('wal_only_uid_999', 'Cell', 'Uncheckpointed WAL Paper', 'active', '2026-12-04T12:00:00+00:00')",
                    &[],
                )
                .unwrap();
            // Copy db + wal while connection is still open (so WAL is uncheckpointed), then omit -shm!
            let wal_ro_dir = base_path.join("wal_without_shm_ro");
            std::fs::create_dir_all(&wal_ro_dir).unwrap();
            std::fs::copy(&db_path, wal_ro_dir.join("rss_ranking.db")).unwrap();
            let src_wal = PathBuf::from(format!("{}-wal", db_path.display()));
            assert!(src_wal.is_file() && std::fs::metadata(&src_wal).unwrap().len() > 0);
            std::fs::copy(&src_wal, wal_ro_dir.join("rss_ranking.db-wal")).unwrap();
            set_tree_readonly(&wal_ro_dir, true);

            let wal_list_cli = CliArgs::parse_from([
                "rss-dr4s",
                "--data-dir",
                wal_ro_dir.to_str().unwrap(),
                "entries",
                "list",
            ]);
            let wal_list_res =
                execute_cli_resource(wal_list_cli.resource.unwrap(), wal_list_cli.data_dir)
                    .await
                    .unwrap();
            // Must include BOTH the checkpointed paper AND the uncheckpointed WAL paper!
            assert_eq!(wal_list_res["returned_count"], 2);
            let titles: Vec<&str> = wal_list_res["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| e["title"].as_str())
                .collect();
            assert!(titles.contains(&"Uncheckpointed WAL Paper"));

            set_tree_readonly(&wal_ro_dir, false);
        }

        // --- Sub-case C: Missing data_dir inside an unwritable parent sandbox mount ---
        let locked_home = base_path.join("locked_home");
        std::fs::create_dir_all(&locked_home).unwrap();
        std::fs::set_permissions(&locked_home, std::fs::Permissions::from_mode(0o555)).unwrap();
        let unreachable_data_dir = locked_home.join("RSS-DecisionRanking4Science");

        // C1. `workspace status` still succeeds!
        let ws_missing_cli = CliArgs::parse_from([
            "rss-dr4s",
            "--data-dir",
            unreachable_data_dir.to_str().unwrap(),
            "workspace",
            "status",
        ]);
        let ws_missing =
            execute_cli_resource(ws_missing_cli.resource.unwrap(), ws_missing_cli.data_dir)
                .await
                .unwrap();
        assert_eq!(ws_missing["data_dir_exists"], false);
        assert_eq!(ws_missing["data_dir_writable"], false);
        assert_eq!(ws_missing["db_exists"], false);

        // C2. `refresh` and `entries list` on missing unwritable path report full path + sandbox hint
        let missing_db_expected = unreachable_data_dir.join("rss_ranking.db");
        for args_vec in [
            vec![
                "rss-dr4s",
                "--data-dir",
                unreachable_data_dir.to_str().unwrap(),
                "refresh",
                "--format",
                "markdown",
            ],
            vec![
                "rss-dr4s",
                "--data-dir",
                unreachable_data_dir.to_str().unwrap(),
                "entries",
                "list",
            ],
        ] {
            let parsed = CliArgs::parse_from(args_vec.clone());
            let err_msg = execute_cli_resource(parsed.resource.unwrap(), parsed.data_dir)
                .await
                .unwrap_err();
            assert!(
                err_msg.contains(missing_db_expected.to_str().unwrap()),
                "Error for {args_vec:?} must name resolved db path, got: {err_msg}"
            );
            assert!(
                err_msg.contains("sandbox") || err_msg.contains("--data-dir"),
                "Error for {args_vec:?} must include sandbox/data-dir guidance, got: {err_msg}"
            );
        }

        // --- Sub-case D: Read-only DB file (`0444`) inside a writable (`0755`) folder ---
        // Must NOT write unsolicited skill files on read-only commands, and must report exact db_path +
        // permission diagnostics on mutating SQL statements!
        {
            let rw_dir_ro_db = base_path.join("rw_dir_with_ro_db");
            std::fs::create_dir_all(&rw_dir_ro_db).unwrap();
            let target_ro_db = rw_dir_ro_db.join("rss_ranking.db");
            std::fs::copy(&db_path, &target_ro_db).unwrap();
            std::fs::set_permissions(&target_ro_db, std::fs::Permissions::from_mode(0o444))
                .unwrap();

            let ro_list = CliArgs::parse_from([
                "rss-dr4s",
                "--data-dir",
                rw_dir_ro_db.to_str().unwrap(),
                "entries",
                "list",
            ]);
            let ro_list_res = execute_cli_resource(ro_list.resource.unwrap(), ro_list.data_dir)
                .await
                .unwrap();
            assert_eq!(ro_list_res["returned_count"], 2);
            // Read-only CLI command must NOT have written AGENTS.md or backups into rw_dir_ro_db
            assert!(
                !rw_dir_ro_db.join("AGENTS.md").exists(),
                "Read-only CLI must not auto-provision files when db_writable is false"
            );

            // `config export` (with no --file) reads the 0444 DB cleanly via open_readonly and writes rss_ranking_config.toml into the writable 0755 folder!
            let ro_exp = CliArgs::parse_from([
                "rss-dr4s",
                "--data-dir",
                rw_dir_ro_db.to_str().unwrap(),
                "config",
                "export",
            ]);
            let ro_exp_res = execute_cli_resource(ro_exp.resource.unwrap(), ro_exp.data_dir)
                .await
                .unwrap();
            assert_eq!(ro_exp_res["exported"], true);
            assert!(rw_dir_ro_db.join("rss_ranking_config.toml").is_file());

            let rw_mut = CliArgs::parse_from([
                "rss-dr4s",
                "--data-dir",
                rw_dir_ro_db.to_str().unwrap(),
                "feeds",
                "add",
                "--url",
                "https://example.com/feed.rss",
                "--title",
                "Example Feed",
            ]);
            let rw_mut_err = execute_cli_resource(rw_mut.resource.unwrap(), rw_mut.data_dir)
                .await
                .unwrap_err();
            assert!(
                rw_mut_err.contains(target_ro_db.to_str().unwrap()),
                "Mutating SQL error on 0444 DB must name exact db_path, got: {rw_mut_err}"
            );
            assert!(
                rw_mut_err.to_lowercase().contains("read-only"),
                "Mutating SQL error on 0444 DB must describe read-only file condition, got: {rw_mut_err}"
            );

            let _ = std::fs::set_permissions(&target_ro_db, std::fs::Permissions::from_mode(0o644));
        }

        // --- Sub-case E: Legacy v1 SQLite schema (no `rankings` table, no `entry_scores` snapshot columns) on a `0555` mount ---
        {
            let leg_ro_dir = base_path.join("legacy_v1_ro");
            std::fs::create_dir_all(&leg_ro_dir).unwrap();
            let leg_db_path = leg_ro_dir.join("rss_ranking.db");
            {
                let raw_c = crate::sqlite_conn::SqliteConn::open(&leg_db_path).unwrap();
                raw_c
                    .execute_batch(
                        r#"
                        CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                        INSERT INTO settings (key, value) VALUES ('ai_provider', 'openrouter');
                        CREATE TABLE feeds (
                            id INTEGER PRIMARY KEY AUTOINCREMENT,
                            title TEXT NOT NULL,
                            url TEXT NOT NULL UNIQUE,
                            category TEXT NOT NULL DEFAULT 'General',
                            enabled INTEGER NOT NULL DEFAULT 1,
                            last_fetched_at TEXT,
                            last_error TEXT,
                            created_at TEXT NOT NULL
                        );
                        INSERT INTO feeds (title, url, category, enabled, created_at)
                        VALUES ('Nature', 'https://www.nature.com/nature.rss', 'General', 1, '2026-01-01T00:00:00Z');
                        CREATE TABLE queries (
                            id INTEGER PRIMARY KEY AUTOINCREMENT,
                            name TEXT NOT NULL,
                            query_type TEXT NOT NULL CHECK (query_type IN ('noul', 'score')),
                            instructions TEXT NOT NULL,
                            criteria_json TEXT NOT NULL DEFAULT '{}',
                            weight REAL NOT NULL DEFAULT 1.0,
                            enabled INTEGER NOT NULL DEFAULT 1,
                            created_at TEXT NOT NULL
                        );
                        INSERT INTO queries (name, query_type, instructions, criteria_json, weight, enabled, created_at)
                        VALUES ('AI Focus', 'noul', 'Is this AI?', '{}', 1.5, 1, '2026-01-01T00:00:00Z');
                        CREATE TABLE entries (
                            id INTEGER PRIMARY KEY AUTOINCREMENT,
                            entry_uid TEXT NOT NULL UNIQUE,
                            feed_id INTEGER,
                            journal_title TEXT NOT NULL DEFAULT '',
                            title TEXT NOT NULL,
                            link TEXT NOT NULL DEFAULT '',
                            authors TEXT NOT NULL DEFAULT '',
                            published_at TEXT NOT NULL DEFAULT '',
                            summary TEXT NOT NULL DEFAULT '',
                            status TEXT NOT NULL DEFAULT 'active',
                            archived_at TEXT,
                            evaluated_at TEXT,
                            created_at TEXT NOT NULL
                        );
                        INSERT INTO entries (entry_uid, feed_id, journal_title, title, status, created_at)
                        VALUES ('uid_legacy_v1_paper', 1, 'Nature', 'Legacy v1 Paper on Read-Only Mount', 'active', '2026-01-01T00:00:00Z');
                        CREATE TABLE entry_scores (
                            entry_id INTEGER NOT NULL,
                            query_id INTEGER NOT NULL,
                            normalized_score REAL NOT NULL,
                            raw_response_json TEXT NOT NULL DEFAULT '{}',
                            evaluated_at TEXT NOT NULL,
                            PRIMARY KEY (entry_id, query_id)
                        );
                        INSERT INTO entry_scores (entry_id, query_id, normalized_score, evaluated_at)
                        VALUES (1, 1, 0.8, '2026-01-01T00:00:00Z');
                        "#,
                    )
                    .unwrap();
            }
            set_tree_readonly(&leg_ro_dir, true);

            for subcmd in [
                vec!["entries", "list", "--format", "markdown"],
                vec!["entries", "get", "--ids", "1"],
                vec!["rankings", "list"],
                vec!["feeds", "list"],
                vec!["queries", "list"],
                vec!["config", "export", "--stdout"],
            ] {
                let mut argv = vec!["rss-dr4s", "--data-dir", leg_ro_dir.to_str().unwrap()];
                argv.extend(subcmd.iter().copied());
                let parsed = CliArgs::parse_from(argv);
                let res = execute_cli_resource(parsed.resource.unwrap(), parsed.data_dir)
                    .await
                    .unwrap_or_else(|e| {
                        panic!("Legacy v1 read-only subcommand {subcmd:?} failed: {e}")
                    });
                if subcmd[0] == "entries" && subcmd[1] == "list" {
                    assert_eq!(res["returned_count"], 1);
                    assert!(res["__raw_stdout__"]
                        .as_str()
                        .unwrap()
                        .contains("Legacy v1 Paper on Read-Only Mount"));
                }
            }

            set_tree_readonly(&leg_ro_dir, false);
        }

        let _ = std::fs::set_permissions(&locked_home, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&base_path);
    }
}
