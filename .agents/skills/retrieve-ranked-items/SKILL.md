---
name: retrieve-ranked-items
description: >-
  Retrieve, read, filter, compare, and summarize the current list of active or
  archived scientific papers in RSS-DecisionRanking4Science—including item ID and
  UID, title, full abstract, authors, journal, publication date, link, total score,
  relevance percentage, and per-query score breakdowns for any ranking configuration.
  Use this skill whenever the user asks to see their current papers, asks what is
  interesting, wants abstracts or score details, or compares ranking tabs.
---

# Retrieve & Explore Ranked Items (`retrieve-ranked-items`)

This skill retrieves the current list of papers from `rss_ranking.db` (instantly, with **zero API calls** and **no password required**), complete with titles, full abstracts, metadata, unique item IDs, and per-rule score breakdowns tailored to any **Multi-Ranking configuration**.

## 1. Item Identifiers (`id` and `entry_uid`)

Every item returned by `./rss-dr4s` carries two unique identifiers:
- **`id`** *(integer, e.g. `42`)*: Concise database primary key (`[ID: 42]`).
- **`entry_uid`** *(32-char hex SHA-256 hash, e.g. `9f86d081884c7d659a2feaa0c55ad015`)*: Deterministic content/DOI/GUID hash (`[UID: ...]`).

Both `id` and `entry_uid` (or any unambiguous 6+ character `entry_uid` prefix) are accepted by `./rss-dr4s entries get` and `./rss-dr4s entries archive` (`archive-items` skill). Keep track of item `id`s when discussing papers with the user so you can archive or inspect them on command.

---

## 2. Choosing the Best Format for AI Agent Communication

By default, `./rss-dr4s entries list` returns **all** matching items (no hidden 10-item cap). Choose `--format` based on how you will use the output:

| Format (`--format` / `-f`) | Best For | Why |
| :--- | :--- | :--- |
| **`markdown`** (`md`) | **Reading, summarizing & natural-language Q&A** *(Recommended)* | Token-efficient structured digest (~55% fewer tokens than pretty JSON) with `#rank`, `[ID \| UID]`, `Score / Max (Relevance%)`, `Title`, `Authors`, `Journal`, `Published`, `Link`, per-rule `Scores`, and full `Abstract`. |
| **`json`** *(default)* | **Programmatic filtering, scripts, `jq`, or Python** | Clean structured JSON with top-level `ranking` rule metadata, `available_rankings`, `counts`, and compact per-item `query_scores` (redundant prompt snapshots stripped). |
| **`jsonl`** | **Streaming / line-by-line processing** | Line 1 is `{"type":"meta",...}`, followed by one compact JSON object per paper. |
| **`full-json`** | **Auditing historical rule snapshots** | Includes raw point-in-time `query_snapshot` and `all_query_scores` on every item. |

### Exact JSON / JSONL Field Names
- **Top-level bundle (`json` / `full-json`, and line 1 `{"type":"meta",...}` in `jsonl`)**: `status`, `ranking` (`id`, `name`, `is_default`, `use_all_queries`, `queries`), `available_rankings`, `total_matching`, `returned_count`, `offset`, `counts`, and `entries` (plus `refresh` when returned by `./rss-dr4s refresh`).
- **Each item in `entries` (and lines 2+ in `jsonl`)**: `rank`, `id`, `entry_uid`, `title`, `authors`, `journal_title`, `feed_id`, `published_at`, `link`, **`summary`** *(the full paper abstract — note: JSON/JSONL uses `"summary"`, **not** `"abstract"`, whereas `--format markdown` renders `- **Abstract:**`)*, `status`, `created_at`, optional `evaluated_at` / `archived_at`, `is_scored`, `weighted_score`, `max_possible_score`, `relevance_pct`, and `query_scores` (`query_id`, `query_name`, `query_type`, `weight`, `enabled`, `normalized_score`, `weighted_contribution`, optional `confidence`, `raw_outcome_text`).

> **Avoiding Stdout Truncation on Large Lists:** If `counts.active_entries` is large (e.g., 40+ papers with full abstracts) and your agent environment truncates long terminal outputs, either:
> - Write directly to a file with `--output ./ranked_items.md` and read it in sections, **or**
> - Paginate with `--offset 0 --limit 25`, `--offset 25 --limit 25`, **or**
> - Filter with `--min-relevance`, `--min-score`, `--search`, or `--feed-id`.

---

## 3. Retrieve Ranked Items (CLI Commands)

```bash
# 1. Retrieve ALL active items under the Primary / Default Ranking as Markdown
./rss-dr4s entries list --format markdown

# 2. Retrieve items ranked under a specific Multi-Ranking tab (by name or ID)
./rss-dr4s entries list --ranking "Spiking & Plasticity" --format markdown

# 3. Retrieve items ranked across ALL queries (ignoring tab subsets)
./rss-dr4s entries list --ranking all --format markdown

# 4. List all configured ranking tabs and their included rules
./rss-dr4s rankings list

# 5. Filter by minimum relevance %, minimum weighted score, keyword search, or feed
./rss-dr4s entries list --min-relevance 50 --format markdown
./rss-dr4s entries list --min-score 1.5 --ranking "Default Ranking" --format markdown
./rss-dr4s entries list --search "hippocampus" --format markdown
./rss-dr4s entries list --feed-ids 1 3 --format markdown

# 6. Inspect specific item(s) by numeric ID or entry_uid hash
./rss-dr4s entries get --ids 42 45 --format markdown

# 7. Browse recently archived papers (retained for 30 days)
./rss-dr4s entries list --status archived --limit 25 --format markdown
```

---

## 4. HTTP REST API Equivalent (When Desktop App is Open on `127.0.0.1:8765`)

- `GET /api/agent/entries?status=active&ranking=Default%20Ranking&format=markdown` — Returns the structured agent bundle (plus `"markdown"` digest string when `format=markdown`). Supports `ranking`, `status`, `feed_id`, `feed_ids`, `search`, `min_score`, `min_relevance`, `scored_only`, `unscored_only`, `offset`, `limit`.
