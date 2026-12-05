use crate::config_toml::{
    apply_toml_import, export_to_toml_with_counts, preview_toml_import, ImportApplyOptions,
};
use crate::database::{Database, DEFAULT_ARCHIVE_RETENTION_DAYS};
use crate::jev_client::{
    get_provider_spec, list_providers_json, normalize_wire_format, resolve_active_provider_config,
};
use crate::password_popup::{
    unlock_crypto_interactively, PasswordPrompter, SANDBOX_REFRESH_HANDOFF_HINT,
};
use crate::skills_provisioner::{expand_tilde, WorkspaceManager};
use crate::text_query::is_jev_query_type;
use crate::AppState;
use clap::{Args, Parser, Subcommand};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct EntryListOptions {
    pub status: String,
    pub ranking: Option<String>,
    pub feed_ids: Option<Vec<i64>>,
    pub search: Option<String>,
    pub min_score: Option<f64>,
    pub min_relevance: Option<f64>,
    pub scored_only: bool,
    pub unscored_only: bool,
    pub offset: usize,
    pub limit: Option<usize>,
    pub include_snapshots: bool,
}

impl Default for EntryListOptions {
    fn default() -> Self {
        Self {
            status: "active".to_string(),
            ranking: None,
            feed_ids: None,
            search: None,
            min_score: None,
            min_relevance: None,
            scored_only: false,
            unscored_only: false,
            offset: 0,
            limit: None,
            include_snapshots: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ArchiveRequest {
    pub ids: Vec<String>,
    pub all: bool,
    pub except: Vec<String>,
    pub below_score: Option<f64>,
    pub below_relevance: Option<f64>,
    pub ranking: Option<String>,
    pub feed_id: Option<i64>,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RefreshCliOptions {
    pub feed_id: Option<i64>,
    pub new_only: bool,
    pub score_only: bool,
    pub skip_scoring: bool,
    pub password_stdin: Option<String>,
    pub no_popup: bool,
    pub list_options: EntryListOptions,
}

pub const DEFAULT_DELEGATE_BASE_URL: &str = "http://127.0.0.1:8765";

pub struct AgentAPI {
    pub state: AppState,
    pub db: Database,
    pub workspace: WorkspaceManager,
    pub delegate_base_url: Option<String>,
}

impl AgentAPI {
    pub fn new(data_dir: Option<PathBuf>, seed_defaults: bool) -> Result<Self, String> {
        let state = AppState::new(data_dir, seed_defaults)?;
        Ok(Self::from_state(state))
    }

    pub fn new_readonly_tolerant(
        data_dir: Option<PathBuf>,
        seed_defaults: bool,
    ) -> Result<Self, String> {
        let state = AppState::new_readonly_tolerant(data_dir, seed_defaults)?;
        Ok(Self::from_state(state))
    }

    pub fn from_state(state: AppState) -> Self {
        let db = state.db.clone();
        let workspace = state.workspace.clone();
        Self {
            state,
            db,
            workspace,
            delegate_base_url: Some(DEFAULT_DELEGATE_BASE_URL.to_string()),
        }
    }

    pub fn list_feeds(&self) -> Result<Vec<Value>, String> {
        self.db.list_feeds()
    }

    pub async fn test_feed(&self, url: &str, max_entries: usize) -> Result<Value, String> {
        self.test_feed_with_options(url, max_entries, true).await
    }

    pub async fn test_feed_with_options(
        &self,
        url: &str,
        max_entries: usize,
        enrich_abstracts: bool,
    ) -> Result<Value, String> {
        self.state
            .preview_feed(url, None, None, max_entries, enrich_abstracts)
            .await
    }

    pub async fn upsert_feed(
        &self,
        url: &str,
        title: Option<&str>,
        category: Option<&str>,
        tags: Option<&[String]>,
        enabled: Option<bool>,
        validate_first: bool,
    ) -> Result<Value, String> {
        let mut resolved_title = title.unwrap_or("").trim().to_string();
        let mut preview_info: Option<Value> = None;

        if validate_first || resolved_title.is_empty() {
            let p = self.test_feed_with_options(url, 5, false).await?;
            if resolved_title.is_empty() {
                resolved_title = p
                    .get("feed_title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(url.trim())
                    .to_string();
            }
            preview_info = Some(p);
        }

        let feed = self
            .db
            .upsert_feed(&resolved_title, url, category, tags, enabled)?;

        let mut res = json!({ "feed": feed });
        if let Some(p) = preview_info {
            let sample_titles: Vec<String> = p
                .get("entries")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .take(3)
                        .filter_map(|e| {
                            e.get("title")
                                .and_then(|t| t.as_str())
                                .map(|s| s.to_string())
                        })
                        .collect()
                })
                .unwrap_or_default();
            res["validation"] = json!({
                "detected_title": p.get("feed_title").cloned().unwrap_or(Value::Null),
                "entry_count": p.get("entry_count").cloned().unwrap_or(Value::Null),
                "sample_titles": sample_titles,
            });
        }
        Ok(res)
    }

    pub fn remove_feed(&self, feed_id: Option<i64>, url: Option<&str>) -> Result<Value, String> {
        if let Some(fid) = feed_id {
            let deleted = self.db.delete_feed(fid)?;
            return Ok(json!({ "deleted": deleted, "feed_id": fid }));
        }
        if let Some(u) = url {
            if !u.trim().is_empty() {
                let deleted = self.db.delete_feed_by_url(u)?;
                return Ok(json!({ "deleted": deleted, "url": u }));
            }
        }
        Err("Provide either feed_id or url to remove a feed.".to_string())
    }

    pub fn list_queries(&self) -> Result<Vec<Value>, String> {
        self.db.list_queries(false)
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
        let query = self.db.upsert_query(
            name,
            query_type,
            instructions,
            criteria,
            weight,
            enabled,
            query_id,
        )?;
        let top_entries = self.list_entries("active", None, None, 5)?;
        let preview: Vec<Value> = top_entries
            .into_iter()
            .map(|e| {
                json!({
                    "id": e.get("id").cloned().unwrap_or(Value::Null),
                    "title": e.get("title").cloned().unwrap_or(Value::Null),
                    "weighted_score": e.get("weighted_score").cloned().unwrap_or(Value::Null),
                    "relevance_pct": e.get("relevance_pct").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        Ok(json!({
            "query": query,
            "top_active_entries_preview": preview,
        }))
    }

    pub fn remove_query(&self, query_id: Option<i64>, name: Option<&str>) -> Result<Value, String> {
        if let Some(qid) = query_id {
            let deleted = self.db.delete_query(qid)?;
            return Ok(json!({ "deleted": deleted, "query_id": qid }));
        }
        if let Some(n) = name {
            if !n.trim().is_empty() {
                let deleted = self.db.delete_query_by_name(n)?;
                return Ok(json!({ "deleted": deleted, "name": n }));
            }
        }
        Err("Provide either query_id or name to remove a query.".to_string())
    }

    pub fn list_entries(
        &self,
        status: &str,
        feed_id: Option<i64>,
        search: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        self.list_entries_for_ranking(status, feed_id, search, None, limit)
    }

    pub fn list_entries_for_ranking(
        &self,
        status: &str,
        feed_id: Option<i64>,
        search: Option<&str>,
        ranking: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        let spec = self.db.resolve_ranking_spec(ranking)?;
        let slice = feed_id.as_ref().map(std::slice::from_ref);
        let entries = self.db.list_entries_with_ranking_opts(
            status,
            slice,
            search,
            spec.ranking_id,
            None,
            spec.force_all,
        )?;
        let cap = limit.max(1);
        Ok(entries.into_iter().take(cap).collect())
    }

    pub fn retrieve_ranked_bundle(&self, opts: &EntryListOptions) -> Result<Value, String> {
        let status = opts.status.trim().to_lowercase();
        if status != "active" && status != "archived" {
            return Err("Invalid status: expected 'active' or 'archived'.".to_string());
        }
        if opts.scored_only && opts.unscored_only {
            return Err("Cannot combine --scored-only and --unscored-only.".to_string());
        }
        if status == "archived" {
            let _ = self
                .db
                .prune_old_archived_entries(DEFAULT_ARCHIVE_RETENTION_DAYS, None);
        }

        let spec = self.db.resolve_ranking_spec(opts.ranking.as_deref())?;
        let raw_entries = self.db.list_entries_with_ranking_opts(
            &status,
            opts.feed_ids.as_deref(),
            opts.search.as_deref(),
            spec.ranking_id,
            None,
            spec.force_all,
        )?;

        let mut ranked_filtered: Vec<Value> = Vec::with_capacity(raw_entries.len());
        for (idx, raw) in raw_entries.into_iter().enumerate() {
            let rank = idx + 1;
            let is_scored = raw["is_scored"].as_bool().unwrap_or(false);
            let w_score = raw["weighted_score"].as_f64().unwrap_or(0.0);
            let rel_pct = raw["relevance_pct"].as_f64().unwrap_or(0.0);

            if opts.scored_only && !is_scored {
                continue;
            }
            if opts.unscored_only && is_scored {
                continue;
            }
            if let Some(min_s) = opts.min_score {
                if !is_scored || w_score < min_s {
                    continue;
                }
            }
            if let Some(min_r) = opts.min_relevance {
                if !is_scored || rel_pct < min_r {
                    continue;
                }
            }

            ranked_filtered.push(shape_entry_for_agent(raw, rank, opts.include_snapshots));
        }

        let total_matching = ranked_filtered.len();
        let iter = ranked_filtered.into_iter().skip(opts.offset);
        let page_entries: Vec<Value> = match opts.limit {
            Some(lim) => iter.take(lim).collect(),
            None => iter.collect(),
        };
        let counts = self.db.get_counts()?;

        Ok(json!({
            "status": status,
            "ranking": spec.meta,
            "available_rankings": spec.available_rankings,
            "total_matching": total_matching,
            "returned_count": page_entries.len(),
            "offset": opts.offset,
            "counts": counts,
            "entries": page_entries,
        }))
    }

    pub fn get_entries_by_refs(
        &self,
        refs: &[String],
        ranking: Option<&str>,
        include_snapshots: bool,
    ) -> Result<Value, String> {
        let resolved = self.db.resolve_entry_identifiers(refs, None)?;
        if resolved.matched_ids.is_empty() {
            return Err(format!(
                "No entries found matching identifier(s): {:?}.",
                resolved.not_found
            ));
        }
        let spec = self.db.resolve_ranking_spec(ranking)?;
        let active_all = self.db.list_entries_with_ranking_opts(
            "active",
            None,
            None,
            spec.ranking_id,
            None,
            spec.force_all,
        )?;
        let archived_all = self
            .db
            .list_entries_with_ranking_opts("archived", None, None, None, None, true)?;

        let mut by_id: HashMap<i64, (usize, Value)> = HashMap::new();
        for (idx, e) in active_all.into_iter().enumerate() {
            if let Some(id) = e["id"].as_i64() {
                by_id.insert(id, (idx + 1, e));
            }
        }
        for (idx, e) in archived_all.into_iter().enumerate() {
            if let Some(id) = e["id"].as_i64() {
                by_id.entry(id).or_insert((idx + 1, e));
            }
        }

        let mut out_entries = Vec::with_capacity(resolved.matched_ids.len());
        for eid in &resolved.matched_ids {
            if let Some((rk, raw)) = by_id.remove(eid) {
                out_entries.push(shape_entry_for_agent(raw, rk, include_snapshots));
            }
        }
        let counts = self.db.get_counts()?;
        Ok(json!({
            "status": "mixed",
            "ranking": spec.meta,
            "available_rankings": spec.available_rankings,
            "total_matching": out_entries.len(),
            "returned_count": out_entries.len(),
            "offset": 0,
            "not_found": resolved.not_found,
            "counts": counts,
            "entries": out_entries,
        }))
    }

    pub fn archive_entries(&self, req: &ArchiveRequest) -> Result<Value, String> {
        let has_explicit_ids = !req.ids.is_empty();
        let has_bulk_mode = req.all || req.below_score.is_some() || req.below_relevance.is_some();

        if has_explicit_ids && has_bulk_mode {
            return Err(
                "Use either --ids <ID...> for specific items OR --all / --below-score / --below-relevance (optionally with --except <ID...>), not both."
                    .to_string(),
            );
        }
        if !has_explicit_ids && !has_bulk_mode {
            return Err(
                "Specify --ids <ID...> to archive specific items, --all (optionally with --except <ID...>) to archive all active items, or --below-score / --below-relevance."
                    .to_string(),
            );
        }

        if has_explicit_ids {
            if !req.except.is_empty() {
                return Err("--except is only used with --all or threshold archiving.".to_string());
            }
            let resolved = self.db.resolve_entry_identifiers(&req.ids, None)?;
            if resolved.matched_ids.is_empty() {
                return Err(format!(
                    "No entries found matching identifier(s): {:?}. Run `./rss-dr4s entries list` to check item IDs.",
                    resolved.not_found
                ));
            }

            let mut to_archive_ids = Vec::new();
            let mut to_archive_summaries = Vec::new();
            let mut already_archived_ids = Vec::new();

            for entry in &resolved.matched_entries {
                let eid = entry["id"].as_i64().unwrap_or(0);
                if entry["status"].as_str() == Some("archived") {
                    already_archived_ids.push(eid);
                } else if eid > 0 {
                    to_archive_ids.push(eid);
                    to_archive_summaries.push(json!({
                        "id": eid,
                        "entry_uid": entry["entry_uid"],
                        "title": entry["title"],
                    }));
                }
            }

            if req.dry_run {
                let counts = self.db.get_counts()?;
                return Ok(json!({
                    "dry_run": true,
                    "would_archive_count": to_archive_ids.len(),
                    "would_archive_ids": to_archive_ids,
                    "would_archive_entries": to_archive_summaries,
                    "already_archived_ids": already_archived_ids,
                    "not_found": resolved.not_found,
                    "counts": counts,
                }));
            }

            let (archived_count, counts) =
                self.db.archive_entries_bulk_with_counts(&to_archive_ids)?;
            return Ok(json!({
                "archived_count": archived_count,
                "archived_ids": to_archive_ids,
                "archived_entries": to_archive_summaries,
                "already_archived_ids": already_archived_ids,
                "not_found": resolved.not_found,
                "kept_active_count": counts["active_entries"],
                "counts": counts,
            }));
        }

        // Bulk mode (`--all`, `--below-score`, `--below-relevance`, with optional `--except` and `--feed-id`)
        let mut except_ids_set = HashSet::new();
        if !req.except.is_empty() {
            let resolved_except = self.db.resolve_entry_identifiers(&req.except, None)?;
            if !resolved_except.not_found.is_empty() {
                return Err(format!(
                    "Refusing to bulk-archive because --except identifier(s) were not found: {:?}. Verify IDs with `./rss-dr4s entries list`.",
                    resolved_except.not_found
                ));
            }
            for id in resolved_except.matched_ids {
                except_ids_set.insert(id);
            }
        }

        let spec = self.db.resolve_ranking_spec(req.ranking.as_deref())?;
        let feed_slice = req.feed_id.as_ref().map(std::slice::from_ref);
        let active_entries = self.db.list_entries_with_ranking_opts(
            "active",
            feed_slice,
            None,
            spec.ranking_id,
            None,
            spec.force_all,
        )?;

        let mut to_archive_ids = Vec::new();
        let mut to_archive_summaries = Vec::new();

        for entry in &active_entries {
            let eid = entry["id"].as_i64().unwrap_or(0);
            if eid <= 0 || except_ids_set.contains(&eid) {
                continue;
            }
            let is_scored = entry["is_scored"].as_bool().unwrap_or(false);
            let w_score = entry["weighted_score"].as_f64().unwrap_or(0.0);
            let rel_pct = entry["relevance_pct"].as_f64().unwrap_or(0.0);

            if let Some(th_score) = req.below_score {
                if !is_scored || w_score >= th_score {
                    continue;
                }
            }
            if let Some(th_rel) = req.below_relevance {
                if !is_scored || rel_pct >= th_rel {
                    continue;
                }
            }

            to_archive_ids.push(eid);
            to_archive_summaries.push(json!({
                "id": eid,
                "entry_uid": entry["entry_uid"],
                "title": entry["title"],
                "weighted_score": w_score,
                "relevance_pct": rel_pct,
            }));
        }

        if req.dry_run {
            let counts = self.db.get_counts()?;
            let current_active = counts["active_entries"].as_i64().unwrap_or(0);
            return Ok(json!({
                "dry_run": true,
                "ranking": spec.meta["name"],
                "would_archive_count": to_archive_ids.len(),
                "would_archive_ids": to_archive_ids,
                "would_archive_entries": to_archive_summaries,
                "would_keep_active_count": (current_active - to_archive_ids.len() as i64).max(0),
                "counts": counts,
            }));
        }

        let (archived_count, counts) = self.db.archive_entries_bulk_with_counts(&to_archive_ids)?;
        Ok(json!({
            "ranking": spec.meta["name"],
            "archived_count": archived_count,
            "archived_ids": to_archive_ids,
            "archived_entries": to_archive_summaries,
            "kept_active_count": counts["active_entries"],
            "counts": counts,
        }))
    }

    pub fn unarchive_entries(&self, raw_ids: &[String]) -> Result<Value, String> {
        let resolved = self.db.resolve_entry_identifiers(raw_ids, None)?;
        if resolved.matched_ids.is_empty() {
            return Err(format!(
                "No entries found matching identifier(s): {:?}.",
                resolved.not_found
            ));
        }

        let mut to_restore_ids = Vec::new();
        let mut to_restore_summaries = Vec::new();
        let mut already_active_ids = Vec::new();

        for entry in &resolved.matched_entries {
            let eid = entry["id"].as_i64().unwrap_or(0);
            if entry["status"].as_str() == Some("active") {
                already_active_ids.push(eid);
            } else if eid > 0 {
                to_restore_ids.push(eid);
                to_restore_summaries.push(json!({
                    "id": eid,
                    "entry_uid": entry["entry_uid"],
                    "title": entry["title"],
                }));
            }
        }

        let (unarchived_count, counts) = self
            .db
            .unarchive_entries_bulk_with_counts(&to_restore_ids)?;
        Ok(json!({
            "unarchived_count": unarchived_count,
            "unarchived_ids": to_restore_ids,
            "unarchived_entries": to_restore_summaries,
            "already_active_ids": already_active_ids,
            "not_found": resolved.not_found,
            "counts": counts,
        }))
    }

    pub async fn refresh_and_rank(
        &self,
        opts: &RefreshCliOptions,
        custom_prompter: Option<&PasswordPrompter>,
    ) -> Result<Value, String> {
        // 1. Validate target ranking upfront BEFORE prompting for any password or making network requests
        let _ = self
            .db
            .resolve_ranking_spec(opts.list_options.ranking.as_deref())?;

        let evaluate_unscored_active = !opts.new_only || opts.score_only;

        let matching_feeds = if opts.score_only {
            0usize
        } else {
            let all_feeds = self.db.list_feeds()?;
            if let Some(fid) = opts.feed_id {
                let found = all_feeds
                    .into_iter()
                    .filter(|f| f.get("id").and_then(|v| v.as_i64()) == Some(fid))
                    .count();
                if found == 0 {
                    return Err(format!(
                        "Feed ID {} not found. Run `./rss-dr4s feeds list` to check configured feed IDs.",
                        fid
                    ));
                }
                found
            } else {
                all_feeds
                    .into_iter()
                    .filter(|f| f.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false))
                    .count()
            }
        };

        let settings = self.db.get_settings()?;
        let provider_cfg = resolve_active_provider_config(&settings);
        let enabled_queries = self.db.list_queries(true)?;
        let enabled_jev_ids: Vec<i64> = enabled_queries
            .iter()
            .filter(|q| {
                q.get("query_type")
                    .and_then(|v| v.as_str())
                    .map(is_jev_query_type)
                    .unwrap_or(false)
            })
            .filter_map(|q| q.get("id").and_then(|v| v.as_i64()))
            .collect();
        let enabled_text_ids: Vec<i64> = enabled_queries
            .iter()
            .filter(|q| {
                q.get("query_type")
                    .and_then(|v| v.as_str())
                    .map(crate::text_query::is_text_query_type)
                    .unwrap_or(false)
            })
            .filter_map(|q| q.get("id").and_then(|v| v.as_i64()))
            .collect();

        let unscored_jev_count = if evaluate_unscored_active && !enabled_jev_ids.is_empty() {
            self.db.get_unscored_active_entries(&enabled_jev_ids)?.len()
        } else {
            0
        };
        let unscored_text_count = if evaluate_unscored_active && !enabled_text_ids.is_empty() {
            self.db
                .get_unscored_active_entries(&enabled_text_ids)?
                .len()
        } else {
            0
        };
        let legacy_enrichment_candidates = if matching_feeds == 0 {
            let legacy_active = self.db.get_entries_for_abstract_enrichment(
                "active",
                opts.feed_id,
                Some(crate::database::CURRENT_ENRICHER_VERSION),
            )?;
            crate::abstract_enricher::count_entries_needing_enrichment(
                &legacy_active,
                &self.state.enricher_endpoints,
            )
        } else {
            0
        };

        if !opts.score_only
            && matching_feeds == 0
            && unscored_jev_count == 0
            && unscored_text_count == 0
            && legacy_enrichment_candidates == 0
        {
            return Err("No enabled RSS feeds to update.".to_string());
        }

        let will_need_jev_scoring = !enabled_jev_ids.is_empty()
            && (matching_feeds > 0 || unscored_jev_count > 0 || legacy_enrichment_candidates > 0);
        let needs_key = !opts.skip_scoring && will_need_jev_scoring && provider_cfg.requires_key;

        // 2. If the desktop app is open on 127.0.0.1:8765 for this exact DB and already unlocked,
        //    delegate to it so we don't ask for the password twice or collide with an active UI refresh.
        let mut delegated_refresh_summary: Option<Value> = None;
        if let Some(ref base_url) = self.delegate_base_url {
            if let Some(summary) = self
                .try_delegate_refresh_to_open_app(
                    base_url,
                    opts.feed_id,
                    evaluate_unscored_active,
                    opts.score_only,
                    opts.skip_scoring,
                    needs_key,
                )
                .await?
            {
                delegated_refresh_summary = Some(summary);
            }
        }

        let mut refresh_summary = match delegated_refresh_summary {
            Some(s) => s,
            None => {
                if needs_key {
                    unlock_crypto_interactively(
                        &self.state.crypto,
                        &provider_cfg.provider_name,
                        &provider_cfg.model,
                        opts.password_stdin.as_deref(),
                        opts.no_popup,
                        custom_prompter,
                    )?;
                }
                let res = self
                    .state
                    .refresh_feeds(
                        opts.feed_id,
                        evaluate_unscored_active,
                        opts.score_only,
                        opts.skip_scoring,
                    )
                    .await;
                self.state.crypto.lock();
                res.map_err(|(_code, msg)| msg)?
            }
        };

        if let Some(network_err) = detect_all_feeds_network_failure(&refresh_summary) {
            return Err(network_err);
        }
        if let Some(feeds_failed) = all_feeds_failed_with_network_errors(&refresh_summary) {
            if let Some(obj) = refresh_summary.as_object_mut() {
                obj.insert(
                    "network_warning".to_string(),
                    json!(format!(
                        "All {feeds_failed} feed(s) failed due to network/DNS errors; do NOT report 0 new papers. {SANDBOX_REFRESH_HANDOFF_HINT}"
                    )),
                );
            }
        }

        let mut bundle = self.retrieve_ranked_bundle(&opts.list_options)?;
        if let Some(obj) = bundle.as_object_mut() {
            obj.insert("refresh".to_string(), refresh_summary);
        }
        Ok(bundle)
    }

    async fn try_delegate_refresh_to_open_app(
        &self,
        base_url: &str,
        feed_id: Option<i64>,
        evaluate_unscored_active: bool,
        skip_fetching: bool,
        skip_scoring: bool,
        needs_key: bool,
    ) -> Result<Option<Value>, String> {
        let base = base_url.trim_end_matches('/');
        if base.is_empty() {
            return Ok(None);
        }

        let probe_client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(150))
            .timeout(Duration::from_millis(400))
            .build()
            .map_err(|e| e.to_string())?;

        let Ok(ws_resp) = probe_client
            .get(format!("{base}/api/workspace"))
            .send()
            .await
        else {
            return Ok(None);
        };
        if !ws_resp.status().is_success() {
            return Ok(None);
        }
        let Ok(ws_json) = ws_resp.json::<Value>().await else {
            return Ok(None);
        };
        let remote_db_str = ws_json
            .get("db_path")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !same_path(Path::new(remote_db_str), &self.db.get_db_path()) {
            return Ok(None);
        }

        // Check if an update is already running in the open desktop window
        if let Ok(prog_resp) = probe_client
            .get(format!("{base}/api/feeds/refresh/progress"))
            .send()
            .await
        {
            if let Ok(prog_json) = prog_resp.json::<Value>().await {
                if prog_json.get("active").and_then(|v| v.as_bool()) == Some(true) {
                    return Err(
                        "A feed refresh is currently in progress in the open desktop application. Wait for it to finish, then run `entries list`."
                            .to_string(),
                    );
                }
            }
        }

        if needs_key {
            let Ok(auth_resp) = probe_client
                .get(format!("{base}/api/auth/status"))
                .send()
                .await
            else {
                return Ok(None);
            };
            let Ok(auth_json) = auth_resp.json::<Value>().await else {
                return Ok(None);
            };
            if auth_json.get("is_unlocked").and_then(|v| v.as_bool()) != Some(true) {
                // Desktop app is locked — fall back to local CLI password popup so we unlock only ephemerally
                return Ok(None);
            }
        }

        let long_client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| e.to_string())?;

        let refresh_resp = long_client
            .post(format!("{base}/api/feeds/refresh"))
            .json(&json!({
                "feed_id": feed_id,
                "evaluate_unscored_active": evaluate_unscored_active,
                "skip_fetching": skip_fetching,
                "skip_scoring": skip_scoring,
            }))
            .send()
            .await
            .map_err(|e| format!("Failed communicating with running desktop instance: {e}"))?;

        let status_code = refresh_resp.status();
        let body_json: Value = refresh_resp.json().await.unwrap_or_else(|_| json!({}));
        if !status_code.is_success() {
            let detail = body_json
                .get("detail")
                .and_then(|v| v.as_str())
                .unwrap_or("Refresh failed in running desktop instance.");
            return Err(detail.to_string());
        }
        Ok(Some(body_json))
    }

    pub fn get_default_ranking(&self) -> Result<Value, String> {
        self.db.get_default_ranking()
    }

    pub fn list_rankings(&self) -> Result<Vec<Value>, String> {
        self.db.list_rankings()
    }

    fn resolve_query_refs(
        &self,
        queries: &[String],
        ranking_label: &str,
    ) -> Result<Vec<i64>, String> {
        let all_queries = self.db.list_queries(false)?;
        let mut resolved_ids = Vec::new();
        for q_ref in queries {
            let trimmed = q_ref.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(qid) = trimmed.parse::<i64>() {
                if all_queries
                    .iter()
                    .any(|q| q.get("id").and_then(|v| v.as_i64()) == Some(qid))
                {
                    resolved_ids.push(qid);
                    continue;
                }
            }
            if let Some(found) = all_queries.iter().find(|q| {
                q.get("name")
                    .and_then(|v| v.as_str())
                    .map(|n| n.eq_ignore_ascii_case(trimmed))
                    .unwrap_or(false)
            }) {
                if let Some(qid) = found.get("id").and_then(|v| v.as_i64()) {
                    resolved_ids.push(qid);
                    continue;
                }
            }
            return Err(format!(
                "Query '{}' not found when configuring ranking '{}'.",
                trimmed, ranking_label
            ));
        }
        Ok(resolved_ids)
    }

    pub fn upsert_ranking(
        &self,
        name: &str,
        queries: &[String],
        ranking_id: Option<i64>,
    ) -> Result<Value, String> {
        let resolved_ids = self.resolve_query_refs(queries, name)?;
        let rk = self
            .db
            .upsert_ranking(Some(name), Some(&resolved_ids), ranking_id)?;
        Ok(json!({ "ranking": rk }))
    }

    pub fn set_ranking_cli(
        &self,
        is_default: bool,
        ranking_id: Option<i64>,
        name: Option<&str>,
        new_name: Option<&str>,
        queries: Option<&[String]>,
        all_queries: bool,
    ) -> Result<Value, String> {
        let def_rk = self.db.get_default_ranking()?;
        let def_name = def_rk["name"].as_str().unwrap_or("Default Ranking");
        let label = new_name.or(name).unwrap_or(def_name);

        let resolved_ids_opt = match queries {
            Some(qs) => Some(self.resolve_query_refs(qs, label)?),
            None => None,
        };

        let targets_default = is_default
            || (ranking_id.is_none()
                && name
                    .map(|n| n.trim().eq_ignore_ascii_case(def_name))
                    .unwrap_or(false));

        if targets_default {
            let target_name = new_name.or(name);
            let use_all = if all_queries {
                Some(true)
            } else if resolved_ids_opt.is_some() {
                Some(false)
            } else {
                None
            };
            let rk = self.db.update_default_ranking(
                target_name,
                resolved_ids_opt.as_deref(),
                use_all,
            )?;
            return Ok(json!({ "ranking": rk, "default_ranking": rk }));
        }

        let mut target_id = ranking_id;
        if target_id.is_none() {
            if let Some(n) = name {
                if let Some(ex) = self.db.get_ranking_by_name(n)? {
                    target_id = ex.get("id").and_then(|v| v.as_i64());
                }
            }
        }
        let final_qids = if all_queries {
            let all_qs = self.db.list_queries(false)?;
            Some(
                all_qs
                    .iter()
                    .filter_map(|q| q.get("id").and_then(|v| v.as_i64()))
                    .collect::<Vec<i64>>(),
            )
        } else {
            resolved_ids_opt
        };
        let effective_name = new_name.or(name);
        let rk = self
            .db
            .upsert_ranking(effective_name, final_qids.as_deref(), target_id)?;
        Ok(json!({ "ranking": rk }))
    }

    pub fn remove_ranking(
        &self,
        ranking_id: Option<i64>,
        name: Option<&str>,
    ) -> Result<Value, String> {
        if let Some(rid) = ranking_id {
            let deleted = self.db.delete_ranking(rid)?;
            return Ok(json!({ "deleted": deleted, "ranking_id": rid }));
        }
        if let Some(n) = name {
            let trimmed = n.trim();
            if !trimmed.is_empty() {
                let def_rk = self.db.get_default_ranking()?;
                let def_name = def_rk["name"].as_str().unwrap_or("Default Ranking");
                if trimmed.eq_ignore_ascii_case("default") || trimmed.eq_ignore_ascii_case(def_name)
                {
                    let promoted = self.db.delete_default_ranking_promote_next()?;
                    return Ok(json!({
                        "deleted": true,
                        "promoted_default_ranking": promoted,
                    }));
                }
                let deleted = self.db.delete_ranking_by_name(trimmed)?;
                return Ok(json!({ "deleted": deleted, "name": trimmed }));
            }
        }
        Err("Provide either --id or --name to remove a ranking.".to_string())
    }

    pub fn reset_all_entries(&self) -> Result<Value, String> {
        let deleted_count = self.db.reset_all_entries()?;
        let counts = self.db.get_counts()?;
        Ok(json!({
            "deleted_count": deleted_count,
            "counts": counts,
        }))
    }

    pub async fn enrich_stored_entries(
        &self,
        status: &str,
        feed_id: Option<i64>,
    ) -> Result<Value, String> {
        self.state.enrich_stored_entries(status, feed_id).await
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn shape_entry_for_agent(raw: Value, rank: usize, include_snapshots: bool) -> Value {
    if include_snapshots {
        let mut m = Map::new();
        m.insert("rank".to_string(), json!(rank));
        if let Some(obj) = raw.as_object() {
            for (k, v) in obj {
                m.insert(k.clone(), v.clone());
            }
        }
        return Value::Object(m);
    }

    let compact_scores: Vec<Value> = raw
        .get("query_scores")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|qs| {
                    let modified = qs["query_modified_since_run"].as_bool().unwrap_or(false);
                    let deleted = qs["query_deleted_since_run"].as_bool().unwrap_or(false);
                    let mut sm = Map::new();
                    sm.insert("query_id".to_string(), qs["query_id"].clone());
                    sm.insert("query_name".to_string(), qs["query_name"].clone());
                    sm.insert("query_type".to_string(), qs["query_type"].clone());
                    sm.insert("weight".to_string(), qs["weight"].clone());
                    sm.insert("enabled".to_string(), qs["enabled"].clone());
                    sm.insert(
                        "normalized_score".to_string(),
                        qs["normalized_score"].clone(),
                    );
                    sm.insert(
                        "weighted_contribution".to_string(),
                        qs["weighted_contribution"].clone(),
                    );
                    if !qs["confidence"].is_null() {
                        sm.insert("confidence".to_string(), qs["confidence"].clone());
                    }
                    sm.insert(
                        "raw_outcome_text".to_string(),
                        qs["raw_outcome_text"].clone(),
                    );
                    if modified {
                        sm.insert("query_modified_since_run".to_string(), json!(true));
                    }
                    if deleted {
                        sm.insert("query_deleted_since_run".to_string(), json!(true));
                    }
                    if (modified || deleted) && !qs["query_snapshot"].is_null() {
                        sm.insert("query_snapshot".to_string(), qs["query_snapshot"].clone());
                    }
                    Value::Object(sm)
                })
                .collect()
        })
        .unwrap_or_default();

    let mut m = Map::new();
    m.insert("rank".to_string(), json!(rank));
    m.insert("id".to_string(), raw["id"].clone());
    m.insert("entry_uid".to_string(), raw["entry_uid"].clone());
    m.insert("title".to_string(), raw["title"].clone());
    m.insert("authors".to_string(), raw["authors"].clone());
    m.insert("journal_title".to_string(), raw["journal_title"].clone());
    m.insert("feed_id".to_string(), raw["feed_id"].clone());
    m.insert("published_at".to_string(), raw["published_at"].clone());
    m.insert("link".to_string(), raw["link"].clone());
    m.insert("summary".to_string(), raw["summary"].clone());
    m.insert("status".to_string(), raw["status"].clone());
    if !raw["archived_at"].is_null() {
        m.insert("archived_at".to_string(), raw["archived_at"].clone());
    }
    if !raw["evaluated_at"].is_null() {
        m.insert("evaluated_at".to_string(), raw["evaluated_at"].clone());
    }
    m.insert("created_at".to_string(), raw["created_at"].clone());
    m.insert("is_scored".to_string(), raw["is_scored"].clone());
    m.insert("weighted_score".to_string(), raw["weighted_score"].clone());
    m.insert(
        "max_possible_score".to_string(),
        raw["max_possible_score"].clone(),
    );
    m.insert("relevance_pct".to_string(), raw["relevance_pct"].clone());
    m.insert("query_scores".to_string(), Value::Array(compact_scores));
    Value::Object(m)
}

fn fmt_signed(v: f64) -> String {
    if v == 0.0 {
        "0".to_string()
    } else if v > 0.0 {
        format!("+{v}")
    } else {
        format!("{v}")
    }
}

pub fn format_agent_bundle_as_markdown(bundle: &Value, refresh_override: Option<&Value>) -> String {
    let mut out = String::with_capacity(4096);
    let rk_name = bundle["ranking"]["name"]
        .as_str()
        .unwrap_or("Default Ranking");
    let rk_id = match &bundle["ranking"]["id"] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => "default".to_string(),
    };
    let status = bundle["status"].as_str().unwrap_or("active");
    let returned = bundle["returned_count"].as_u64().unwrap_or(0);
    let total_matching = bundle["total_matching"].as_u64().unwrap_or(0);
    let active_c = bundle["counts"]["active_entries"].as_i64().unwrap_or(0);
    let arch_c = bundle["counts"]["archived_entries"].as_i64().unwrap_or(0);

    out.push_str(&format!(
        "# Ranked Papers — {rk_name} ({returned} of {total_matching} {status}; {active_c} active, {arch_c} archived)\n"
    ));

    if let Some(rf) = refresh_override.or_else(|| bundle.get("refresh")) {
        let feeds_fetched = rf["feeds_fetched"].as_u64().unwrap_or(0);
        let new_ins = rf["newly_inserted"].as_u64().unwrap_or(0);
        let abs_enr = rf["abstracts_enriched"].as_u64().unwrap_or(0);
        let eval_c = rf["entries_evaluated"].as_u64().unwrap_or(0);
        let skipped = rf["skipped_known"].as_u64().unwrap_or(0);
        out.push_str(&format!(
            "- **Refresh Summary:** {feeds_fetched} feed(s) checked · +{new_ins} new paper(s) ({skipped} already known) · {abs_enr} abstract(s) enriched · {eval_c} paper(s) evaluated\n"
        ));
        if let Some(ferrs) = rf["feed_errors"].as_array() {
            for fe in ferrs {
                out.push_str(&format!(
                    "- **Feed Warning (`{}`):** {}\n",
                    fe["title"].as_str().unwrap_or("feed"),
                    fe["error"].as_str().unwrap_or("unknown error")
                ));
            }
            if let Some(warning) = rf["network_warning"].as_str() {
                out.push_str(&format!("- **Network/Sandbox Warning:** {warning}\n"));
            } else if let Some(feeds_failed) = all_feeds_failed_with_network_errors(rf) {
                out.push_str(&format!(
                    "- **Network/Sandbox Warning:** All {feeds_failed} feed(s) failed due to network/DNS errors; do NOT report 0 new papers. {SANDBOX_REFRESH_HANDOFF_HINT}\n"
                ));
            }
        }
        if let Some(eerrs) = rf["evaluation_errors"].as_array() {
            for ee in eerrs {
                out.push_str(&format!(
                    "- **Scoring Warning (`{}`):** {}\n",
                    ee["title"].as_str().unwrap_or("entry"),
                    ee["error"].as_str().unwrap_or("unknown error")
                ));
            }
        }
    }

    out.push_str(&format!(
        "- **Active Ranking:** `{rk_name}` (`id: {rk_id}`)\n"
    ));
    if let Some(qs) = bundle["ranking"]["queries"].as_array() {
        if qs.is_empty() {
            out.push_str("- **Ranking Rules:** *(none configured)*\n");
        } else {
            let parts: Vec<String> = qs
                .iter()
                .map(|q| {
                    let qn = q["name"].as_str().unwrap_or("Rule");
                    let qt = q["query_type"].as_str().unwrap_or("noul");
                    let qw = q["weight"].as_f64().unwrap_or(1.0);
                    let en = q["enabled"].as_bool().unwrap_or(true);
                    if en {
                        format!("`{qn}` [{qt}, w={}]", fmt_signed(qw))
                    } else {
                        format!("`{qn}` [{qt}, w={}, disabled]", fmt_signed(qw))
                    }
                })
                .collect();
            out.push_str(&format!("- **Ranking Rules:** {}\n", parts.join(" · ")));
        }
    }

    if let Some(avail) = bundle["available_rankings"].as_array() {
        if avail.len() > 1 {
            let tabs: Vec<String> = avail
                .iter()
                .map(|r| {
                    let n = r["name"].as_str().unwrap_or("");
                    match &r["id"] {
                        Value::String(s) => format!("`{n}` ({s})"),
                        Value::Number(num) => format!("`{n}` (id={num})"),
                        _ => format!("`{n}`"),
                    }
                })
                .collect();
            out.push_str(&format!("- **Available Rankings:** {}\n", tabs.join(", ")));
        }
    }
    if let Some(nf_arr) = bundle.get("not_found").and_then(|v| v.as_array()) {
        if !nf_arr.is_empty() {
            let missing: Vec<String> = nf_arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| format!("`{s}`")))
                .collect();
            out.push_str(&format!(
                "- **Not Found Warning:** Identifier(s) not found: {}\n",
                missing.join(", ")
            ));
        }
    }
    out.push_str(
        "- **Archive Command:** `./rss-dr4s entries archive --ids <ID...>` (or `--all` / `--all --except <ID...>`)\n",
    );

