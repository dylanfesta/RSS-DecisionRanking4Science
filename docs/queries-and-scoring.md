# Queries, Syntax & Relevance Scoring

**RSS-DecisionRanking4Science** combines **fast local Text Queries** (deterministic, accent-invariant, zero API cost) with **structured AI Decision-Model Queries** (calibrated probabilities for nuanced semantic criteria). Every query outputs a normalized score $s_{e,q} \in [0.0, 1.0]$ and carries a signed weight $w_q \in \mathbb{R}$.

---

## 1. Normalized Weighted Sum & Negative Penalties

For a paper $e$ and a ranking tab $r$ with selected enabled query subset $Q_r$, the combined weighted score is:

$$
R_r(e) = \sum_{q \in Q_r} w_q \cdot s_{e,q}
$$

and the displayed **Relevance %** normalizes $R_r(e)$ against the sum of positive weights $W_r^+ = \sum_{q \in Q_r,\, w_q > 0} w_q$ (or $\sum_{q \in Q_r} |w_q|$ when a ranking consists solely of penalty queries):

$$
\text{Relevance \%} = 100 \times \frac{R_r(e)}{W_r^+}
$$

- **Positive Weights ($w_q > 0$)**: Boost papers that match desired topics, model organisms, labs, or methods.
- **Negative Weights ($w_q < 0$)**: Subtract $|w_q| \cdot s_{e,q}$ to demote unwanted modalities (e.g., fMRI/EEG in an invasive electrophysiology feed), narrative reviews, or publisher errata.
- **Instant Offline Re-Weighting**: Changing any query's weight immediately recalculates $R_r(e)$ and re-sorts all stored papers without making new API requests.
- **Historical Query Snapshots**: Each score row in `entry_scores` stores a full snapshot of the query at evaluation time (`query_name_snapshot`, `weight_snapshot`, `raw_outcome_text`, `confidence`, and `query_snapshot_json`). Editing or deleting a query later never corrupts historical breakdowns—modified Jev/Decision queries are marked so you can selectively re-score active entries via **⚡ Score Unscored Active** if desired.

---

## 2. Fast Local Text Queries (Instant · Free · Accent-Invariant)

Text queries execute locally in microseconds—even when your API key is locked or unconfigured—and automatically score **all** stored papers (`active` and `archived`) whenever created or edited. Each text query cleanly targets **either** the **Author List** **or** the **Title & Abstract**:

| Query Type | Target Field(s) | Score $s_{e,q}$ | Typical Use Cases |
| :--- | :--- | :--- | :--- |
| `text_author` | `entry.authors` only | `1.0` on match, else `0.0` | Favorite labs, collaborators, specific co-author pairs, author exclusions |
| `text_title_abstract` | `entry.title` + `entry.summary` | `1.0` on match, else `0.0` | Word-stem wildcards (`neur*`), exact phrases, excluding errata/corrections |

Both types are **case-insensitive** and **Unicode accent/diacritic-invariant** across NFC and NFD normalization (`Muller` = `Müller`, `Kovacs` = `Kovács`, `Weiss` = `Weiß`, `Lucja` = `Łucja`, `O'Connor` = `O’Connor`).

### A. Author List Syntax (`text_author`)

Author queries parse individual author names across journal citation conventions (`First Last`, `F. Last`, `F. M. Last`, `Last, First`, `Last, F.`, PubMed `Last FM`, surname particles like `van Dijk` or `de Vries`, and hyphenated surnames) **without** falsely combining an initial from one author with the surname of another.

| Query Expression | Matches | Does *Not* Match |
| :--- | :--- | :--- |
| `Doe` | *Jane Doe*, *J. Doe*, *Jane M. Doe*, *Doe, J.* | *Doering, J.* |
| `J Doe` or `J.M. Doe` | *Jane Doe*, *J. Doe*, *Jane M. Doe*, *Doe JM* | *Claire Doe*, *Claire J., Mario Doe* |
| `Jane Doe` | *Jane Doe*, *Jane M. Doe*, *J. Doe* (abbreviated feed) | *Julia Doe* (conflicting full given name) |
| `Sofia Muller` | *Sofia Müller*, *Müller, Sofia*, *S. Müller* | *Otto Müller* |
| `J Doe OR Sofia Muller OR Rossi` | Any paper with at least one listed author | — |
| `J Doe; Sofia Muller; Claire Martin` | Semicolons `;` act as `OR` between authors | — |
| `Jane Doe AND Sofia Muller` | Co-authored papers listing **both** authors | Single-author match |
| `Doe AND NOT C Doe` | *Jane Doe* without *C. Doe* on the author list | Papers co-authored by *C. Doe* |
| `"Or Levy"` | Author named *Or Levy* (quotes escape Boolean `OR`) | — |

