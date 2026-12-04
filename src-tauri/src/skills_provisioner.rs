use crate::version_manager::{list_version_backups, sanitize_version_dir_name, APP_VERSION};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

static STATUS_PROBE_COUNTER: AtomicUsize = AtomicUsize::new(1);

const EMBEDDED_AGENTS_MD: &str = include_str!("../../AGENTS.md");
const EMBEDDED_GEMINI_MD: &str = include_str!("../../GEMINI.md");
const EMBEDDED_CLAUDE_MD: &str = include_str!("../../CLAUDE.md");

const EMBEDDED_SKILLS: &[(&str, &str)] = &[
    (
        "refresh-and-rank",
        include_str!("../../.agents/skills/refresh-and-rank/SKILL.md"),
    ),
    (
        "retrieve-ranked-items",
        include_str!("../../.agents/skills/retrieve-ranked-items/SKILL.md"),
    ),
    (
        "archive-items",
        include_str!("../../.agents/skills/archive-items/SKILL.md"),
    ),
    (
        "manage-rss-feeds",
        include_str!("../../.agents/skills/manage-rss-feeds/SKILL.md"),
    ),
    (
        "manage-text-queries",
        include_str!("../../.agents/skills/manage-text-queries/SKILL.md"),
    ),
    (
        "manage-decision-queries",
        include_str!("../../.agents/skills/manage-decision-queries/SKILL.md"),
    ),
    (
        "import-export-config",
        include_str!("../../.agents/skills/import-export-config/SKILL.md"),
    ),
];

#[derive(Clone)]
pub struct WorkspaceManager {
    data_dir: Arc<RwLock<PathBuf>>,
    config_file: PathBuf,
    is_first_run: Arc<RwLock<bool>>,
}

impl WorkspaceManager {
    pub fn new(cli_override: Option<PathBuf>) -> Self {
        let config_dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rss-decisionranking4science");
        let env_dir = std::env::var("RSS_DR4S_DATA_DIR").ok();
        Self::new_with_config_and_env(config_dir, cli_override, env_dir.as_deref())
    }

    /// Resolves the Data & AI Skills Folder without attempting to create directories,
    /// provision skill files, rewrite `workspace.json`, or open SQLite.
    pub fn new_inspect_only(cli_override: Option<PathBuf>) -> Self {
        let config_dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rss-decisionranking4science");
        let env_dir = std::env::var("RSS_DR4S_DATA_DIR").ok();
        Self::new_with_config_and_env_opts(config_dir, cli_override, env_dir.as_deref(), false)
    }

    pub(crate) fn new_with_config_and_env(
        config_dir: PathBuf,
        cli_override: Option<PathBuf>,
        env_data_dir: Option<&str>,
    ) -> Self {
        Self::new_with_config_and_env_opts(config_dir, cli_override, env_data_dir, true)
    }

    pub(crate) fn new_with_config_and_env_opts(
        config_dir: PathBuf,
        cli_override: Option<PathBuf>,
        env_data_dir: Option<&str>,
        auto_provision: bool,
    ) -> Self {
        let config_file = config_dir.join("workspace.json");

        let mut first_run = !config_file.exists();

        let cli_trimmed = cli_override
            .as_ref()
            .map(|p| p.to_string_lossy().trim().to_string())
            .filter(|s| !s.is_empty());
        let env_trimmed = env_data_dir
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let (resolved_dir, is_ephemeral_override) = if let Some(ov) = cli_trimmed {
            (expand_tilde(&ov), true)
        } else if let Some(env_dir) = env_trimmed {
            (expand_tilde(&env_dir), true)
        } else {
            (
                load_or_default_data_dir(&config_file, &mut first_run),
                false,
            )
        };

        if !resolved_dir.exists() {
            first_run = true;
        }

        let mgr = Self {
            data_dir: Arc::new(RwLock::new(resolved_dir)),
            config_file,
            is_first_run: Arc::new(RwLock::new(first_run)),
        };

        if auto_provision {
            let _ = mgr.provision_workspace_internal(false);
            if !is_ephemeral_override {
                let _ = mgr.save_workspace_config();
            }
        }
        mgr
    }

