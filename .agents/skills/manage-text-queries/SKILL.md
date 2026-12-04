---
name: manage-text-queries
description: >-
  List, inspect, create, edit, re-weight (positive boosts or negative penalties),
  enable/disable, test, or remove fast local Text Queries for Author Lists
  (text_author) or Title/Abstract search (text_title_abstract) in
  RSS-DecisionRanking4Science, and include them in custom Multi-Ranking tabs. Use
  this skill whenever the user asks to see, check, add, edit, or delete author or
  keyword filter rules, boost specific authors/collaborators/labs (e.g., "J Doe",
  "Jane Doe", "Sofia Müller", "Mario Rossi"), add wildcard/phrase rules on titles
  and abstracts (e.g., "neur*", "synaptic plasticity", AND/OR/NOT), or penalize
  errata, corrections, or unwanted terms without making AI API calls.
---

# Manage Author & Title/Abstract Text Queries (`manage-text-queries`)

This skill allows you to create, update, re-weight, test, and remove **deterministic local Text Queries** (`text_author` and `text_title_abstract`) in **RSS-DecisionRanking4Science** via `./rss-dr4s` (or HTTP `127.0.0.1:8765`).

Text queries execute locally in microseconds with **zero AI/API calls** (even when the API key is locked or unset). Creating or editing a text query immediately evaluates and scores **all** stored papers (both `active` and `archived`) in `rss_ranking.db`.

---

## 1. Two Tidy Text Query Types (Either / Or)

Each text query targets **either** the **Author List** **or** the **Title & Abstract**:

| Query Type (`--type`) | Target Field(s) | Normalized Score $s \in \{0.0, 1.0\}$ | Weighted Contribution |
|---|---|---|---|
| `text_author` (aliases: `author`, `authors`) | `entry.authors` only | `1.0` if expression matches, else `0.0` | $w_q \cdot s$ ($w_q > 0$ boosts, $w_q < 0$ penalizes) |
| `text_title_abstract` (aliases: `title_abstract`, `text`) | `entry.title` + `entry.summary` | `1.0` if expression matches, else `0.0` | $w_q \cdot s$ ($w_q > 0$ boosts, $w_q < 0$ penalizes) |

Both types are **case-insensitive** and **Unicode accent/diacritic-invariant** across precomposed (NFC) and decomposed (NFD) forms (`Muller` = `Müller`, `Kovacs` = `Kovács`, `Weiss` = `Weiß`, `Lucja` = `Łucja`, `O'Connor` = `O’Connor`).

---

## 2. Syntax & Best Practices

### A. Author List Queries (`--type text_author`)

Matches individual authors across academic citation styles (`First Last`, `F. Last`, `F. M. Last`, `Last, First`, `Last, F.`, PubMed `Last FM`, surname particles like `van Dijk` or `de Vries`, and hyphenated surnames) **without** falsely combining an initial from one author with the surname of another.

- **Surname only**: `Doe` matches *Jane Doe*, *J. Doe*, *Jane M. Doe*, *Doe, J.*
- **Initial(s) + surname**: `J Doe`, `J. Doe`, or `J.M. Doe` matches *Jane Doe*, *J. Doe*, *Jane M. Doe* (and rejects *C. Doe*).
- **Full given name + surname**: `Jane Doe` matches *Jane Doe*, *Jane M. Doe*, and abbreviated feeds *J. Doe*, while rejecting different full given names like *Julia Doe*.
- **Accented names**: `Sofia Muller` matches *Sofia Müller*; `Eva Kovacs` matches *Éva Kovács*.
- **Multiple authors (`OR` / `;`)**:
  - `J Doe OR Sofia Muller OR Rossi`
  - `J Doe; Sofia Muller; Claire Martin` (`;` acts as `OR`)
- **Co-authorship (`AND`) & exclusions (`NOT`)**:
  - `J Doe AND Sofia Muller` (papers co-authored by both)
  - `Doe AND NOT C Doe`
- **Names colliding with Boolean operators**: Wrap in double quotes, e.g. `"Or Levy"`.
- **Important**: Do **not** separate multiple full author names with commas (commas denote `Lastname, Firstname` for a single author); use `OR`, `;`, or `AND`.

### B. Title / Abstract Queries (`--type text_title_abstract`)

Searches word tokens across Title and Abstract using word-boundary wildcards, exact phrases, and Boolean operators:

- **Word-boundary `*` wildcards**:
  - `neur*` matches *neuron*, *neurons*, *neural*, *neuroscience* — and **never** matches internal substrings like *aneurysm*.
  - `*plasticity` matches *plasticity*, *neuroplasticity*, *metaplasticity*.
