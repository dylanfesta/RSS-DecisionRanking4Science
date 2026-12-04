//! Automatic fallback abstract enrichment for RSS entries with missing, standfirst, or 1–2 sentence summaries.
//!
//! Queries free, keyless scholarly APIs (and generic semantic HTML metadata as a last resort) in waterfall order:
//!   1. arXiv Atom API (when an arXiv ID is present)
//!   2. Crossref REST API (by DOI, or strict title match which also resolves missing DOIs)
//!   3. OpenAlex REST API (reconstructing `abstract_inverted_index` via DOI or strict title match)
//!   4. NCBI PubMed E-utilities (`esearch` + `efetch` XML — includes closed-access publisher abstracts)
//!   5. Europe PMC REST API (`abstractText` via DOI or strict title match)
//!   6. Semantic Scholar Graph API (`abstract` via DOI or arXiv ID)
//!   7. Article landing page semantic metadata (`citation_abstract`, `doc-abstract`, JSON-LD, `#Abs1-content`)
//!
//! Stops immediately once a genuine paragraph abstract is found and silently updates `entry["summary"]` in place.

use crate::rss_service::{unescape_html_entities, USER_AGENT as BROWSER_USER_AGENT};
use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub const POLITE_USER_AGENT: &str = concat!(
    "RSS-DecisionRanking4Science/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/dylanfesta/RSS-DecisionRanking4Science; scholarly-rss-reader)"
);

const MAX_CONCURRENT_ENRICHMENTS: usize = 4;

#[derive(Debug, Clone)]
pub struct EnricherEndpoints {
    pub arxiv_api_url: String,
    pub crossref_api_url: String,
    pub openalex_api_url: String,
    pub pubmed_api_url: String,
    pub europepmc_api_url: String,
    pub semanticscholar_api_url: String,
    pub allow_local_or_example_urls: bool,
}

impl Default for EnricherEndpoints {
    fn default() -> Self {
        Self {
            arxiv_api_url: "https://export.arxiv.org/api/query".to_string(),
            crossref_api_url: "https://api.crossref.org".to_string(),
            openalex_api_url: "https://api.openalex.org".to_string(),
            pubmed_api_url: "https://eutils.ncbi.nlm.nih.gov/entrez/eutils".to_string(),
            europepmc_api_url: "https://www.ebi.ac.uk/europepmc/webservices/rest".to_string(),
            semanticscholar_api_url: "https://api.semanticscholar.org/graph/v1".to_string(),
            allow_local_or_example_urls: false,
        }
    }
}

pub fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

pub fn encode_doi_path(doi: &str) -> String {
    doi.split('/')
        .map(percent_encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn decode_basic_url_escapes(input: &str) -> String {
    let mut s = input.to_string();
    for (pat, rep) in [
        ("%2F", "/"),
        ("%2f", "/"),
        ("%3A", ":"),
        ("%3a", ":"),
        ("%28", "("),
        ("%29", ")"),
        ("%3B", ";"),
        ("%3b", ";"),
    ] {
        if s.contains(pat) {
            s = s.replace(pat, rep);
        }
    }
    s
}

fn clean_extracted_doi(raw_doi: &str) -> Option<String> {
    let mut s = raw_doi.trim().to_string();
    // Strip query parameters or fragment identifiers if extracted from a URL
    if let Some((before_q, _)) = s.split_once('?') {
        s = before_q.to_string();
    }
    if let Some((before_hash, _)) = s.split_once('#') {
        s = before_hash.to_string();
    }

    // Trim trailing punctuation while preserving balanced parentheses (e.g. Elsevier/Cell PII DOIs)
    loop {
        let trimmed = s.trim_end_matches(&['.', ',', ';', ':', ']', '}', '>', '\'', '"'][..]);
        if trimmed.len() != s.len() {
            s = trimmed.to_string();
            continue;
        }
        if s.ends_with(')') {
            let open_cnt = s.chars().filter(|&c| c == '(').count();
            let close_cnt = s.chars().filter(|&c| c == ')').count();
            if close_cnt > open_cnt {
                s.pop();
                continue;
            }
        }
        break;
    }

    // Strip common publisher URL suffixes attached to DOIs in article links
    for suffix in [
        ".full.pdf",
        ".pdf",
        ".epdf",
        ".full",
        ".short",
        ".abstract",
        "/full",
        "/abstract",
        "/pdf",
        "/epdf",
        "/meta",
        "/suppinfo",
    ] {
        if s.len() > suffix.len() + 8 && s.to_ascii_lowercase().ends_with(suffix) {
            s.truncate(s.len() - suffix.len());
            break;
        }
    }

    // Strip version suffixes on bioRxiv / medRxiv / arXiv DOIs (e.g. 10.1101/2026.11.18.624123v1)
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("10.1101/")
        || lower.starts_with("10.64898/")
        || lower.starts_with("10.48550/arxiv.")
    {
        static VERSION_RE: OnceLock<Regex> = OnceLock::new();
        let vre = VERSION_RE.get_or_init(|| Regex::new(r"(?i)v\d+$").unwrap());
        s = vre.replace(&s, "").into_owned();
    }

    if s.starts_with("10.") && s.contains('/') && s.len() >= 8 {
        Some(s)
    } else {
        None
    }
}

pub fn extract_doi_from_text(raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let decoded = unescape_html_entities(&decode_basic_url_escapes(raw));

    static DOI_RE: OnceLock<Regex> = OnceLock::new();
    let doi_re = DOI_RE.get_or_init(|| Regex::new(r"(?i)\b(10\.\d{4,9}/[^\s\x22'<>]+)").unwrap());

    if let Some(caps) = doi_re.captures(&decoded) {
        if let Some(m) = caps.get(1) {
            if let Some(clean) = clean_extracted_doi(m.as_str()) {
                return Some(clean);
            }
        }
    }

    // Fallback: Nature article URLs (https://www.nature.com/articles/s41586-026-08123-4 -> 10.1038/...)
    static NATURE_URL_RE: OnceLock<Regex> = OnceLock::new();
    let nat_re = NATURE_URL_RE.get_or_init(|| {
        Regex::new(r"(?i)https?://(?:www\.)?nature\.com/articles/([a-z0-9][a-z0-9._-]+)").unwrap()
    });
    if let Some(caps) = nat_re.captures(&decoded) {
        if let Some(m) = caps.get(1) {
            return clean_extracted_doi(&format!("10.1038/{}", m.as_str()));
        }
    }

    None
}

pub fn extract_arxiv_id_from_text(raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let decoded = unescape_html_entities(&decode_basic_url_escapes(raw));

    static ARXIV_DOI_RE: OnceLock<Regex> = OnceLock::new();
    let doi_re = ARXIV_DOI_RE
        .get_or_init(|| Regex::new(r"(?i)\b10\.48550/arxiv\.(\d{4}\.\d{4,5})(?:v\d+)?\b").unwrap());
    if let Some(caps) = doi_re.captures(&decoded) {
        if let Some(m) = caps.get(1) {
            return Some(m.as_str().to_string());
        }
    }

    static ARXIV_ID_RE: OnceLock<Regex> = OnceLock::new();
    let id_re = ARXIV_ID_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:arxiv\.org/(?:abs|pdf|html)/|oai:arxiv\.org:|arxiv:)(\d{4}\.\d{4,5}|[a-z-]+/\d{7})(?:v\d+)?(?:\.pdf)?\b",
        )
        .unwrap()
    });
    if let Some(caps) = id_re.captures(&decoded) {
        if let Some(m) = caps.get(1) {
            return Some(m.as_str().to_string());
        }
    }

    None
}

pub fn extract_identifiers_from_parts(parts: &[&str]) -> (Option<String>, Option<String>) {
    let mut doi: Option<String> = None;
    let mut arxiv_id: Option<String> = None;

    for part in parts {
        if doi.is_none() {
            doi = extract_doi_from_text(part);
        }
        if arxiv_id.is_none() {
            arxiv_id = extract_arxiv_id_from_text(part);
        }
        if doi.is_some() && arxiv_id.is_some() {
            break;
        }
    }

    if doi.is_none() {
        if let Some(ref aid) = arxiv_id {
            if aid
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false)
            {
                doi = Some(format!("10.48550/arXiv.{aid}"));
            }
        }
    }

    (doi, arxiv_id)
}

pub fn clean_abstract_markup(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }

    static TITLE_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static INLINE_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static ANY_TAG_RE: OnceLock<Regex> = OnceLock::new();
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    static LEADING_LABEL_PUNCT_RE: OnceLock<Regex> = OnceLock::new();
    static LEADING_ABSTRACT_UPPER_RE: OnceLock<Regex> = OnceLock::new();

    let title_re = TITLE_TAG_RE
        .get_or_init(|| Regex::new(r"(?is)<(?:jats:)?title\b[^>]*>.*?</(?:jats:)?title>").unwrap());
    let block_re = BLOCK_TAG_RE.get_or_init(|| {
        Regex::new(r"(?i)</?(?:jats:)?(?:p|sec|list-item|div|br|tr|li|h[1-6])\b[^>]*>").unwrap()
    });
    let inline_re = INLINE_TAG_RE.get_or_init(|| {
        Regex::new(
            r"(?i)</?(?:jats:)?(?:italic|bold|sub|sup|sc|underline|monospace|span|i|b|em|strong|u|small|a)\b[^>]*>",
        )
        .unwrap()
    });
    let any_tag_re = ANY_TAG_RE.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let lead_punct_re = LEADING_LABEL_PUNCT_RE
        .get_or_init(|| Regex::new(r"(?i)^(?:abstract|summary)\s*[:.\-—]+\s*").unwrap());
    let lead_upper_re = LEADING_ABSTRACT_UPPER_RE
        .get_or_init(|| Regex::new(r"^(?:ABSTRACT|Abstract|SUMMARY|Summary)\s+([A-Z])").unwrap());

    let s = title_re.replace_all(raw, "\n");
    let s = block_re.replace_all(&s, "\n");
    let s = inline_re.replace_all(&s, "");
    let s = any_tag_re.replace_all(&s, " ");
    let s = unescape_html_entities(&s);

    let mut lines: Vec<String> = s
        .lines()
        .map(|line| ws_re.replace_all(line, " ").trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();

    if let Some(first) = lines.first().cloned() {
        if matches!(
            first.to_ascii_lowercase().as_str(),
            "abstract" | "abstract:" | "summary" | "summary:"
        ) {
            lines.remove(0);
        }
    }

    let joined = lines.join("\n").trim().to_string();
    let stripped = lead_punct_re.replace(&joined, "").into_owned();
    lead_upper_re.replace(&stripped, "$1").trim().to_string()
}