    pub fn new_for_dir(dir: impl AsRef<Path>) -> Self {
        Self::new_for_dir_opts(dir, true)
    }

    pub fn new_for_dir_inspect_only(dir: impl AsRef<Path>) -> Self {
        Self::new_for_dir_opts(dir, false)
    }

    fn new_for_dir_opts(dir: impl AsRef<Path>, auto_provision: bool) -> Self {
        let path_buf = expand_tilde(dir.as_ref().to_string_lossy().trim());
        let config_file = path_buf.join(".workspace_meta.json");
        let first_run = !EMBEDDED_SKILLS.iter().all(|&(slug, _)| {
            path_buf
                .join(".agents")
                .join("skills")
                .join(slug)
                .join("SKILL.md")
                .exists()
        });
        let mgr = Self {
            data_dir: Arc::new(RwLock::new(path_buf)),
            config_file,
            is_first_run: Arc::new(RwLock::new(first_run)),
        };
        if auto_provision {
            let _ = mgr.provision_workspace_internal(false);
        }
        mgr
    }

    pub fn get_data_dir(&self) -> PathBuf {
        self.data_dir.read().unwrap().clone()
    }

    pub fn get_db_path(&self) -> PathBuf {
        self.get_data_dir().join("rss_ranking.db")
    }

    pub fn get_secrets_path(&self) -> PathBuf {
        self.get_data_dir().join("secrets.enc")
    }