    let Some(entries) = bundle["entries"].as_array() else {
        return out;
    };
    if entries.is_empty() {
        out.push_str(&format!(
            "\n*No {status} papers matched the current query.*\n"
        ));
        return out;
    }

    for entry in entries {
        let rank = entry["rank"].as_u64().unwrap_or(0);
        let id = entry["id"].as_i64().unwrap_or(0);
        let uid = entry["entry_uid"].as_str().unwrap_or("");
        let is_scored = entry["is_scored"].as_bool().unwrap_or(false);
        let score_badge = if is_scored {
            format!(
                "Score: {} / {} ({}%)",
                entry["weighted_score"].as_f64().unwrap_or(0.0),
                entry["max_possible_score"].as_f64().unwrap_or(0.0),
                entry["relevance_pct"].as_f64().unwrap_or(0.0)
            )
        } else {
            "UNSCORED".to_string()
        };
        let status_badge = if entry["status"].as_str() == Some("archived") {
            " · [ARCHIVED]"
        } else {
            ""
        };

        out.push_str(&format!(
            "\n---\n## #{rank} · [ID: {id} | UID: {uid}] · {score_badge}{status_badge}\n"
        ));
        out.push_str(&format!(
            "- **Title:** {}\n",
            entry["title"].as_str().unwrap_or("Untitled")
        ));
        let authors = entry["authors"].as_str().unwrap_or("").trim();
        out.push_str(&format!(
            "- **Authors:** {}\n",
            if authors.is_empty() { "—" } else { authors }
        ));
        let journal = entry["journal_title"].as_str().unwrap_or("").trim();
        let pub_at = entry["published_at"].as_str().unwrap_or("").trim();
        let fid_disp = match entry["feed_id"].as_i64() {
            Some(fid) => format!(" (feed_id: {fid})"),
            None => String::new(),
        };
        out.push_str(&format!(
            "- **Journal:** {}{} · **Published:** {}\n",
            if journal.is_empty() { "—" } else { journal },
            fid_disp,
            if pub_at.is_empty() { "—" } else { pub_at }
        ));
        let link = entry["link"].as_str().unwrap_or("").trim();
        if !link.is_empty() {
            out.push_str(&format!("- **Link:** {link}\n"));
        }

        if let Some(qscores) = entry["query_scores"].as_array() {
            if !qscores.is_empty() {
                out.push_str("- **Scores:**\n");
                for qs in qscores {
                    let qname = qs["query_name"].as_str().unwrap_or("Query");
                    let qtype = qs["query_type"].as_str().unwrap_or("noul");
                    let qw = qs["weight"].as_f64().unwrap_or(1.0);
                    let contrib = qs["weighted_contribution"].as_f64().unwrap_or(0.0);
                    let norm = qs["normalized_score"].as_f64().unwrap_or(0.0);
                    let outcome = qs["raw_outcome_text"].as_str().unwrap_or("");
                    let en_note = if qs["enabled"].as_bool().unwrap_or(true) {
                        ""
                    } else {
                        " [disabled]"
                    };
                    out.push_str(&format!(
                        "  - `{qname}` [{qtype}, w={}]{en_note}: **{}** (norm={norm:.4} · {outcome})\n",
                        fmt_signed(qw),
                        fmt_signed(contrib),
                    ));
                }
            }
        }

        let summary = entry["summary"].as_str().unwrap_or("").trim();
        out.push_str("- **Abstract:**\n");
        if summary.is_empty() {
            out.push_str("*(No abstract available)*\n");
        } else {
            out.push_str(summary);
            out.push('\n');
        }
    }

