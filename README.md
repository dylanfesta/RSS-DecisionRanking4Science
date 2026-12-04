# RSS-DecisionRanking4Science

[![Download Latest Release](https://img.shields.io/github/v/release/dylanfesta/RSS-DecisionRanking4Science?include_prereleases&label=Download%20Desktop%20App&style=for-the-badge&logo=github&color=2ea44f)](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest)
[![Read Documentation](https://img.shields.io/badge/Documentation-GitHub%20Pages-2563eb?style=for-the-badge&logo=readthedocs&logoColor=white)](https://dylanfesta.github.io/RSS-DecisionRanking4Science/)

[![Docs Deployment](https://github.com/dylanfesta/RSS-DecisionRanking4Science/actions/workflows/docs.yml/badge.svg)](https://github.com/dylanfesta/RSS-DecisionRanking4Science/actions/workflows/docs.yml)
[![License: CC0-1.0](https://img.shields.io/badge/License-CC0_1.0-lightgrey.svg)](http://creativecommons.org/publicdomain/zero/1.0/)
[![Status: Experimental Alpha](https://img.shields.io/badge/status-alpha%20%2F%20untested-orange.svg)](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux-blue.svg)](#download-desktop-app)

## Intro

This started as a small app I made for myself, and it slowly expanded into the current version as I added more features and ideas.

**The problem:** each week, hundreds of new papers pop up in a constant deluge. Keeping up with the literature is next to impossible. There are plenty of excellent platforms built around article recommendation (likely more powerful than what I propose here), but they are paywalled, and their algorithms are often opaque and difficult to steer.

What if you could write your own recommendation and ranking algorithms, run them (almost) for free, and see the outcome in full transparency?

The idea behind **RSS-DecisionRanking4Science** is simple:

1. Follow your scientific field's journals through RSS feeds.
2. Download the full abstract when it is not provided in the RSS feed.
3. Run a completely transparent set of queries on each abstract. Those can be classic filters (searching for specific authors or words) or **based on a decision model such as Jev** (this is the non-free part).
4. Display the papers in ranked order, with a detailed breakdown of the ranking score.
5. Allow for multiple ranking profiles.
6. Includes Skills and APIs that allow your favorite AI agent to refresh & rank feeds (via a lightweight password pop-up), retrieve & discuss papers, archive items, add RSS feeds, and define rules in natural language (🤖 very experimental!)

*This work was supported in part by complimentary access to Google Antigravity and Gemini 4 Carbon to accelerate scientific workflows. I thank the Antigravity team for their generosity.*

> [!WARNING]
> **Experimental Alpha Software & API Spending Limits**
> - **API Key Safety:** Scoring new papers across several queries typically costs only a few cents, and seen/archived papers are never re-scored. Because this alpha software is **not thoroughly tested**, **always use API keys configured with a small maximum spending limit** (e.g., a \$1–\$5 cap on OpenRouter or NanoGPT).
> - **Provided As-Is:** Expect rough edges and breaking changes across diverse environments. Released under CC0-1.0 without warranty—use at your own risk!

---

## Download Desktop App

Grab the pre-built installer for your platform below, or browse [**All Releases →**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest). For first-launch OS notes (macOS Gatekeeper `xattr -cr`, Windows SmartScreen, Linux `.AppImage`), query syntax tables, and a 5-minute walkthrough, see the **[Full User Documentation →](https://dylanfesta.github.io/RSS-DecisionRanking4Science/)**.

| Operating System | Primary Installer (1-Click Download) | Alternative Formats |
| :--- | :--- | :--- |
| **Windows** (x64) | [**⬇ Download `.exe` Setup**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Windows_x64-setup.exe) | [`.msi` Installer](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Windows_x64.msi) |
| **macOS** (Apple Silicon M1–M4) | [**⬇ Download `.dmg` (Apple Silicon)**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_macOS_AppleSilicon.dmg) | — |
| **macOS** (Intel x64) | [**⬇ Download `.dmg` (Intel x64)**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_macOS_Intel.dmg) | — |
| **Linux** (x86_64) | [**⬇ Download `.deb` (Ubuntu / Debian)**](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Linux_amd64.deb) | [`.AppImage` (Universal)](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Linux_amd64.AppImage) · [`.rpm` (Fedora / RHEL)](https://github.com/dylanfesta/RSS-DecisionRanking4Science/releases/latest/download/RSS-DecisionRanking4Science_Linux_x86_64.rpm) |

**Documentation Quick Links:**
[Installation & OS Notes](https://dylanfesta.github.io/RSS-DecisionRanking4Science/installation/) · [First 5 Minutes](https://dylanfesta.github.io/RSS-DecisionRanking4Science/getting-started/) · [Feeds & Abstract Waterfall](https://dylanfesta.github.io/RSS-DecisionRanking4Science/feeds-and-enrichment/) · [Queries & Syntax](https://dylanfesta.github.io/RSS-DecisionRanking4Science/queries-and-scoring/) · [Multi-Ranking Tabs](https://dylanfesta.github.io/RSS-DecisionRanking4Science/rankings-and-archive/) · [AI Agents, CLI & TOML](https://dylanfesta.github.io/RSS-DecisionRanking4Science/ai-agents-cli-and-toml/)

---

## FAQs

### Is this a general-purpose RSS reader?

Definitely not! I tested it *only* on RSS feeds from scientific journals. I assume entries have specific fields such as author, abstract, and DOI. There are many excellent free and open-source RSS readers with text-based filters. For example, I use [NotQuiteRSS](https://github.com/birdie-github/notquiterss).

### I really like the current list of papers that popped up—can I save it permanently?

No. This app is intended as a way to discover fresh new papers on a daily or weekly basis. I suggest saving and organizing the papers of interest in a citation manager like Zotero.  
**Archived papers are automatically deleted after 30 days.**

### Can I use this app for literature search?

No. Right now, the app reads papers *only* from the RSS feeds set by the user.

### What do you mean, it's not free?

This app requires sending queries to a decision model for each rule and each abstract. You can pick the provider you prefer, but it must provide a decision model like Jev. If you prefer to avoid that, you can simply use your own local decision model (not tested).

### I am poor, bye.

No, wait! For a normal use, this app costs only a few cents per week. Ask a friend or a colleague for an API key from OpenRouter or NanoGPT with spending capped at \$1 and see how far it can get you.

### Cool idea! Let me copy it and implement it in my closed-source platform, obviously behind a subscription! And of course never ever mentioning this repository.

... 🥲

---

## Technical Architecture & Developer Guide

If you are cloning this repository to hack on the codebase, run headless CLI pipelines, or build custom binaries, everything below is self-contained.

### Repository Layout

```text
RSS-DecisionRanking4Science/
├── src/                               # Vanilla HTML/CSS/JS frontend (embedded via include_str!)
│   ├── index.html                     # Single-window layout, ranking bar, tester & native <dialog> modals
│   ├── styles.css                     # Light/Dark CSS custom-property theme
│   └── app.js                         # Client-side ranking projection, state & Tauri IPC / HTTP bridge
├── src-tauri/                         # Rust backend (Tauri v2 + Axum loopback server + clap CLI)
│   ├── Cargo.toml                     # Crate `rss-decisionranking4science` (`desktop` feature default)
│   ├── tauri.conf.json                # Bundle metadata & window config
│   └── src/
│       ├── main.rs                    # Dual entrypoint: subcommand -> CLI; no args -> Tauri GUI
│       ├── lib.rs                     # AppState, Tauri IPC + 127.0.0.1:8765 Axum REST router & tests
│       ├── database.rs                # SQLite WAL schema, migrations, snapshots & subset projection
│       ├── sqlite_conn.rs             # Thin FFI wrapper around libsqlite3-sys (bundled SQLite)
│       ├── jev_client.rs              # `systemone` & `openai_decisions` wire protocols + 9 presets
│       ├── text_query.rs              # Accent-invariant `text_author` & `text_title_abstract` engine
│       ├── rss_service.rs             # RSS 2.0, Atom 1.0 & RDF RSS 1.0 parser + SHA-256 entry UIDs
│       ├── abstract_enricher.rs       # 7-stage waterfall (arXiv/Crossref/OpenAlex/PubMed/EPMC/S2/HTML)
│       ├── http_client.rs             # Proxy (`HTTP_PROXY`/`HTTPS_PROXY`) & custom/system CA builder
│       ├── config_toml.rs             # Human-readable TOML export/import + conflict detection
│       ├── version_manager.rs         # Automatic `backups/v<ver>/` snapshots & rolling TOML recovery
│       ├── crypto_store.rs            # PBKDF2-HMAC-SHA256 (600k iter) + AES-256-GCM key store
│       ├── skills_provisioner.rs      # Provisions `~/RSS-DecisionRanking4Science` skills & wrappers
│       ├── password_popup.rs          # Cross-platform OS password pop-up for headless CLI refresh
│       └── agent_cli.rs               # `clap` CLI (`refresh`, `entries`, `feeds`, `queries`, `config`, etc.)
├── .agents/skills/                    # Embedded AI Agent skills (`refresh-and-rank`, `retrieve-ranked-items`,
│                                      # `archive-items`, `manage-rss-feeds`, `manage-text-queries`,
│                                      # `manage-decision-queries`, `import-export-config`)
├── docs/ & mkdocs.yml                 # MkDocs Material documentation source
├── scripts/set-version.sh             # Single-command SemVer + WiX MSI version synchronizer
└── rss-dr4s                           # Local developer CLI wrapper script
```

### Key Design Details

- **Single Binary (Desktop GUI + Headless CLI)**: Running `rss-decisionranking4science` with no subcommands launches the Tauri v2 desktop window, starts a loopback HTTP server on `127.0.0.1:8765`, and watches `rss_ranking.db` (`-wal` mtime/size) so external CLI edits update the UI live. Passing any subcommand executes synchronously as a JSON CLI and exits.
- **Data & AI Skills Folder**: Defaults to `~/RSS-DecisionRanking4Science` (override via `--data-dir <path>` or `RSS_DR4S_DATA_DIR`). Stores `rss_ranking.db` (WAL mode), `secrets.enc`, `./rss-dr4s`, `AGENTS.md`, and `.agents/skills/*`.
- **Normalized Scoring & On-the-Fly Multi-Ranking**: All query types (`noul`, `score`, `text_author`, `text_title_abstract`) store $s_{e,q} \in [0, 1]$ plus point-in-time query snapshots in `entry_scores` (no cascading delete FK to `queries`). Each ranking tab selects $Q_r \subseteq Q$ and computes $R_r(e) = \sum_{q \in Q_r} w_q \cdot s_{e,q}$ in memory without re-querying Decision APIs.

### Build, Test & Run Commands

**Prerequisites:** Rust (stable) and Node.js (LTS). For desktop GUI builds on Linux, install Tauri v2 system packages (`libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libssl-dev xdg-utils` on Ubuntu/Debian, or `webkit2gtk4.1-devel libappindicator-gtk3-devel librsvg2-devel openssl-devel` on Fedora).

```bash
# 1. Run the full Rust unit & integration test suite + lints
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
node --check src/app.js

# 2. Launch the Tauri desktop app in development mode
cargo run --manifest-path src-tauri/Cargo.toml

# 3. Build production OS installer bundles (.deb, .rpm, .AppImage, .dmg, .exe, .msi)
npm install
npm run build

# 4. Build headless CLI binary ONLY (no WebKitGTK / GUI dependencies needed)
cargo build --release --manifest-path src-tauri/Cargo.toml --no-default-features

# 5. Bump or verify version sync across Cargo.toml, tauri.conf.json, package.json & index.html
./scripts/set-version.sh --check
./scripts/set-version.sh alpha   # or explicit SemVer, e.g. 0.2.0-alpha.1

# 6. Preview or strict-build the MkDocs documentation site locally
pip install -r docs/requirements.txt
mkdocs serve
mkdocs build --strict
```

### Headless CLI Quick Reference (`./rss-dr4s`)

```bash
# Manage feeds & preview XML
./rss-dr4s feeds list
./rss-dr4s feeds test --url "https://www.nature.com/neuro.rss" --max-entries 5
./rss-dr4s feeds add --url "https://www.nature.com/neuro.rss" --category "Neuroscience" --tags "neuro" --test

# Add local Text queries (0 API calls) & Decision-Model queries
./rss-dr4s queries set --name "Key Authors" --type text_author --weight 2.0 --instructions "J Doe OR Sofia Muller"
./rss-dr4s queries set --name "Spiking Keywords" --type text_title_abstract --weight 1.5 --instructions 'neur* AND (spik* OR "synaptic plasticity") -fmri'
./rss-dr4s queries set --name "fMRI/EEG Penalty" --type noul --weight -1.5 --instructions "Does this paper primarily rely on fMRI or EEG data?"

# Customize primary ranking or create custom Multi-Ranking tabs
./rss-dr4s rankings list
./rss-dr4s rankings set --name "Spiking & Authors" --queries "Key Authors" "Spiking Keywords"
# Refresh feeds (opens lightweight OS password pop-up if needed), retrieve & archive items
./rss-dr4s refresh --format markdown
./rss-dr4s entries list --status active --ranking "Spiking & Authors" --format markdown
./rss-dr4s entries archive --ids 12 15
./rss-dr4s entries archive --all --except 14 22

# Configure Decision-Model providers & portable TOML configs
./rss-dr4s providers list
./rss-dr4s config export --file ./rss_ranking_config.toml
./rss-dr4s config import --file ./rss_ranking_config.toml --dry-run
```

---

## License

Dedicated to the public domain under **[CC0 1.0 Universal (CC0-1.0)](./LICENSE)**. Provided strictly **as-is**, without warranty of any kind.
