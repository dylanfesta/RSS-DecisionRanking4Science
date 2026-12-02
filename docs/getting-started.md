# Getting Started (First 5 Minutes)

Once **RSS-DecisionRanking4Science** is open, you can go from raw journal feeds to a scored, personalized reading list in four quick steps.

---

## Step 1: Connect a Decision-Model API Key (or Start Offline with Text Queries)

- **Want to try the app immediately with zero API setup?** You can create **Text Queries** (**Author List** and **Title/Abstract** wildcards/Booleans) right away in **Queries & Tester**—they run 100% locally and never require an API key.
- **To enable semantic AI Decision-Model scoring**:
  1. Click **Unlock / Key** in the top-right header (or open **Settings**).
  2. Keep the default preset **OpenRouter (Jev, Clef & Decider)** with model `typesafe/jev-1.14` (or pick NanoGPT, OfoxAI, TypeSafe Direct, Perplexity Decisions, OpenAI Decisions, or a custom/local endpoint).
  3. Create an API key on your provider's portal—**recommended: set a small USD spending cap (e.g., \$1–\$5)** on the key for peace of mind.
  4. Paste the API key, choose a **Session Encryption Password**, and click **🔐 Encrypt & Save API Key**.

Your API key is encrypted at rest in `secrets.enc` (`PBKDF2-HMAC-SHA256` with 600,000 iterations + `AES-256-GCM`) and is only decrypted into RAM when you unlock your session.

---

## Step 2: Review or Add Your Scientific RSS Feeds

Open the **RSS Feeds** tab:

1. Starter feeds (*Nature*, *Science*, *Nature Communications*, *Science Advances*) are pre-loaded so you can test immediately—toggle any feed on/off or delete ones outside your field.
2. Click **+ Add RSS Feed**, paste a journal or preprint RSS/Atom/RDF URL (e.g., `https://www.nature.com/neuro.rss` or `https://rss.arxiv.org/rss/q-bio.NC`), optionally add a **Category** and **Tags**, and click **🔍 Test / Preview URL** to verify the parsed papers before saving.

---

## Step 3: Define Positive Boosts & Negative Penalties

Open the **Queries & Tester** tab:

- **Click `+ Add Text Query`** for fast, free, deterministic rules:
  - *Author List (`text_author`)*: e.g. `J Doe OR Sofia Muller OR Elena Rossi` (`w = +2.0`) to highlight favorite labs and collaborators (accent- and format-invariant).
  - *Title / Abstract (`text_title_abstract`)*: e.g. `neur* AND (spik* OR "synaptic plasticity") -fmri` (`w = +1.5`), or `"author correction" OR erratum` (`w = -3.0`) to push errata to the bottom for free.
- **Click `+ Add Decision Query`** for nuanced semantic evaluation by your Decision Model:
  - *Yes/No (`noul`)*: e.g. *"Does this paper report invasive electrophysiological or optical recordings in behaving animals?"* (`w = +2.0`), or a negative penalty like *"Does this paper primarily rely on fMRI or EEG data?"* (`w = -1.5`).
  - *Ordered Rubric (`score`)*: 3–4 concrete levels from lowest (`[0]`) to highest (`[K-1]`) relevance.
- Click the encircled **`?`** icon inside either form at any time for built-in syntax tables and prompt examples, or test a rule on real feed entries in the **🔬 Individual Query Tester** on the right.

---

## Step 4: Update Feeds, Explore Rankings & Archive

Return to **Default Ranking** (first tab on the top bar) and click **↻ Update Feeds (New Entries Only)**:

1. **Fetch & Deduplicate**: Enabled feeds are fetched concurrently; any paper already in **Active** or **Archive** is skipped automatically.
2. **Abstract Waterfall Enrichment**: Papers whose RSS feed only provides a 1-sentence standfirst or missing summary are automatically enriched via arXiv, Crossref, OpenAlex, PubMed, Europe PMC, Semantic Scholar, or publisher metadata before AI evaluation.
3. **Score & Rank**: New papers are evaluated once and ordered by weighted relevance score, displaying a color-coded relevance badge and expandable per-query score breakdown.
4. **Customize Tabs & Triage**:
   - Use the **query-selection bar** at the top of **Default Ranking** to toggle queries or **Rename** the tab—or click **`+`** next to it in the navigation bar to create additional **Multi-Ranking Tabs** for different projects (recalculated on the fly with zero extra AI calls!).
   - Filter by journal using the **All Journals** dropdown (which shows **`above / total`** counts against your threshold) and archive low-scoring papers in one click with **Archive Below %**.