pub fn reconstruct_openalex_abstract(inverted_index: &Value) -> Option<String> {
    let obj = inverted_index.as_object()?;
    if obj.is_empty() {
        return None;
    }

    let mut max_pos: usize = 0;
    let mut has_any = false;
    for positions in obj.values() {
        if let Some(arr) = positions.as_array() {
            for pos_val in arr {
                if let Some(p) = pos_val.as_u64() {
                    let idx = p as usize;
                    if idx > 25_000 {
                        continue;
                    }
                    has_any = true;
                    if idx > max_pos {
                        max_pos = idx;
                    }
                }
            }
        }
    }

    if !has_any {
        return None;
    }

    let mut slots: Vec<Option<&str>> = vec![None; max_pos + 1];
    for (word, positions) in obj {
        if let Some(arr) = positions.as_array() {
            for pos_val in arr {
                if let Some(p) = pos_val.as_u64() {
                    let idx = p as usize;
                    if idx <= max_pos {
                        slots[idx] = Some(word.as_str());
                    }
                }
            }
        }
    }

    let raw_joined = slots
        .into_iter()
        .flatten()
        .filter(|w| !w.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");

    let cleaned = clean_abstract_markup(&raw_joined);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

pub fn is_non_abstract_article_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    const SKIP_PREFIXES: &[&str] = &[
        "author correction:",
        "publisher correction:",
        "correction:",
        "correction to:",
        "erratum:",
        "erratum to:",
        "corrigendum:",
        "corrigendum to:",
        "retraction:",
        "retraction note:",
        "expression of concern:",
    ];
    SKIP_PREFIXES.iter().any(|p| lower.starts_with(p))
}

pub fn strip_rss_boilerplate_for_check(raw: &str) -> String {
    if raw.trim().is_empty() {
        return String::new();
    }

    static NATURE_META_LINE_RE: OnceLock<Regex> = OnceLock::new();
    static CITATION_LINE_RE: OnceLock<Regex> = OnceLock::new();
    static ARXIV_LINE_RE: OnceLock<Regex> = OnceLock::new();
    static KV_META_LINE_RE: OnceLock<Regex> = OnceLock::new();
    static INLINE_NATURE_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static INLINE_ARXIV_PREFIX_RE: OnceLock<Regex> = OnceLock::new();
    static LEADING_LABEL_RE: OnceLock<Regex> = OnceLock::new();

    let nat_re = NATURE_META_LINE_RE.get_or_init(|| {
        Regex::new(r"(?i)^[^.!?]{1,110},\s*published online:\s*.*doi:\s*10\.\d{4,9}/\S+\s*$")
            .unwrap()
    });
    let cit_re = CITATION_LINE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^[^.!?]{1,110},\s*(?:volume|vol\.?|issue|no\.?|ahead of print)\b.*(?:issue|page|pp\.?|\b20\d{2}\b).*$",
        )
        .unwrap()
    });
    let arxiv_re = ARXIV_LINE_RE
        .get_or_init(|| Regex::new(r"(?i)^arxiv:\S+\s+announce type:\s*\S+$").unwrap());
    let kv_re = KV_META_LINE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:doi|pmid|pmcid|url|link|published(?: online)?|publication date|authors?|source)\s*:\s*.+$",
        )
        .unwrap()
    });
    let inline_nat_re = INLINE_NATURE_PREFIX_RE.get_or_init(|| {
        Regex::new(r"(?i)^[^.!?]{1,110},\s*published online:[^.!?]*?doi:\s*10\.\d{4,9}/\S+\s+")
            .unwrap()
    });
    let inline_arxiv_re = INLINE_ARXIV_PREFIX_RE
        .get_or_init(|| Regex::new(r"(?i)^arxiv:\S+\s+announce type:\s*\S+\s+").unwrap());
    let lead_label_re = LEADING_LABEL_RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:abstract|summary|graphical abstract)\s*[:.\-—]\s*").unwrap()
    });

    let cleaned = clean_abstract_markup(raw);
    let kept_lines: Vec<&str> = cleaned
        .lines()
        .map(|l| l.trim())
        .filter(|l| {
            if l.is_empty() {
                return false;
            }
            if nat_re.is_match(l) || cit_re.is_match(l) || arxiv_re.is_match(l) {
                return false;
            }
            if kv_re.is_match(l) && count_words(l) <= 18 {
                return false;
            }
            true
        })
        .collect();

    let joined = kept_lines.join(" ");
    let s = inline_nat_re.replace(&joined, "");
    let s = inline_arxiv_re.replace(&s, "");
    let s = lead_label_re.replace(&s, "");
    let trimmed = s.trim();

    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "" | "no abstract"
            | "no abstract."
            | "no abstract available"
            | "no abstract available."
            | "abstract not available"
            | "abstract not available."
            | "[no abstract]"
            | "n/a"
            | "none"
            | "graphical abstract"
            | "graphical abstract."
            | "graphical abstract available"
            | "graphical abstract available."
    ) || lower.starts_with("no abstract available")
        || lower.starts_with("abstract not available")
    {
        return String::new();
    }

    trimmed.to_string()
}

pub fn count_words(text: &str) -> usize {
    text.split_whitespace()
        .filter(|tok| tok.chars().any(|c| c.is_alphanumeric()))
        .count()
}

pub fn count_sentences(text: &str) -> usize {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }

    static ABBR_RE: OnceLock<Regex> = OnceLock::new();
    static INITIAL_RE: OnceLock<Regex> = OnceLock::new();
    static DECIMAL_RE: OnceLock<Regex> = OnceLock::new();
    static SENT_SPLIT_RE: OnceLock<Regex> = OnceLock::new();

    let abbr_re = ABBR_RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(?:et\s+al|e\.g|i\.e|vs|v|cf|ca|approx|fig|figs|eq|eqs|ref|refs|dr|prof|mr|mrs|ms|jr|sr|vol|no|pp|ch|sec|sp|spp|subsp|var|inc|ltd|co|u\.s|u\.k)\.",
        )
        .unwrap()
    });
    let init_re = INITIAL_RE.get_or_init(|| Regex::new(r"\b([A-Z])\.").unwrap());
    let dec_re = DECIMAL_RE.get_or_init(|| Regex::new(r"(\d)\.(\d)").unwrap());
    let split_re = SENT_SPLIT_RE.get_or_init(|| Regex::new(r"[.!?]+(?:\s+|$)").unwrap());

    let protected = abbr_re.replace_all(trimmed, "ABBR");
    let protected = init_re.replace_all(&protected, "$1");
    let protected = dec_re.replace_all(&protected, "${1}_${2}");

    split_re
        .split(&protected)
        .filter(|seg| count_words(seg) >= 2)
        .count()
        .max(1)
}

pub fn effective_abstract_word_count(summary: &str) -> usize {
    let effective = strip_rss_boilerplate_for_check(summary);
    count_words(&effective)
}

/// Detects publisher RSS editorial standfirsts / blurbs that are NOT the paper's actual abstract,
/// such as Nature's `"Nature ..., Published online: DD Month YYYY; doi:10.1038/...\n<standfirst>"`
/// or short third-person editorial summaries (`"In this Review, X et al. consider..."`, `"The authors identify..."`).
pub fn is_rss_editorial_standfirst(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }

    static NATURE_HEADER_RE: OnceLock<Regex> = OnceLock::new();
    static INLINE_NATURE_RE: OnceLock<Regex> = OnceLock::new();
    static EDITORIAL_VOICE_RE: OnceLock<Regex> = OnceLock::new();

    let nat_line_re = NATURE_HEADER_RE.get_or_init(|| {
        Regex::new(r"(?i)^[^.!?]{1,110},\s*published online:\s*.*doi:\s*10\.\d{4,9}/\S+\s*$")
            .unwrap()
    });
    let inline_nat_re = INLINE_NATURE_RE.get_or_init(|| {
        Regex::new(r"(?i)^[^.!?]{1,110},\s*published online:[^.!?]*?doi:\s*10\.\d{4,9}/\S+\s+")
            .unwrap()
    });
    let editorial_re = EDITORIAL_VOICE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^in this (?:review|perspective|article|study|paper|comment|primer)\b|\bet\s+al\.\s+(?:consider|review|discuss|examine|explore|describe|show|demonstrate|report|identify|investigate|present|propose|synthesize|outline|highlight|argue)\b|^(?:here,\s+)?the authors\s+(?:identify|show|demonstrate|report|find|reveal|describe|present|investigate|examine|explore|review|discuss|propose)\b)",
        )
        .unwrap()
    });

    let cleaned = clean_abstract_markup(trimmed);
    let first_line = cleaned
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let effective = strip_rss_boilerplate_for_check(trimmed);
    let words = count_words(&effective);

    if (nat_line_re.is_match(first_line) || inline_nat_re.is_match(&cleaned)) && words < 150 {
        return true;
    }

    if words > 0 && words < 110 && editorial_re.is_match(&effective) {
        return true;
    }

    false
}

/// Returns `true` ONLY when an entry lacks a genuine abstract (e.g. empty, placeholder,
/// publisher editorial standfirst, or just 1–2 short teaser sentences rather than an abstract),
/// excluding errata/corrections.
pub fn needs_abstract_enrichment(summary: &str, title: &str) -> bool {
    if is_non_abstract_article_title(title) {
        return false;
    }
    if is_rss_editorial_standfirst(summary) {
        return true;
    }
    let effective = strip_rss_boilerplate_for_check(summary);
    if effective.is_empty() {
        return true;
    }
    let words = count_words(&effective);
    if words < 40 {
        return true;
    }
    let sentences = count_sentences(&effective);
    sentences <= 2 && words < 85
}