- **Exact consecutive phrases (`"..."`)**:
  - `"synaptic plasticity"`, `"working memory"`, `"spiking neur*"` (wildcards work inside phrases too; phrases never falsely bridge the boundary between Title end and Abstract start).
- **Hyphen invariance**:
  - `spike-timing` matches both *spike-timing-dependent* and *spike timing*.
- **Boolean logic (`AND`, `OR`, `NOT`, `-term`, `(...)`)**:
  - Space-separated terms default to implicit `AND` (`spiking plasticity` == `spiking AND plasticity`).
  - `(primate* OR macaque* OR monkey*) AND (cortex OR prefrontal)`
  - `neur* AND (spik* OR "synaptic plasticity") AND NOT (fmri OR eeg)`
  - `neur* -fmri -eeg` (`-` prefix negates a term, phrase, or `(...)` group).
- **Zero-cost negative penalties**:
  - Penalize corrections/errata for free with negative weight: `--weight -3.0 --instructions '"author correction" OR "publisher correction" OR erratum OR corrigendum'`.

---

## 3. CLI Commands (`./rss-dr4s`)

Always inspect existing queries first so names and weights stay consistent:

```bash
# 1. List all configured Text & Decision queries
./rss-dr4s queries list
```

### Add or Update an Author List Query (`text_author`)

```bash
./rss-dr4s queries set \
  --name "Favorite Labs & Collaborators" \
  --type text_author \
  --weight 2.0 \
  --instructions 'J Doe OR Sofia Muller OR Elena Rossi OR "Or Levy"'
```

### Add or Update a Title / Abstract Query (`text_title_abstract`)

```bash
# Positive boost for spiking network & plasticity papers
./rss-dr4s queries set \
  --name "Spiking & Plasticity Keywords" \
  --type text_title_abstract \
  --weight 1.5 \
  --instructions 'neur* AND (spik* OR stdp OR "synaptic plasticity") AND NOT (fmri OR eeg)'

# Negative penalty for errata / author corrections (0 AI calls!)
./rss-dr4s queries set \
  --name "Errata & Corrections (Penalty)" \
  --type text_title_abstract \
  --weight -3.0 \
  --instructions '"author correction" OR "publisher correction" OR erratum OR corrigendum'
```

### Re-Weight, Disable/Enable, or Remove a Text Query

```bash
# Quickly adjust weight (immediately updates rankings)
./rss-dr4s queries weight --name "Favorite Labs & Collaborators" --weight 2.5

# Disable or re-enable without deleting
./rss-dr4s queries set --name "Favorite Labs & Collaborators" --disabled
./rss-dr4s queries set --name "Favorite Labs & Collaborators" --enabled

# Delete a query
./rss-dr4s queries remove --name "Errata & Corrections (Penalty)"
```

### Combine Text Queries into Custom Multi-Ranking Tabs

Text queries and Decision queries can be freely mixed in custom **Multi-Ranking Tabs** (recalculated on the fly with zero API calls):

```bash
./rss-dr4s rankings set \
  --name "Collaborators & Spiking Plasticity" \
  --queries "Favorite Labs & Collaborators" "Spiking & Plasticity Keywords" "Errata & Corrections (Penalty)"

./rss-dr4s entries list --status active --ranking "Collaborators & Spiking Plasticity" --format markdown
```

---

## 4. Dry-Run Testing & HTTP API (When App is Open on `127.0.0.1:8765`)

If the desktop app is running, you can also dry-run test an ad-hoc `text_author` or `text_title_abstract` expression against any sample title, author list, and abstract via `POST /api/queries/test` (works even when API keys are locked):

```bash
curl -sS -X POST http://127.0.0.1:8765/api/queries/test \
  -H "Content-Type: application/json" \
  -d '{
    "custom_query": {
      "name": "Author Check",
      "query_type": "text_author",
      "weight": 2.0,
      "instructions": "Jane Doe AND Sofia Muller"
    },
    "entry": {
      "title": "Population coding in visual cortex",
      "authors": "Doe, J., Müller, Sofia",
      "summary": "Recurrent cortical circuit dynamics."
    }
  }'
```

---

## 5. Verification Step

1. Every `./rss-dr4s queries set` command validates query syntax upfront (returning a clear error on unmatched parentheses, unclosed quotes, bare `*`, or invalid commas between full author names) and returns `top_active_entries_preview` with the updated top-ranked papers.
2. Run `./rss-dr4s entries list --status active --format markdown` (optionally with `--ranking "<Tab Name>"` or `--limit 5`) via the `retrieve-ranked-items` skill to confirm matched papers show `"Match — ..."` in their `Scores` breakdown.
