# RSS-DecisionRanking4Science — Architecture & AI Agent Guide

**RSS-DecisionRanking4Science** is a local scientific journal RSS reader and relevance ranker powered by structured **Decision Models** (`systemone` & `openai_decisions` wire protocols—with **TypeSafe Jev** (`typesafe/jev-1.14`) as the primary default model alongside Cloudflare Clef, Perplexity Decider, OpenAI Decisions, and custom/local gateways) and **fast local Text Queries**.

It allows researchers and AI agents to refresh scientific RSS/Atom/RDF feeds in the background (with a lightweight OS password pop-up when an encrypted API key is needed—without opening the full desktop app), retrieve the complete ranked paper list with full abstracts, IDs, and per-query scores for any ranking configuration, triage and archive items in natural language, and manage feeds, Text/Decision rules, Multi-Ranking tabs, and portable TOML configs.

---

## 1. Self-Contained Data & AI Skills Folder

RSS-DecisionRanking4Science stores its database, encrypted API key, local CLI wrapper (`./rss-dr4s` / `rss-dr4s.cmd`), and AI Agent skills (`AGENTS.md`, `GEMINI.md`, `CLAUDE.md`, `.agents/skills/*`) together in a single **Data & AI Skills Folder** (by default `~/RSS-DecisionRanking4Science`, or a custom folder chosen in the app's **🤖 AI Skills & Info** frame).

```text
~/RSS-DecisionRanking4Science/        # Active Data & AI Skills Folder
├── rss_ranking.db                    # SQLite WAL database (feeds, queries, rankings, entries, scores)
├── secrets.enc                       # PBKDF2-HMAC-SHA256 + AES-256-GCM encrypted provider API keys
├── rss-dr4s                          # Local CLI wrapper script (Linux / macOS)
├── rss-dr4s.cmd                      # Local CLI wrapper script (Windows)
├── AGENTS.md                         # Architecture & AI Agent instructions
├── GEMINI.md                         # Antigravity / Gemini CLI instructions
├── CLAUDE.md                         # Claude Code instructions
└── .agents/
    └── skills/
        ├── refresh-and-rank/         # Refresh feeds (with OS password pop-up), score & return full list
        │   └── SKILL.md
        ├── retrieve-ranked-items/    # Retrieve papers, full abstracts, IDs & scores per ranking tab
        │   └── SKILL.md
        ├── archive-items/            # Archive/restore items by ID/UID, --all, --except, or score thresholds
        │   └── SKILL.md
        ├── manage-rss-feeds/         # Add, tag, test/preview, and manage RSS/Atom/RDF feeds
        │   └── SKILL.md
        ├── manage-text-queries/      # List, create, edit, weight & remove Author/Title/Abstract text queries
        │   └── SKILL.md
        ├── manage-decision-queries/  # List, create, edit, weight & remove Decision queries & Multi-Ranking tabs
        │   └── SKILL.md
        └── import-export-config/     # Export & import TOML feeds, rules, and rankings
            └── SKILL.md
```

### Key Architectural Principles
1. **SQLite WAL Mode Concurrency (`rss_ranking.db`)**:
   - The database uses `PRAGMA journal_mode=WAL;`.
   - Every CLI action (`./rss-dr4s refresh`, `entries archive`, `feeds ...`, `queries ...`) writes directly to `rss_ranking.db`. If the desktop app is already open, an automatic SQLite change watcher updates the UI live; if the desktop app is opened later, the updated list is immediately ready.
2. **Item Identifiers (`id` & `entry_uid`), Incremental Memory & 1-Month Archive Retention**:
   - Every paper has both a concise integer primary key `id` (e.g. `42`) and a deterministic 32-char SHA-256 `entry_uid` (computed from DOI, GUID, or canonical link). Both are returned in all item listings and accepted by `entries get`, `entries archive`, and `entries unarchive`.
   - Both `status = 'active'` and `status = 'archived'` entries remain in `entries`. Future feed updates check `get_known_entry_uids()` and **only evaluate genuinely new papers**.
   - Archived entries older than 30 days (`archived_at` / `created_at`) are automatically pruned.
3. **Normalized Weighted Sum, Local Text Queries, Negative Weights & Multi-Ranking**:
   - Every query $q$ produces a normalized score $s_{e,q} \in [0.0, 1.0]$ stored in `entry_scores`:
     - **`text_author` (Author List Only, Local & Free)**: Accent- and format-invariant (`Muller` = `Müller`, `J Doe`, `Jane Doe`, `Doe`, `AND`/`OR`/`NOT`); $s_{e,q} \in \{0.0, 1.0\}$.
     - **`text_title_abstract` (Title/Abstract Only, Local & Free)**: Accent-invariant word wildcards (`neur*`), exact `"phrases"`, and `AND`/`OR`/`NOT`; $s_{e,q} \in \{0.0, 1.0\}$.
     - **`noul` (Yes/No Decision-Model Probability)**: $s_{e,q} = P(\text{true}) \in [0.0, 1.0]$.
     - **`score` (Ordered Decision-Model Rubric with $K \ge 2$ levels)**: $s_{e,q} = \frac{\sum_{i=0}^{K-1} i \cdot p_i}{K - 1} \in [0.0, 1.0]$.
   - Each query has a weight $w_q \in \mathbb{R}$ ($w_q > 0$ boosts, $w_q < 0$ penalizes).
   - **Multi-Ranking Tabs (`rankings`)**: Both the primary **Default Ranking** and custom ranking tabs select any subset of queries $Q_r \subseteq Q$. Total score $R_r(e) = \sum_{q \in Q_r} w_q \cdot s_{e,q}$ is computed dynamically on the fly with **zero extra API calls**.
4. **Historical Query Snapshots (`entry_scores`)**:
   - When an article is evaluated, `entry_scores` stores the point-in-time snapshot of each query (`query_name_snapshot`, `query_type_snapshot`, `weight_snapshot`, `weighted_score_snapshot`, `raw_outcome_text`, `confidence`, and `query_snapshot_json` without a cascading foreign key to `queries`).

---

## 2. End-to-End Natural-Language Reading Workflow (No GUI Needed)

### A. Refresh Feeds & Perform Ranking (`refresh-and-rank` skill)

- **Never ask the user to type their password in chat.** `./rss-dr4s refresh` automatically opens a **lightweight OS password pop-up** (`zenity`/`kdialog`/`yad`/`tk` on Linux, AppleScript on macOS, WinForms on Windows) when `secrets.enc` needs unlocking, runs RSS fetching + abstract waterfall enrichment + Decision-Model scoring in the background, and returns the **full ranked list**.
- Run outside display/network-blocking sandboxes so the pop-up and HTTPS calls can run:

```bash
# Refresh all enabled feeds, score papers, and return the full ranked list in compact Markdown
./rss-dr4s refresh --format markdown

# Refresh and view under a specific Multi-Ranking tab (or --format json / --output ./papers.md)
./rss-dr4s refresh --ranking "Spiking Models & Plasticity" --format markdown

# Score unscored active items ONLY without fetching RSS feeds (e.g., after adding a Decision query)
./rss-dr4s refresh --score-only --format markdown

# Refresh feeds, enrich abstracts & score local Text Queries ONLY (no password / no AI API calls)
./rss-dr4s refresh --skip-scoring --format markdown
```

### B. Retrieve & Explore Ranked Items (`retrieve-ranked-items` skill)

`./rss-dr4s entries list` returns **all** matching items (full abstracts, `id`, `entry_uid`, rank, metadata, and per-query score breakdowns) with zero API calls:

```bash
# Retrieve full active list as token-efficient Markdown (or --format json / --format jsonl)
./rss-dr4s entries list --format markdown

# Retrieve items under a specific Multi-Ranking tab (or --ranking all)
./rss-dr4s entries list --ranking "Spiking Models & Plasticity" --format markdown

# Filter by minimum relevance %, minimum weighted score, search text, or feed IDs
./rss-dr4s entries list --min-relevance 50 --format markdown
./rss-dr4s entries list --search "plasticity" --feed-ids 1 2 --format markdown

# Inspect specific item(s) by numeric ID or entry_uid hash
./rss-dr4s entries get --ids 42 45 --format markdown
```

### C. Archive or Restore Items (`archive-items` skill)

```bash
# Archive specific items by numeric ID, full entry_uid, or unambiguous 6+ char entry_uid prefix
./rss-dr4s entries archive --ids 12 15 19

# Keep selected papers active and archive everything else (aborts safely if any --except ID is unknown)
./rss-dr4s entries archive --all --except 14 22

# Archive all active items (or below a relevance/score threshold, with optional --dry-run)
./rss-dr4s entries archive --all
./rss-dr4s entries archive --below-relevance 35 --ranking "Default Ranking" --dry-run

# Restore archived items back to active
./rss-dr4s entries unarchive --ids 12 15

# Reset all RSS entries (active & archived) to start over blank
./rss-dr4s entries reset
```

---

## 3. Managing Feeds, Queries, Providers & TOML Configs

### A. Managing RSS Feeds (`manage-rss-feeds` skill)

```bash
./rss-dr4s feeds list
./rss-dr4s feeds test --url "https://www.nature.com/neuro.rss" --max-entries 5
./rss-dr4s feeds add \
  --url "https://www.nature.com/neuro.rss" \
  --title "Nature Neuroscience" \
  --category "Neuroscience" \
  --tags "neuroscience" "peer-reviewed" \
  --test
./rss-dr4s feeds remove --url "https://www.nature.com/neuro.rss"
```

### B. Managing Text & Decision Queries, Weights & Multi-Ranking Tabs (`manage-text-queries` & `manage-decision-queries` skills)

```bash
./rss-dr4s queries list

./rss-dr4s queries set \
  --name "Key Collaborators & Labs" \
  --type text_author \
  --weight 1.5 \
  --instructions "J Doe OR Sofia Muller OR Rossi"

./rss-dr4s queries set \
  --name "Spiking & Plasticity Keywords" \
  --type text_title_abstract \
  --weight 1.5 \
  --instructions 'neur* AND (spik* OR "synaptic plasticity") AND NOT (fmri OR eeg)'

./rss-dr4s queries set \
  --name "Uses fMRI or EEG (Penalty)" \
  --type noul \
  --weight -1.0 \
  --instructions "Does this paper primarily rely on or report functional MRI (fMRI) or electroencephalography (EEG) experiments/data?" \
  --true-desc "The study uses, analyzes, or focuses on fMRI or EEG data." \
  --false-desc "The study does not involve fMRI or EEG."

./rss-dr4s queries set \
  --name "Computational / AI Methodology Depth" \
  --type score \
  --weight 2.0 \
  --instructions "Rate the depth of computational modeling, machine learning, or quantitative data analysis in this paper." \
  --levels \
    "No computational, statistical, or modeling focus mentioned" \
    "Uses standard statistical or bioinformatics tools as a minor component" \
    "Develops or heavily applies advanced computational models, algorithms, or AI"

./rss-dr4s queries weight --name "Uses fMRI or EEG (Penalty)" --weight -1.5

./rss-dr4s rankings list
./rss-dr4s rankings set --default --new-name "Core Neuroscience" --queries "Spiking & Plasticity Keywords" "Computational / AI Methodology Depth"
./rss-dr4s rankings reset-default
./rss-dr4s rankings set \
  --name "Spiking Models & Plasticity" \
  --queries "Spiking & Plasticity Keywords" "Computational / AI Methodology Depth" "Uses fMRI or EEG (Penalty)"
./rss-dr4s rankings remove --name "Spiking Models & Plasticity"
./rss-dr4s queries remove --name "Uses fMRI or EEG (Penalty)"
```

### C. Configuring Decision Providers, API URL & Model Name

Supported presets across `systemone` and `openai_decisions`: `openrouter`, `nanogpt`, `ofox`, `typesafe`, `perplexity`, `openai-decisions`, `local-decider`, `litellm`, `custom`.

```bash
./rss-dr4s providers list
./rss-dr4s providers set --provider nanogpt
./rss-dr4s providers set --provider perplexity --model "pplx-decider-latest"
./rss-dr4s providers set --provider openai-decisions --model "gpt-6-luna"
./rss-dr4s providers set \
  --provider custom \
  --custom-name "My Lab Decision Gateway" \
  --api-url "https://decisions.mylab.org/v1/systemone" \
  --wire-format systemone \
  --model "cloudflare/clef"
```

### D. Exporting & Importing Feeds + Filter Rules as TOML (`import-export-config` skill)

```bash
./rss-dr4s config export --file ./rss_ranking_config.toml
./rss-dr4s config import --file ./rss_ranking_config.toml --dry-run
./rss-dr4s config import --file ./rss_ranking_config.toml --on-conflict override-all
./rss-dr4s config import --file ./rss_ranking_config.toml --on-conflict skip-existing
```

---

## 4. HTTP REST API for Agents (When Desktop App is Open on `127.0.0.1:8765`)

- `GET /api/agent/entries` — Retrieve agent-optimized ranked items (`?status=active&ranking=<name|id|default|all>&format=json|markdown&min_score=...&min_relevance=...&search=...&limit=...&offset=...`).
- `POST /api/agent/entries/archive` — Archive by `{ "ids": [...] }`, `{ "all": true, "except": [...] }`, or `{ "below_relevance": 35.0, "ranking": "...", "dry_run": false }`.
- `POST /api/agent/entries/unarchive` — Restore archived entries `{ "ids": [...] }`.
- `GET /api/feeds` / `POST /api/agent/feeds` — List or idempotently upsert RSS feeds.
- `GET /api/queries` / `POST /api/agent/queries` — List or idempotently upsert Text and Decision queries.
- `GET /api/rankings` / `PUT /api/rankings/default` / `POST /api/agent/rankings` — Manage primary and custom Multi-Ranking tabs.
- `GET /api/config/export` / `POST /api/config/export-file` / `POST /api/config/import/preview` / `POST /api/config/import/apply` — TOML config export and conflict-checked import.
- `GET /api/entries?status=active` / `POST /api/entries/archive-bulk` / `POST /api/entries/reset-all` — Core UI & bulk endpoints.
