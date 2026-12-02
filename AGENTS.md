# RSS-DecisionRanking4Science — Architecture & AI Agent Guide

**RSS-DecisionRanking4Science** is a local scientific journal RSS reader and relevance ranker powered by structured **Decision Models** (`systemone` & `openai_decisions` wire protocols—with **TypeSafe Jev** (`typesafe/jev-1.14`) as the primary default model alongside Cloudflare Clef, Perplexity Decider, OpenAI Decisions, and custom/local gateways) and **fast local Text Queries**.

It allows researchers and AI agents to curate scientific RSS/Atom/RDF feeds, define both **fast local Text Queries** (`text_author` for Author Lists and `text_title_abstract` for Title/Abstract wildcards & Boolean logic) and **AI Decision Queries** (`noul` Yes/No probabilities and `score` ordered rubrics) with **positive or negative weights**, organize **Multi-Ranking Tabs** (including full customization of the primary **Default Ranking**) over query subsets recalculated on the fly with zero extra API calls, and rank newly published papers while remembering all previously seen or archived papers.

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
        ├── manage-rss-feeds/         # Skill for adding, tagging, testing, and managing RSS feeds
        │   └── SKILL.md
        ├── manage-text-queries/      # Skill for fast local Author List & Title/Abstract text queries
        │   └── SKILL.md
        ├── manage-decision-queries/  # Skill for creating, editing, and weighting Decision queries & rankings
        │   └── SKILL.md
        └── import-export-config/     # Skill for exporting & importing TOML feeds, rules, and rankings
            └── SKILL.md
```

### Key Architectural Principles
1. **SQLite WAL Mode Concurrency (`rss_ranking.db`)**:
   - The database uses `PRAGMA journal_mode=WAL;`.
   - When an AI agent runs CLI commands (`./rss-dr4s feeds ...` or `./rss-dr4s queries ...`), changes are written directly to `rss_ranking.db` and are **immediately live** in the open Tauri desktop window via an automatic SQLite change watcher.
2. **Incremental Memory (New Entries Only) & 1-Month Archive Retention**:
   - Every RSS entry is hashed into a deterministic `entry_uid` (from its DOI, GUID, or canonical link).
   - Both `status = 'active'` and `status = 'archived'` entries remain in the `entries` table. Future feed updates check `get_known_entry_uids()` and **only evaluate genuinely new papers** with your configured Decision Model.
   - When the app is opened, any archived entry older than 1 month (30 days since `archived_at` / `created_at`) is automatically pruned.
3. **Normalized Weighted Sum, Local Text Queries, Negative Weights & Multi-Ranking**:
   - Every query $q$ produces a normalized score $s_{e,q} \in [0.0, 1.0]$ stored in `entry_scores`:
     - **`text_author` (Author List Only, Local & Free)**: Accent- and format-invariant (`Muller` = `Müller`, `J Doe`, `Jane Doe`, `Doe`, `AND`/`OR`/`NOT`); $s_{e,q} \in \{0.0, 1.0\}$.
     - **`text_title_abstract` (Title/Abstract Only, Local & Free)**: Accent-invariant word wildcards (`neur*`), exact `"phrases"`, and `AND`/`OR`/`NOT`; $s_{e,q} \in \{0.0, 1.0\}$.
     - **`noul` (Yes/No Decision-Model Probability)**: $s_{e,q} = P(\text{true}) \in [0.0, 1.0]$.
     - **`score` (Ordered Decision-Model Rubric with $K \ge 2$ levels)**: $s_{e,q} = \frac{\sum_{i=0}^{K-1} i \cdot p_i}{K - 1} \in [0.0, 1.0]$.
   - Each query has a weight $w_q \in \mathbb{R}$:
     - **Positive weight ($w_q > 0$)**: Boosts papers matching the query.
     - **Negative weight ($w_q < 0$)**: Penalizes/subtracts from the ranking when a paper matches an unwanted topic or methodology (e.g., `Uses fMRI or EEG (Penalty)` with $w_q = -1.0$).
   - **Multi-Ranking Tabs (`rankings`)**: Both the primary **Default Ranking** and custom ranking tabs can select any subset of queries $Q_r \subseteq Q$ and be renamed freely. Total score $R_r(e) = \sum_{q \in Q_r} w_q \cdot s_{e,q}$ is computed dynamically on the fly, so **creating/modifying ranking tabs or changing query weights re-ranks all papers instantly without making new Decision API calls**. Archiving an article removes it from all active ranking lists while retaining all per-query scores in Archive.
4. **Historical Query Snapshots (`entry_scores`)**:
   - When an article is evaluated, `entry_scores` stores the complete snapshot of each query at the time the test was run (`query_name_snapshot`, `query_type_snapshot`, `weight_snapshot`, `weighted_score_snapshot`, `raw_outcome_text`, `confidence`, and `query_snapshot_json` without a cascading foreign key to `queries`).
   - If a query's name, instructions, or criteria are later modified (or the query is deleted), already-evaluated articles preserve and display their exact query breakdown from the time their test was run.

---

## 2. Using AI Agents to Manage Feeds & Queries

AI agents operating inside the Data & AI Skills Folder (or repository root) should use the **`./rss-dr4s` Agent CLI** (which works whether the Tauri desktop app is running or closed and always outputs structured JSON), or the idempotent HTTP endpoints when the desktop app is open (`127.0.0.1:8765`).

### A. Managing RSS Feeds (`manage-rss-feeds` skill)

```bash
# 1. List all configured RSS feeds
./rss-dr4s feeds list

