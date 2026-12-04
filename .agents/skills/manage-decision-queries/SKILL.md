---
name: manage-decision-queries
description: >-
  List, inspect, create, edit, re-weight (positive boosts and negative penalties),
  enable/disable, or remove AI Decision-Model relevance queries (noul Yes/No
  probabilities and score ordered rubrics), local Text Queries (Author List or
  Title/Abstract), and Multi-Ranking tabs in RSS-DecisionRanking4Science. Use this
  skill whenever the user asks to see, check, list, add, modify, disable, or delete
  current queries/rules or ranking tabs, evaluate with TypeSafe Jev, Cloudflare Clef,
  Perplexity Decider, or OpenAI Decisions, penalize unwanted topics or methods (such
  as fMRI, EEG, errata, or reviews), or adjust query weights.
---

# Manage Decision-Model Queries, Weights & Multi-Ranking Tabs (`manage-decision-queries`)

This skill allows you to manage **AI Decision-Model queries** (`noul` Yes/No probabilities and `score` ordered rubrics—evaluated via structured Decision APIs such as TypeSafe Jev `typesafe/jev-1.14`, Cloudflare Clef, Perplexity Decider, or OpenAI Decisions), **fast local Text Queries** (`text_author`, `text_title_abstract`), weights ($w_q \in \mathbb{R}$), and **Multi-Ranking Tabs** in **RSS-DecisionRanking4Science** without using the GUI.

## How Queries, Weights & Multi-Ranking Work

1. **Query Types**:
   - **`noul` (Yes/No Decision-Model Probability)**: Evaluates a binary condition on each paper and returns a calibrated probability $s \in [0.0, 1.0]$. Requires `--instructions` and optional `--true-desc` and `--false-desc`.
   - **`score` (Ordered Decision-Model Rubric Scale)**: Places each paper on an ordered scale of $K \ge 2$ concrete rubric levels (`--levels "Level 1 (lowest)" ... "Level K (highest)"`) and normalizes the expected score onto $s \in [0.0, 1.0]$.
   - **`text_author` (Author List Only — Instant & Free)**: Case- and accent-invariant (`Muller` = `Müller`, `Kovacs` = `Kovács`), matching `J Doe`, `Jane Doe`, `Doe`, `Doe, J.`, etc., with `AND`, `OR`, `NOT`, `(...)`, and `;`. Scores `1.0` on match, `0.0` otherwise.
   - **`text_title_abstract` (Title/Abstract Only — Instant & Free)**: Case- and accent-invariant word wildcards (`neur*`), exact `"phrases"`, and `AND` / `OR` / `NOT` / `(...)`. Scores `1.0` on match, `0.0` otherwise.
2. **Weights ($w_q \in \mathbb{R}$)**:
   - **Positive Weight ($w_q > 0$)**: Boosts the ranking of papers that match the query (e.g., `w = 2.0` for desired methodologies).
   - **Negative Weight ($w_q < 0$)**: Subtracts $w_q \cdot s$ from the paper's total score to penalize unwanted paper types or methodologies (e.g., `w = -1.0` for papers using fMRI or EEG).
   - Changing a query's weight immediately recalculates the ranking of all scored papers in `rss_ranking.db` without making new Decision API calls.
3. **Multi-Ranking Tabs**:
   - Customize the primary ranking (`--default`) or create additional ranking tabs over any subset of queries via `./rss-dr4s rankings set --name "..." --queries "Query A" "Query B"`. Scores and paper orderings recalculate on the fly without running new AI queries.

## 1. List Existing Queries

Always inspect the current queries and weights first:

```bash
./rss-dr4s queries list
```

## 2. Create or Update a Yes/No (`noul`) Decision Query

Use `queries set` to idempotently create or update a query by `--name`:

```bash
./rss-dr4s queries set \
  --name "Uses fMRI or EEG (Penalty)" \
  --type noul \
  --weight -1.0 \
  --instructions "Does this paper primarily rely on or report functional MRI (fMRI) or electroencephalography (EEG) experiments/data?" \
  --true-desc "The study uses, analyzes, or focuses on fMRI or EEG data." \
  --false-desc "The study does not involve fMRI or EEG."
```

