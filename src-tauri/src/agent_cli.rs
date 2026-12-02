use crate::abstract_enricher::{
    count_entries_needing_enrichment, enrich_entries_missing_abstracts, EnricherEndpoints,
};
use crate::config_toml::{
    apply_toml_import, export_to_toml_with_counts, preview_toml_import, ImportApplyOptions,
};
use crate::database::{Database, CURRENT_ENRICHER_VERSION};
use crate::jev_client::{
    get_provider_spec, list_providers_json, normalize_wire_format, resolve_active_provider_config,
};
use crate::rss_service::fetch_and_parse_feed;
use crate::skills_provisioner::{expand_tilde, WorkspaceManager};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

pub struct AgentAPI {
    pub db: Database,
    pub workspace: WorkspaceManager,
}

impl AgentAPI {
    pub fn new(data_dir: Option<PathBuf>, seed_defaults: bool) -> Result<Self, String> {
        let workspace = match data_dir {
            Some(d) => WorkspaceManager::new_for_dir(d),
            None => WorkspaceManager::new(None),
        };
        let db = Database::new(workspace.get_db_path(), seed_defaults)?;
        Ok(Self { db, workspace })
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
        let mut parsed = fetch_and_parse_feed(url, None, None, max_entries).await?;
        let known_summaries = self.db.get_known_entry_summaries()?;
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
                enrich_entries_missing_abstracts(&mut unseen_batch, &EnricherEndpoints::default())
                    .await;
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
        let def_rk = self.db.get_default_ranking()?;
        let def_name = def_rk["name"].as_str().unwrap_or("Default Ranking");
        let mut force_all = false;
        let resolved_ranking_id = match ranking.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            None => None,
            Some(r_str) if r_str.eq_ignore_ascii_case("default") => None,
            Some(r_str) if r_str.eq_ignore_ascii_case("all") => {
                force_all = true;
                None
            }
            Some(r_str) => {
                if let Ok(rid) = r_str.parse::<i64>() {
                    Some(rid)
                } else if r_str.eq_ignore_ascii_case(def_name) {
                    None
                } else if let Some(rk) = self.db.get_ranking_by_name(r_str)? {
                    rk.get("id").and_then(|v| v.as_i64())
                } else {
                    return Err(format!("Ranking '{}' not found.", r_str));
                }
            }
        };
        let slice = feed_id.as_ref().map(std::slice::from_ref);
        let entries = self.db.list_entries_with_ranking_opts(
            status,
            slice,
            search,
            resolved_ranking_id,
            None,
            force_all,
        )?;
        let cap = limit.max(1);
        Ok(entries.into_iter().take(cap).collect())
    }

    pub fn get_default_ranking(&self) -> Result<Value, String> {
        self.db.get_default_ranking()
    }

    pub fn list_rankings(&self) -> Result<Vec<Value>, String> {
        self.db.list_rankings()
    }

    fn resolve_query_refs(&self, queries: &[String], ranking_label: &str) -> Result<Vec<i64>, String> {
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
            let rk = self
                .db
                .update_default_ranking(target_name, resolved_ids_opt.as_deref(), use_all)?;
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
        let endpoints = EnricherEndpoints::default();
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
        let candidates = count_entries_needing_enrichment(&batch, &endpoints);
        let enriched_count = enrich_entries_missing_abstracts(&mut batch, &endpoints).await;

        let mut checked_ids = Vec::with_capacity(orig_map.len());
        let mut upgraded = Vec::new();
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
                upgraded.push((*eid, new_sum));
            }
        }
        self.db.apply_abstract_enrichment_upgrades(
            &checked_ids,
            &upgraded,
            false,
            CURRENT_ENRICHER_VERSION,
        )?;
        Ok(json!({
            "candidates_checked": candidates,
            "enriched_count": enriched_count,
            "updated_entry_ids": upgraded.iter().map(|(id, _)| *id).collect::<Vec<i64>>(),
        }))
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "rss-dr4s",
    about = "RSS-DecisionRanking4Science Agent CLI — Manage RSS feeds, Decision & Text queries, TOML configs, and ranked entries"
)]
pub struct CliArgs {
    #[arg(long = "data-dir")]
    pub data_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub resource: Option<CliResource>,
}

#[derive(Subcommand, Debug)]
pub enum CliResource {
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
    /// Inspect ranked active or archived entries
    Entries {
        #[command(subcommand)]
        action: EntriesAction,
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
    /// List all configured Jev queries and weights as JSON
    List,
    /// Create or update a Jev query (by --name or --id) with positive or negative weight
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
    /// Delete a Jev query by --id or --name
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
    /// List ranked entries as JSON
    List {
        #[arg(long, default_value = "active")]
        status: String,
        #[arg(long = "feed-id")]
        feed_id: Option<i64>,
        #[arg(long)]
        search: Option<String>,
        /// Optional custom ranking name or ID (defaults to global 'all' ranking)
        #[arg(long)]
        ranking: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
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

pub async fn execute_cli_resource(
    resource: CliResource,
    data_dir: Option<PathBuf>,
) -> Result<Value, String> {
    let api = AgentAPI::new(data_dir, true)?;

    match resource {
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
                    None => api
                        .workspace
                        .get_data_dir()
                        .join("rss_ranking_config.toml"),
                };
                if let Some(parent) = target_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("Failed to create directory: {}", e))?;
                    }
                }
                std::fs::write(&target_path, &toml_text).map_err(|e| {
                    format!("Failed to write TOML file '{}': {}", target_path.display(), e)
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
                    format!("Failed to read TOML file '{}': {}", resolved_path.display(), e)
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
                                        let existing_title = fc.existing["title"]
                                            .as_str()
                                            .unwrap_or("");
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
            EntriesAction::List {
                status,
                feed_id,
                search,
                ranking,
                limit,
            } => {
                let entries = api.list_entries_for_ranking(
                    &status,
                    feed_id,
                    search.as_deref(),
                    ranking.as_deref(),
                    limit,
                )?;
                let counts = api.db.get_counts()?;
                Ok(json!({
                    "entries": entries,
                    "counts": counts,
                }))
            }
            EntriesAction::Enrich { status, feed_id } => {
                api.enrich_stored_entries(&status, feed_id).await
            }
            EntriesAction::Reset => api.reset_all_entries(),
        },
        CliResource::Workspace { action } => match action {
            WorkspaceAction::Status => Ok(api.workspace.get_status()),
            WorkspaceAction::Resync => api.workspace.provision_workspace(),
        },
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
            eprintln!(
                "{}",
                serde_json::to_string_pretty(&json!({ "error": err }))
                    .unwrap_or_else(|_| format!("{{\"error\": {:?}}}", err))
            );
            1
        }
    }
}
