# AI Agents, Local CLI, Providers & Portable TOML

**RSS-DecisionRanking4Science** is designed from the ground up to work seamlessly alongside AI coding assistants (**Antigravity**, **Claude Code**, **Gemini CLI**, **Cursor**, **Codex**) as well as terminal scripts and reproducible `.toml` configurations.

---

## 1. Natural-Language Control via Your Data & AI Skills Folder

Every Data & AI Skills Folder (by default `~/RSS-DecisionRanking4Science`) is automatically provisioned with local agent instructions and seven specialized skills—no global plugin installation required:

```text
~/RSS-DecisionRanking4Science/
├── rss_ranking.db                    # SQLite WAL database
├── secrets.enc                       # Encrypted provider API keys (never read/exported by skills)
├── rss-dr4s                          # Local CLI wrapper (Linux / macOS)
├── rss-dr4s.cmd                      # Local CLI wrapper (Windows)
├── AGENTS.md / CLAUDE.md / GEMINI.md # Agent entrypoints
└── .agents/skills/
    ├── refresh-and-rank/SKILL.md     # Background refresh (with OS password pop-up), scoring & full list
    ├── retrieve-ranked-items/SKILL.md # Retrieve papers, abstracts, IDs & scores per ranking tab
    ├── archive-items/SKILL.md        # Archive/restore items by ID/UID, --all, --except, or thresholds
    ├── manage-rss-feeds/SKILL.md     # Discover, test/preview, tag & add journal feeds
    ├── manage-text-queries/SKILL.md  # List, create, edit, weight & remove Author/Title/Abstract rules
    ├── manage-decision-queries/SKILL.md # List, create, edit, weight & remove Decision queries & Multi-Ranking tabs
    └── import-export-config/SKILL.md # Portable TOML export/import with conflict resolution
```

### How to Use It (Zero-GUI Daily Workflow)

1. Click **🤖 AI Skills & Info → 📋 Copy Path** in the app header (or `cd ~/RSS-DecisionRanking4Science`).
2. Open your AI coding assistant inside `~/RSS-DecisionRanking4Science`.
3. Ask in plain English—without ever opening the desktop app directly:
   - *"Update my feeds and rank the new papers, then tell me what looks most interesting today."* → Runs `./rss-dr4s refresh --format markdown`, shows a small native OS password pop-up to unlock `secrets.enc` in RAM, fetches/enriches/scores everything in the background, and returns the full ranked list with abstracts, scores, and item IDs.
   - *"How do the top papers look under my 'Spiking & Collaborators' ranking tab?"* → Runs `./rss-dr4s entries list --ranking "Spiking & Collaborators" --format markdown` (0 API calls).
   - *"Keep those two dendritic plasticity papers and archive everything else."* → Runs `./rss-dr4s entries archive --all --except 14 22`.
   - *"What queries and ranking tabs do I have right now? Remove the fMRI penalty rule."* → Runs `./rss-dr4s queries list`, `./rss-dr4s rankings list`, and `./rss-dr4s queries remove --name "..."`.
   - *"Subscribe to Nature Neuroscience, Neuron, and arXiv q-bio.NC—test each feed URL first and tag the arXiv feed as preprint."*
   - *"Export my feeds, rules, and rankings to `./lab_reading_list.toml`."*

Because `rss_ranking.db` runs in **SQLite WAL mode** (with a 5-second `busy_timeout` and automatic file-change watcher), you can even use the desktop UI and your AI agent **at the same time**:

- **Live UI Sync**: Any CLI or HTTP change made by your AI agent (`archive`, `feeds`, `queries`, `rankings`, or `refresh`) automatically reloads the open desktop window within ~1 second.
- **Smart Open-App Delegation**: If the desktop app is already open and unlocked when the agent runs `./rss-dr4s refresh`, the CLI delegates directly to the running app—skipping a duplicate password pop-up and preventing concurrent duplicate refreshes.

### Output Formats, Item IDs & Sandbox / Proxy Notes

- **Item Identifiers (`id` & `entry_uid`)**: Every returned paper carries both a concise integer primary key `id` (e.g. `42`) and a deterministic 32-char SHA-256 `entry_uid` (or any unambiguous 6+ character hex prefix). All are accepted by `entries get`, `entries archive` (`--ids` / `--except`), and `entries unarchive`.
- **Agent-Optimized Output Formats (`--format` / `-f`)**:
  - `markdown` *(recommended for LLM reading & natural-language Q&A)* — compact structured digest (~55% fewer tokens than pretty JSON) with `#rank · [ID | UID]`, relevance scores, per-rule breakdowns, and `- **Abstract:**`.
  - `json` *(default, for scripts / `jq` / Python)* — structured bundle where each item stores its full abstract in `"summary"`, alongside `jsonl` (streaming) and `full-json` (with historical rule snapshots). Use `--output <file>` or `--offset` / `--limit` for very large lists.