## 3. Create or Update an Ordered Rubric (`score`) Decision Query

Provide at least 2 `--levels` ordered from **lowest relevance (`[0]`)** to **highest relevance (`[K-1]`)**:

```bash
./rss-dr4s queries set \
  --name "Single-Cell & Spatial Omics Focus" \
  --type score \
  --weight 2.5 \
  --instructions "Rate how central single-cell sequencing or spatial transcriptomics is to this study." \
  --levels \
    "No mention of single-cell or spatial omics" \
    "Uses existing single-cell datasets only for secondary validation" \
    "Develops novel single-cell/spatial omics methods or primary biological discovery"
```

## 4. Create Local Text Queries (`text_author` or `text_title_abstract`)

```bash
# Author List query (accent-invariant, instant local evaluation across all papers)
./rss-dr4s queries set \
  --name "Key Collaborators" \
  --type text_author \
  --weight 1.5 \
  --instructions "J Doe OR Sofia Muller"

# Title / Abstract query (word wildcards, phrases, AND/OR/NOT)
./rss-dr4s queries set \
  --name "Spiking & Plasticity" \
  --type text_title_abstract \
  --weight 1.5 \
  --instructions 'neur* AND (spik* OR "synaptic plasticity") AND NOT fmri'
```

## 5. Manage Multi-Ranking Tabs (Including Primary / Default Ranking)

```bash
# List the primary ranking and all custom ranking tabs
./rss-dr4s rankings list

# Rename or customize the query subset of the primary ("Default Ranking") tab
./rss-dr4s rankings set \
  --default \
  --new-name "Core Neuroscience" \
  --queries "Spiking & Plasticity" "Single-Cell & Spatial Omics Focus"

# Reset the primary ranking back to "Default Ranking" with all queries auto-included
./rss-dr4s rankings reset-default

# Create or update an additional ranking tab over a subset of queries
./rss-dr4s rankings set \
  --name "Spiking Network Models" \
  --queries "Spiking & Plasticity" "Single-Cell & Spatial Omics Focus"

# View entries ordered by a specific ranking tab (full abstracts & scores)
./rss-dr4s entries list --ranking "Spiking Network Models" --format markdown

# Remove a ranking tab (removing --default promotes the next tab when 2+ tabs exist)
./rss-dr4s rankings remove --name "Spiking Network Models"
```

## 6. Adjust a Query's Weight Only

To quickly tune a positive or negative weight on an existing query by `--name` (or `--id`):

```bash
./rss-dr4s queries weight --name "Uses fMRI or EEG (Penalty)" --weight -1.5
```

## 7. Remove a Query

```bash
./rss-dr4s queries remove --name "Uses fMRI or EEG (Penalty)"
```

## 8. Validation & Scoring Step

After creating, updating, or re-weighting a query:
1. Check the JSON response returned by `queries set` or `queries weight`—it includes `top_active_entries_preview` showing the updated top 5 ranked papers.
2. **Note on AI Decision Queries (`noul` / `score`)**: Re-weighting or editing ranking tabs recalculates scores instantly on already-scored papers, whereas adding a **new** Decision query (or changing its instructions/criteria) requires scoring active papers against the Decision API—use the `refresh-and-rank` skill (`./rss-dr4s refresh --score-only --format markdown`) to evaluate active papers via the lightweight password pop-up.
3. Use `retrieve-ranked-items` (`./rss-dr4s entries list --format markdown`) to inspect the full ranked list, and `archive-items` (`./rss-dr4s entries archive ...`) to triage papers.

> **Tip:** For full syntax rules and examples on Author List (`text_author`) and Title/Abstract (`text_title_abstract`) wildcard/Boolean queries, see the dedicated `manage-text-queries` skill. To export or import all filter rules, feeds, and rankings as a readable TOML file, see the `import-export-config` skill (`./rss-dr4s config export` / `./rss-dr4s config import`).