    out
}

pub fn format_agent_bundle_as_jsonl(bundle: &Value) -> String {
    let mut lines = Vec::new();
    let mut meta = json!({
        "type": "meta",
        "status": bundle["status"],
        "ranking": bundle["ranking"],
        "available_rankings": bundle["available_rankings"],
        "total_matching": bundle["total_matching"],
        "returned_count": bundle["returned_count"],
        "offset": bundle["offset"],
        "counts": bundle["counts"],
    });
    if let Some(rf) = bundle.get("refresh") {
        meta["refresh"] = rf.clone();
    }
    if let Some(nf) = bundle.get("not_found").and_then(|v| v.as_array()) {
        if !nf.is_empty() {
            meta["not_found"] = json!(nf);
        }
    }
    lines.push(serde_json::to_string(&meta).unwrap_or_else(|_| "{}".to_string()));
    if let Some(entries) = bundle["entries"].as_array() {
        for e in entries {
            lines.push(serde_json::to_string(e).unwrap_or_else(|_| "{}".to_string()));
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub(crate) fn validate_output_format(fmt: &str) -> Result<&'static str, String> {
    match fmt.trim().to_ascii_lowercase().as_str() {
        "json" => Ok("json"),
        "full-json" | "full_json" | "raw-json" => Ok("full-json"),
        "markdown" | "md" => Ok("markdown"),
        "jsonl" | "ndjson" => Ok("jsonl"),
        other => Err(format!(
            "Unsupported --format '{}'. Expected one of: json, markdown (or md), jsonl, full-json.",
            other
        )),
    }
}

fn finalize_formatted_bundle(
    mut bundle: Value,
    fmt: &str,
    output_file: Option<PathBuf>,
) -> Result<Value, String> {
    let norm_fmt = validate_output_format(fmt)?;
    let rendered_text_opt: Option<String> = match norm_fmt {
        "markdown" => Some(format_agent_bundle_as_markdown(&bundle, None)),
        "jsonl" => Some(format_agent_bundle_as_jsonl(&bundle)),
        _ => None,
    };

    if let Some(raw_out_path) = output_file {
        let resolved_path = expand_tilde(&raw_out_path.to_string_lossy());
        if let Some(parent) = resolved_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create output directory: {e}"))?;
            }
        }
        let content_to_write = match &rendered_text_opt {
            Some(txt) => txt.clone(),
            None => serde_json::to_string_pretty(&bundle).unwrap_or_else(|_| "{}".to_string()),
        };
        std::fs::write(&resolved_path, &content_to_write).map_err(|e| {
            format!(
                "Failed writing output to '{}': {}",
                resolved_path.display(),
                e
            )
        })?;
        let mut resp = json!({
            "written": true,
            "path": resolved_path.to_string_lossy(),
            "format": norm_fmt,
            "status": bundle["status"],
            "ranking": bundle["ranking"],
            "total_matching": bundle["total_matching"],
            "returned_count": bundle["returned_count"],
            "counts": bundle["counts"],
        });
        if let Some(rf) = bundle.get("refresh") {
            resp["refresh"] = rf.clone();
        }
        return Ok(resp);
    }

    if let Some(txt) = rendered_text_opt {
        if let Some(obj) = bundle.as_object_mut() {
            obj.insert("format".to_string(), json!(norm_fmt));
            obj.insert("__raw_stdout__".to_string(), Value::String(txt));
        }
    }
    Ok(bundle)
}