    fn save_workspace_config(&self) -> Result<(), String> {
        if let Some(parent) = self.config_file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config dir: {}", e))?;
        }
        let dir = self.get_data_dir();
        let payload = json!({
            "data_dir": dir.to_string_lossy(),
            "app_version": APP_VERSION,
        });
        let pretty = serde_json::to_string_pretty(&payload).unwrap_or_default();
        write_bytes_sync(&self.config_file, pretty.as_bytes(), false)
            .map_err(|e| format!("Failed to write workspace config: {}", e))?;
        if let Some(parent) = self.config_file.parent() {
            let ver_tag = sanitize_version_dir_name(APP_VERSION);
            let _ = write_bytes_sync(
                &parent.join(format!("workspace_{ver_tag}.json")),
                pretty.as_bytes(),
                false,
            );
        }
        Ok(())
    }

    pub fn set_data_dir(&self, raw_path: &str) -> Result<PathBuf, String> {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return Err("Data & AI Skills Folder path cannot be empty.".to_string());
        }
        let new_dir = expand_tilde(trimmed);
        std::fs::create_dir_all(&new_dir)
            .map_err(|e| format!("Failed to create folder '{}': {}", new_dir.display(), e))?;

        let old_dir = self.get_data_dir();
        if old_dir != new_dir {
            let old_db = old_dir.join("rss_ranking.db");
            let new_db = new_dir.join("rss_ranking.db");
            if old_db.exists() && !new_db.exists() {
                let _ = std::fs::copy(&old_db, &new_db);
            }
            let old_sec = old_dir.join("secrets.enc");
            let new_sec = new_dir.join("secrets.enc");
            if old_sec.exists() && !new_sec.exists() {
                let _ = std::fs::copy(&old_sec, &new_sec);
            }
        }

        if let Ok(mut g) = self.data_dir.write() {
            *g = new_dir.clone();
        }
        if let Ok(mut fr) = self.is_first_run.write() {
            *fr = false;
        }
        self.provision_workspace_internal(true)?;
        self.save_workspace_config()?;
        Ok(new_dir)
    }

    pub fn provision_workspace(&self) -> Result<Value, String> {
        self.provision_workspace_internal(true)
    }

    pub fn provision_workspace_if_missing(&self) -> Result<Value, String> {
        self.provision_workspace_internal(false)
    }

    fn provision_workspace_internal(&self, force_overwrite: bool) -> Result<Value, String> {
        let dir = self.get_data_dir();
        std::fs::create_dir_all(&dir).map_err(|e| {
            format!(
                "Failed to create workspace folder '{}': {} ({:?}). If running inside a sandboxed AI agent, run outside the sandbox or pass `--data-dir <writable_folder>`.",
                dir.display(),
                e,
                e.kind()
            )
        })?;

        for (doc_name, doc_content) in [
            ("AGENTS.md", EMBEDDED_AGENTS_MD),
            ("GEMINI.md", EMBEDDED_GEMINI_MD),
            ("CLAUDE.md", EMBEDDED_CLAUDE_MD),
        ] {
            let target = dir.join(doc_name);
            write_bytes_sync(&target, doc_content.as_bytes(), force_overwrite).map_err(|e| {
                format!(
                    "Failed to write '{}': {}. If running inside a sandboxed AI agent with a read-only mount, run outside the sandbox or use `workspace status`.",
                    target.display(),
                    e
                )
            })?;
        }

        let skills_root = dir.join(".agents").join("skills");
        for &(skill_slug, skill_md) in EMBEDDED_SKILLS {
            let skill_dir = skills_root.join(skill_slug);
            std::fs::create_dir_all(&skill_dir).map_err(|e| {
                format!(
                    "Failed to create skill folder '{}': {} ({:?}). If running inside a sandboxed AI agent with a read-only mount, run outside the sandbox or use `workspace status`.",
                    skill_dir.display(),
                    e,
                    e.kind()
                )
            })?;
            let skill_file = skill_dir.join("SKILL.md");
            write_bytes_sync(&skill_file, skill_md.as_bytes(), force_overwrite).map_err(|e| {
                format!(
                    "Failed to write '{}': {}. If running inside a sandboxed AI agent with a read-only mount, run outside the sandbox or use `workspace status`.",
                    skill_file.display(),
                    e
                )
            })?;
        }

        let exe_path = std::env::current_exe()
            .unwrap_or_else(|_| PathBuf::from("rss-decisionranking4science"))
            .to_string_lossy()
            .to_string();
        let data_dir_str = dir.to_string_lossy().to_string();

        let sh_script = format!(
            "#!/usr/bin/env sh\n# Auto-generated by RSS-DecisionRanking4Science\n# Invokes the local RSS-DecisionRanking4Science agent CLI against this Data & AI Skills Folder.\nAPP_BIN=\"{exe}\"\nDATA_DIR=\"{data}\"\nif [ -x \"$APP_BIN\" ]; then\n  exec \"$APP_BIN\" --data-dir \"$DATA_DIR\" \"$@\"\nelse\n  exec rss-decisionranking4science --data-dir \"$DATA_DIR\" \"$@\"\nfi\n",
            exe = exe_path,
            data = data_dir_str
        );
        let sh_path = dir.join("rss-dr4s");
        let sh_written = write_bytes_sync(&sh_path, sh_script.as_bytes(), force_overwrite)
            .map_err(|e| format!("Failed to write rss-dr4s wrapper: {}", e))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(&sh_path) {
                if sh_written || meta.permissions().mode() & 0o111 == 0 {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o755);
                    let _ = std::fs::set_permissions(&sh_path, perms);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = sh_written;

        let cmd_script = format!(
            "@echo off\r\nREM Auto-generated by RSS-DecisionRanking4Science\r\nSET \"APP_BIN={exe}\"\r\nSET \"DATA_DIR={data}\"\r\nIF EXIST \"%APP_BIN%\" (\r\n  \"%APP_BIN%\" --data-dir \"%DATA_DIR%\" %*\r\n) ELSE (\r\n  rss-decisionranking4science --data-dir \"%DATA_DIR%\" %*\r\n)\r\n",
            exe = exe_path,
            data = data_dir_str
        );
        let cmd_path = dir.join("rss-dr4s.cmd");
        write_bytes_sync(&cmd_path, cmd_script.as_bytes(), force_overwrite)
            .map_err(|e| format!("Failed to write rss-dr4s.cmd wrapper: {}", e))?;

        Ok(self.get_status())
    }

    pub fn get_status(&self) -> Value {
        let dir = self.get_data_dir();
        let mut tracked: Vec<String> = vec![
            "rss_ranking.db".to_string(),
            "secrets.enc".to_string(),
            "rss-dr4s".to_string(),
            "AGENTS.md".to_string(),
            "GEMINI.md".to_string(),
            "CLAUDE.md".to_string(),
        ];
        for &(skill_slug, _) in EMBEDDED_SKILLS {
            tracked.push(format!(".agents/skills/{skill_slug}/SKILL.md"));
        }

        let skills_provisioned = dir.join("AGENTS.md").exists()
            && dir.join("rss-dr4s").exists()
            && EMBEDDED_SKILLS.iter().all(|&(slug, _)| {
                dir.join(".agents")
                    .join("skills")
                    .join(slug)
                    .join("SKILL.md")
                    .exists()
            });

        let files: Vec<Value> = tracked
            .iter()
            .map(|rel| {
                let abs = dir.join(rel);
                json!({
                    "rel_path": rel,
                    "abs_path": abs.to_string_lossy(),
                    "exists": abs.exists(),
                })
            })
            .collect();

        let first_run = self.is_first_run.read().map(|g| *g).unwrap_or(false);
        let backups = list_version_backups(&dir);
        let db_path = self.get_db_path();
        let data_dir_exists = dir.is_dir();
        let data_dir_writable = is_directory_writable_non_destructive(&dir);
        let db_exists = db_path.is_file();
        let db_readable = db_exists && std::fs::File::open(&db_path).is_ok();
        let db_writable = db_exists
            && data_dir_writable
            && std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&db_path)
                .is_ok();

        json!({
            "app_version": APP_VERSION,
            "data_dir": dir.to_string_lossy(),
            "data_dir_exists": data_dir_exists,
            "data_dir_writable": data_dir_writable,
            "backups_dir": dir.join("backups").to_string_lossy(),
            "version_backups": backups,
            "db_path": db_path.to_string_lossy(),
            "db_exists": db_exists,
            "db_readable": db_readable,
            "db_writable": db_writable,
            "secrets_path": self.get_secrets_path().to_string_lossy(),
            "cli_wrapper_path": dir.join("rss-dr4s").to_string_lossy(),
            "is_first_run": first_run,
            "skills_provisioned": skills_provisioned,
            "provisioned_files": files,
        })
    }

    pub fn open_in_file_manager(&self) -> Result<(), String> {
        let dir = self.get_data_dir();
        open::that(&dir).map_err(|e| format!("Failed to open folder '{}': {}", dir.display(), e))
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn load_or_default_data_dir(config_file: &Path, first_run: &mut bool) -> PathBuf {
    if config_file.exists() {
        if let Ok(raw) = std::fs::read_to_string(config_file) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(d) = v.get("data_dir").and_then(|x| x.as_str()) {
                    if !d.trim().is_empty() {
                        return expand_tilde(d.trim());
                    }
                }
            }
        }
    }
    *first_run = true;
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("RSS-DecisionRanking4Science")
}

