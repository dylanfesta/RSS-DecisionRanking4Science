# RSS-DecisionRanking4Science — Claude Code Instructions

Please read [AGENTS.md](./AGENTS.md) and use the local skills in `.agents/skills/`:
- [`manage-rss-feeds`](./.agents/skills/manage-rss-feeds/SKILL.md): Add, test/preview, list, tag, or remove scientific journal RSS/Atom feeds via `./rss-dr4s feeds ...`.
- [`manage-text-queries`](./.agents/skills/manage-text-queries/SKILL.md): Create, edit, re-weight, or test fast local Author List (`text_author`) and Title/Abstract (`text_title_abstract`) queries (accent-invariant, wildcards, `AND`/`OR`/`NOT`, zero AI calls) via `./rss-dr4s queries ...`.
- [`manage-decision-queries`](./.agents/skills/manage-decision-queries/SKILL.md): Create, edit, re-weight (positive boost or negative penalty), or remove AI Decision-Model relevance queries and Multi-Ranking tabs via `./rss-dr4s queries ...` and `./rss-dr4s rankings ...`.
- [`import-export-config`](./.agents/skills/import-export-config/SKILL.md): Export or import RSS feeds (including name, category, tags), filter rules, and rankings as human-readable TOML via `./rss-dr4s config export|import`.