fn parse_feed_ids_arg(
    feed_id: Option<i64>,
    feed_ids: Option<&[String]>,
) -> Result<Option<Vec<i64>>, String> {
    let mut out = Vec::new();
    if let Some(fid) = feed_id {
        out.push(fid);
    }
    if let Some(list) = feed_ids {
        for item in list {
            for part in item.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed = trimmed
                    .parse::<i64>()
                    .map_err(|_| format!("Invalid feed ID '{}': expected an integer.", trimmed))?;
                if !out.contains(&parsed) {
                    out.push(parsed);
                }
            }
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "rss-dr4s",
    about = "RSS-DecisionRanking4Science Agent CLI — Refresh & rank feeds (with password popup), retrieve ranked items, archive papers, and manage feeds/queries/TOML"
)]
pub struct CliArgs {
    #[arg(long = "data-dir")]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub resource: Option<CliResource>,
}

#[derive(Subcommand, Debug)]
pub enum CliResource {
    /// Refresh RSS feeds in the background (prompts for API key password in a popup if needed), score papers, and return the full ranked list
    Refresh(RefreshCliArgs),
    /// Archive active papers by ID / UID, --all, --all --except <ID...>, or score thresholds
    Archive(ArchiveCliArgs),
    /// Inspect, refresh, archive, or restore ranked entries
    Entries {
        #[command(subcommand)]
        action: EntriesAction,
    },
    /// List, add/upsert, test, or remove RSS feeds
    Feeds {
        #[command(subcommand)]
        action: FeedsAction,
    },
    /// List, create/update, re-weight, or remove Decision & Text queries
    Queries {
        #[command(subcommand)]
        action: QueriesAction,
    },
    /// List, create/update, or remove custom multi-ranking tabs (subsets of queries)
    Rankings {
        #[command(subcommand)]
        action: RankingsAction,
    },
    /// Export or import RSS feeds (including tags), filter rules, and rankings as human-readable TOML
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Inspect or provision the Data & AI Skills Folder
    Workspace {
        #[command(subcommand)]
        action: WorkspaceAction,
    },
    /// List or configure Decision-Model provider API URL and model name
    Providers {
        #[command(subcommand)]
        action: ProvidersAction,
    },
}

