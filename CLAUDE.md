# RSS-DecisionRanking4Science — Claude Code Instructions

Please read [AGENTS.md](./AGENTS.md) and use the local skills in `.agents/skills/`:
- [`refresh-and-rank`](./.agents/skills/refresh-and-rank/SKILL.md): Refresh RSS feeds in the background (with a lightweight OS password pop-up when the API key is locked), score papers, and return the full ranked list via `./rss-dr4s refresh`.
- [`retrieve-ranked-items`](./.agents/skills/retrieve-ranked-items/SKILL.md): Retrieve, filter, and explore active or archived papers (with item `id` & `entry_uid`, full abstracts, metadata, and per-query scores for any ranking tab) via `./rss-dr4s entries list` / `entries get`.
- [`archive-items`](./.agents/skills/archive-items/SKILL.md): Archive or restore papers by `id` / `entry_uid`, `--all`, `--all --except <ID...>`, or score thresholds via `./rss-dr4s entries archive` / `entries unarchive`.
- [`manage-rss-feeds`](./.agents/skills/manage-rss-feeds/SKILL.md): Add, test/preview, list, tag, or remove scientific journal RSS/Atom feeds via `./rss-dr4s feeds ...`.
- [`manage-text-queries`](./.agents/skills/manage-text-queries/SKILL.md): List, inspect, create, edit, re-weight, enable/disable, test, or remove fast local Author List (`text_author`) and Title/Abstract (`text_title_abstract`) queries (accent-invariant, wildcards, `AND`/`OR`/`NOT`, zero AI calls) via `./rss-dr4s queries ...`.
- [`manage-decision-queries`](./.agents/skills/manage-decision-queries/SKILL.md): List, inspect, create, edit, re-weight (positive boost or negative penalty), enable/disable, or remove AI Decision-Model relevance queries and Multi-Ranking tabs via `./rss-dr4s queries ...` and `./rss-dr4s rankings ...`.
- [`import-export-config`](./.agents/skills/import-export-config/SKILL.md): Export or import RSS feeds (including name, category, tags), filter rules, and rankings as human-readable TOML via `./rss-dr4s config export|import`.