fn normalize_title_for_match(raw: &str) -> Vec<String> {
    let cleaned = clean_abstract_markup(raw).to_lowercase();
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in cleaned.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub fn titles_match_strictly(expected_title: &str, candidate_title: &str) -> bool {
    let a = normalize_title_for_match(expected_title);
    let b = normalize_title_for_match(candidate_title);
    if a.len() < 4 || b.len() < 4 {
        return false;
    }
    if a == b {
        return true;
    }
    let len_diff = a.len().abs_diff(b.len());
    if len_diff > 3 {
        return false;
    }
    let set_a: HashSet<&str> = a.iter().map(|s| s.as_str()).collect();
    let set_b: HashSet<&str> = b.iter().map(|s| s.as_str()).collect();
    let inter = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    union > 0 && (inter as f64 / union as f64) >= 0.90
}

fn is_local_or_reserved_example(feed_url: &str, link: &str, doi: &str) -> bool {
    let f = feed_url.trim().to_ascii_lowercase();
    let l = link.trim().to_ascii_lowercase();
    let d = doi.trim().to_ascii_lowercase();
    if f.starts_with("file://") {
        return true;
    }
    if d.starts_with("10.1000/") || d.starts_with("10.5555/") {
        return true;
    }
    for reserved in [
        "//example.org",
        "//www.example.org",
        "//example.com",
        "//www.example.com",
    ] {
        if l.contains(reserved) || f.contains(reserved) {
            return true;
        }
    }
    false
}

fn parse_arxiv_atom_summary(xml_bytes: &[u8]) -> Option<String> {
    let xml_str = String::from_utf8_lossy(xml_bytes);
    let mut reader = Reader::from_str(&xml_str);
    reader.config_mut().trim_text(false);

    let mut in_entry = false;
    let mut in_summary = false;
    let mut buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "entry" {
                    in_entry = true;
                } else if in_entry && tag == "summary" {
                    in_summary = true;
                    buf.clear();
                }
            }
            Ok(Event::Text(e)) if in_summary => {
                if let Ok(t) = e.unescape() {
                    buf.push_str(&t);
                }
            }
            Ok(Event::CData(e)) if in_summary => {
                buf.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if in_entry && tag == "summary" {
                    let cleaned = clean_abstract_markup(&buf);
                    if !cleaned.is_empty() {
                        return Some(cleaned);
                    }
                    in_summary = false;
                } else if tag == "entry" {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    None
}

async fn fetch_arxiv_abstract(
    client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    arxiv_id: &str,
) -> Option<String> {
    let url = format!(
        "{}?id_list={}",
        endpoints.arxiv_api_url.trim_end_matches('/'),
        percent_encode_component(arxiv_id)
    );
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    parse_arxiv_atom_summary(&bytes)
}

async fn fetch_crossref_abstract(
    client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    doi: Option<&str>,
    title: &str,
) -> (Option<String>, Option<String>) {
    let base = endpoints.crossref_api_url.trim_end_matches('/');

    if let Some(d) = doi.filter(|s| !s.is_empty()) {
        let url = format!("{}/works/{}", base, encode_doi_path(d));
        if let Ok(resp) = client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    let raw_abs = val
                        .get("message")
                        .and_then(|m| m.get("abstract"))
                        .and_then(|a| a.as_str())
                        .map(clean_abstract_markup)
                        .filter(|s| !s.is_empty());
                    return (raw_abs, None);
                }
            }
        }
        return (None, None);
    }

    if normalize_title_for_match(title).len() < 4 {
        return (None, None);
    }

    let url = format!(
        "{}/works?query.title={}&rows=3",
        base,
        percent_encode_component(title)
    );
    let Ok(resp) = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
    else {
        return (None, None);
    };
    if !resp.status().is_success() {
        return (None, None);
    }
    let Ok(val) = resp.json::<Value>().await else {
        return (None, None);
    };
    let Some(items) = val
        .get("message")
        .and_then(|m| m.get("items"))
        .and_then(|i| i.as_array())
    else {
        return (None, None);
    };

    for item in items {
        let cand_title = item
            .get("title")
            .and_then(|t| t.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if titles_match_strictly(title, cand_title) {
            let resolved_doi = item
                .get("DOI")
                .and_then(|v| v.as_str())
                .and_then(extract_doi_from_text);
            let abs = item
                .get("abstract")
                .and_then(|v| v.as_str())
                .map(clean_abstract_markup)
                .filter(|s| !s.is_empty());
            return (abs, resolved_doi);
        }
    }

    (None, None)
}

async fn fetch_openalex_abstract(
    client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    doi: Option<&str>,
    title: &str,
) -> (Option<String>, Option<String>) {
    let base = endpoints.openalex_api_url.trim_end_matches('/');

    if let Some(d) = doi.filter(|s| !s.is_empty()) {
        let url = format!(
            "{}/works/https://doi.org/{}?select=id,doi,title,abstract_inverted_index",
            base,
            encode_doi_path(d)
        );
        if let Ok(resp) = client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    let abs = val
                        .get("abstract_inverted_index")
                        .and_then(reconstruct_openalex_abstract);
                    return (abs, None);
                }
            }
        }
        return (None, None);
    }

    if normalize_title_for_match(title).len() < 4 {
        return (None, None);
    }

    let url = format!(
        "{}/works?search={}&per-page=3&select=id,doi,title,abstract_inverted_index",
        base,
        percent_encode_component(title)
    );
    let Ok(resp) = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
    else {
        return (None, None);
    };
    if !resp.status().is_success() {
        return (None, None);
    }
    let Ok(val) = resp.json::<Value>().await else {
        return (None, None);
    };
    let Some(results) = val.get("results").and_then(|r| r.as_array()) else {
        return (None, None);
    };

    for work in results {
        let cand_title = work
            .get("title")
            .or_else(|| work.get("display_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if titles_match_strictly(title, cand_title) {
            let resolved_doi = work
                .get("doi")
                .and_then(|v| v.as_str())
                .and_then(extract_doi_from_text);
            let abs = work
                .get("abstract_inverted_index")
                .and_then(reconstruct_openalex_abstract);
            return (abs, resolved_doi);
        }
    }

    (None, None)
}

async fn wait_pubmed_rate_limit(is_loopback: bool) {
    static PUBMED_NEXT_SLOT: OnceLock<tokio::sync::Mutex<tokio::time::Instant>> = OnceLock::new();
    if is_loopback {
        return;
    }
    let mtx = PUBMED_NEXT_SLOT.get_or_init(|| tokio::sync::Mutex::new(tokio::time::Instant::now()));
    let sleep_until = {
        let mut next = mtx.lock().await;
        let now = tokio::time::Instant::now();
        let scheduled = if *next > now { *next } else { now };
        *next = scheduled + Duration::from_millis(350);
        scheduled
    };
    tokio::time::sleep_until(sleep_until).await;
}

pub fn parse_pubmed_efetch_xml(xml_str: &str, require_title_match: Option<&str>) -> Option<String> {
    static ARTICLE_RE: OnceLock<Regex> = OnceLock::new();
    static TITLE_RE: OnceLock<Regex> = OnceLock::new();
    static ABSTRACT_BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static ABSTRACT_TEXT_RE: OnceLock<Regex> = OnceLock::new();
    static LABEL_ATTR_RE: OnceLock<Regex> = OnceLock::new();

    let art_re = ARTICLE_RE
        .get_or_init(|| Regex::new(r"(?is)<PubmedArticle\b[^>]*>(.*?)</PubmedArticle>").unwrap());
    let title_re = TITLE_RE
        .get_or_init(|| Regex::new(r"(?is)<ArticleTitle\b[^>]*>(.*?)</ArticleTitle>").unwrap());
    let abs_block_re = ABSTRACT_BLOCK_RE
        .get_or_init(|| Regex::new(r"(?is)<Abstract\b[^>]*>(.*?)</Abstract>").unwrap());
    let abs_text_re = ABSTRACT_TEXT_RE
        .get_or_init(|| Regex::new(r"(?is)<AbstractText\b([^>]*)>(.*?)</AbstractText>").unwrap());
    let label_re =
        LABEL_ATTR_RE.get_or_init(|| Regex::new(r#"(?i)\bLabel\s*=\s*["']([^"']+)["']"#).unwrap());

    for art_caps in art_re.captures_iter(xml_str) {
        let Some(art_body) = art_caps.get(1).map(|m| m.as_str()) else {
            continue;
        };

        if let Some(expected_title) = require_title_match {
            let cand_title = title_re
                .captures(art_body)
                .and_then(|c| c.get(1))
                .map(|m| clean_abstract_markup(m.as_str()))
                .unwrap_or_default();
            if !titles_match_strictly(expected_title, &cand_title) {
                continue;
            }
        }

        let Some(abs_body) = abs_block_re
            .captures(art_body)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
        else {
            continue;
        };

        let mut parts: Vec<String> = Vec::new();
        for seg_caps in abs_text_re.captures_iter(abs_body) {
            let attrs = seg_caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let inner = seg_caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let cleaned_seg = clean_abstract_markup(inner);
            if cleaned_seg.is_empty() {
                continue;
            }
            if let Some(lbl_raw) = label_re
                .captures(attrs)
                .and_then(|c| c.get(1))
                .map(|m| unescape_html_entities(m.as_str()).trim().to_string())
            {
                let lbl_low = lbl_raw.to_ascii_lowercase();
                if !lbl_low.is_empty()
                    && !matches!(
                        lbl_low.as_str(),
                        "unlabelled" | "unlabeled" | "abstract" | "summary" | "none"
                    )
                    && !cleaned_seg.to_ascii_lowercase().starts_with(&lbl_low)
                {
                    parts.push(format!(
                        "{}: {}",
                        lbl_raw.trim_end_matches(':'),
                        cleaned_seg
                    ));
                    continue;
                }
            }
            parts.push(cleaned_seg);
        }

        let joined = parts.join("\n").trim().to_string();
        if !joined.is_empty() {
            return Some(joined);
        }
    }

    None
}

async fn fetch_pubmed_abstract(
    client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    doi: Option<&str>,
    title: &str,
) -> Option<String> {
    let base = endpoints.pubmed_api_url.trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let loopback = is_loopback_url(base);

    let (term, retmax, title_guard) = if let Some(d) = doi.filter(|s| !s.is_empty()) {
        (format!("\"{}\"[LID] OR \"{}\"[AID]", d, d), 1usize, None)
    } else if normalize_title_for_match(title).len() >= 4 {
        let safe_title = title.replace('"', " ");
        (format!("\"{}\"[Title]", safe_title), 3usize, Some(title))
    } else {
        return None;
    };

    wait_pubmed_rate_limit(loopback).await;
    let search_url = format!(
        "{}/esearch.fcgi?db=pubmed&term={}&retmode=json&retmax={}",
        base,
        percent_encode_component(&term),
        retmax
    );
    let resp = client
        .get(&search_url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    let id_list = val
        .get("esearchresult")
        .and_then(|r| r.get("idlist"))
        .and_then(|arr| arr.as_array())?;
    let pmids: Vec<&str> = id_list
        .iter()
        .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
        .collect();
    if pmids.is_empty() {
        return None;
    }

    wait_pubmed_rate_limit(loopback).await;
    let fetch_url = format!(
        "{}/efetch.fcgi?db=pubmed&id={}&retmode=xml",
        base,
        percent_encode_component(&pmids.join(","))
    );
    let xml_resp = client.get(&fetch_url).send().await.ok()?;
    if !xml_resp.status().is_success() {
        return None;
    }
    let bytes = xml_resp.bytes().await.ok()?;
    let xml_str = String::from_utf8_lossy(&bytes);
    parse_pubmed_efetch_xml(&xml_str, title_guard)
}

async fn fetch_europepmc_abstract(
    client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    doi: Option<&str>,
    title: &str,
) -> Option<String> {
    let base = endpoints.europepmc_api_url.trim_end_matches('/');

    if let Some(d) = doi.filter(|s| !s.is_empty()) {
        let query = format!("DOI:\"{}\"", d);
        let url = format!(
            "{}/search?query={}&resultType=core&format=json&pageSize=1",
            base,
            percent_encode_component(&query)
        );
        if let Ok(resp) = client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(abs) = val
                        .get("resultList")
                        .and_then(|rl| rl.get("result"))
                        .and_then(|arr| arr.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|item| item.get("abstractText"))
                        .and_then(|v| v.as_str())
                        .map(clean_abstract_markup)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(abs);
                    }
                }
            }
        }
        return None;
    }

    if normalize_title_for_match(title).len() < 4 {
        return None;
    }

    let safe_title = title.replace('"', " ");
    let query = format!("TITLE:\"{}\"", safe_title);
    let url = format!(
        "{}/search?query={}&resultType=core&format=json&pageSize=3",
        base,
        percent_encode_component(&query)
    );
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    let results = val
        .get("resultList")
        .and_then(|rl| rl.get("result"))
        .and_then(|arr| arr.as_array())?;

    for item in results {
        let cand_title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
        if titles_match_strictly(title, cand_title) {
            if let Some(abs) = item
                .get("abstractText")
                .and_then(|v| v.as_str())
                .map(clean_abstract_markup)
                .filter(|s| !s.is_empty())
            {
                return Some(abs);
            }
        }
    }
    None
}

