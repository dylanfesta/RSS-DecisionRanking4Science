# Multi-Ranking Tabs & Archive

Researchers rarely read papers through a single monolithic lens—some mornings you want **experimental primate systems neuroscience**, and other times you want **theoretical spiking networks & synaptic plasticity** or **papers from close collaborators**.

**RSS-DecisionRanking4Science** evaluates your enabled queries once per new paper, then lets you slice those stored per-query scores into as many **Multi-Ranking Tabs** as you like—recalculated **instantly on the fly with zero extra AI calls**.

---

## 1. Customizing the Primary Ranking ("Default Ranking")

The first tab on the main navigation bar starts out named **Default Ranking** (showing your active paper count badge) and displays its full configuration bar right at the top of the view:

- **Auto-Includes New Queries by Default**: When all queries are selected on the primary tab, any new Text or Decision query you create later is **automatically included** in the primary ranking.
- **Custom Query Subsets**: Uncheck any query chip in the bar (or click **Clear** / **Select all**) to restrict the primary tab to a specific subset of rules—paper scores, relevance badges, journal threshold counts, and sort order recalculate immediately in memory!
- **Inline Rename**: Click **Rename** (or double-click the ranking title in the configuration bar) to give your primary tab any custom name (e.g., *Core Lab Feed*). Press `Enter` to save or `Escape` to cancel.
- **Hide / Show Query Chips**: Click **Hide Queries ▲** / **Choose Queries ▼** to collapse or expand the query chip selector when reading.
- **One-Click Reset**: Whenever the primary tab is your sole ranking tab and has been renamed or restricted to a subset, a **Reset Default** button appears to restore `"Default Ranking"` with all queries included.

---

## 2. Creating Additional Multi-Ranking Tabs (`+`)

Click the discreet **`+`** button next to your ranking tabs in the main navigation bar to open **Create Custom Ranking Tab**:

1. Enter a **Ranking Tab Name** (e.g., *Primate Electrophysiology* or *Spiking & Plasticity*).
2. Check the subset of **Text** and/or **Decision** queries that define this view.
3. Click **Create Ranking Tab**.

The new tab appears directly alongside your primary ranking in the single-row navigation bar (supporting `←` / `→` / `Home` / `End` keyboard navigation across tabs):

- **Zero Extra API Cost**: Creating, editing, renaming, or deleting a ranking tab never calls an external Decision API—it simply projects each active paper's already-stored `entry_scores` onto that tab's query subset $Q_r$.
- **Independent Subset Tuning**: Toggle query chips on any tab at any time; changes persist automatically to `rss_ranking.db` (and export cleanly under `[[rankings]]` in `.toml` configs).
- **Deleting Tabs**: When two or more ranking tabs exist, **Delete Tab** is available on *every* tab—including the primary tab (deleting the primary tab smoothly promotes the next tab in line to become the new primary tab).

---

## 3. Unified Archive & 30-Day Memory

Archiving is **global across all ranking tabs** so you never have to dismiss the same irrelevant paper twice:

- **Single-Click Archive & Undo**: Clicking **Archive** on a paper removes it from **Default Ranking** and all custom **Multi-Ranking Tabs** simultaneously, moving it to the **Archive** tab.
- **Bulk `Archive Below %`**: Set a percentage cutoff in the toolbar (default `35%`) and click **Archive Below %** to archive all currently displayed scored papers below that threshold under the **active ranking tab**.
- **Full Score Preservation in Archive**: Archived papers do not store redundant tab metadata—instead, they retain their complete per-query `entry_scores` across all queries. If you click **Restore** in **Archive**, the paper immediately reappears in every ranking tab with its exact subset scores intact!
- **Permanent Deduplication & 30-Day Pruning**:
  - Both **Active** and **Archived** papers are tracked by SHA-256 UID so future feed updates skip them without re-scoring.
  - Archived papers older than **30 days** are automatically pruned on startup to keep `rss_ranking.db` lean (active papers are never auto-pruned).
  - Clicking **Reset All** in the top header wipes both active and archived entries if you ever want to start completely fresh.