#[derive(Args, Debug, Clone)]
pub struct RefreshCliArgs {
    /// Refresh only a specific feed ID (defaults to all enabled feeds)
    #[arg(long = "feed-id")]
    pub feed_id: Option<i64>,
    /// Ranking configuration name, ID, 'default', or 'all' for the returned list (defaults to primary ranking)
    #[arg(long)]
    pub ranking: Option<String>,
    /// Output format: json (default), markdown (md), jsonl, or full-json
    #[arg(long, short = 'f', default_value = "json")]
    pub format: String,
    /// Optional cap on number of items returned after refreshing (defaults to returning ALL active items)
    #[arg(long)]
    pub limit: Option<usize>,
    /// Optional pagination offset into the ranked list
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// Optional search string filter on the returned list
    #[arg(long)]
    pub search: Option<String>,
    /// Optional minimum weighted_score filter on the returned list
    #[arg(long = "min-score", allow_hyphen_values = true)]
    pub min_score: Option<f64>,
    /// Optional minimum relevance_pct filter on the returned list
    #[arg(long = "min-relevance", allow_hyphen_values = true)]
    pub min_relevance: Option<f64>,
    /// Optional file path to write the formatted output
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
    /// Score only newly fetched papers (by default, refresh also scores any pre-existing unscored active papers)
    #[arg(long = "new-only")]
    pub new_only: bool,
    /// Skip fetching RSS feeds and only score unscored active papers
    #[arg(long = "score-only", alias = "no-fetch")]
    pub score_only: bool,
    /// Fetch feeds, enrich abstracts, and run local text queries without unlocking or calling Decision-Model APIs
    #[arg(long = "skip-scoring")]
    pub skip_scoring: bool,
    /// Read the API key decryption password from stdin instead of opening a GUI popup
    #[arg(long = "password-stdin")]
    pub password_stdin: bool,
    /// Fail immediately instead of opening a GUI password popup when the API key is locked
    #[arg(long = "no-popup")]
    pub no_popup: bool,
}

#[derive(Args, Debug, Clone)]
pub struct EntriesListCliArgs {
    /// Entry status: active (default) or archived
    #[arg(long, default_value = "active")]
    pub status: String,
    /// Ranking configuration name, ID, 'default', or 'all' (defaults to primary ranking)
    #[arg(long)]
    pub ranking: Option<String>,
    /// Filter by a single feed ID
    #[arg(long = "feed-id")]
    pub feed_id: Option<i64>,
    /// Filter by multiple feed IDs (space- or comma-separated)
    #[arg(long = "feed-ids", num_args = 1..)]
    pub feed_ids: Option<Vec<String>>,
    /// Substring filter on title, abstract, authors, or journal
    #[arg(long)]
    pub search: Option<String>,
    /// Minimum weighted_score filter
    #[arg(long = "min-score", allow_hyphen_values = true)]
    pub min_score: Option<f64>,
    /// Minimum relevance_pct filter (0..100)
    #[arg(long = "min-relevance", allow_hyphen_values = true)]
    pub min_relevance: Option<f64>,
    /// Return only scored items
    #[arg(long = "scored-only")]
    pub scored_only: bool,
    /// Return only unscored items
    #[arg(long = "unscored-only")]
    pub unscored_only: bool,
    /// Pagination offset (0-based)
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// Maximum number of items to return (omit to return ALL matching items)
    #[arg(long)]
    pub limit: Option<usize>,
    /// Output format: json (default), markdown (md), jsonl, or full-json
    #[arg(long, short = 'f', default_value = "json")]
    pub format: String,
    /// Optional file path to write the formatted output
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
}

#[derive(Args, Debug, Clone)]
pub struct EntriesGetCliArgs {
    /// Numeric item ID(s) or entry_uid hash(es) (space- or comma-separated)
    #[arg(long = "ids", alias = "id", required = true, num_args = 1..)]
    pub ids: Vec<String>,
    /// Ranking configuration name, ID, 'default', or 'all'
    #[arg(long)]
    pub ranking: Option<String>,
    /// Output format: json (default), markdown (md), jsonl, or full-json
    #[arg(long, short = 'f', default_value = "json")]
    pub format: String,
    /// Optional file path to write the formatted output
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,
}

#[derive(Args, Debug, Clone)]
pub struct ArchiveCliArgs {
    /// Specific item ID(s) or entry_uid hash(es) to archive (space- or comma-separated)
    #[arg(long = "ids", alias = "id", num_args = 1..)]
    pub ids: Vec<String>,
    /// Archive all active items (optionally combined with --except, --feed-id, --below-score, or --below-relevance)
    #[arg(long)]
    pub all: bool,
    /// Item ID(s) or entry_uid hash(es) to KEEP active when using --all or threshold archiving
    #[arg(long = "except", alias = "keep", num_args = 1..)]
    pub except: Vec<String>,
    /// Archive scored active items with weighted_score strictly below this threshold
    #[arg(long = "below-score", allow_hyphen_values = true)]
    pub below_score: Option<f64>,
    /// Archive scored active items with relevance_pct strictly below this threshold
    #[arg(long = "below-relevance", allow_hyphen_values = true)]
    pub below_relevance: Option<f64>,
    /// Ranking configuration used when evaluating --below-score or --below-relevance
    #[arg(long)]
    pub ranking: Option<String>,
    /// Restrict bulk archiving to a single feed ID
    #[arg(long = "feed-id")]
    pub feed_id: Option<i64>,
    /// Preview which items would be archived without modifying the database
    #[arg(long = "dry-run")]
    pub dry_run: bool,
}