async fn fetch_semanticscholar_abstract(
    client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    doi: Option<&str>,
    arxiv_id: Option<&str>,
) -> Option<String> {
    let base = endpoints.semanticscholar_api_url.trim_end_matches('/');
    let paper_id = if let Some(d) = doi.filter(|s| !s.is_empty()) {
        format!("DOI:{}", encode_doi_path(d))
    } else {
        let aid = arxiv_id.filter(|s| !s.is_empty())?;
        format!("ARXIV:{}", percent_encode_component(aid))
    };

    let url = format!("{}/paper/{}?fields=title,abstract", base, paper_id);
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    val.get("abstract")
        .and_then(|v| v.as_str())
        .map(clean_abstract_markup)
        .filter(|s| !s.is_empty())
}

fn is_loopback_url(u: &str) -> bool {
    crate::http_client::is_loopback_url(u)
}

fn find_html_tag_end(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn parse_html_attrs_lower(attr_slice: &str) -> Vec<(&str, &str)> {
    let bytes = attr_slice.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < n {
        while i < n && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let k_start = i;
        while i < n && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let key = &attr_slice[k_start..i];
        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < n && bytes[i] == b'=' {
            i += 1;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < n && bytes[i] != q {
                    i += 1;
                }
                let val = &attr_slice[v_start..i];
                if i < n && bytes[i] == q {
                    i += 1;
                }
                if !key.is_empty() {
                    out.push((key, val));
                }
            } else {
                let v_start = i;
                while i < n && !bytes[i].is_ascii_whitespace() && bytes[i] != b'/' {
                    i += 1;
                }
                let val = &attr_slice[v_start..i];
                if !key.is_empty() {
                    out.push((key, val));
                }
            }
        } else if !key.is_empty() {
            out.push((key, ""));
        }
    }
    out
}

fn attr_equals_lower(attrs: &[(&str, &str)], target_key: &str, expected_val: &str) -> bool {
    attrs
        .iter()
        .any(|(k, v)| *k == target_key && v.trim() == expected_val)
}

fn attr_has_tokens_lower(attrs: &[(&str, &str)], target_key: &str, tokens: &[&str]) -> bool {
    attrs.iter().any(|(k, v)| {
        if *k != target_key {
            return false;
        }
        let present: Vec<&str> = v.split_whitespace().collect();
        tokens.iter().all(|req| present.contains(req))
    })
}

fn skip_raw_text_element(lower_ascii: &str, tag_end: usize, close_pat: &str) -> usize {
    match lower_ascii[tag_end..].find(close_pat) {
        Some(rel) => find_html_tag_end(lower_ascii, tag_end + rel).unwrap_or(lower_ascii.len()),
        None => lower_ascii.len(),
    }
}

/// Extracts the inner HTML of the first balanced element whose tag is in `allowed_tags` and whose
/// lowercased attributes match `predicate`. Safely handles nested tags of the same name.
fn extract_balanced_html_element<F>(
    html: &str,
    lower_ascii: &str,
    allowed_tags: &[&str],
    predicate: F,
) -> Option<String>
where
    F: Fn(&str, &[(&str, &str)]) -> bool,
{
    let bytes = lower_ascii.as_bytes();
    let n = bytes.len();
    let mut pos = 0;

    while let Some(rel_lt) = lower_ascii[pos..].find('<') {
        let lt = pos + rel_lt;
        if lt + 1 >= n {
            break;
        }
        if lower_ascii[lt..].starts_with("<!--") {
            pos = lower_ascii[lt + 4..]
                .find("-->")
                .map(|r| lt + 4 + r + 3)
                .unwrap_or(n);
            continue;
        }
        let next_b = bytes[lt + 1];
        if next_b == b'!' || next_b == b'?' || next_b == b'/' {
            pos = find_html_tag_end(lower_ascii, lt).unwrap_or(lt + 1);
            continue;
        }
        if !next_b.is_ascii_alphabetic() {
            pos = lt + 1;
            continue;
        }

        let mut name_end = lt + 1;
        while name_end < n
            && (bytes[name_end].is_ascii_alphanumeric()
                || bytes[name_end] == b'-'
                || bytes[name_end] == b':')
        {
            name_end += 1;
        }
        let tag_name = &lower_ascii[lt + 1..name_end];
        let Some(tag_end) = find_html_tag_end(lower_ascii, lt) else {
            break;
        };

        if tag_name == "script" {
            pos = skip_raw_text_element(lower_ascii, tag_end, "</script");
            continue;
        }
        if tag_name == "style" {
            pos = skip_raw_text_element(lower_ascii, tag_end, "</style");
            continue;
        }

        let self_closing = lower_ascii[lt..tag_end - 1].trim_end().ends_with('/');
        if !self_closing && allowed_tags.contains(&tag_name) {
            let attr_slice = &lower_ascii[name_end..tag_end - 1];
            let attrs = parse_html_attrs_lower(attr_slice);
            if predicate(tag_name, &attrs) {
                let content_start = tag_end;
                let mut depth = 1usize;
                let mut scan = content_start;

                while let Some(inner_rel) = lower_ascii[scan..].find('<') {
                    let ilt = scan + inner_rel;
                    if ilt + 1 >= n {
                        break;
                    }
                    if lower_ascii[ilt..].starts_with("<!--") {
                        scan = lower_ascii[ilt + 4..]
                            .find("-->")
                            .map(|r| ilt + 4 + r + 3)
                            .unwrap_or(n);
                        continue;
                    }
                    let Some(iend) = find_html_tag_end(lower_ascii, ilt) else {
                        break;
                    };

                    if bytes[ilt + 1] == b'/' {
                        let mut cname_end = ilt + 2;
                        while cname_end < iend - 1
                            && (bytes[cname_end].is_ascii_alphanumeric()
                                || bytes[cname_end] == b'-'
                                || bytes[cname_end] == b':')
                        {
                            cname_end += 1;
                        }
                        if &lower_ascii[ilt + 2..cname_end] == tag_name {
                            depth -= 1;
                            if depth == 0 {
                                return html.get(content_start..ilt).map(|s| s.to_string());
                            }
                        }
                        scan = iend;
                    } else if bytes[ilt + 1].is_ascii_alphabetic() {
                        let mut oname_end = ilt + 1;
                        while oname_end < iend - 1
                            && (bytes[oname_end].is_ascii_alphanumeric()
                                || bytes[oname_end] == b'-'
                                || bytes[oname_end] == b':')
                        {
                            oname_end += 1;
                        }
                        let inner_name = &lower_ascii[ilt + 1..oname_end];
                        if inner_name == "script" {
                            scan = skip_raw_text_element(lower_ascii, iend, "</script");
                        } else if inner_name == "style" {
                            scan = skip_raw_text_element(lower_ascii, iend, "</style");
                        } else {
                            let inner_self_close =
                                lower_ascii[ilt..iend - 1].trim_end().ends_with('/');
                            if inner_name == tag_name && !inner_self_close {
                                depth += 1;
                            }
                            scan = iend;
                        }
                    } else {
                        scan = iend;
                    }
                }
            }
        }

        pos = tag_end;
    }

    None
}

fn is_html_boilerplate_junk(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    const JUNK_PHRASES: &[&str] = &[
        "enable javascript",
        "verify you are human",
        "checking your browser",
        "cloudflare",
        "we use cookies",
        "cookie policy",
        "sign in to access",
        "purchase instant access",
        "subscribe to this journal",
    ];
    count_words(&lower) < 40 && JUNK_PHRASES.iter().any(|p| lower.contains(p))
}

fn clean_html_abstract_container(inner_html: &str) -> Option<String> {
    static STRIP_SUBTREES_RE: OnceLock<Regex> = OnceLock::new();
    static GENERIC_HEADING_RE: OnceLock<Regex> = OnceLock::new();

    let subtree_re = STRIP_SUBTREES_RE.get_or_init(|| {
        Regex::new(
            r"(?is)<(?:script|style|button|nav|figure|aside|svg|noscript)\b[^>]*>.*?</(?:script|style|button|nav|figure|aside|svg|noscript)>",
        )
        .unwrap()
    });
    let heading_re = GENERIC_HEADING_RE.get_or_init(|| {
        Regex::new(
            r"(?is)<h[1-6]\b[^>]*>\s*(?:abstract|summary|author\s+summary|synopsis)\s*:?\s*</h[1-6]>",
        )
        .unwrap()
    });

    let s = subtree_re.replace_all(inner_html, " ");
    let s = heading_re.replace_all(&s, "\n");
    let cleaned = clean_abstract_markup(&s);
    if cleaned.is_empty() || is_html_boilerplate_junk(&cleaned) || count_words(&cleaned) < 12 {
        None
    } else {
        Some(cleaned)
    }
}

fn extract_html_meta_content(
    html: &str,
    lower_ascii: &str,
    target_names: &[&str],
) -> Option<String> {
    let bytes = lower_ascii.as_bytes();
    let n = bytes.len();
    let mut pos = 0;

    while let Some(rel) = lower_ascii[pos..].find("<meta") {
        let lt = pos + rel;
        if lt + 5 < n
            && !bytes[lt + 5].is_ascii_whitespace()
            && bytes[lt + 5] != b'/'
            && bytes[lt + 5] != b'>'
        {
            pos = lt + 5;
            continue;
        }
        let Some(tag_end) = find_html_tag_end(lower_ascii, lt) else {
            break;
        };
        let attrs_lower = parse_html_attrs_lower(&lower_ascii[lt + 5..tag_end - 1]);
        let matched_name = attrs_lower.iter().any(|(k, v)| {
            (*k == "name" || *k == "property") && target_names.iter().any(|t| v.trim() == *t)
        });
        if matched_name {
            // Re-parse on original-case tag slice to preserve capitalization!
            if let Some(orig_slice) = html.get(lt + 5..tag_end - 1) {
                for (k, v) in parse_html_attrs_lower(orig_slice) {
                    if k.eq_ignore_ascii_case("content") {
                        let cleaned = clean_abstract_markup(v);
                        if !cleaned.is_empty()
                            && !is_html_boilerplate_junk(&cleaned)
                            && count_words(&cleaned) >= 12
                        {
                            return Some(cleaned);
                        }
                    }
                }
            }
        }
        pos = tag_end;
    }
    None
}

