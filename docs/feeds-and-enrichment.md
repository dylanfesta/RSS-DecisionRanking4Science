# RSS Feeds, Tags & Missing-Abstract Enrichment

Scientific publishers emit wildly different feed dialects—from clean arXiv Atom feeds with full abstracts to RDF RSS 1.0 feeds with multiple `<dc:creator>` tags and short editorial standfirsts. **RSS-DecisionRanking4Science** normalizes them automatically before scoring.

---

## 1. Adding, Tagging & Previewing Feeds

In the **RSS Feeds** tab (or via `./rss-dr4s feeds ...`):

- **Supported Formats**: RSS 2.0, Atom 1.0, and RDF / RSS 1.0 (including multi-author `<dc:creator>` aggregation and HTML entity/tag stripping). HTML login/paywall pages accidentally pasted as feed URLs are detected and rejected with a clear error.
- **Live Test / Preview**: Click **🔍 Test / Preview URL** when adding or editing any feed to inspect the detected feed title and sample parsed entries (title, authors, publication date, and cleaned summary) before saving.
- **Categories & Searchable Tags**: Assign a primary **Category** (e.g. `Neuroscience`, `Preprints`, `Biophysics`) plus arbitrary comma-separated **Tags** (e.g. `peer-reviewed`, `computational`, `methods`). Both categories and tags are searchable inside the journal filter dropdown and preserved in `.toml` exports.

### Handy Scientific Feed URL Patterns

| Publisher / Server | URL Pattern | Examples |
| :--- | :--- | :--- |
| **Nature Portfolio** | `https://www.nature.com/<code>.rss` | `nature.rss`, `neuro.rss`, `nmeth.rss`, `ncomms.rss` |
| **Science / AAAS** | `https://www.science.org/action/showFeed?type=etoc&feed=rss&jc=<code>` | `science`, `sciadv`, `scisignal` |
| **Cell Press** | `https://www.cell.com/<slug>/current.rss` | `cell`, `neuron`, `current-biology` |
| **arXiv** | `https://rss.arxiv.org/rss/<archive>` | `q-bio.NC`, `cs.LG`, `physics.bio-ph`, `stat.ML` |
| **APS Physics** | `https://feeds.aps.org/rss/recent/<journal>.xml` | `prl.xml`, `prx.xml`, `pre.xml` |
| **PNAS** | `https://www.pnas.org/action/showFeed?type=etoc&feed=rss&jc=pnas` | `pnas` |

---

## 2. Multi-Journal Filtering & Threshold Counters

On both your ranking tabs and **Archive**, the **All Journals** dropdown lets you slice your reading list without disabling feeds globally:

- **Search by title, category, or `#tag`** right inside the dropdown.
- **Threshold Ratio Badges (`above / total`)**: Next to each journal, a live counter such as **`4 / 18`** shows how many papers in that journal meet or exceed your **Archive Below %** threshold (default `35%`) under the **currently active ranking tab**, out of total active papers from that journal.
- **One-click `Only`**: Hover any journal row and click **Only** to isolate that single journal immediately, or use **Select all** / **Select none**.

---

## 3. Automatic 7-Stage Missing-Abstract Waterfall

Many major journals (such as *Nature* and *Nature Reviews*) put only a 1–2 sentence third-person editorial standfirst in their RSS feed (`"In this Review, Doe et al. consider..."` or `"The authors identify..."`) rather than the actual scientific abstract. Scoring a 30-word teaser instead of the real abstract degrades both keyword matching and Decision-Model accuracy.

Whenever **RSS-DecisionRanking4Science** detects a missing, truncated, or editorial-standfirst summary during feed updates (or when you run `./rss-dr4s entries enrich`), it queries free, keyless scholarly sources in waterfall order and stops as soon as a genuine abstract is recovered:

1. **arXiv Atom API** (for preprints with an arXiv identifier)
2. **Crossref REST API** (by DOI, or strict normalized title match—also resolving missing DOIs)
3. **OpenAlex REST API** (reconstructing `abstract_inverted_index` by DOI or strict title match)
4. **NCBI PubMed E-utilities** (`esearch` + `efetch` XML—often carrying full publisher-deposited abstracts for closed-access biomedical journals)
5. **Europe PMC REST API** (`abstractText` by DOI or strict title match)
6. **Semantic Scholar Graph API** (by DOI or arXiv ID)
7. **Article Landing Page Semantic Metadata** (`#Abs1-content`, `citation_abstract`, `dc.description`, JSON-LD)

Recovered abstracts replace the teaser in `rss_ranking.db` *before* local Text Queries and Decision Models run, ensuring every paper is ranked on its full scientific content.