#[derive(Args, Debug, Clone)]
pub struct UnarchiveCliArgs {
    /// Archived item ID(s) or entry_uid hash(es) to restore to active (space- or comma-separated)
    #[arg(long = "ids", alias = "id", required = true, num_args = 1..)]
    pub ids: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum FeedsAction {
    /// List all configured RSS feeds as JSON
    List,
    /// Add or update an RSS feed by URL
    Add {
        #[arg(long)]
        url: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value = "General")]
        category: String,
        /// Optional tags (space- or comma-separated, e.g. --tags preprint neuroscience)
        #[arg(long, num_args = 1..)]
        tags: Option<Vec<String>>,
        #[arg(long)]
        disabled: bool,
        #[arg(long)]
        test: bool,
    },
    /// Live-fetch and preview an RSS feed URL without saving
    Test {
        #[arg(long)]
        url: String,
        #[arg(long = "max-entries", default_value_t = 5)]
        max_entries: usize,
    },
    /// Remove an RSS feed by --id or --url
    Remove {
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        url: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum QueriesAction {
    /// List all configured Decision & Text queries and weights as JSON
    List,
    /// Create or update a query (by --name or --id) with positive or negative weight
    Set {
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        name: String,
        #[arg(long = "type")]
        query_type: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        weight: Option<f64>,
        #[arg(long)]
        instructions: Option<String>,
        #[arg(long = "true-desc")]
        true_desc: Option<String>,
        #[arg(long = "false-desc")]
        false_desc: Option<String>,
        #[arg(long, num_args = 1..)]
        levels: Option<Vec<String>>,
        #[arg(long)]
        disabled: bool,
        #[arg(long)]
        enabled: bool,
    },
    /// Quickly set a query's positive or negative weight
    Weight {
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        weight: f64,
    },
    /// Delete a query by --id or --name
    Remove {
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum RankingsAction {
    /// List the primary/default ranking and all custom multi-ranking tabs as JSON
    List,
    /// Create or update a ranking tab (including --default for the primary ranking)
    Set {
        /// Target the primary/default ranking tab
        #[arg(long)]
        default: bool,
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        name: Option<String>,
        /// Optional new name when renaming an existing ranking tab
        #[arg(long = "new-name", alias = "rename")]
        new_name: Option<String>,
        #[arg(long, alias = "rules", num_args = 0..)]
        queries: Option<Vec<String>>,
        /// Include all queries (auto-includes future queries on the primary ranking)
        #[arg(long = "all-queries")]
        all_queries: bool,
    },
    /// Reset the primary/default ranking back to "Default Ranking" with all queries
    ResetDefault,
    /// Remove a ranking tab by --id, --name, or --default (promotes next tab when removing primary)
    Remove {
        #[arg(long)]
        default: bool,
        #[arg(long)]
        id: Option<i64>,
        #[arg(long)]
        name: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// Export RSS feeds (with name, category, tags), filter rules, and rankings to a human-readable TOML file
    Export {
        /// Output TOML file path (defaults to <data_dir>/rss_ranking_config.toml)
        #[arg(long, short = 'o', alias = "output")]
        file: Option<PathBuf>,
        /// Print raw TOML directly to stdout instead of writing a file
        #[arg(long)]
        stdout: bool,
    },
    /// Import RSS feeds, filter rules, and rankings from a TOML file with conflict detection
    Import {
        /// Path to the TOML configuration file
        #[arg(long, short = 'i', alias = "input")]
        file: PathBuf,
        /// Validate and report new vs. conflicting items without modifying the database
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Conflict policy: ask (default), override-all, skip-existing, or abort
        #[arg(long = "on-conflict", default_value = "ask")]
        on_conflict: String,
        /// Specific conflicting feed URLs to override (case-insensitive)
        #[arg(long = "override-feeds", num_args = 1..)]
        override_feeds: Vec<String>,
        /// Specific conflicting filter rule names to override (case-insensitive)
        #[arg(long = "override-rules", num_args = 1..)]
        override_rules: Vec<String>,
        /// Specific conflicting ranking names to override (case-insensitive)
        #[arg(long = "override-rankings", num_args = 1..)]
        override_rankings: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum EntriesAction {
    /// Retrieve the full ranked list of active or archived entries (with abstracts, IDs, and per-rule scores)
    List(EntriesListCliArgs),
    /// Inspect specific entry/entries by numeric ID or entry_uid hash
    #[command(alias = "show")]
    Get(EntriesGetCliArgs),
    /// Refresh RSS feeds in the background (with lightweight password popup if needed), score papers, and return the full ranked list
    Refresh(RefreshCliArgs),
    /// Archive entries by ID / entry_uid, --all, --all --except <ID...>, or score thresholds
    Archive(ArchiveCliArgs),
    /// Restore archived entries back to active by ID or entry_uid
    #[command(alias = "restore")]
    Unarchive(UnarchiveCliArgs),
    /// Re-fetch and enrich missing or standfirst abstracts for stored entries
    Enrich {
        #[arg(long, default_value = "active")]
        status: String,
        #[arg(long = "feed-id")]
        feed_id: Option<i64>,
    },
    /// Delete all active and archived RSS entries to start over blank
    Reset,
}

#[derive(Subcommand, Debug)]
pub enum WorkspaceAction {
    /// Show Data & AI Skills Folder paths and provisioned files
    Status,
    /// Re-sync/provision skills and wrapper scripts into the folder
    Resync,
}

#[derive(Subcommand, Debug)]
pub enum ProvidersAction {
    /// List all Decision/SystemOne provider presets and the active endpoint + model configuration
    List,
    /// Configure Decision provider preset, API URL, wire format, and model name
    Set {
        /// Provider preset: openrouter, nanogpt, ofox, typesafe, perplexity, openai-decisions, local-decider, litellm, or custom
        #[arg(long)]
        provider: Option<String>,
        /// Decision model name (e.g. typesafe/jev-1.14, jev-latest, cloudflare/clef, pplx-decider-latest, gpt-6-luna)
        #[arg(long)]
        model: Option<String>,
        /// Provider Decisions API URL (e.g. https://api.nano-gpt.com/api/v1/systemone)
        #[arg(long = "api-url", alias = "base-url")]
        api_url: Option<String>,
        /// Wire protocol: systemone (Jev/Clef/Decider) or openai_decisions (gpt-6-luna)
        #[arg(long = "wire-format")]
        wire_format: Option<String>,
        /// Optional portal/dashboard URL for API keys
        #[arg(long = "portal-url")]
        portal_url: Option<String>,
        /// Optional display name for a custom endpoint
        #[arg(long = "custom-name")]
        custom_name: Option<String>,
    },
}

enum PromptChoice {
    Yes,
    No,
    All,
    Cancel,
}

fn prompt_conflict_tty(label: &str, details: &str) -> Result<PromptChoice, String> {
    let mut stderr = io::stderr();
    loop {
        writeln!(stderr, "\nConflict: {}", label).map_err(|e| e.to_string())?;
        writeln!(stderr, "  {}", details).map_err(|e| e.to_string())?;
        write!(
            stderr,
            "Override existing item? [y]es / [n]o / [a]ll (override all) / [c]ancel: "
        )
        .map_err(|e| e.to_string())?;
        stderr.flush().map_err(|e| e.to_string())?;

        let mut input = String::new();
        io::stdin()
            .read_line(&mut input)
            .map_err(|e| format!("Failed reading input: {}", e))?;
        match input.trim().to_lowercase().as_str() {
            "y" | "yes" => return Ok(PromptChoice::Yes),
            "n" | "no" => return Ok(PromptChoice::No),
            "a" | "all" | "override-all" => return Ok(PromptChoice::All),
            "c" | "cancel" | "q" | "quit" => return Ok(PromptChoice::Cancel),
            _ => {
                writeln!(stderr, "Please enter y, n, a, or c.").map_err(|e| e.to_string())?;
            }
        }
    }
}

async fn run_refresh_cli_args(api: &AgentAPI, r: RefreshCliArgs) -> Result<Value, String> {
    let norm_fmt = validate_output_format(&r.format)?;
    let stdin_pwd = if r.password_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("Failed reading password from stdin: {e}"))?;
        Some(buf)
    } else {
        None
    };

    let opts = RefreshCliOptions {
        feed_id: r.feed_id,
        new_only: r.new_only,
        score_only: r.score_only,
        skip_scoring: r.skip_scoring,
        password_stdin: stdin_pwd,
        no_popup: r.no_popup,
        list_options: EntryListOptions {
            status: "active".to_string(),
            ranking: r.ranking,
            feed_ids: r.feed_id.map(|fid| vec![fid]),
            search: r.search,
            min_score: r.min_score,
            min_relevance: r.min_relevance,
            scored_only: false,
            unscored_only: false,
            offset: r.offset,
            limit: r.limit,
            include_snapshots: norm_fmt == "full-json",
        },
    };
    let bundle = api.refresh_and_rank(&opts, None).await?;
    finalize_formatted_bundle(bundle, norm_fmt, r.output)
}

fn run_archive_cli_args(api: &AgentAPI, a: ArchiveCliArgs) -> Result<Value, String> {
    api.archive_entries(&ArchiveRequest {
        ids: a.ids,
        all: a.all,
        except: a.except,
        below_score: a.below_score,
        below_relevance: a.below_relevance,
        ranking: a.ranking,
        feed_id: a.feed_id,
        dry_run: a.dry_run,
    })
}

fn is_readonly_cli_resource(resource: &CliResource) -> bool {
    match resource {
        CliResource::Archive(a) => a.dry_run,
        CliResource::Feeds { action } => matches!(action, FeedsAction::List),
        CliResource::Queries { action } => matches!(action, QueriesAction::List),
        CliResource::Rankings { action } => matches!(action, RankingsAction::List),
        CliResource::Config { action } => match action {
            ConfigAction::Export { .. } => true,
            ConfigAction::Import { dry_run, .. } => *dry_run,
        },
        CliResource::Entries { action } => match action {
            EntriesAction::List(_) | EntriesAction::Get(_) => true,
            EntriesAction::Archive(a) => a.dry_run,
            _ => false,
        },
        CliResource::Providers { action } => matches!(action, ProvidersAction::List),
        CliResource::Refresh(_) | CliResource::Workspace { .. } => false,
    }
}

pub async fn execute_cli_resource(
    resource: CliResource,
    data_dir: Option<PathBuf>,
) -> Result<Value, String> {
    // 1. `workspace` subcommands do not require opening SQLite at all (`workspace status` inspects
    //    the resolved Data & AI Skills Folder without touching SQLite or failing on read-only mounts).
    if let CliResource::Workspace { action } = resource {
        return match action {
            WorkspaceAction::Status => {
                let ws = AppState::resolve_workspace_inspect_only(data_dir);
                let mut status = ws.get_status();
                if status["data_dir_writable"].as_bool() == Some(true) {
                    let _ = ws.provision_workspace_if_missing();
                    status = ws.get_status();
                }
                Ok(status)
            }
            WorkspaceAction::Resync => {
                let ws = AppState::resolve_workspace_inspect_only(data_dir);
                ws.provision_workspace()
            }
        };
    }

    // 2. `feeds test` live-fetches and previews an RSS URL without writing to SQLite; allow it to
    //    work even when the local database does not exist yet or is on a read-only sandbox mount.
    if let CliResource::Feeds {
        action: FeedsAction::Test { url, max_entries },
    } = resource
    {
        if let Ok(api) = AgentAPI::new_readonly_tolerant(data_dir, true) {
            return api.test_feed(&url, max_entries).await;
        }
        let mut parsed =
            crate::fetch_and_parse_feed_with_context(&url, None, None, max_entries).await?;
        if let Some(entries) = parsed.get_mut("entries").and_then(|v| v.as_array_mut()) {
            let mut batch: Vec<Value> = entries.clone();
            for entry in batch.iter_mut() {
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("already_seen".to_string(), Value::Bool(false));
                }
            }
            if !batch.is_empty() {
                let endpoints = crate::abstract_enricher::EnricherEndpoints::default();
                crate::abstract_enricher::enrich_entries_missing_abstracts(&mut batch, &endpoints)
                    .await;
            }
            *entries = batch;
        }
        return Ok(parsed);
    }

    // 3. Read-only CLI commands fall back cleanly to read-only SQLite access on read-only mounts,
    //    whereas mutating commands open SQLite read-write with full path + sandbox diagnostics.
    let api = if is_readonly_cli_resource(&resource) {
        AgentAPI::new_readonly_tolerant(data_dir, true)?
    } else {
        AgentAPI::new(data_dir, true)?
    };

    match resource {
        CliResource::Refresh(r) => run_refresh_cli_args(&api, r).await,
        CliResource::Archive(a) => run_archive_cli_args(&api, a),
        CliResource::Feeds { action } => match action {
            FeedsAction::List => Ok(json!({ "feeds": api.list_feeds()? })),
            FeedsAction::Add {
                url,
                title,
                category,
                tags,
                disabled,
                test,
            } => {
                let norm_tags = tags.map(|t| Database::normalize_tags(&t));
                api.upsert_feed(
                    &url,
                    title.as_deref(),
                    Some(&category),
                    norm_tags.as_deref(),
                    Some(!disabled),
                    test,
                )
                .await
            }
            FeedsAction::Test { url, max_entries } => api.test_feed(&url, max_entries).await,
            FeedsAction::Remove { id, url } => api.remove_feed(id, url.as_deref()),
        },
        CliResource::Queries { action } => match action {
            QueriesAction::List => Ok(json!({ "queries": api.list_queries()? })),
            QueriesAction::Set {
                id,
                name,
                query_type,
                weight,
                instructions,
                true_desc,
                false_desc,
                levels,
                disabled,
                enabled,
            } => {
                let criteria: Option<Value> = if let Some(lvls) = levels {
                    Some(json!(lvls))
                } else if true_desc.is_some() || false_desc.is_some() {
                    Some(json!({
                        "true": true_desc.unwrap_or_default(),
                        "false": false_desc.unwrap_or_default(),
                    }))
                } else {
                    None
                };

                let enabled_val = if disabled {
                    Some(false)
                } else if enabled {
                    Some(true)
                } else {
                    None
                };

                api.upsert_query(
                    Some(&name),
                    query_type.as_deref(),
                    instructions.as_deref(),
                    criteria.as_ref(),
                    weight,
                    enabled_val,
                    id,
                )
            }
            QueriesAction::Weight { id, name, weight } => {
                if id.is_none() && name.as_deref().unwrap_or("").trim().is_empty() {
                    return Err("Provide either --id or --name to set query weight.".to_string());
                }
                api.upsert_query(name.as_deref(), None, None, None, Some(weight), None, id)
            }
            QueriesAction::Remove { id, name } => api.remove_query(id, name.as_deref()),
        },
        CliResource::Rankings { action } => match action {
            RankingsAction::List => Ok(json!({
                "default_ranking": api.get_default_ranking()?,
                "rankings": api.list_rankings()?,
            })),
            RankingsAction::Set {
                default,
                id,
                name,
                new_name,
                queries,
                all_queries,
            } => api.set_ranking_cli(
                default,
                id,
                name.as_deref(),
                new_name.as_deref(),
                queries.as_deref(),
                all_queries,
            ),
            RankingsAction::ResetDefault => {
                let rk = api.db.reset_default_ranking()?;
                Ok(json!({ "ranking": rk, "default_ranking": rk }))
            }
            RankingsAction::Remove { default, id, name } => {
                if default {
                    api.remove_ranking(None, Some("default"))
                } else {
                    api.remove_ranking(id, name.as_deref())
                }
            }
        },
        CliResource::Config { action } => match action {
            ConfigAction::Export { file, stdout } => {
                let (toml_text, feeds_count, rules_count, rankings_count) =
                    export_to_toml_with_counts(&api.db)?;
                if stdout {
                    return Ok(json!({
                        "__raw_stdout__": toml_text,
                        "feeds_count": feeds_count,
                        "rules_count": rules_count,
                        "rankings_count": rankings_count,
                    }));
                }
                let target_path = match file {
                    Some(p) => expand_tilde(&p.to_string_lossy()),
                    None => api.workspace.get_data_dir().join("rss_ranking_config.toml"),
                };
                if let Some(parent) = target_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("Failed to create directory: {}", e))?;
                    }
                }
                std::fs::write(&target_path, &toml_text).map_err(|e| {
                    format!(
                        "Failed to write TOML file '{}': {}",
                        target_path.display(),
                        e
                    )
                })?;
                Ok(json!({
                    "exported": true,
                    "path": target_path.to_string_lossy(),
                    "feeds_count": feeds_count,
                    "rules_count": rules_count,
                    "rankings_count": rankings_count,
                }))
            }
            ConfigAction::Import {
                file,
                dry_run,
                on_conflict,
                override_feeds,
                override_rules,
                override_rankings,
            } => {
                let resolved_path = expand_tilde(&file.to_string_lossy());
                let raw_toml = std::fs::read_to_string(&resolved_path).map_err(|e| {
                    format!(
                        "Failed to read TOML file '{}': {}",
                        resolved_path.display(),
                        e
                    )
                })?;

                let preview = preview_toml_import(&api.db, &raw_toml)?;
                if dry_run {
                    return Ok(json!({
                        "dry_run": true,
                        "applied": false,
                        "path": resolved_path.to_string_lossy(),
                        "preview": preview,
                    }));
                }

                let policy = on_conflict.trim().to_lowercase();
                if !matches!(
                    policy.as_str(),
                    "ask" | "override-all" | "skip-existing" | "abort"
                ) {
                    return Err(format!(
                        "Invalid --on-conflict value '{}'. Use: ask, override-all, skip-existing, or abort.",
                        on_conflict
                    ));
                }

                let mut opts = ImportApplyOptions {
                    override_all: policy == "override-all",
                    override_feed_urls: override_feeds
                        .iter()
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect(),
                    override_rule_names: override_rules
                        .iter()
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect(),
                    override_ranking_names: override_rankings
                        .iter()
                        .map(|s| s.trim().to_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect(),
                };

                if preview.has_conflicts {
                    match policy.as_str() {
                        "override-all" | "skip-existing" => {}
                        "abort" => {
                            return Ok(json!({
                                "status": "cancelled",
                                "applied": false,
                                "message": format!(
                                    "Import cancelled: {} conflicting item(s) found and --on-conflict abort was set.",
                                    preview.conflict_count
                                ),
                                "preview": preview,
                            }));
                        }
                        "ask" => {
                            let has_explicit_overrides = !opts.override_feed_urls.is_empty()
                                || !opts.override_rule_names.is_empty()
                                || !opts.override_ranking_names.is_empty();
                            if !has_explicit_overrides {
                                if io::stdin().is_terminal() {
                                    let mut override_all = false;
                                    let mut chosen_feeds = HashSet::new();
                                    let mut chosen_rules = HashSet::new();
                                    let mut chosen_rankings = HashSet::new();

                                    for fc in &preview.conflicting_feeds {
                                        if override_all {
                                            break;
                                        }
                                        let existing_title =
                                            fc.existing["title"].as_str().unwrap_or("");
                                        let label = format!(
                                            "RSS Feed '{}' ({})",
                                            fc.incoming.name, fc.incoming.url
                                        );
                                        let details = format!(
                                            "Existing: title='{}', category='{}', tags={:?}  -->  Incoming: title='{}', category='{}', tags={:?}",
                                            existing_title,
                                            fc.existing["category"].as_str().unwrap_or("General"),
                                            fc.existing["tags"],
                                            fc.incoming.name,
                                            fc.incoming.category,
                                            fc.incoming.tags
                                        );
                                        match prompt_conflict_tty(&label, &details)? {
                                            PromptChoice::Yes => {
                                                chosen_feeds.insert(fc.key.clone());
                                            }
                                            PromptChoice::No => {}
                                            PromptChoice::All => {
                                                override_all = true;
                                            }
                                            PromptChoice::Cancel => {
                                                return Ok(json!({
                                                    "status": "cancelled",
                                                    "applied": false,
                                                    "message": "Import cancelled by user. No changes were made.",
                                                }));
                                            }
                                        }
                                    }

                                    for rc in &preview.conflicting_rules {
                                        if override_all {
                                            break;
                                        }
                                        let label = format!("Filter Rule '{}'", rc.incoming.name);
                                        let details = format!(
                                            "Existing: type='{}', weight={}  -->  Incoming: type='{}', weight={}",
                                            rc.existing["query_type"].as_str().unwrap_or("noul"),
                                            rc.existing["weight"],
                                            rc.incoming.query_type,
                                            rc.incoming.weight
                                        );
                                        match prompt_conflict_tty(&label, &details)? {
                                            PromptChoice::Yes => {
                                                chosen_rules.insert(rc.key.clone());
                                            }
                                            PromptChoice::No => {}
                                            PromptChoice::All => {
                                                override_all = true;
                                            }
                                            PromptChoice::Cancel => {
                                                return Ok(json!({
                                                    "status": "cancelled",
                                                    "applied": false,
                                                    "message": "Import cancelled by user. No changes were made.",
                                                }));
                                            }
                                        }
                                    }

                                    for rkc in &preview.conflicting_rankings {
                                        if override_all {
                                            break;
                                        }
                                        let label = format!("Ranking Tab '{}'", rkc.incoming.name);
                                        let existing_rules = rkc
                                            .existing
                                            .get("rules")
                                            .cloned()
                                            .unwrap_or_else(|| json!([]));
                                        let details = format!(
                                            "Existing rules: {}  -->  Incoming rules: {:?}",
                                            existing_rules, rkc.incoming.rules
                                        );
                                        match prompt_conflict_tty(&label, &details)? {
                                            PromptChoice::Yes => {
                                                chosen_rankings.insert(rkc.key.clone());
                                            }
                                            PromptChoice::No => {}
                                            PromptChoice::All => {
                                                override_all = true;
                                            }
                                            PromptChoice::Cancel => {
                                                return Ok(json!({
                                                    "status": "cancelled",
                                                    "applied": false,
                                                    "message": "Import cancelled by user. No changes were made.",
                                                }));
                                            }
                                        }
                                    }

                                    opts.override_all = override_all;
                                    opts.override_feed_urls = chosen_feeds;
                                    opts.override_rule_names = chosen_rules;
                                    opts.override_ranking_names = chosen_rankings;
                                } else {
                                    return Ok(json!({
                                        "status": "conflicts_detected",
                                        "applied": false,
                                        "path": resolved_path.to_string_lossy(),
                                        "message": "Existing feeds, filter rules, or ranking tabs conflict with the TOML file. Ask the user whether to override (Yes/No per item, Override All, or Cancel), then re-run with --on-conflict override-all, --on-conflict skip-existing, or --override-feeds / --override-rules / --override-rankings.",
                                        "preview": preview,
                                    }));
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let summary = apply_toml_import(&api.db, &raw_toml, &opts)?;
                let counts = api.db.get_counts()?;
                Ok(json!({
                    "status": "imported",
                    "applied": true,
                    "path": resolved_path.to_string_lossy(),
                    "summary": summary,
                    "counts": counts,
                }))
            }
        },
        CliResource::Entries { action } => match action {
            EntriesAction::List(l) => {
                let norm_fmt = validate_output_format(&l.format)?;
                let feed_ids = parse_feed_ids_arg(l.feed_id, l.feed_ids.as_deref())?;
                let opts = EntryListOptions {
                    status: l.status,
                    ranking: l.ranking,
                    feed_ids,
                    search: l.search,
                    min_score: l.min_score,
                    min_relevance: l.min_relevance,
                    scored_only: l.scored_only,
                    unscored_only: l.unscored_only,
                    offset: l.offset,
                    limit: l.limit,
                    include_snapshots: norm_fmt == "full-json",
                };
                let bundle = api.retrieve_ranked_bundle(&opts)?;
                finalize_formatted_bundle(bundle, norm_fmt, l.output)
            }
            EntriesAction::Get(g) => {
                let norm_fmt = validate_output_format(&g.format)?;
                let bundle =
                    api.get_entries_by_refs(&g.ids, g.ranking.as_deref(), norm_fmt == "full-json")?;
                finalize_formatted_bundle(bundle, norm_fmt, g.output)
            }
            EntriesAction::Refresh(r) => run_refresh_cli_args(&api, r).await,
            EntriesAction::Archive(a) => run_archive_cli_args(&api, a),
            EntriesAction::Unarchive(u) => api.unarchive_entries(&u.ids),
            EntriesAction::Enrich { status, feed_id } => {
                api.enrich_stored_entries(&status, feed_id).await
            }
            EntriesAction::Reset => api.reset_all_entries(),
        },
        CliResource::Workspace { .. } => unreachable!("handled above without opening SQLite"),
        CliResource::Providers { action } => match action {
            ProvidersAction::List => {
                let settings = api.db.get_settings()?;
                let active = resolve_active_provider_config(&settings);
                Ok(json!({
                    "active_provider": active,
                    "providers": list_providers_json(),
                }))
            }
            ProvidersAction::Set {
                provider,
                model,
                api_url,
                wire_format,
                portal_url,
                custom_name,
            } => {
                let current_settings = api.db.get_settings()?;
                let current_pid = current_settings
                    .get("ai_provider")
                    .cloned()
                    .unwrap_or_else(|| "openrouter".to_string());
                let provider_changed = provider.is_some();
                let target_pid = provider
                    .as_deref()
                    .map(|p| get_provider_spec(p).id.to_string())
                    .unwrap_or(current_pid);
                let spec = get_provider_spec(&target_pid);

                let mut updates = HashMap::new();
                updates.insert("ai_provider".to_string(), spec.id.to_string());

                if let Some(m) = model {
                    let clean = m.trim();
                    if clean.is_empty() {
                        return Err("Decision model name cannot be empty.".to_string());
                    }
                    updates.insert("jev_model".to_string(), clean.to_string());
                } else if provider_changed {
                    updates.insert("jev_model".to_string(), spec.default_model.to_string());
                }

                if let Some(url) = api_url {
                    let clean = url.trim();
                    if !clean.starts_with("http://") && !clean.starts_with("https://") {
                        return Err(
                            "Provider Decisions API URL must start with http:// or https://."
                                .to_string(),
                        );
                    }
                    updates.insert("provider_api_url".to_string(), clean.to_string());
                } else if provider_changed && spec.id != "custom" {
                    updates.insert("provider_api_url".to_string(), spec.api_url.to_string());
                }

                if let Some(wf) = wire_format {
                    updates.insert(
                        "provider_wire_format".to_string(),
                        normalize_wire_format(&wf).to_string(),
                    );
                } else if provider_changed {
                    updates.insert(
                        "provider_wire_format".to_string(),
                        spec.wire_format.to_string(),
                    );
                }

                if let Some(pu) = portal_url {
                    updates.insert("custom_portal_url".to_string(), pu.trim().to_string());
                } else if provider_changed && spec.id != "custom" {
                    updates.insert("custom_portal_url".to_string(), String::new());
                }

                if let Some(cn) = custom_name {
                    updates.insert("custom_provider_name".to_string(), cn.trim().to_string());
                } else if provider_changed && spec.id != "custom" {
                    updates.insert("custom_provider_name".to_string(), String::new());
                }

                let updated_settings = api.db.update_settings(&updates)?;
                let active = resolve_active_provider_config(&updated_settings);
                Ok(json!({
                    "active_provider": active,
                    "settings": updated_settings,
                }))
            }
        },
    }
}

pub fn run_agent_cli_from_args(args: CliArgs) -> i32 {
    let data_dir_for_diag = args.data_dir.clone();
    let Some(resource) = args.resource else {
        return 0;
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio runtime");
    match rt.block_on(execute_cli_resource(resource, args.data_dir)) {
        Ok(val) => {
            if let Some(raw) = val.get("__raw_stdout__").and_then(|v| v.as_str()) {
                print!("{}", raw);
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".to_string())
                );
            }
            0
        }
        Err(err) => {
            let ws = AppState::resolve_workspace_inspect_only(data_dir_for_diag);
            let err_obj = build_cli_error_json(&err, &ws);
            eprintln!(
                "{}",
                serde_json::to_string_pretty(&err_obj)
                    .unwrap_or_else(|_| format!("{{\"error\": {:?}}}", err))
            );
            1
        }
    }
}

pub(crate) fn is_network_or_sandbox_feed_error(err: &str) -> bool {
    let lower = err.to_lowercase();
    lower.contains("dns")
        || lower.contains("failed to lookup address")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("name or service not known")
        || lower.contains("nodename nor servname")
        || lower.contains("no such host")
        || lower.contains("network is unreachable")
        || lower.contains("network unreachable")
        || lower.contains("host is unreachable")
        || lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("connection refused")
        || lower.contains("connect error")
        || lower.contains("error sending request")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("proxy")
}

pub(crate) fn all_feeds_failed_with_network_errors(refresh_summary: &Value) -> Option<u64> {
    let feeds_fetched = refresh_summary["feeds_fetched"].as_u64().unwrap_or(0);
    if feeds_fetched == 0 {
        return None;
    }
    let feed_errors = refresh_summary["feed_errors"].as_array()?;
    if (feed_errors.len() as u64) < feeds_fetched {
        return None;
    }
    let all_network = feed_errors.iter().all(|fe| {
        fe.get("error")
            .and_then(|v| v.as_str())
            .map(is_network_or_sandbox_feed_error)
            .unwrap_or(false)
    });
    if all_network {
        Some(feeds_fetched)
    } else {
        None
    }
}

pub(crate) fn detect_all_feeds_network_failure(refresh_summary: &Value) -> Option<String> {
    let feeds_fetched = all_feeds_failed_with_network_errors(refresh_summary)?;
    let newly_inserted = refresh_summary["newly_inserted"].as_u64().unwrap_or(0);
    let abstracts_enriched = refresh_summary["abstracts_enriched"].as_u64().unwrap_or(0);
    let entries_evaluated = refresh_summary["entries_evaluated"].as_u64().unwrap_or(0);
    if newly_inserted > 0 || abstracts_enriched > 0 || entries_evaluated > 0 {
        return None;
    }
    let feed_errors = refresh_summary["feed_errors"].as_array()?;
    let sample_title = feed_errors
        .first()
        .and_then(|fe| fe.get("title"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("feed");
    let sample_err = feed_errors
        .first()
        .and_then(|fe| fe.get("error"))
        .and_then(|v| v.as_str())
        .unwrap_or("network error");

    Some(format!(
        "Refresh failed: all {feeds_fetched} enabled RSS feed(s) failed due to network/DNS errors (0 feeds reached; first error: `{sample_title}`: {sample_err}). Do NOT report 0 new papers. {SANDBOX_REFRESH_HANDOFF_HINT}"
    ))
}

pub(crate) fn build_cli_error_json(err: &str, ws: &WorkspaceManager) -> Value {
    let data_dir = ws.get_data_dir();
    let db_path = ws.get_db_path();
    let mut err_obj = json!({
        "error": err,
        "data_dir": data_dir.to_string_lossy(),
        "db_path": db_path.to_string_lossy(),
    });
    let lower = err.to_lowercase();
    let is_popup_or_network_sandbox_err = lower.contains("could not open gui password pop-up")
        || (lower.contains("enabled rss feed(s) failed due to network/dns")
            && lower.contains("do not report 0 new papers"));
    let is_fs_or_sqlite_err = !is_popup_or_network_sandbox_err
        && (lower.contains("sqlite")
            || lower.contains("database")
            || lower.contains("read-only")
            || lower.contains("readonly")
            || lower.contains("permission denied")
            || lower.contains("failed to create")
            || lower.contains("failed to write")
            || lower.contains("failed writing")
            || lower.contains("inaccessible"));
    if is_popup_or_network_sandbox_err {
        if let Some(obj) = err_obj.as_object_mut() {
            obj.insert("hint".to_string(), json!(SANDBOX_REFRESH_HANDOFF_HINT));
        }
    } else if is_fs_or_sqlite_err {
        if let Some(obj) = err_obj.as_object_mut() {
            let st = ws.get_status();
            obj.insert("data_dir_exists".to_string(), st["data_dir_exists"].clone());
            obj.insert(
                "data_dir_writable".to_string(),
                st["data_dir_writable"].clone(),
            );
            obj.insert("db_exists".to_string(), st["db_exists"].clone());
            obj.insert("db_readable".to_string(), st["db_readable"].clone());
            obj.insert("db_writable".to_string(), st["db_writable"].clone());
            obj.insert(
                "hint".to_string(),
                json!(
                    "If running inside a sandboxed AI agent where the Data & AI Skills Folder is outside the writable workspace or mounted read-only, run write commands (such as `./rss-dr4s refresh` or `archive`) outside the sandbox, or pass `--data-dir <writable_folder>` (or `RSS_DR4S_DATA_DIR`). Read-only commands (`workspace status`, `entries list`, `entries get`, `feeds list`, `queries list`, `rankings list`) work without write access when `rss_ranking.db` is readable."
                ),
            );
        }
    }
    err_obj
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_all_feeds_network_failure_and_edge_cases() {
        // 1. All feeds failed with DNS/network errors and nothing inserted/evaluated -> returns actionable error
        let all_dns_fail = json!({
            "feeds_fetched": 2,
            "newly_inserted": 0,
            "abstracts_enriched": 0,
            "entries_evaluated": 0,
            "feed_errors": [
                { "feed_id": 1, "title": "Nature Neuroscience", "error": "error sending request for url: dns error: failed to lookup address information: Temporary failure in name resolution" },
                { "feed_id": 2, "title": "Neuron", "error": "error sending request for url: Operation not permitted (os error 1)" }
            ]
        });
        let err = detect_all_feeds_network_failure(&all_dns_fail)
            .expect("expected network failure error");
        assert!(err.contains("all 2 enabled RSS feed(s) failed due to network/DNS errors"));
        assert!(err.contains("Do NOT report 0 new papers"));
        assert!(err.contains("Do NOT retry with `--skip-scoring`"));
        assert!(err.contains("./rss-dr4s refresh"));
        assert!(err.contains("Update Feeds"));
        assert!(err.contains("./rss-dr4s entries list --format markdown"));

        // 2. Partial failure (1 of 2 feeds failed) -> None (not an all-feeds outage)
        let partial_fail = json!({
            "feeds_fetched": 2,
            "newly_inserted": 0,
            "abstracts_enriched": 0,
            "entries_evaluated": 0,
            "feed_errors": [
                { "feed_id": 1, "title": "Nature Neuroscience", "error": "dns error: failed to lookup address information" }
            ]
        });
        assert!(detect_all_feeds_network_failure(&partial_fail).is_none());

        // 3. Non-network HTTP 404 error on all feeds -> None (broken feed URL, not sandbox network block)
        let http_404 = json!({
            "feeds_fetched": 1,
            "newly_inserted": 0,
            "abstracts_enriched": 0,
            "entries_evaluated": 0,
            "feed_errors": [
                { "feed_id": 1, "title": "Old Feed", "error": "HTTP status 404 Not Found for URL https://example.org/rss" }
            ]
        });
        assert!(detect_all_feeds_network_failure(&http_404).is_none());

        // 4. Score-only refresh (0 feeds fetched) -> None
        let score_only = json!({
            "feeds_fetched": 0,
            "newly_inserted": 0,
            "abstracts_enriched": 0,
            "entries_evaluated": 0,
            "feed_errors": []
        });
        assert!(detect_all_feeds_network_failure(&score_only).is_none());

        // 5. All feeds failed with DNS error, but pre-existing entries were evaluated -> returns None,
        //    and markdown formatter still emits Network/Sandbox Warning with handoff hint.
        let evaluated_bundle = json!({
            "status": "active",
            "ranking": { "id": "default", "name": "Default Ranking", "queries": [] },
            "available_rankings": [],
            "total_matching": 0,
            "returned_count": 0,
            "counts": { "active_entries": 0, "archived_entries": 0 },
            "entries": [],
            "refresh": {
                "feeds_fetched": 1,
                "newly_inserted": 0,
                "skipped_known": 0,
                "abstracts_enriched": 0,
                "entries_evaluated": 2,
                "feed_errors": [
                    { "feed_id": 1, "title": "Nature", "error": "dns error: Temporary failure in name resolution" }
                ],
                "evaluation_errors": []
            }
        });
        assert!(detect_all_feeds_network_failure(&evaluated_bundle["refresh"]).is_none());
        let md = format_agent_bundle_as_markdown(&evaluated_bundle, None);
        assert!(md.contains("Network/Sandbox Warning:"));
        assert!(md.contains("Do NOT retry with `--skip-scoring`"));
    }

    #[test]
    fn test_build_cli_error_json_attaches_sandbox_handoff_hint() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rss_dr4s_cli_err_json_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let ws = WorkspaceManager::new(Some(tmp_dir.clone()));

        // 1. GUI popup unavailable (even with "permission denied" in stderr) -> sandbox refresh hint
        let popup_err = format!(
            "Could not open GUI password pop-up (zenity display error: Permission denied). {SANDBOX_REFRESH_HANDOFF_HINT}"
        );
        let popup_json = build_cli_error_json(&popup_err, &ws);
        assert_eq!(popup_json["hint"], json!(SANDBOX_REFRESH_HANDOFF_HINT));
        assert!(popup_json.get("db_writable").is_none());

        // 2. All-feeds network failure (even with "Permission denied" in sample_err) -> sandbox refresh hint
        let net_err = format!(
            "Refresh failed: all 3 enabled RSS feed(s) failed due to network/DNS errors (0 feeds reached; first error: `Nature`: Permission denied). Do NOT report 0 new papers. {SANDBOX_REFRESH_HANDOFF_HINT}"
        );
        let net_json = build_cli_error_json(&net_err, &ws);
        assert_eq!(net_json["hint"], json!(SANDBOX_REFRESH_HANDOFF_HINT));

        // 3. SQLite read-only error -> filesystem/SQLite hint + status fields
        let fs_json =
            build_cli_error_json("SQLite error: attempt to write a readonly database", &ws);
        assert!(fs_json["hint"].as_str().unwrap().contains("read-only"));
        assert!(fs_json.get("db_writable").is_some());

        // 4. Generic validation error -> no hint field
        let generic_json = build_cli_error_json("Feed ID 99 not found.", &ws);
        assert!(generic_json.get("hint").is_none());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn test_refresh_and_rank_fails_loudly_when_all_feeds_fail_with_network_errors() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rss_dr4s_all_feeds_net_fail_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();

        // Reserve an ephemeral port and immediately drop it so connections are refused cleanly.
        let closed_port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };

        let mut agent = AgentAPI::new(Some(tmp_dir.clone()), false).unwrap();
        agent.delegate_base_url = None;
        agent
            .db
            .upsert_feed(
                "Unreachable Feed",
                &format!("http://127.0.0.1:{closed_port}/feed.rss"),
                Some("Neuroscience"),
                None,
                Some(true),
            )
            .unwrap();

        let err = agent
            .refresh_and_rank(
                &RefreshCliOptions {
                    skip_scoring: true,
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap_err();

        assert!(err.contains("all 1 enabled RSS feed(s) failed due to network/DNS errors"));
        assert!(err.contains("Do NOT report 0 new papers"));
        assert!(err.contains("Do NOT retry with `--skip-scoring`"));
        assert!(err.contains("./rss-dr4s entries list --format markdown"));

        // Simulate a pre-existing active entry missing its local text-query score (e.g., before
        // backfill): all feeds still fail with network errors, while local scoring succeeds
        // (`entries_evaluated == 1`). Refresh should succeed AND attach `refresh.network_warning`
        // for both JSON and Markdown callers.
        for q in agent.db.list_queries(false).unwrap() {
            if let Some(qid) = q.get("id").and_then(|v| v.as_i64()) {
                agent.db.delete_query(qid).unwrap();
            }
        }
        agent
            .db
            .upsert_query(
                Some("Local Plasticity Rule"),
                Some("text_title_abstract"),
                Some("plasticity"),
                None,
                Some(1.0),
                Some(true),
                None,
            )
            .unwrap();
        let feed_id = agent.db.list_feeds().unwrap()[0]["id"].as_i64().unwrap();
        agent
            .db
            .insert_new_entries(&[json!({
                "entry_uid": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
                "feed_id": feed_id,
                "title": "Synaptic plasticity in spiking networks",
                "link": "https://example.org/paper-1",
                "authors": "Jane Doe",
                "published_at": "2026-01-01 00:00 UTC",
                "summary": "We study synaptic plasticity in spiking neural networks.",
                "abstract_source": "rss",
                "enricher_version": crate::database::CURRENT_ENRICHER_VERSION,
                "doi": ""
            })])
            .unwrap();
        {
            let conn = crate::sqlite_conn::SqliteConn::open(&agent.db.get_db_path()).unwrap();
            conn.execute_batch("DELETE FROM entry_scores;").unwrap();
        }

        let bundle = agent
            .refresh_and_rank(&RefreshCliOptions::default(), None)
            .await
            .unwrap();

        assert_eq!(bundle["refresh"]["feeds_fetched"], 1);
        assert_eq!(bundle["refresh"]["entries_evaluated"], 1);
        let warning = bundle["refresh"]["network_warning"]
            .as_str()
            .expect("expected refresh.network_warning in JSON bundle");
        assert!(warning.contains("do NOT report 0 new papers"));
        assert!(warning.contains("Do NOT retry with `--skip-scoring`"));

        let md = format_agent_bundle_as_markdown(&bundle, None);
        assert!(md.contains("Network/Sandbox Warning:"));
        assert!(md.contains("Do NOT retry with `--skip-scoring`"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