fn find_json_ld_article_text(
    val: &Value,
    field: &str,
    require_article_ctx: bool,
) -> Option<String> {
    match val {
        Value::Object(map) => {
            let is_article_type = map
                .get("@type")
                .map(|t| match t {
                    Value::String(s) => {
                        let l = s.to_ascii_lowercase();
                        l.contains("article") || l.contains("preprint") || l.contains("paper")
                    }
                    Value::Array(arr) => arr.iter().any(|x| {
                        x.as_str()
                            .map(|s| {
                                let l = s.to_ascii_lowercase();
                                l.contains("article") || l.contains("preprint")
                            })
                            .unwrap_or(false)
                    }),
                    _ => false,
                })
                .unwrap_or(false);

            if !require_article_ctx || is_article_type {
                if let Some(raw) = map.get(field).and_then(|v| v.as_str()) {
                    let cleaned = clean_abstract_markup(raw);
                    if !cleaned.is_empty()
                        && !is_html_boilerplate_junk(&cleaned)
                        && count_words(&cleaned) >= 15
                    {
                        return Some(cleaned);
                    }
                }
            }

            if let Some(main_ent) = map.get("mainEntity") {
                if let Some(found) = find_json_ld_article_text(main_ent, field, false) {
                    return Some(found);
                }
            }
            if let Some(graph) = map.get("@graph") {
                if let Some(found) = find_json_ld_article_text(graph, field, require_article_ctx) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(found) = find_json_ld_article_text(item, field, require_article_ctx) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_json_ld_abstract(html: &str, lower_ascii: &str) -> Option<(String, bool)> {
    let mut pos = 0;
    let mut parsed_blocks: Vec<Value> = Vec::new();

    while let Some(rel) = lower_ascii[pos..].find("<script") {
        let lt = pos + rel;
        let Some(tag_end) = find_html_tag_end(lower_ascii, lt) else {
            break;
        };
        let close_pos = match lower_ascii[tag_end..].find("</script") {
            Some(r) => tag_end + r,
            None => break,
        };
        let attrs = parse_html_attrs_lower(&lower_ascii[lt + 7..tag_end - 1]);
        let is_ld = attrs
            .iter()
            .any(|(k, v)| *k == "type" && v.contains("ld+json"));
        if is_ld {
            if let Some(json_raw) = html.get(tag_end..close_pos) {
                let unescaped = json_raw.trim();
                if let Ok(val) = serde_json::from_str::<Value>(unescaped) {
                    parsed_blocks.push(val);
                }
            }
        }
        pos = find_html_tag_end(lower_ascii, close_pos).unwrap_or(close_pos + 8);
    }

    for block in &parsed_blocks {
        if let Some(abs) = find_json_ld_article_text(block, "abstract", false) {
            return Some((abs, true));
        }
    }
    for block in &parsed_blocks {
        if let Some(desc) = find_json_ld_article_text(block, "description", true) {
            return Some((desc, false));
        }
    }
    None
}

/// Extracts `(cleaned_abstract, is_authoritative_abstract_element)` from a publisher's HTML
/// article landing page (e.g. Nature/Springer `#Abs1-content`, `role="doc-abstract"`,
/// HighWire `citation_abstract`, JSON-LD `ScholarlyArticle`, or Dublin Core `dc.description`).
pub fn extract_abstract_from_article_html(html: &str) -> Option<(String, bool)> {
    if html.trim().is_empty() {
        return None;
    }
    let lower_ascii = html.to_ascii_lowercase();

    // 1. Springer Nature / Nature / BMC `#Abs1-content` (pure <p> abstract without standfirst!)
    if let Some(inner) =
        extract_balanced_html_element(html, &lower_ascii, &["div", "section"], |_tag, attrs| {
            attr_equals_lower(attrs, "id", "abs1-content")
        })
    {
        if let Some(cleaned) = clean_html_abstract_container(&inner) {
            return Some((cleaned, true));
        }
    }

    // 2. Nature / Springer `<section data-title="Abstract">`
    if let Some(inner) =
        extract_balanced_html_element(html, &lower_ascii, &["section", "div"], |_tag, attrs| {
            attr_equals_lower(attrs, "data-title", "abstract")
        })
    {
        if let Some(cleaned) = clean_html_abstract_container(&inner) {
            return Some((cleaned, true));
        }
    }

    // 3. Semantic `role="doc-abstract"` or `itemprop="abstract"` (Science, Wiley, JATS HTML)
    if let Some(inner) =
        extract_balanced_html_element(html, &lower_ascii, &["section", "div"], |_tag, attrs| {
            attr_equals_lower(attrs, "role", "doc-abstract")
                || attr_equals_lower(attrs, "itemprop", "abstract")
                || attr_equals_lower(attrs, "property", "abstract")
        })
    {
        if let Some(cleaned) = clean_html_abstract_container(&inner) {
            return Some((cleaned, true));
        }
    }

    // 4. Publisher-specific abstract containers (Cell/Elsevier, Wiley, ACS, bioRxiv, PNAS, eLife, PLOS, Oxford)
    if let Some(inner) =
        extract_balanced_html_element(html, &lower_ascii, &["section", "div"], |_tag, attrs| {
            attr_equals_lower(attrs, "id", "abstracts")
                || attr_has_tokens_lower(attrs, "class", &["abstract", "author"])
                || attr_has_tokens_lower(attrs, "class", &["article-section__abstract"])
                || attr_has_tokens_lower(attrs, "class", &["abstractsection"])
                || attr_has_tokens_lower(attrs, "class", &["hlfld-abstract"])
                || attr_has_tokens_lower(attrs, "class", &["section", "abstract"])
                || attr_equals_lower(attrs, "id", "abstract")
                || attr_equals_lower(attrs, "id", "abs1")
        })
    {
        if let Some(cleaned) = clean_html_abstract_container(&inner) {
            return Some((cleaned, true));
        }
    }

    // 5. HighWire / DCTerms explicit abstract meta tags (`citation_abstract`, `dcterms.abstract`)
    if let Some(meta_abs) = extract_html_meta_content(
        html,
        &lower_ascii,
        &["citation_abstract", "dcterms.abstract"],
    ) {
        return Some((meta_abs, true));
    }

    // 6. JSON-LD `ScholarlyArticle` (`abstract` or `mainEntity.description`)
    if let Some((ld_abs, is_auth)) = extract_json_ld_abstract(html, &lower_ascii) {
        return Some((ld_abs, is_auth));
    }

    // 7. Dublin Core `dc.description` fallback
    if let Some(dc_desc) = extract_html_meta_content(html, &lower_ascii, &["dc.description"]) {
        return Some((dc_desc, false));
    }

    None
}

async fn fetch_publisher_html_abstract(
    html_client: &reqwest::Client,
    link: &str,
    doi: Option<&str>,
    uses_loopback: bool,
) -> Option<(String, bool)> {
    let mut candidate_urls: Vec<String> = Vec::new();

    let trimmed_link = link.trim();
    if (trimmed_link.starts_with("http://") || trimmed_link.starts_with("https://"))
        && !trimmed_link.to_ascii_lowercase().ends_with(".pdf")
    {
        let link_lower = trimmed_link.to_ascii_lowercase();
        // If the link is a generic doi.org URL for a 10.1038 Nature DOI, try direct nature.com first
        if (link_lower.contains("://doi.org/10.1038/")
            || link_lower.contains("://dx.doi.org/10.1038/"))
            && !uses_loopback
        {
            if let Some(d) = doi.filter(|s| s.to_ascii_lowercase().starts_with("10.1038/")) {
                if let Some((_, suffix)) = d.split_once('/') {
                    candidate_urls.push(format!("https://www.nature.com/articles/{suffix}"));
                }
            }
        }
        candidate_urls.push(trimmed_link.to_string());
    }

    if let Some(d) = doi.filter(|s| !s.is_empty()) {
        if !uses_loopback {
            if d.to_ascii_lowercase().starts_with("10.1038/") {
                if let Some((_, suffix)) = d.split_once('/') {
                    let nat_url = format!("https://www.nature.com/articles/{suffix}");
                    if !candidate_urls.contains(&nat_url) {
                        candidate_urls.push(nat_url);
                    }
                }
            }
            let doi_url = format!("https://doi.org/{}", encode_doi_path(d));
            if !candidate_urls.contains(&doi_url) {
                candidate_urls.push(doi_url);
            }
        }
    }

    const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;

    for url in candidate_urls {
        if uses_loopback && !is_loopback_url(&url) {
            continue;
        }
        let Ok(mut resp) = html_client
            .get(&url)
            .header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
            .await
        else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        if let Some(ct) = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        {
            let ct_low = ct.to_ascii_lowercase();
            if ct_low.starts_with("application/pdf")
                || ct_low.starts_with("application/octet-stream")
                || ct_low.starts_with("image/")
            {
                continue;
            }
        }

        let mut body_buf: Vec<u8> = Vec::with_capacity(65_536);
        while let Ok(Some(chunk)) = resp.chunk().await {
            let remaining = MAX_HTML_BYTES.saturating_sub(body_buf.len());
            if chunk.len() >= remaining {
                body_buf.extend_from_slice(&chunk[..remaining]);
                break;
            }
            body_buf.extend_from_slice(&chunk);
        }
        if body_buf.is_empty() {
            continue;
        }

        let html_str = String::from_utf8_lossy(&body_buf);
        if let Some(res) = extract_abstract_from_article_html(&html_str) {
            return Some(res);
        }
    }

    None
}

fn texts_are_substantially_same(a: &str, b: &str) -> bool {
    let ta = normalize_title_for_match(a);
    let tb = normalize_title_for_match(b);
    if ta.is_empty() || tb.is_empty() {
        return false;
    }
    if ta == tb {
        return true;
    }
    if ta.len().abs_diff(tb.len()) > 4 {
        return false;
    }
    let sa: HashSet<&str> = ta.iter().map(|s| s.as_str()).collect();
    let sb: HashSet<&str> = tb.iter().map(|s| s.as_str()).collect();
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    union > 0 && (inter as f64 / union as f64) >= 0.90
}

/// Some publisher metadata fields (e.g. Nature's `dc.description` and JSON-LD `description`)
/// concatenate `<Abstract> <Editorial Standfirst>`. When `orig_effective` is that standfirst,
/// strip the duplicated trailing standfirst so only the clean abstract remains.
fn strip_duplicated_standfirst_suffix(candidate: &str, orig_effective: &str) -> String {
    let cand_trim = candidate.trim();
    let orig_trim = orig_effective.trim();
    if orig_trim.len() < 35 || cand_trim.len() <= orig_trim.len() + 40 {
        return cand_trim.to_string();
    }
    if let Some(prefix) = cand_trim.strip_suffix(orig_trim) {
        let trimmed_prefix = prefix.trim();
        if count_words(trimmed_prefix) >= 25 {
            return trimmed_prefix.to_string();
        }
    }
    cand_trim.to_string()
}

#[allow(clippy::too_many_arguments)]
async fn enrich_single_entry(
    client: &reqwest::Client,
    html_client: &reqwest::Client,
    endpoints: &EnricherEndpoints,
    uses_loopback: bool,
    title: String,
    existing_summary: String,
    link: String,
    feed_url: String,
    initial_doi: Option<String>,
    initial_arxiv_id: Option<String>,
) -> Option<String> {
    if !needs_abstract_enrichment(&existing_summary, &title) {
        return None;
    }

    let (inferred_doi, inferred_arxiv) =
        extract_identifiers_from_parts(&[&link, &existing_summary, &feed_url]);
    let mut doi = initial_doi.filter(|s| !s.is_empty()).or(inferred_doi);
    let arxiv_id = initial_arxiv_id
        .filter(|s| !s.is_empty())
        .or(inferred_arxiv);

    if !endpoints.allow_local_or_example_urls
        && is_local_or_reserved_example(&feed_url, &link, doi.as_deref().unwrap_or(""))
    {
        return None;
    }

    let orig_effective = strip_rss_boilerplate_for_check(&existing_summary);
    let orig_words = count_words(&orig_effective);
    let orig_is_standfirst = is_rss_editorial_standfirst(&existing_summary);
    let mut best_fallback: Option<(bool, usize, String)> = None;

    let mut evaluate_candidate = |cand: Option<String>, authoritative: bool| -> Option<String> {
        let raw_cand = cand?;
        let cleaned = strip_duplicated_standfirst_suffix(&raw_cand, &orig_effective);
        let cand_effective = strip_rss_boilerplate_for_check(&cleaned);
        let cand_words = count_words(&cand_effective);
        if cand_words == 0 || texts_are_substantially_same(&cand_effective, &orig_effective) {
            return None;
        }

        // Full multi-sentence paragraph abstract that is not a standfirst -> immediate win!
        if !needs_abstract_enrichment(&cleaned, &title)
            && (orig_is_standfirst || authoritative || cand_words > orig_words + 5)
        {
            return Some(cleaned);
        }

        // Concise real abstract (e.g. 2-sentence or <40-word abstract on a short Nature paper):
        // record as best fallback while allowing subsequent sources a chance to find a fuller version.
        let qualifies_as_fallback =
            (authoritative && cand_words >= 18 && (orig_is_standfirst || cand_words > orig_words))
                || (orig_is_standfirst && cand_words >= 25 && cand_words > orig_words)
                || (!orig_is_standfirst && cand_words >= 25 && cand_words >= orig_words + 8);

        if qualifies_as_fallback {
            let replace_best = match &best_fallback {
                Some((prev_auth, prev_w, _)) => {
                    (authoritative && !*prev_auth)
                        || (authoritative == *prev_auth && cand_words > *prev_w)
                }
                None => true,
            };
            if replace_best {
                best_fallback = Some((authoritative, cand_words, cleaned));
            }
        }
        None
    };

    // 1. arXiv Atom API (instant when arXiv ID is present)
    if let Some(ref aid) = arxiv_id {
        let cand = fetch_arxiv_abstract(client, endpoints, aid).await;
        if let Some(win) = evaluate_candidate(cand, true) {
            return Some(win);
        }
    }

    // 2. Crossref REST API (also resolves missing DOIs via strict title matching)
    {
        let (cand, resolved_doi) =
            fetch_crossref_abstract(client, endpoints, doi.as_deref(), &title).await;
        if doi.is_none() && resolved_doi.is_some() {
            doi = resolved_doi;
        }
        if let Some(win) = evaluate_candidate(cand, false) {
            return Some(win);
        }
    }

    // 3. OpenAlex REST API (reconstructs `abstract_inverted_index`)
    {
        let (cand, resolved_doi) =
            fetch_openalex_abstract(client, endpoints, doi.as_deref(), &title).await;
        if doi.is_none() && resolved_doi.is_some() {
            doi = resolved_doi;
        }
        if let Some(win) = evaluate_candidate(cand, false) {
            return Some(win);
        }
    }

    // 4. NCBI PubMed E-utilities (`esearch` + `efetch` XML — general keyless API that includes
    //    closed-access publisher abstracts elided from Crossref, OpenAlex, and Semantic Scholar)
    {
        let cand = fetch_pubmed_abstract(client, endpoints, doi.as_deref(), &title).await;
        if let Some(win) = evaluate_candidate(cand, true) {
            return Some(win);
        }
    }

    // 5. Europe PMC REST API (with crisp timeout so slow EBI responses don't stall waterfall)
    {
        let cand = fetch_europepmc_abstract(client, endpoints, doi.as_deref(), &title).await;
        if let Some(win) = evaluate_candidate(cand, false) {
            return Some(win);
        }
    }

    // 6. Semantic Scholar Graph API
    {
        let cand =
            fetch_semanticscholar_abstract(client, endpoints, doi.as_deref(), arxiv_id.as_deref())
                .await;
        if let Some(win) = evaluate_candidate(cand, false) {
            return Some(win);
        }
    }

    // 7. Generic semantic HTML metadata fallback (`citation_abstract`, `doc-abstract`, JSON-LD, `#Abs1-content`)
    //    Reached only if all 6 general scholarly APIs above returned no abstract (e.g. non-PubMed closed-access or minute-zero RSS)
    {
        if let Some((html_abs, is_auth)) =
            fetch_publisher_html_abstract(html_client, &link, doi.as_deref(), uses_loopback).await
        {
            if let Some(win) = evaluate_candidate(Some(html_abs), is_auth) {
                return Some(win);
            }
        }
    }

    if let Some((_, _, fb)) = best_fallback {
        return Some(fb);
    }

    None
}

type EnrichmentCandidate = (
    usize,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
);

fn collect_enrichment_candidates(
    entries: &[Value],
    endpoints: &EnricherEndpoints,
) -> Vec<EnrichmentCandidate> {
    let mut candidates = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let title = entry
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let summary = entry
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !needs_abstract_enrichment(&summary, &title) {
            continue;
        }
        let link = entry
            .get("link")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let feed_url = entry
            .get("feed_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let doi = entry
            .get("doi")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let arxiv_id = entry
            .get("arxiv_id")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        if !endpoints.allow_local_or_example_urls
            && is_local_or_reserved_example(&feed_url, &link, doi.as_deref().unwrap_or(""))
        {
            continue;
        }

        candidates.push((idx, title, summary, link, feed_url, doi, arxiv_id));
    }
    candidates
}

pub fn count_entries_needing_enrichment(entries: &[Value], endpoints: &EnricherEndpoints) -> usize {
    collect_enrichment_candidates(entries, endpoints).len()
}

/// Inspects a batch of entry JSON objects, identifies only those missing a full-paragraph
/// abstract, and concurrently enriches their `"summary"` fields in place via free scholarly APIs.
pub async fn enrich_entries_missing_abstracts(
    entries: &mut [Value],
    endpoints: &EnricherEndpoints,
) -> usize {
    enrich_entries_missing_abstracts_with_progress(entries, endpoints, None, |_, _, _, _| {}).await
}

pub async fn enrich_entries_missing_abstracts_with_progress<F>(
    entries: &mut [Value],
    endpoints: &EnricherEndpoints,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> usize
where
    F: FnMut(usize, usize, usize, &str),
{
    if entries.is_empty() {
        return 0;
    }

    let candidates = collect_enrichment_candidates(entries, endpoints);
    let total_candidates = candidates.len();
    if total_candidates == 0 {
        return 0;
    }

    let uses_loopback = [
        &endpoints.arxiv_api_url,
        &endpoints.crossref_api_url,
        &endpoints.openalex_api_url,
        &endpoints.pubmed_api_url,
        &endpoints.europepmc_api_url,
        &endpoints.semanticscholar_api_url,
    ]
    .iter()
    .any(|u| is_loopback_url(u));

    let builder = crate::http_client::configure_http_client_builder(
        reqwest::Client::builder()
            .user_agent(POLITE_USER_AGENT)
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::limited(5)),
        uses_loopback,
    );
    let html_builder = crate::http_client::configure_http_client_builder(
        reqwest::Client::builder()
            .user_agent(BROWSER_USER_AGENT)
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::limited(8)),
        uses_loopback,
    );
    let Ok(client) = builder.build() else {
        return 0;
    };
    let Ok(html_client) = html_builder.build() else {
        return 0;
    };

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_ENRICHMENTS));
    let shared_endpoints = Arc::new(endpoints.clone());
    let mut join_set = JoinSet::new();

    for (idx, title, summary, link, feed_url, doi, arxiv_id) in candidates {
        if cancel_flag
            .map(|f| f.load(Ordering::Relaxed))
            .unwrap_or(false)
        {
            break;
        }
        let sem = Arc::clone(&semaphore);
        let cli = client.clone();
        let hcli = html_client.clone();
        let ep = Arc::clone(&shared_endpoints);
        join_set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return (idx, None, title);
            };
            let progress_title = title.clone();
            let enriched = enrich_single_entry(
                &cli,
                &hcli,
                &ep,
                uses_loopback,
                title,
                summary,
                link,
                feed_url,
                doi,
                arxiv_id,
            )
            .await;
            (idx, enriched, progress_title)
        });
    }

    let mut completed_count = 0usize;
    let mut enriched_count = 0usize;
    while let Some(res) = join_set.join_next().await {
        if cancel_flag
            .map(|f| f.load(Ordering::Relaxed))
            .unwrap_or(false)
        {
            join_set.abort_all();
            break;
        }
        if let Ok((idx, maybe_summary, item_title)) = res {
            completed_count += 1;
            if let Some(new_summary) = maybe_summary {
                if let Some(obj) = entries.get_mut(idx).and_then(|v| v.as_object_mut()) {
                    obj.insert("summary".to_string(), Value::String(new_summary));
                    enriched_count += 1;
                }
            }
            on_progress(
                completed_count,
                total_candidates,
                enriched_count,
                &item_title,
            );
        }
    }

    enriched_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_needs_abstract_enrichment_heuristics() {
        // 1. Empty and placeholder summaries need enrichment
        assert!(needs_abstract_enrichment("", "Cortical Circuit Dynamics"));
        assert!(needs_abstract_enrichment(
            "No abstract available.",
            "Cortical Circuit Dynamics"
        ));
        assert!(needs_abstract_enrichment(
            "Graphical abstract available",
            "Catalytic Cycle of Iron Complexes"
        ));

        // 2. Nature-style bibliographic header + 1-sentence standfirst needs enrichment
        let nature_teaser = "Nature, Published online: 20 November 2026; doi:10.1038/s41586-026-08123-4\n\
            Single-cell transcriptomics reveals how astrocyte state transitions regulate synaptic plasticity during sleep.";
        assert!(needs_abstract_enrichment(
            nature_teaser,
            "Astrocyte State Transitions Regulate Synaptic Plasticity"
        ));

        // 3. Science-style 2-sentence teaser needs enrichment
        let science_teaser = "Science, Volume 390, Issue 6775, Page 412-418, November 2026.\n\
            Cryo-electron microscopy captures gating transitions in human mechanosensitive channels. \
            These structures explain how lipid tension opens the transmembrane pore.";
        assert!(needs_abstract_enrichment(
            science_teaser,
            "Gating Transitions in Mechanosensitive Channels"
        ));

        // 4. Full multi-sentence paragraph abstract (including abbreviations like et al., Fig., e.g., decimals) MUST NOT trigger enrichment
        let full_abstract = "Understanding how neural circuits integrate sensory evidence across timescales remains a central challenge in systems neuroscience. \
            Building on prior observations (Smith et al., 2024; e.g. cortical gain modulation at p < 0.05), we recorded simultaneously from 12,400 neurons across six cortical areas in behaving mice. \
            We found that recurrentpopulation dynamics encode latent decision variables along low-dimensional manifolds that remain stable across weeks. \
            Optogenetic perturbation of feedback projections selectively disrupted integration over intervals longer than 1.5 seconds without impairing sensory detection. \
            Together, these findings establish a distributed circuit mechanism for hierarchical temporal integration.";
        assert!(!needs_abstract_enrichment(
            full_abstract,
            "Distributed Circuit Mechanisms for Temporal Integration"
        ));

        // 5. Errata / Author Corrections are skipped
        assert!(!needs_abstract_enrichment(
            "Correction to Fig. 2.",
            "Author Correction: Distributed Circuit Mechanisms for Temporal Integration"
        ));
        assert!(!needs_abstract_enrichment(
            "Erratum regarding author affiliation.",
            "Erratum: Quantum Hall Transport"
        ));
    }

    #[test]
    fn test_doi_and_arxiv_extraction() {
        // Nature URL slug -> 10.1038/...
        let (doi1, arx1) = extract_identifiers_from_parts(&[
            "https://www.nature.com/articles/s41586-026-08123-4?utm_source=feed",
        ]);
        assert_eq!(doi1.as_deref(), Some("10.1038/s41586-026-08123-4"));
        assert!(arx1.is_none());

        // Science link with /doi/abs/ and query param
        let (doi2, _) = extract_identifiers_from_parts(&[
            "https://www.science.org/doi/abs/10.1126/science.adq9876?af=R",
        ]);
        assert_eq!(doi2.as_deref(), Some("10.1126/science.adq9876"));

        // Elsevier SII DOI containing balanced parentheses
        let (doi3, _) = extract_identifiers_from_parts(&["doi:10.1016/S0896-6273(26)00812-3."]);
        assert_eq!(doi3.as_deref(), Some("10.1016/S0896-6273(26)00812-3"));

        // Versioned bioRxiv URL strips v1 suffix
        let (doi4, _) = extract_identifiers_from_parts(&[
            "https://www.biorxiv.org/content/10.1101/2026.11.18.624123v2.full",
        ]);
        assert_eq!(doi4.as_deref(), Some("10.1101/2026.11.18.624123"));

        // arXiv link extracts both arxiv_id and canonical arXiv DOI
        let (doi5, arx5) = extract_identifiers_from_parts(&["https://arxiv.org/abs/2611.12345v1"]);
        assert_eq!(arx5.as_deref(), Some("2611.12345"));
        assert_eq!(doi5.as_deref(), Some("10.48550/arXiv.2611.12345"));
    }

    #[test]
    fn test_jats_cleaning_and_openalex_inverted_index_reconstruction() {
        let jats = "<jats:title>Abstract</jats:title><jats:p>We study CO<jats:sub>2</jats:sub> reduction on <jats:italic>Cu</jats:italic> surfaces.</jats:p>";
        assert_eq!(
            clean_abstract_markup(jats),
            "We study CO2 reduction on Cu surfaces."
        );

        // Ensure "Abstract representations..." (adjective) is NOT stripped
        assert_eq!(
            clean_abstract_markup("Abstract representations emerge in prefrontal cortex."),
            "Abstract representations emerge in prefrontal cortex."
        );

        let inv = json!({
            "Abstract:": [0],
            "Quantum": [1],
            "coherence": [2, 6],
            "enhances": [3],
            "energy": [4],
            "transfer;": [5],
            "persists": [7],
            "at": [8],
            "300K.": [9]
        });
        assert_eq!(
            reconstruct_openalex_abstract(&inv).as_deref(),
            Some("Quantum coherence enhances energy transfer; coherence persists at 300K.")
        );
    }

    #[tokio::test]
    async fn test_arxiv_parsing_strict_titles_and_semanticscholar_fallthrough() {
        use axum::{
            extract::{Path as AxumPath, Query as AxumQuery},
            http::StatusCode,
            response::IntoResponse,
            routing::get,
            Json, Router,
        };
        use std::collections::HashMap;

        // 1. Strict title matching rejects short generic titles ("Editorial") and unrelated papers
        assert!(!titles_match_strictly("Editorial", "Editorial"));
        assert!(!titles_match_strictly("In Brief", "In Brief"));
        assert!(titles_match_strictly(
            "Single-Cell Multiomics of Human Cortical Development",
            "Single-cell multiomics of human cortical development."
        ));
        assert!(!titles_match_strictly(
            "Single-Cell Multiomics of Human Cortical Development",
            "Single-Cell Multiomics of Mouse Retinal Development"
        ));

        // 2. Mock server testing:
        //    - Entry A: arXiv ID resolved directly from arXiv Atom XML
        //    - Entry B: Crossref returns only a 1-sentence standfirst (not a full paragraph!) ->
        //               waterfall continues through OpenAlex (404) and Europe PMC (empty) to Semantic Scholar!
        let arxiv_atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>ArXiv Query</title>
  <entry>
    <id>http://arxiv.org/abs/2611.54321v1</id>
    <title>Scalable Diffusion Transformers for Molecular Dynamics</title>
    <summary>  Equivariant score-based generative models enable rapid sampling of Boltzmann ensembles across biomolecular conformational landscapes.
Here we introduce a linear-attention diffusion transformer trained on millisecond-scale all-atom trajectories of 1,200 globular proteins.
Our architecture achieves a hundredfold speedup over conventional Langevin integration while preserving free-energy barriers and transition rates.
We validate zero-shot transferability on unseen membrane receptors and intrinsically disordered peptides.  </summary>
  </entry>
</feed>"#;

        let s2_full_abstract = " Non-equilibrium phase transitions in driven open quantum systems exhibit universality classes distinct from thermal equilibrium. \
            Using tensor-network simulations and trapped-ion experiments up to 56 spins, we map the dissipative critical point across varying Lindblad jump rates. \
            Finite-size scaling of steady-state entanglement entropy reveals anomalous dynamical exponents that violate classical Hohenberg-Halperin predictions. \
            These observations establish an experimental benchmark for driven-dissipative criticality.";

        let app = Router::new()
            .route(
                "/arxiv",
                get(move |AxumQuery(q): AxumQuery<HashMap<String, String>>| async move {
                    if q.get("id_list").map(|s| s.as_str()) == Some("2611.54321") {
                        (StatusCode::OK, arxiv_atom).into_response()
                    } else {
                        (StatusCode::NOT_FOUND, "").into_response()
                    }
                }),
            )
            .route(
                "/crossref/works/{*doi}",
                get(|AxumPath(doi): AxumPath<String>| async move {
                    if doi == "10.1103/PhysRevX.16.041099" {
                        // Crossref only has a 1-sentence teaser -> waterfall MUST keep looking!
                        (
                            StatusCode::OK,
                            Json(json!({
                                "message": {
                                    "DOI": doi,
                                    "abstract": "<jats:p>We study driven-dissipative criticality in trapped ions.</jats:p>"
                                }
                            })),
                        )
                            .into_response()
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
                    }
                }),
            )
            .route(
                "/openalex/works/{*doi_path}",
                get(|| async { (StatusCode::NOT_FOUND, Json(json!({}))) }),
            )
            .route(
                "/europepmc/search",
                get(|| async { Json(json!({ "resultList": { "result": [] } })) }),
            )
            .route(
                "/s2/paper/{*paper_id}",
                get(move |AxumPath(paper_id): AxumPath<String>| async move {
                    if paper_id == "DOI:10.1103/PhysRevX.16.041099" {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "title": "Driven-Dissipative Criticality in Trapped-Ion Spin Chains",
                                "abstract": s2_full_abstract
                            })),
                        )
                            .into_response()
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/arxiv", addr),
            crossref_api_url: format!("http://{}/crossref", addr),
            openalex_api_url: format!("http://{}/openalex", addr),
            pubmed_api_url: format!("http://{}/pubmed", addr),
            europepmc_api_url: format!("http://{}/europepmc", addr),
            semanticscholar_api_url: format!("http://{}/s2", addr),
            allow_local_or_example_urls: true,
        };

        let mut batch = vec![
            json!({
                "title": "Scalable Diffusion Transformers for Molecular Dynamics",
                "link": "https://arxiv.org/abs/2611.54321v1",
                "summary": "Short preprint announcement.",
            }),
            json!({
                "title": "Driven-Dissipative Criticality in Trapped-Ion Spin Chains",
                "link": "https://journals.aps.org/prx/abstract/10.1103/PhysRevX.16.041099",
                "doi": "10.1103/PhysRevX.16.041099",
                "summary": "Driven quantum spin chains show novel phase transitions.",
            }),
        ];

        let enriched = enrich_entries_missing_abstracts(&mut batch, &endpoints).await;
        assert_eq!(enriched, 2);
        assert!(batch[0]["summary"]
            .as_str()
            .unwrap()
            .contains("1,200 globular proteins"));
        assert!(batch[1]["summary"]
            .as_str()
            .unwrap()
            .contains("Hohenberg-Halperin predictions"));
    }

    #[tokio::test]
    async fn test_nature_publisher_html_fallback_and_concise_real_abstracts() {
        use axum::{
            http::{header, StatusCode},
            response::IntoResponse,
            routing::get,
            Json, Router,
        };

        // 1. Exact Nature Reviews Neuroscience case (s41583-026-01100-x):
        //    All 4 scholarly APIs elide the closed-access abstract, while Nature's article HTML
        //    exposes the full abstract inside `#Abs1-content` (even with nested <div>/<p> tags).
        let nrn_html = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta property="og:description" content="The capacity to learn regularities in the environment, known as statistical learning, underpins many cognitive abilities. Focusing on three well-established sequential statistical learning tasks, in this Review, Doe et al. consider how statistical learning may be most usefully defined and review the evidence for the involvement of specific learning processes and neural circuits." />
  <meta name="dc.description" content="The ability to learn environmental regularities &#8212; statistical learning &#8212; is crucial for language, cognition and behaviour." />
</head>
<body>
  <section data-title="Abstract">
    <div class="c-article-section" id="Abs1-section">
      <h2 class="c-article-section__title" id="Abs1">Abstract</h2>
      <div class="c-article-section__content" id="Abs1-content">
        <div class="nested-wrapper"><p>The ability to learn environmental regularities &#8212; statistical learning &#8212; is crucial for language, cognition and behaviour. Despite decades of research, fundamental questions remain about what statistical learning is, how the mind supports it and where in the brain it is implemented. We address these questions with a framework based on Marr&#8217;s levels of analysis. At the &#8216;what&#8217; level, we suggest that statistical learning is best defined in terms of its goal: to learn latent structure in the input across repeated exposures. We focus on three widely studied sequential statistical learning tasks that embody this definition: embedded pattern, artificial grammar and serial reaction time tasks. At the &#8216;how&#8217; and &#8216;where&#8217; levels, our comprehensive reviews reveal that sequential statistical learning depends on at least two cognitive learning processes (prediction-based learning and chunking) and two well-established neural learning circuits (rooted in the basal ganglia and the&nbsp;medial temporal lobe). Overall, our synthesis elucidates the cognitive and neural substrates of sequential statistical learning and provides predictions to guide future research.</p></div>
      </div>
    </div>
  </section>
</body>
</html>"#;

        // 2. Exact Nature Neuroscience concise-abstract case (s41593-026-02520-9):
        //    73-word real abstract in `#Abs1-content` vs 36-word RSS standfirst; `dc.description`
        //    concatenates abstract + standfirst, whereas `#Abs1-content` yields the pure abstract.
        let nneuro_html = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta property="og:description" content="The authors identify neurons in the frontal cortex of awake mice with highly selective visual receptive fields. These neurons prioritize encoding of binocular visual space, require V1 input and provide functional feedback throughout the visual cortex." />
  <meta name="dc.description" content="It is thought that elementary stimulus encoding happens primarily in the sensory cortex. We found that frontal cortex neurons in awake mice show highly selective visual spatial receptive fields, akin to the visual cortex. These neurons were most sensitive to binocular visual space, required retinotopically aligned V1 input and sent functional axonal feedback throughout the visual cortex, particularly binocular V1. This reveals a cortex-wide circuit suitable for selective feedback control of spatial vision. The authors identify neurons in the frontal cortex of awake mice with highly selective visual receptive fields. These neurons prioritize encoding of binocular visual space, require V1 input and provide functional feedback throughout the visual cortex." />
</head>
<body>
  <div class="c-article-section" id="Abs1-section">
    <h2 class="c-article-section__title" id="Abs1">Abstract</h2>
    <div class="c-article-section__content" id="Abs1-content"><p>It is thought that elementary stimulus encoding happens primarily in the sensory cortex. We found that frontal cortex neurons in awake mice show highly selective visual spatial receptive fields, akin to the visual cortex. These neurons were most sensitive to binocular visual space, required retinotopically aligned V1 input and sent functional axonal feedback throughout the visual cortex, particularly binocular V1. This reveals a cortex-wide circuit suitable for selective feedback control of spatial vision.</p></div>
  </div>
</body>
</html>"#;

        // 3. Even shorter 2-sentence real abstract (41 words) replacing a 37-word RSS standfirst
        let brief_html = r#"<!DOCTYPE html>
<html><head>
  <meta content="In vivo patch-clamp recordings in awake mouse barrel cortex demonstrate that apical dendritic plateau potentials gate single-trial whisker learning. Optogenetic silencing of thalamocortical matrix projections abolishes plateau generation and prevents behavioral adaptation." name="citation_abstract" />
</head><body></body></html>"#;

        let app = Router::new()
            .route(
                "/crossref/works/{*doi}",
                get(|| async {
                    // Publisher deposited bibliographic metadata WITHOUT an abstract
                    (
                        StatusCode::OK,
                        Json(json!({ "message": { "title": ["Mock"] } })),
                    )
                }),
            )
            .route(
                "/openalex/works/{*doi_path}",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({ "abstract_inverted_index": Value::Null })),
                    )
                }),
            )
            .route(
                "/europepmc/search",
                get(|| async { Json(json!({ "resultList": { "result": [] } })) }),
            )
            .route(
                "/s2/paper/{*paper_id}",
                get(|| async { (StatusCode::OK, Json(json!({ "abstract": Value::Null }))) }),
            )
            .route(
                "/articles/s41583-026-01100-x",
                get(move || async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        nrn_html,
                    )
                        .into_response()
                }),
            )
            .route(
                "/articles/s41593-026-02520-9",
                get(move || async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        nneuro_html,
                    )
                        .into_response()
                }),
            )
            .route(
                "/articles/s41593-026-02999-1",
                get(move || async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        brief_html,
                    )
                        .into_response()
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/arxiv", addr),
            crossref_api_url: format!("http://{}/crossref", addr),
            openalex_api_url: format!("http://{}/openalex", addr),
            pubmed_api_url: format!("http://{}/pubmed", addr),
            europepmc_api_url: format!("http://{}/europepmc", addr),
            semanticscholar_api_url: format!("http://{}/s2", addr),
            allow_local_or_example_urls: true,
        };

        let mut batch = vec![
            json!({
                "title": "The what, how and where of statistical learning: a neurocognitive synthesis",
                "link": format!("http://{}/articles/s41583-026-01100-x", addr),
                "doi": "10.1038/s41583-026-01100-x",
                "summary": "Nature Reviews Neuroscience, Published online: 25 November 2026; doi:10.1038/s41583-026-01100-x\nThe capacity to learn regularities in the environment, known as statistical learning, underpins many cognitive abilities. Focusing on three well-established sequential statistical learning tasks, in this Review, Doe et al. consider how statistical learning may be most usefully defined and review the evidence for the involvement of specific learning processes and neural circuits.",
            }),
            json!({
                "title": "Highly selective visual circuits in mouse frontal cortex",
                "link": format!("http://{}/articles/s41593-026-02520-9", addr),
                "doi": "10.1038/s41593-026-02520-9",
                "summary": "Nature Neuroscience, Published online: 24 November 2026; doi:10.1038/s41593-026-02520-9\nThe authors identify neurons in the frontal cortex of awake mice with highly selective visual receptive fields. These neurons prioritize encoding of binocular visual space, require V1 input and provide functional feedback throughout the visual cortex.",
            }),
            json!({
                "title": "Dendritic Plateau Potentials Gate Whisker Learning",
                "link": format!("http://{}/articles/s41593-026-02999-1", addr),
                "doi": "10.1038/s41593-026-02999-1",
                "summary": "Nature Neuroscience, Published online: 28 November 2026; doi:10.1038/s41593-026-02999-1\nThe authors report that apical dendritic plateau potentials in barrel cortex neurons are required for rapid whisker-based sensory learning in behaving mice and depend on thalamic matrix input.",
            }),
        ];

        let enriched = enrich_entries_missing_abstracts(&mut batch, &endpoints).await;
        assert_eq!(enriched, 3);

        // Entry 0: full Marr's levels abstract without RSS header or standfirst
        let abs0 = batch[0]["summary"].as_str().unwrap();
        assert!(abs0.starts_with(
            "The ability to learn environmental regularities — statistical learning — is crucial"
        ));
        assert!(abs0.contains("Marr’s levels of analysis"));
        assert!(!abs0.contains("Doe et al. consider"));
        assert!(!abs0.contains("Published online:"));

        // Entry 1: pure 73-word abstract from #Abs1-content without standfirst appended
        let abs1 = batch[1]["summary"].as_str().unwrap();
        assert_eq!(
            abs1,
            "It is thought that elementary stimulus encoding happens primarily in the sensory cortex. We found that frontal cortex neurons in awake mice show highly selective visual spatial receptive fields, akin to the visual cortex. These neurons were most sensitive to binocular visual space, required retinotopically aligned V1 input and sent functional axonal feedback throughout the visual cortex, particularly binocular V1. This reveals a cortex-wide circuit suitable for selective feedback control of spatial vision."
        );

        // Entry 2: concise 2-sentence real abstract (32 words) replaces 28-word editorial standfirst
        let abs2 = batch[2]["summary"].as_str().unwrap();
        assert!(abs2.starts_with("In vivo patch-clamp recordings in awake mouse barrel cortex"));
        assert!(!abs2.contains("The authors report"));
    }

    #[tokio::test]
    async fn test_ncbi_pubmed_eutils_resolves_closed_access_publisher_abstracts() {
        use axum::{extract::Query as AxumQuery, http::StatusCode, routing::get, Json, Router};
        use std::collections::HashMap;

        // Exact PubMed efetch XML structure for closed-access Nature Reviews Neuroscience (PMID 43086462)
        // where Crossref, OpenAlex, and Semantic Scholar all elide the abstract.
        let pubmed_xml = r#"<?xml version="1.0" ?>
<!DOCTYPE PubmedArticleSet PUBLIC "-//NLM//DTD PubMedArticle, 1st January 2024//EN" "https://dtd.nlm.nih.gov/ncbi/pubmed/out/pubmed_240101.dtd">
<PubmedArticleSet>
  <PubmedArticle>
    <MedlineCitation Status="Publisher" Owner="NLM">
      <PMID Version="1">43086462</PMID>
      <Article PubModel="Print-Electronic">
        <ArticleTitle>The what, how and where of statistical learning: a neurocognitive synthesis.</ArticleTitle>
        <Abstract>
          <AbstractText>The ability to learn environmental regularities - statistical learning - is crucial for language, cognition and behaviour. Despite decades of research, fundamental questions remain about what statistical learning is, how the mind supports it and where in the brain it is implemented. We address these questions with a framework based on Marr&#8217;s levels of analysis. At the &#8216;what&#8217; level, we suggest that statistical learning is best defined in terms of its goal: to learn latent structure in the input across repeated exposures. At the &#8216;how&#8217; and &#8216;where&#8217; levels, our comprehensive reviews reveal that sequential statistical learning depends on at least two cognitive learning processes (prediction-based learning and chunking) and two well-established neural learning circuits (rooted in the basal ganglia and the&#xa0;medial temporal lobe).</AbstractText>
        </Abstract>
      </Article>
    </MedlineCitation>
  </PubmedArticle>
</PubmedArticleSet>"#;

        let app = Router::new()
            .route(
                "/crossref/works/{*doi}",
                get(|| async { (StatusCode::OK, Json(json!({ "message": {} }))) }),
            )
            .route(
                "/openalex/works/{*doi_path}",
                get(|| async {
                    (
                        StatusCode::OK,
                        Json(json!({ "abstract_inverted_index": Value::Null })),
                    )
                }),
            )
            .route(
                "/pubmed/esearch.fcgi",
                get(
                    |AxumQuery(q): AxumQuery<HashMap<String, String>>| async move {
                        let term = q.get("term").cloned().unwrap_or_default();
                        if term.contains("10.1038/s41583-026-01100-x") {
                            Json(json!({
                                "esearchresult": {
                                    "count": "1",
                                    "idlist": ["43086462"]
                                }
                            }))
                        } else {
                            Json(json!({ "esearchresult": { "count": "0", "idlist": [] } }))
                        }
                    },
                ),
            )
            .route(
                "/pubmed/efetch.fcgi",
                get(
                    move |AxumQuery(q): AxumQuery<HashMap<String, String>>| async move {
                        if q.get("id").map(|s| s.as_str()) == Some("43086462") {
                            (StatusCode::OK, pubmed_xml)
                        } else {
                            (StatusCode::NOT_FOUND, "")
                        }
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let endpoints = EnricherEndpoints {
            arxiv_api_url: format!("http://{}/unused", addr),
            crossref_api_url: format!("http://{}/crossref", addr),
            openalex_api_url: format!("http://{}/openalex", addr),
            pubmed_api_url: format!("http://{}/pubmed", addr),
            europepmc_api_url: format!("http://{}/unused", addr),
            semanticscholar_api_url: format!("http://{}/unused", addr),
            allow_local_or_example_urls: true,
        };

        let mut batch = vec![json!({
            "title": "The what, how and where of statistical learning: a neurocognitive synthesis",
            "link": "https://www.nature.com/articles/s41583-026-01100-x",
            "doi": "10.1038/s41583-026-01100-x",
            "summary": "Nature Reviews Neuroscience, Published online: 25 November 2026; doi:10.1038/s41583-026-01100-x\nThe capacity to learn regularities in the environment, known as statistical learning, underpins many cognitive abilities. Focusing on three well-established sequential statistical learning tasks, in this Review, Doe et al. consider how statistical learning may be most usefully defined and review the evidence for the involvement of specific learning processes and neural circuits."
        })];

        let enriched = enrich_entries_missing_abstracts(&mut batch, &endpoints).await;
        assert_eq!(enriched, 1);
        let abs = batch[0]["summary"].as_str().unwrap();
        assert!(abs.contains("Marr’s levels of analysis"));
        assert!(abs.contains("the medial temporal lobe"));
        assert!(!abs.contains("Doe et al. consider"));
    }
}