pub fn can_create_or_write_directory(dir: &Path) -> bool {
    if dir.exists() {
        return is_directory_writable_non_destructive(dir);
    }
    let mut anc = dir.parent();
    while let Some(a) = anc {
        let eff = if a.as_os_str().is_empty() {
            Path::new(".")
        } else {
            a
        };
        if eff.exists() {
            return is_directory_writable_non_destructive(eff);
        }
        if a.as_os_str().is_empty() {
            break;
        }
        anc = a.parent();
    }
    is_directory_writable_non_destructive(Path::new("."))
}

fn is_directory_writable_non_destructive(dir: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    if !meta.is_dir() || meta.permissions().readonly() {
        return false;
    }
    let seq = STATUS_PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".rss_dr4s_ws_probe_{}_{}", std::process::id(), seq));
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
}

fn write_bytes_sync(path: &Path, content: &[u8], force_overwrite: bool) -> Result<bool, String> {
    if !force_overwrite {
        if let Ok(existing) = std::fs::read(path) {
            if existing == content {
                return Ok(false);
            }
        }
    }
    std::fs::write(path, content).map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static WS_TEST_COUNTER: AtomicUsize = AtomicUsize::new(1);

    fn temp_ws_test_dir(label: &str) -> PathBuf {
        let n = WS_TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let p = std::env::temp_dir().join(format!(
            "rss_dr4s_ws_mgr_test_{}_{}_{}",
            std::process::id(),
            n,
            label
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn test_ephemeral_cli_and_env_overrides_preserve_persisted_workspace_json() {
        let root = temp_ws_test_dir("preserve_config");
        let config_dir = root.join("config");
        let config_file = config_dir.join("workspace.json");
        let ver_tag = sanitize_version_dir_name(APP_VERSION);
        let ver_config_file = config_dir.join(format!("workspace_{ver_tag}.json"));

        let user_real_dir = root.join("user_real_data");
        let ephemeral_cli_dir = root.join("ephemeral_cli_data");
        let ephemeral_env_dir = root.join("ephemeral_env_data");

        // 1. Fresh config dir: ephemeral overrides MUST NOT create workspace.json
        let fresh_cli = WorkspaceManager::new_with_config_and_env(
            config_dir.clone(),
            Some(ephemeral_cli_dir.clone()),
            None,
        );
        assert_eq!(fresh_cli.get_data_dir(), ephemeral_cli_dir);
        assert!(ephemeral_cli_dir.join("AGENTS.md").exists());
        assert!(!config_file.exists());
        assert!(!ver_config_file.exists());

        let fresh_env = WorkspaceManager::new_with_config_and_env(
            config_dir.clone(),
            None,
            Some(&ephemeral_env_dir.to_string_lossy()),
        );
        assert_eq!(fresh_env.get_data_dir(), ephemeral_env_dir);
        assert!(ephemeral_env_dir.join("AGENTS.md").exists());
        assert!(!config_file.exists());
        assert!(!ver_config_file.exists());

        // 2. Persist user's real data folder into workspace.json (as the desktop UI does)
        std::fs::create_dir_all(&config_dir).unwrap();
        let initial_payload = serde_json::to_string_pretty(&json!({
            "data_dir": user_real_dir.to_string_lossy(),
            "app_version": APP_VERSION,
        }))
        .unwrap();
        std::fs::write(&config_file, &initial_payload).unwrap();

        let normal_mgr = WorkspaceManager::new_with_config_and_env(config_dir.clone(), None, None);
        assert_eq!(normal_mgr.get_data_dir(), user_real_dir);
        assert!(config_file.exists());
        assert!(ver_config_file.exists());
        let saved_before = std::fs::read_to_string(&config_file).unwrap();
        let saved_ver_before = std::fs::read_to_string(&ver_config_file).unwrap();

        // 3. Ephemeral CLI override (`cli_override = Some(...)`) must NOT overwrite workspace.json
        let cli_override_dir2 = root.join("ephemeral_cli_2");
        let cli_mgr = WorkspaceManager::new_with_config_and_env(
            config_dir.clone(),
            Some(cli_override_dir2.clone()),
            Some(&ephemeral_env_dir.to_string_lossy()),
        );
        assert_eq!(cli_mgr.get_data_dir(), cli_override_dir2);
        assert_eq!(std::fs::read_to_string(&config_file).unwrap(), saved_before);
        assert_eq!(
            std::fs::read_to_string(&ver_config_file).unwrap(),
            saved_ver_before
        );

        // 4. Ephemeral env override (`RSS_DR4S_DATA_DIR`) must NOT overwrite workspace.json
        let env_override_dir2 = root.join("ephemeral_env_2");
        let env_mgr = WorkspaceManager::new_with_config_and_env(
            config_dir.clone(),
            None,
            Some(&env_override_dir2.to_string_lossy()),
        );
        assert_eq!(env_mgr.get_data_dir(), env_override_dir2);
        assert_eq!(std::fs::read_to_string(&config_file).unwrap(), saved_before);
        assert_eq!(
            std::fs::read_to_string(&ver_config_file).unwrap(),
            saved_ver_before
        );

        // 5. Blank/whitespace overrides fall back to persisted workspace.json
        let blank_mgr = WorkspaceManager::new_with_config_and_env(
            config_dir.clone(),
            Some(PathBuf::from("   ")),
            Some("  "),
        );
        assert_eq!(blank_mgr.get_data_dir(), user_real_dir);

        // 6. Opening the desktop UI afterwards (no CLI or env override) opens user_real_dir!
        let reopened_ui = WorkspaceManager::new_with_config_and_env(config_dir, None, None);
        assert_eq!(reopened_ui.get_data_dir(), user_real_dir);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn test_workspace_manager_new_reads_env_without_clobbering_xdg_workspace_json() {
        use std::ffi::OsString;
        use std::sync::Mutex;

        static ENV_LOCK: Mutex<()> = Mutex::new(());
        struct EnvGuard {
            prev_xdg: Option<OsString>,
            prev_data_dir: Option<OsString>,
        }
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.prev_xdg {
                    Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
                    None => std::env::remove_var("XDG_CONFIG_HOME"),
                }
                match &self.prev_data_dir {
                    Some(v) => std::env::set_var("RSS_DR4S_DATA_DIR", v),
                    None => std::env::remove_var("RSS_DR4S_DATA_DIR"),
                }
            }
        }

        let _lock = ENV_LOCK.lock().unwrap();
        let _guard = EnvGuard {
            prev_xdg: std::env::var_os("XDG_CONFIG_HOME"),
            prev_data_dir: std::env::var_os("RSS_DR4S_DATA_DIR"),
        };

        let root = temp_ws_test_dir("xdg_env_e2e");
        let xdg_cfg = root.join("xdg_config");
        let real_dir = root.join("real_user_workspace");
        let env_dir = root.join("env_override_workspace");
        let cli_dir = root.join("cli_override_workspace");

        std::env::set_var("XDG_CONFIG_HOME", &xdg_cfg);
        std::env::remove_var("RSS_DR4S_DATA_DIR");

        let app_cfg_dir = xdg_cfg.join("rss-decisionranking4science");
        std::fs::create_dir_all(&app_cfg_dir).unwrap();
        std::fs::write(
            app_cfg_dir.join("workspace.json"),
            serde_json::to_string_pretty(&json!({
                "data_dir": real_dir.to_string_lossy(),
                "app_version": APP_VERSION,
            }))
            .unwrap(),
        )
        .unwrap();

        // Ephemeral RSS_DR4S_DATA_DIR via WorkspaceManager::new(None)
        std::env::set_var("RSS_DR4S_DATA_DIR", &env_dir);
        let mgr_env = WorkspaceManager::new(None);
        assert_eq!(mgr_env.get_data_dir(), env_dir);

        // Ephemeral cli_override via WorkspaceManager::new(Some(...))
        let mgr_cli = WorkspaceManager::new(Some(cli_dir.clone()));
        assert_eq!(mgr_cli.get_data_dir(), cli_dir);

        // Blank/whitespace cli_data_dir in AppState::new falls through to env/workspace.json
        // without creating a literal whitespace directory in CWD
        let state_blank_cli = crate::AppState::new(Some(PathBuf::from("   ")), false).unwrap();
        assert_eq!(state_blank_cli.workspace.get_data_dir(), env_dir);

        // Remove RSS_DR4S_DATA_DIR and launch normally -> still points to real_dir!
        std::env::remove_var("RSS_DR4S_DATA_DIR");
        let mgr_ui = WorkspaceManager::new(None);
        assert_eq!(mgr_ui.get_data_dir(), real_dir);
        let state_blank_ui = crate::AppState::new(Some(PathBuf::from("   ")), false).unwrap();
        assert_eq!(state_blank_ui.workspace.get_data_dir(), real_dir);

        let _ = std::fs::remove_dir_all(&root);
    }
}
