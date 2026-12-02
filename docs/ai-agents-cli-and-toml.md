# AI Agents, Local CLI, Providers & Portable TOML

**RSS-DecisionRanking4Science** is designed from the ground up to work seamlessly alongside AI coding assistants (**Antigravity**, **Claude Code**, **Gemini CLI**, **Cursor**, **Codex**) as well as terminal scripts and reproducible `.toml` configurations.

---

## 1. Natural-Language Control via Your Data & AI Skills Folder

Every Data & AI Skills Folder (by default `~/RSS-DecisionRanking4Science`) is automatically provisioned with local agent instructions and four specialized skills—no global plugin installation required:

```text
~/RSS-DecisionRanking4Science/
├── rss_ranking.db                    # SQLite WAL database
├── secrets.enc                       # Encrypted provider API keys (never read/exported by skills)
├── rss-dr4s                          # Local CLI wrapper (Linux / macOS)
├── rss-dr4s.cmd                      # Local CLI wrapper (Windows)
├── AGENTS.md / CLAUDE.md / GEMINI.md # Agent entrypoints
└── .agents/skills/
    ├── manage-rss-feeds/SKILL.md     # Discover, test/preview, tag & add journal feeds
    ├── manage-text-queries/SKILL.md  # Author List & Title/Abstract wildcard/Boolean rules
    ├── manage-decision-queries/SKILL.md # Decision-Model rubrics, weights & Multi-Ranking tabs
    └── import-export-config/SKILL.md # Portable TOML export/import with conflict resolution
```

### How to Use It

1. Click **🤖 AI Skills & Info → 📋 Copy Path** in the app header.
2. Open your AI coding assistant inside `~/RSS-DecisionRanking4Science`.
3. Ask in plain English:
   - *"Subscribe to Nature Neuroscience, Neuron, and arXiv q-bio.NC—test each feed URL first and tag the arXiv feed as preprint."*
   - *"Add an author query for Jane Doe OR Sofia Müller (+2.0), and penalize author corrections or errata (-3.0)."*
   - *"Create a Decision rubric query for spiking network modeling depth (+2.5), and make a new ranking tab called 'Spiking & Collaborators'."*
   - *"Export my feeds, rules, and rankings to `./lab_reading_list.toml`."*

Because `rss_ranking.db` runs in **SQLite WAL mode** with an automatic file-change watcher, every CLI update made by your AI agent updates the open **RSS-DecisionRanking4Science** desktop window **live**!

---

## 2. Local CLI Reference (`./rss-dr4s`)

All `./rss-dr4s` commands work whether the desktop GUI is open or closed and output structured JSON:

```bash
# Feeds
./rss-dr4s feeds list
./rss-dr4s feeds test --url "https://www.nature.com/neuro.rss" --max-entries 5
./rss-dr4s feeds add --url "https://www.nature.com/neuro.rss" --category "Neuroscience" --tags "neuro" "peer-reviewed" --test
./rss-dr4s feeds remove --url "https://www.nature.com/neuro.rss"

# Text & Decision Queries
./rss-dr4s queries list
./rss-dr4s queries set --name "Favorite Authors" --type text_author --weight 2.0 --instructions 'J Doe OR Sofia Muller OR "Or Levy"'
./rss-dr4s queries set --name "Spiking Keywords" --type text_title_abstract --weight 1.5 --instructions 'neur* AND (spik* OR "synaptic plasticity") -fmri'
./rss-dr4s queries set --name "Uses fMRI/EEG" --type noul --weight -1.5 --instructions "Does this paper primarily rely on fMRI or EEG data?"
./rss-dr4s queries weight --name "Uses fMRI/EEG" --weight -2.0
./rss-dr4s queries remove --name "Uses fMRI/EEG"

# Multi-Ranking Tabs (Primary & Custom)
./rss-dr4s rankings list
./rss-dr4s rankings set --default --new-name "Main Neuroscience" --queries "Favorite Authors" "Spiking Keywords"
./rss-dr4s rankings reset-default
./rss-dr4s rankings set --name "Collaborators Only" --queries "Favorite Authors"
./rss-dr4s rankings remove --name "Collaborators Only"

# Ranked Entries & Abstract Re-Enrichment
./rss-dr4s entries list --status active --ranking "Collaborators Only" --limit 10
./rss-dr4s entries enrich --status active
./rss-dr4s entries reset

# Decision Providers & Workspace
./rss-dr4s providers list
./rss-dr4s providers set --provider openrouter --model "typesafe/jev-1.14"
./rss-dr4s workspace status
./rss-dr4s workspace resync
```