!!! tip "Commas Inside Author Queries"
    Because academic citations use a comma inside a **single** author's name (`Doe, Jane`), separate **multiple** authors with `OR`, `;`, or `AND` rather than commas (`Jane Doe OR Sofia Muller`).

### B. Title / Abstract Syntax (`text_title_abstract`)

Title/Abstract queries tokenize words across the paper's title and abstract (without ever allowing a multi-word phrase to falsely bridge the boundary between the end of the title and the start of the abstract):

| Syntax | Example | Behavior |
| :--- | :--- | :--- |
| **Prefix / Suffix Wildcards (`*`)** | `neur*`, `*plasticity`, `*synap*` | Matches word tokens (`neuron`, `neurons`, `neural`, `neuroplasticity`); `neur*` **never** matches internal substrings like `aneurysm`. |
| **Exact Phrases (`"..."`)** | `"synaptic plasticity"`, `"spiking neur*"` | Consecutive word sequence (wildcards also work inside quoted phrases). |
| **Hyphen Equivalence** | `single-cell` or `"single cell"` | Matches both `single-cell` and `single cell`. |
| **Implicit `AND`** | `spiking plasticity` | Equivalent to `spiking AND plasticity`. |
| **Boolean `AND` / `OR` / `NOT` & `(...)`** | `neur* AND (spik* OR stdp) AND NOT (fmri OR eeg)` | Standard precedence: `NOT` > `AND` > `OR`. |
| **Shorthand Negation (`-`)** | `neur* -fmri -"author correction"` | `-` before a word, phrase, or `(...)` group negates it. |

---

## 3. AI Decision-Model Queries (`noul` & `score`)

Decision Queries send each new paper's title, journal, authors, and abstract to your configured **Decision Model** (by default **TypeSafe Jev** `typesafe/jev-1.14`, or Cloudflare Clef, Perplexity Decider, OpenAI Decisions, etc.):

### Yes / No Probability (`noul`)

Evaluates a binary condition and sets $s_{e,q} = P(\text{Yes}) \in [0.0, 1.0]$:

- **Instructions**: Ask a clear, observable question grounded in title/abstract content—e.g., *"Does this paper report invasive electrophysiological or optical neural recordings in non-human primates?"*
- **Optional `When True` & `When False` Descriptions**: Strongly recommended to resolve boundary cases (e.g., specifying whether purely theoretical models of primate cortex count as `True` or `False`).

### Ordered Rubric Scale (`score`)

Evaluates $K \ge 2$ ordered rubric levels `[0, 1, ..., K-1]` from lowest to highest relevance, returning a probability distribution $(p_0, \dots, p_{K-1})$ whose expected value is normalized onto $[0.0, 1.0]$:

$$
s_{e,q} = \frac{1}{K - 1} \sum_{i=0}^{K-1} i \cdot p_i
$$

**Example 3-Level Rubric (`Computational Modeling Depth`):**

- `Level 1 [0%]`: *Purely descriptive or experimental study with no mathematical or computational modeling.*
- `Level 2 [50%]`: *Applies standard statistical tests, GLM fitting, or off-the-shelf bioinformatics pipelines.*
- `Level 3 [100%]`: *Develops or analyzes mechanistic circuit models, spiking/recurrent networks, or novel machine learning architectures.*

### Best Practices for Decision Queries

1. **Keep each query modular (one concept per rule)**: Create separate queries for *Primate Recordings*, *Spiking Network Models*, and *Synaptic Plasticity* rather than one giant prompt—you can then mix and match subsets across **Multi-Ranking Tabs** with zero extra API calls!
2. **Offload exact names & keywords to Text Queries**: Use free `text_author` and `text_title_abstract` queries for author watchlists, specific gene/method acronyms, and errata penalties, reserving Decision Queries for semantic judgment.
3. **Validate in the Individual Query Tester**: Pick 2–3 real abstracts in **Queries & Tester → 🔬 Individual Query Tester** and click **▶ Run Individual Query** to verify probabilities and confidence before scoring your full feed.
