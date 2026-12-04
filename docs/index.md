# RSS-DecisionRanking4Science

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

```mermaid
flowchart LR
    FEEDS["1. Follow Journal RSS Feeds\n(Nature, Science, Neuron, arXiv, bioRxiv…)"] --> ENRICH["2. Enrich Missing Abstracts\n(7-Stage Scholarly Waterfall)"]
    ENRICH --> SCORE["3. Run Transparent Queries\n(Classic Text Filters + Decision Models like Jev)"]
    SCORE --> RANK["4. Multi-Ranking Profiles\n(Ranked Order & Full Score Breakdown)"]
```

!!! warning "Experimental Alpha Software & API Spending Limits"
    - **Set an API Key Spending Cap**: Scoring a typical batch of feeds with a Decision Model costs only a few cents per week. Because this is early alpha software, **always use an API key configured with a small maximum spending limit** (for example, a \$1–\$5 cap on OpenRouter or NanoGPT).
    - **Provided As-Is**: Released into the public domain under **CC0-1.0** without warranty of any kind.

---

## Where to Go Next

- **[Installation & First Launch](installation.md)** — 1-click installers for Windows (`.exe`/`.msi`), macOS Apple Silicon & Intel (`.dmg` + Gatekeeper note), and Linux (`.deb`, `.AppImage`, `.rpm`), or building from source.
- **[First 5 Minutes](getting-started.md)** — Start immediately with free local Text Queries, or connect a Decision-Model provider with local `AES-256-GCM` key encryption (`secrets.enc`).
- **[Feeds, Tags & Abstract Enrichment](feeds-and-enrichment.md)** — Manage journal feeds, filter by journal badges (`above / total`), and see how missing or truncated publisher standfirsts are automatically upgraded to full abstracts.
- **[Queries & Scoring](queries-and-scoring.md)** — Complete syntax guide and examples for Author List queries, Title/Abstract wildcards, Decision-Model `noul` & `score` rubrics, negative penalties, and the Individual Query Tester.
- **[Multi-Ranking Tabs & Archive](rankings-and-archive.md)** — Customize or rename **Default Ranking**, create specialized ranking tabs (`+`) for distinct research subfields with zero extra AI calls, and triage papers into the 30-day Archive.
- **[AI Agents, CLI & Portable TOML](ai-agents-cli-and-toml.md)** — Refresh & rank feeds in the background (via a lightweight OS password pop-up), retrieve ranked items with full abstracts & IDs per ranking tab, archive papers, and manage feeds, rules, and `.toml` configs in plain English from Antigravity, Claude Code, Gemini CLI, Cursor, or Codex.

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

No, wait! In my tests, using this app costs only a few cents per week. Ask a friend or a colleague for an API key from OpenRouter or NanoGPT with spending capped at \$1 and see how far it can get you.

### Cool idea! Let me copy it and implement it in my closed-source platform, obviously behind a subscription! And of course never ever mentioning this repository.

... 🥲
