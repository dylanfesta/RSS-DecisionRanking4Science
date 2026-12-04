---
name: refresh-and-rank
description: >-
  Refresh scientific RSS/Atom feeds in the background, enrich missing abstracts,
  unlock the Decision-Model API key via a lightweight OS password pop-up (without
  opening the full desktop app), score papers, and return the full updated ranked
  list. Use this skill whenever the user asks to refresh, update, fetch new papers,
  score unscored active papers, or update and retrieve their ranked reading list.
---

# Refresh Feeds & Perform Ranking (`refresh-and-rank`)

This skill refreshes enabled scientific RSS/Atom/RDF feeds, downloads full abstracts when missing or truncated, evaluates both **local Text Queries** and **AI Decision-Model Queries** (`noul` / `score`), saves all results into `rss_ranking.db`, and returns the **complete updated ranked paper list**—all without opening the full desktop application.

## 1. Security & Execution Rules (Read First)

1. **NEVER ask the user to type or paste their encryption password in the chat.**
   - When AI Decision-Model queries are enabled and `secrets.enc` is locked, `./rss-dr4s refresh` automatically opens a **small native OS password pop-up dialog** on the user's screen (`zenity` / `kdialog` / `yad` / `tk` on Linux, AppleScript dialog on macOS, WinForms dialog on Windows).
   - The password unlocks `secrets.enc` strictly in ephemeral process RAM, runs all background fetching and scoring, and is cleared when the CLI exits.
2. **Run outside display/network-blocking sandboxes with a generous timeout.**
   - Because `refresh` opens a native GUI password pop-up and makes live HTTPS requests to journal RSS feeds, abstract APIs, and your Decision-Model provider, execute `./rss-dr4s refresh` **outside any restricted sandbox** (with GUI display and network access enabled) and allow at least **120–180 seconds** for the user to enter their password and for concurrent scoring to finish.
3. **Zero pop-up when no key unlock is needed.**
   - If only local Text Queries (`text_author`, `text_title_abstract`) are enabled, if using `local-decider`, or if the desktop app is already open and unlocked on `127.0.0.1:8765`, `refresh` runs immediately with **no password prompt**.

---

## 2. Refresh & Return the Full Ranked List

Run `./rss-dr4s refresh` with `--format markdown` (recommended for reading and summarizing full abstracts & scores) or `--format json`:

```bash
# Refresh all enabled feeds, score papers, and return the full ranked list as Markdown
./rss-dr4s refresh --format markdown

# Refresh and view the returned list under a specific Multi-Ranking tab
./rss-dr4s refresh --ranking "Spiking & Plasticity" --format markdown

# Refresh and return structured JSON instead of Markdown
./rss-dr4s refresh --format json
```

### What Happens Automatically
1. **Password Pop-up (if needed)**: Prompts once on-screen (allowing up to 3 attempts on typos; exits cleanly if the user clicks Cancel).
2. **Concurrent RSS Fetch & Deduplication**: Fetches enabled feeds in parallel and skips all previously seen `active` and `archived` papers (`entry_uid`).
3. **7-Stage Abstract Waterfall Enrichment**: Upgrades missing, short, or standfirst/teaser summaries into full scientific abstracts via arXiv, Crossref, OpenAlex, PubMed, Europe PMC, Semantic Scholar, and publisher metadata.
4. **Local Text + Concurrent Decision-Model Ranking**: Scores new papers—and any pre-existing active papers missing scores for enabled rules—saving point-in-time query snapshots into `rss_ranking.db`.
5. **Returns Full Ranked List**: Outputs the `refresh` summary (`feeds_fetched`, `newly_inserted`, `skipped_known`, `abstracts_enriched`, `entries_evaluated`) followed by every active paper in `entries` with its `rank`, numeric `id`, `entry_uid`, `title`, `authors`, `journal_title`, `feed_id`, `published_at`, `link`, `weighted_score`, `max_possible_score`, `relevance_pct`, per-rule `query_scores` breakdown, and full abstract (`"summary"` in `--format json` / `jsonl` / `full-json`, rendered as `- **Abstract:**` in `--format markdown`—note there is no `"abstract"` key in JSON/JSONL).

---

## 3. Useful Variants

```bash
# Score unscored active papers ONLY without fetching RSS feeds
# (ideal right after adding or editing a Decision query via manage-decision-queries)
./rss-dr4s refresh --score-only --format markdown

# Refresh only a single feed by ID
./rss-dr4s refresh --feed-id 3 --format markdown

# Refresh feeds, enrich abstracts, and run local Text Queries ONLY (no password / no AI API calls)
./rss-dr4s refresh --skip-scoring --format markdown

# Write the full refreshed & ranked digest to a file (useful if 50+ full abstracts might exceed bash stdout limits)
./rss-dr4s refresh --format markdown --output ./latest_ranked_papers.md
```

---

## 4. Natural-Language Workflow After Refreshing

1. **Inspect & Summarize**: Read the returned ranked list (titles, full abstracts, and per-query score breakdowns) to answer the user's natural-language questions (e.g., *"What is interesting today?"*, *"Any papers on dendritic computation?"*). Mention item `[ID: <id>]` alongside papers you highlight so follow-up triage is effortless.
2. **Switch Rankings Instantly (0 API Calls)**: Use the `retrieve-ranked-items` skill (`./rss-dr4s entries list --ranking "<Tab Name>" --format markdown`) to re-view the papers under any other ranking configuration.
3. **Triage & Archive**: When the user asks to archive everything, archive specific papers, or keep a few and archive the rest, use the `archive-items` skill (`./rss-dr4s entries archive ...`). When the user later opens the desktop UI, the updated and triaged list is immediately ready.