# 2. Test / preview a feed URL before adding
./rss-dr4s feeds test --url "https://www.nature.com/neuro.rss" --max-entries 5

# 3. Add or update (upsert by URL) an RSS feed with category and tags (auto-detects title if --title omitted)
./rss-dr4s feeds add \
  --url "https://www.nature.com/neuro.rss" \
  --title "Nature Neuroscience" \
  --category "Neuroscience" \
  --tags "neuroscience" "peer-reviewed" \
  --test

# 4. Remove a feed by URL or ID
./rss-dr4s feeds remove --url "https://www.nature.com/neuro.rss"
```

### B. Managing Text & Decision Queries, Weights & Multi-Ranking Tabs (`manage-text-queries` & `manage-decision-queries` skills)

```bash
# 1. List all queries (Text & Decision) and their current weights
./rss-dr4s queries list

# 2. Add a fast local Author List query (accent-invariant: Muller == Müller; supports J Doe, Jane Doe, Doe)
./rss-dr4s queries set \
  --name "Key Collaborators & Labs" \
  --type text_author \
  --weight 1.5 \
  --instructions "J Doe OR Sofia Muller OR Rossi"

# 3. Add a fast local Title/Abstract query (wildcards neur*, "phrases", AND/OR/NOT — zero AI calls)
./rss-dr4s queries set \
  --name "Spiking & Plasticity Keywords" \
  --type text_title_abstract \
  --weight 1.5 \
  --instructions 'neur* AND (spik* OR "synaptic plasticity") AND NOT (fmri OR eeg)'

# 4. Add or update a Yes/No (`noul`) Decision query (positive or negative weight)
./rss-dr4s queries set \
  --name "Uses fMRI or EEG (Penalty)" \
  --type noul \
  --weight -1.0 \
  --instructions "Does this paper primarily rely on or report functional MRI (fMRI) or electroencephalography (EEG) experiments/data?" \
  --true-desc "The study uses, analyzes, or focuses on fMRI or EEG data." \
  --false-desc "The study does not involve fMRI or EEG."

# 5. Add or update an Ordered Rubric (`score`) Decision query (2+ levels from lowest to highest)
./rss-dr4s queries set \
  --name "Computational / AI Methodology Depth" \
  --type score \
  --weight 2.0 \
  --instructions "Rate the depth of computational modeling, machine learning, or quantitative data analysis in this paper." \
  --levels \
    "No computational, statistical, or modeling focus mentioned" \
    "Uses standard statistical or bioinformatics tools as a minor component" \
    "Develops or heavily applies advanced computational models, algorithms, or AI"

# 6. Quickly change a query's weight by name (immediately re-calculates rankings!)
./rss-dr4s queries weight --name "Uses fMRI or EEG (Penalty)" --weight -1.5

# 7. Customize the primary ranking ("Default Ranking") or additional Multi-Ranking Tabs
./rss-dr4s rankings list
./rss-dr4s rankings set --default --new-name "Core Neuroscience" --queries "Spiking & Plasticity Keywords" "Computational / AI Methodology Depth"
./rss-dr4s rankings reset-default
./rss-dr4s rankings set \
  --name "Spiking Models & Plasticity" \
  --queries "Spiking & Plasticity Keywords" "Computational / AI Methodology Depth" "Uses fMRI or EEG (Penalty)"
./rss-dr4s entries list --status active --ranking "Spiking Models & Plasticity" --limit 10
./rss-dr4s rankings remove --name "Spiking Models & Plasticity"

# 8. Remove a query by name or ID
./rss-dr4s queries remove --name "Uses fMRI or EEG (Penalty)"
```

### C. Configuring Decision Providers, API URL & Model Name

RSS-DecisionRanking4Science natively supports **all major System One / Decision-Model providers** (zero chat-completion text hacks) across both wire dialects (`systemone` and `openai_decisions`):
- **Multi-Model Decision Gateways**: `openrouter` (`https://openrouter.ai/api/alpha/decisions` · default `typesafe/jev-1.14`), `nanogpt` (`https://api.nano-gpt.com/api/v1/systemone`), `ofox` (`https://api.ofox.ai/typesafe/v1/systemone`)
- **First-Party Decision Labs**: `typesafe` (`https://api.typesafe.ai/v1/systemone` · `jev-latest`), `perplexity` (`https://api.perplexity.ai/v1/decisions` · `pplx-decider-latest`), `openai-decisions` (`https://api.openai.com/v1/decisions` · `gpt-6-luna`)
- **Local & Custom Gateways**: `local-decider` (`http://127.0.0.1:8080/v1/decisions`), `litellm` (`http://127.0.0.1:4000/v1/systemone`), `custom`