- **OS Password Pop-Up**: When `secrets.enc` is locked and AI Decision-Model rules need scoring, `./rss-dr4s refresh` opens a lightweight native password dialog (`zenity` / `kdialog` / `yad` / `wish` / `tkinter` on Linux, AppleScript on macOS, WinForms on Windows) with up to 3 attempts, decrypting strictly in ephemeral RAM and never exposing your password in chat. If only local Text Queries are enabled, zero pop-up is shown.
- **AI Agent Sandboxes, Read-Only Mounts & Proxies**:
  - Open your AI agent inside `~/RSS-DecisionRanking4Science` so `rss_ranking.db` is inside its writable workspace, and let `./rss-dr4s refresh` run **outside** display/network-blocking sandboxes so the password pop-up and HTTPS calls are allowed.
  - Read-only commands (`workspace status`, `entries list`, `entries get`, `feeds list`, `queries list`, `rankings list`, `providers list`, `config export`) work even on read-only sandbox mounts, while write commands report the exact resolved `db_path` and sandbox hint if blocked.
  - Outbound requests automatically honor `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` and custom TLS CA bundles (`SSL_CERT_FILE`, `CURL_CA_BUNDLE`, `REQUESTS_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS`, `SSL_CERT_DIR`, `~/.curlrc`).

### Agent-Specific Sandbox & Permission Notes

`./rss-dr4s refresh` needs both **GUI display access** (to show the native OS password pop-up when `secrets.enc` is locked) and **outbound network access** (to fetch RSS feeds, enrich abstracts, and call your Decision-Model API). All local commands (`entries list`, `entries get`, `entries archive`, `feeds list`, `queries`, `rankings`, `config export`) run entirely offline against `rss_ranking.db`.

- **Universal Fallback (Works in Every Agent, Even Strict Sandboxes):** If an agent's sandbox blocks the password pop-up or outbound network, run `./rss-dr4s refresh` in your own terminal (or click **Update Feeds** in the desktop app) and reply when done—then ask the agent to run `./rss-dr4s entries list --format markdown` to read and triage the updated list. If the desktop app is already open and unlocked on `127.0.0.1:8765`, agents with loopback access automatically delegate to it without showing a second password pop-up.
- **OpenAI Codex CLI:** The default workspace sandbox blocks outbound network/DNS and GUI display sockets. Either adjust permissions with `/permissions` (or approve unsandboxed execution when prompted) so `./rss-dr4s refresh` can reach the display and network, or use the terminal / desktop-app handoff above and let Codex read via `./rss-dr4s entries list --format markdown`.
- **Claude Code:** Approve unsandboxed host execution when Claude Code requests permission to run `./rss-dr4s refresh` outside the sandbox (or allow it in your shell permissions), or refresh in your terminal / desktop app first.
- **Antigravity:** Approve the unsandboxed command prompt (`BypassSandbox`) when running `./rss-dr4s refresh` so the OS password pop-up and HTTPS calls are allowed, or use the terminal / desktop-app handoff.
- **Gemini CLI:** Open Gemini CLI inside `~/RSS-DecisionRanking4Science` and allow host execution (bypass/disable the command sandbox for `./rss-dr4s refresh`) so display and network access are available, or refresh in your terminal / desktop app first.
- **Cursor:** Approve host (non-sandboxed) terminal execution when the agent runs `./rss-dr4s refresh`, or run `./rss-dr4s refresh` directly in Cursor's integrated terminal / the desktop app and let the agent inspect `./rss-dr4s entries list --format markdown`.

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

# Refresh, Retrieve, Archive & Re-Enrich Ranked Entries
./rss-dr4s refresh --format markdown
./rss-dr4s refresh --score-only --format markdown
./rss-dr4s entries list --status active --ranking "Collaborators Only" --format markdown
./rss-dr4s entries get --ids 12 15 --format markdown
./rss-dr4s entries archive --ids 12 15
./rss-dr4s entries archive --all --except 14 22
./rss-dr4s entries unarchive --ids 12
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