---

## 3. Supported Decision-Model Providers & Wire Protocols

In **Settings** (or via `./rss-dr4s providers set`), you can switch between built-in Decision-Model presets or point to any custom HTTP endpoint:

| Preset ID | Provider | Default Endpoint | Default Model | Wire Protocol |
| :--- | :--- | :--- | :--- | :--- |
| `openrouter` | **OpenRouter** *(Default)* | `https://openrouter.ai/api/alpha/decisions` | `typesafe/jev-1.14` | `systemone` |
| `nanogpt` | **NanoGPT** | `https://api.nano-gpt.com/api/v1/systemone` | `typesafe/jev-1.14` | `systemone` |
| `ofox` | **OfoxAI** | `https://api.ofox.ai/typesafe/v1/systemone` | `typesafe/jev-1.14` | `systemone` |
| `typesafe` | **TypeSafe AI (Direct)** | `https://api.typesafe.ai/v1/systemone` | `jev-latest` | `systemone` |
| `perplexity` | **Perplexity Decisions** | `https://api.perplexity.ai/v1/decisions` | `pplx-decider-latest` | `systemone` |
| `openai-decisions` | **OpenAI Decisions** | `https://api.openai.com/v1/decisions` | `gpt-6-luna` | `openai_decisions` |
| `local-decider` | **Local Decision Server** | `http://127.0.0.1:8080/v1/decisions` | `local-decider` | `systemone` *(no key required)* |
| `litellm` | **LiteLLM Proxy** | `http://127.0.0.1:4000/v1/systemone` | `typesafe/jev-1.14` | `systemone` |
| `custom` | **Custom Endpoint** | User-configured URL | User-configured model | `systemone` or `openai_decisions` |

Separate API keys can be saved per provider under the same master encryption password in `secrets.enc`.

---

## 4. Portable TOML Export, Import & Automatic Versioned Backups

### Sharing or Backing Up Configs (`.toml`)

Export your feeds (with categories & tags), Text/Decision rules, and ranking tabs from **Settings → 📤 Export to TOML...** or via CLI:

```bash
./rss-dr4s config export --file ./rss_ranking_config.toml
./rss-dr4s config import --file ./rss_ranking_config.toml --dry-run
./rss-dr4s config import --file ./rss_ranking_config.toml --on-conflict ask
```

```toml
version = 1

[[feeds]]
name = "Nature Neuroscience"
url = "https://www.nature.com/neuro.rss"
category = "Neuroscience"
tags = ["neuroscience", "peer-reviewed"]
enabled = true

[[rules]]
name = "Favorite Authors"
type = "text_author"
weight = 2.0
enabled = true
instructions = "Jane Doe OR Sofia Muller"

[[rules]]
name = "Computational Depth"
type = "score"
weight = 2.0
enabled = true
instructions = "Rate the depth of computational or mathematical modeling."
levels = [
  "No computational or mathematical modeling",
  "Standard statistical analysis as a minor component",
  "Develops or heavily analyzes mechanistic or AI models",
]

[[rankings]]
name = "Modeling & Collaborators"
rules = ["Favorite Authors", "Computational Depth"]
```

!!! note "Safe Conflict Resolution & Zero Secret Leakage"
    API keys are **never** written to `.toml` exports. When importing a `.toml` file whose feed URL, rule name, or ranking tab name already exists locally, both the desktop UI and CLI let you inspect differences side-by-side and choose **Yes (Override)**, **No (Keep Existing)**, **Override All**, or **Cancel**.

### Automatic Versioned Backups & Self-Healing Recovery

Whenever **RSS-DecisionRanking4Science** upgrades to a new application version:

1. Before touching `rss_ranking.db`, it snapshots your previous database (`VACUUM INTO`), `secrets.enc`, and a full `rss_ranking_config.toml` into `~/RSS-DecisionRanking4Science/backups/v<previous_version>/`.
2. Every feed, query, or ranking edit also updates a rolling `backups/latest_feeds_and_rules.toml` snapshot—so even if a database file is ever damaged, all feeds, tags, rules, rankings, and provider settings are recovered automatically on launch.
