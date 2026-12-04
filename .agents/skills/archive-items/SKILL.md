---
name: archive-items
description: >-
  Archive (dismiss) or unarchive (restore) papers in RSS-DecisionRanking4Science
  by item ID or entry_uid hash, archive all active items, keep selected papers and
  archive everything else (--all --except), or archive items below a score or
  relevance threshold. Use this skill whenever the user asks to archive all or
  part of their paper list, clear read/uninteresting items, keep only certain
  papers, or restore an archived paper.
---

# Archive & Restore Items (`archive-items`)

This skill moves papers from the `active` reading list into `archived` status (or restores them back to `active`) in `rss_ranking.db`.

### How Archiving Works
- **Immediate Sync**: Archived papers disappear immediately from all active ranking views (both in `./rss-dr4s entries list` and live in the desktop UI via SQLite WAL watching).
- **30-Day Deduplication Memory**: Archived papers remain stored in `rss_ranking.db` (`status = 'archived'`) for 30 days with all their historical query scores intact, so future feed refreshes **never re-download or re-score them**.
- **Flexible Identifiers**: Every `--ids` and `--except` flag accepts **numeric `id`s** (e.g. `42`), **full 32-char `entry_uid` hashes** (e.g. `9f86d081884c7d659a2feaa0c55ad015`), or **unambiguous 6+ character `entry_uid` prefixes** (e.g. `9f86d081`), space- or comma-separated.

---

## 1. Archive Specific Items by ID or UID

```bash
# Archive specific items by numeric ID (from `entries list` or `refresh`)
./rss-dr4s entries archive --ids 12 15 19

# Or by entry_uid (full hash or unambiguous 6+ char hex prefix)
./rss-dr4s entries archive --ids 9f86d081884c7d659a2feaa0c55ad015 a4c0192b
```

*(Top-level shorthand `./rss-dr4s archive ...` works identically to `./rss-dr4s entries archive ...`.)*

---

## 2. Keep Selected Papers & Archive Everything Else (`--all --except`)

When the user says *"Keep those 3 interesting papers and archive everything else"*:

```bash
# Keep items 14, 22, and 31 active; archive all other active items
./rss-dr4s entries archive --all --except 14 22 31
```

> **Built-in Safety Guard:** If any identifier passed to `--except` is not found (or is an ambiguous prefix), the command **aborts before archiving anything** so a typo can never accidentally archive a paper the user asked to keep.

---

## 3. Archive Everything (`--all`)

When the user says *"Archive everything"* or *"Clear my active list"*:

```bash
# Archive all currently active papers
./rss-dr4s entries archive --all

# Or archive all active papers from a specific feed only
./rss-dr4s entries archive --all --feed-id 4
```

---

## 4. Archive Low-Scoring Items by Threshold (with `--dry-run`)

Archive scored active items whose score falls strictly below a threshold under the primary ranking or a named `--ranking` tab (unscored papers are never archived by score thresholds):

```bash
# Preview first without modifying rss_ranking.db
./rss-dr4s entries archive --below-relevance 35 --ranking "Default Ranking" --dry-run

# Apply threshold archiving (optionally protecting specific items with --except)
./rss-dr4s entries archive --below-relevance 35 --ranking "Default Ranking"
./rss-dr4s entries archive --below-score 0.5 --except 18
```

---

## 5. Undo / Restore Archived Items (`unarchive`)

If the user asks to bring back or unarchive one or more papers:

```bash
./rss-dr4s entries unarchive --ids 12 15
```

---

## 6. HTTP REST API Equivalent (When Desktop App is Open on `127.0.0.1:8765`)

- `POST /api/agent/entries/archive` — Accepts `{ "ids": [12, 15] }`, `{ "all": true, "except": [14, 22] }`, or `{ "below_relevance": 35.0, "ranking": "Default Ranking", "dry_run": false }`.
- `POST /api/agent/entries/unarchive` — Accepts `{ "ids": [12, 15] }`.