Both the **Provider Decisions API URL** and **Decision Model Name** remain directly editable for any provider.

```bash
# 1. Inspect all Decision-Model provider presets and the active URL + model
./rss-dr4s providers list

# 2. Switch to NanoGPT (auto-sets https://api.nano-gpt.com/api/v1/systemone + typesafe/jev-1.14)
./rss-dr4s providers set --provider nanogpt

# 3. Switch to Perplexity Decisions or OpenAI Decisions (gpt-6-luna)
./rss-dr4s providers set --provider perplexity --model "pplx-decider-latest"
./rss-dr4s providers set --provider openai-decisions --model "gpt-6-luna"

# 4. Point to a custom System One or OpenAI Decisions gateway URL and model
./rss-dr4s providers set \
  --provider custom \
  --custom-name "My Lab Decision Gateway" \
  --api-url "https://decisions.mylab.org/v1/systemone" \
  --wire-format systemone \
  --model "cloudflare/clef"
```

### D. Exporting & Importing Feeds + Filter Rules as TOML (`import-export-config` skill)

Export your entire RSS feed list (including `name`, `url`, `category`, `tags`, `enabled`), filter rules (`[[rules]]`), and rankings (`[[rankings]]`) to an easy-to-read `.toml` file—or import a `.toml` file with safe conflict detection (existing feed URLs, filter rule names, or ranking names prompt for **Override Yes/No**, **Override All**, or **Cancel**):

```bash
# 1. Export feeds, filter rules, and rankings to a TOML file (or pass --stdout for raw TOML)
./rss-dr4s config export --file ./rss_ranking_config.toml

# 2. Preview an import first (detects conflicts without modifying rss_ranking.db)
./rss-dr4s config import --file ./rss_ranking_config.toml --dry-run

# 3. Import with explicit conflict handling (after asking the user if conflicts exist)
./rss-dr4s config import --file ./rss_ranking_config.toml --on-conflict override-all
./rss-dr4s config import --file ./rss_ranking_config.toml --on-conflict skip-existing
./rss-dr4s config import --file ./rss_ranking_config.toml \
  --on-conflict skip-existing \
  --override-feeds "https://www.nature.com/neuro.rss" \
  --override-rules "Neuroscience Paper"
```

### E. Inspecting or Resetting Ranked Entries

```bash
# View top 10 ranked active entries as JSON
./rss-dr4s entries list --status active --limit 10

# Reset all RSS entries (active & archived) to start over blank
./rss-dr4s entries reset
```

---

## 3. HTTP REST API for Agents (When Desktop App is Open on `127.0.0.1:8765`)

- `GET /api/feeds` — List all RSS feeds.
- `POST /api/agent/feeds` — Idempotent upsert by `url` (supports optional `tags`):
  ```json
  {
    "url": "https://www.nature.com/neuro.rss",
    "title": "Nature Neuroscience",
    "category": "Neuroscience",
    "tags": ["neuroscience", "peer-reviewed"],
    "enabled": true,
    "validate_first": true
  }
  ```
- `GET /api/config/export` — Export RSS feeds (with categories & tags), filter rules, and custom ranking tabs as TOML (`{ toml, feeds_count, rules_count, rankings_count, default_export_path }`).
- `POST /api/config/export-file` — Write exported TOML directly to `{ "path": "/path/to/config.toml" }` (returns `feeds_count`, `rules_count`, `rankings_count`).
- `POST /api/config/import/preview` — Validate TOML (`{ "toml": "..." }` or `{ "path": "..." }`) and detect conflicts against existing feeds, rules, and rankings.
- `POST /api/config/import/apply` — Apply TOML import with `{ "toml": "...", "override_all": false, "override_feed_urls": [...], "override_rule_names": [...], "override_ranking_names": [...] }`.
- `GET /api/queries` — List all Text and Decision queries.
- `POST /api/agent/queries` — Idempotent upsert by `name` or `id` (supports partial updates like changing only `weight`):
  ```json
  {
    "name": "Uses fMRI or EEG (Penalty)",
    "query_type": "noul",
    "weight": -1.0,
    "instructions": "Does this paper primarily rely on or report functional MRI (fMRI) or electroencephalography (EEG) experiments/data?",
    "criteria": {
      "true": "The study uses, analyzes, or focuses on fMRI or EEG data.",
      "false": "The study does not involve fMRI or EEG."
    }
  }
  ```
- `GET /api/entries?status=active` — List ranked entries with per-query score breakdowns (optional `&ranking_id=default`, `&ranking_id=all`, `&ranking_id=<id>`, or `&query_ids=1,2`).
- `GET /api/rankings` / `PUT /api/rankings/default` / `POST /api/rankings` / `PUT /api/rankings/:id` / `DELETE /api/rankings/:id` — Manage the primary ranking and custom multi-ranking tabs (`POST /api/agent/rankings` for idempotent upsert).
- `POST /api/entries/reset-all` — Delete all active and archived RSS entries and scores so the next feed update re-reads and re-scores from scratch.
