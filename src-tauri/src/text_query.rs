//! Fast, local, accent-invariant text-based queries for Author lists and Title/Abstract search.
//!
//! Supports two tidy query classes:
//! - `text_author`: Smart author matching ("J Doe", "Jane Doe", "Doe", "Doe, J.",
//!   hyphenated/apostrophe surnames, PubMed initials) with Boolean `AND`, `OR`, `NOT`, `(...)`,
//!   and `"..."` quotes. Never falsely combines initials from one author with surnames of another.
//! - `text_title_abstract`: Word-boundary prefix/suffix/infix wildcards (`neur*`, `*plasticity`),
//!   exact phrases (`"synaptic plasticity"`), hyphen-invariant compound terms (`spike-timing` ==
//!   `"spike timing"`), Boolean `AND` (explicit or implicit), `OR`, `NOT` (and `-term`), and `(...)`.
//!
//! Both classes are case-insensitive and Unicode diacritic-invariant ("Muller" == "Müller",
//! "Kovacs" == "Kovács", "Weiss" == "Weiß", both NFC and NFD decomposed forms).

use serde_json::{json, Value};

pub const QUERY_TYPE_NOUL: &str = "noul";
pub const QUERY_TYPE_SCORE: &str = "score";
pub const QUERY_TYPE_TEXT_AUTHOR: &str = "text_author";
pub const QUERY_TYPE_TEXT_TITLE_ABSTRACT: &str = "text_title_abstract";

pub fn normalize_query_type_alias(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "noul" => QUERY_TYPE_NOUL,
        "score" => QUERY_TYPE_SCORE,
        "text_author" | "text-author" | "author" | "authors" => QUERY_TYPE_TEXT_AUTHOR,
        "text_title_abstract"
        | "text-title-abstract"
        | "title_abstract"
        | "title-abstract"
        | "text" => QUERY_TYPE_TEXT_TITLE_ABSTRACT,
        _ => raw.trim(),
    }
}

pub fn is_text_query_type(qtype: &str) -> bool {
    matches!(
        qtype.trim(),
        QUERY_TYPE_TEXT_AUTHOR | QUERY_TYPE_TEXT_TITLE_ABSTRACT
    )
}

pub fn is_jev_query_type(qtype: &str) -> bool {
    matches!(qtype.trim(), QUERY_TYPE_NOUL | QUERY_TYPE_SCORE)
}

pub fn is_valid_query_type(qtype: &str) -> bool {
    is_jev_query_type(qtype) || is_text_query_type(qtype)
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn is_combining_diacritic(c: char) -> bool {
    let u = c as u32;
    (0x0300..=0x036F).contains(&u)
        || (0x1AB0..=0x1AFF).contains(&u)
        || (0x1DC0..=0x1DFF).contains(&u)
        || (0x20D0..=0x20FF).contains(&u)
        || (0xFE20..=0xFE2F).contains(&u)
}

/// Folds Latin accents/diacritics (both precomposed NFC and combining NFD), ligatures,
/// smart quotes, and Unicode dashes into canonical lowercase form.
pub fn fold_diacritics_lower(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if is_combining_diacritic(ch) {
            continue;
        }
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
            continue;
        }
        match ch {
            // Curly apostrophes & quotes, dashes
            '’' | '‘' | 'ʼ' | '‛' | '′' => out.push('\''),
            '“' | '”' | '„' | '‟' | '«' | '»' => out.push('"'),
            '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' => out.push('-'),
            '\u{00A0}' | '\u{2009}' | '\u{200A}' | '\u{202F}' => out.push(' '),
            'µ' => out.push('μ'),

            // Multi-char Latin ligatures / sharp s
            'ß' | 'ẞ' => out.push_str("ss"),
            'æ' | 'Æ' | 'ǣ' | 'Ǣ' | 'ǽ' | 'Ǽ' => out.push_str("ae"),
            'œ' | 'Œ' => out.push_str("oe"),
            'þ' | 'Þ' => out.push_str("th"),
            'ĳ' | 'Ĳ' => out.push_str("ij"),
            'Ǆ' | 'ǅ' | 'ǆ' | 'Ǳ' | 'ǲ' | 'ǳ' => out.push_str("dz"),
            'Ǉ' | 'ǈ' | 'ǉ' => out.push_str("lj"),
            'Ǌ' | 'ǋ' | 'ǌ' => out.push_str("nj"),

            // Precomposed Latin vowels & consonants -> ASCII lowercase
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǻ' | 'ȁ' | 'ȃ' | 'ȧ'
            | 'ạ' | 'ả' | 'ấ' | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' | 'À' | 'Á'
            | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' | 'Ǎ' | 'Ǻ' | 'Ȁ' | 'Ȃ' | 'Ȧ' | 'Ạ' | 'Ả'
            | 'Ấ' | 'Ầ' | 'Ẩ' | 'Ẫ' | 'Ậ' | 'Ắ' | 'Ằ' | 'Ẳ' | 'Ẵ' | 'Ặ' => {
                out.push('a')
            }
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' | 'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => out.push('c'),
            'ď' | 'đ' | 'ð' | 'Ď' | 'Đ' | 'Ð' => out.push('d'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ȩ' | 'ẹ' | 'ẻ'
            | 'ẽ' | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ' | 'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę'
            | 'Ě' | 'Ȅ' | 'Ȇ' | 'Ȩ' | 'Ẹ' | 'Ẻ' | 'Ẽ' | 'Ế' | 'Ề' | 'Ể' | 'Ễ' | 'Ệ' => {
                out.push('e')
            }
            'ĝ' | 'ğ' | 'ġ' | 'ģ' | 'ǧ' | 'ǵ' | 'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' | 'Ǧ' | 'Ǵ' => {
                out.push('g')
            }
            'ĥ' | 'ħ' | 'ȟ' | 'Ĥ' | 'Ħ' | 'Ȟ' => out.push('h'),
            'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' | 'ȉ' | 'ȋ' | 'ỉ' | 'ị'
            | 'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' | 'Ǐ' | 'Ȉ' | 'Ȋ' | 'Ỉ' | 'Ị' => {
                out.push('i')
            }
            'ĵ' | 'ǰ' | 'Ĵ' => out.push('j'),
            'ķ' | 'ǩ' | 'Ķ' | 'Ǩ' => out.push('k'),
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' | 'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => out.push('l'),
            'ñ' | 'ń' | 'ņ' | 'ň' | 'ŉ' | 'ǹ' | 'Ñ' | 'Ń' | 'Ņ' | 'Ň' | 'Ǹ' => {
                out.push('n')
            }
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' | 'ǿ' | 'ȍ' | 'ȏ' | 'ȫ'
            | 'ȭ' | 'ȯ' | 'ȱ' | 'ơ' | 'ọ' | 'ỏ' | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở'
            | 'ỡ' | 'ợ' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' | 'Ǒ' | 'Ǿ' | 'Ȍ'
            | 'Ȏ' | 'Ȫ' | 'Ȭ' | 'Ȯ' | 'Ȱ' | 'Ơ' | 'Ọ' | 'Ỏ' | 'Ố' | 'Ồ' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ớ'
            | 'Ờ' | 'Ở' | 'Ỡ' | 'Ợ' => out.push('o'),
            'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' | 'Ŕ' | 'Ŗ' | 'Ř' | 'Ȑ' | 'Ȓ' => out.push('r'),
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' | 'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' => out.push('s'),
            'ţ' | 'ť' | 'ŧ' | 'ț' | 'Ţ' | 'Ť' | 'Ŧ' | 'Ț' => out.push('t'),
            'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' | 'ȕ' | 'ȗ' | 'ư'
            | 'ụ' | 'ủ' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' | 'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ'
            | 'Ů' | 'Ű' | 'Ų' | 'Ǔ' | 'Ȕ' | 'Ȗ' | 'Ư' | 'Ụ' | 'Ủ' | 'Ứ' | 'Ừ' | 'Ử' | 'Ữ' | 'Ự' => {
                out.push('u')
            }
            'ŵ' | 'ẁ' | 'ẃ' | 'ẅ' | 'Ŵ' | 'Ẁ' | 'Ẃ' | 'Ẅ' => out.push('w'),
            'ý' | 'ÿ' | 'ŷ' | 'ȳ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' | 'Ý' | 'Ÿ' | 'Ŷ' | 'Ȳ' | 'Ỳ' | 'Ỵ'
            | 'Ỷ' | 'Ỹ' => out.push('y'),
            'ź' | 'ż' | 'ž' | 'Ź' | 'Ż' | 'Ž' => out.push('z'),
            other => {
                for lc in other.to_lowercase() {
                    if !is_combining_diacritic(lc) {
                        out.push(lc);
                    }
                }
            }
        }
    }
    out
}

/// Glob wildcard match on a single word token where `*` matches 0 or more characters.
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == text;
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti: usize = 0;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

// ============================================================================
// Shared Boolean Expression AST & Recursive-Descent Parser
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum TextExpr<Leaf> {
    Leaf(Leaf),
    Not(Box<TextExpr<Leaf>>),
    And(Box<TextExpr<Leaf>>, Box<TextExpr<Leaf>>),
    Or(Box<TextExpr<Leaf>>, Box<TextExpr<Leaf>>),
}

impl<Leaf> TextExpr<Leaf> {
    pub fn evaluate<F>(&self, pred: &mut F) -> bool
    where
        F: FnMut(&Leaf) -> bool,
    {
        self.evaluate_with_polarity(false, &mut |leaf, _negated| pred(leaf))
    }

    pub fn evaluate_with_polarity<F>(&self, negated: bool, pred: &mut F) -> bool
    where
        F: FnMut(&Leaf, bool) -> bool,
    {
        match self {
            TextExpr::Leaf(leaf) => pred(leaf, negated),
            TextExpr::Not(inner) => !inner.evaluate_with_polarity(!negated, pred),
            TextExpr::And(lhs, rhs) => {
                let l = lhs.evaluate_with_polarity(negated, pred);
                if !l {
                    false
                } else {
                    rhs.evaluate_with_polarity(negated, pred)
                }
            }
            TextExpr::Or(lhs, rhs) => {
                let l = lhs.evaluate_with_polarity(negated, pred);
                if l {
                    true
                } else {
                    rhs.evaluate_with_polarity(negated, pred)
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum BoolToken<RawLeaf> {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Leaf(RawLeaf),
}

fn parse_bool_tokens<RawLeaf, Leaf, F>(
    tokens: Vec<BoolToken<RawLeaf>>,
    build_leaf: F,
) -> Result<TextExpr<Leaf>, String>
where
    F: FnMut(RawLeaf) -> Result<Leaf, String>,
{
    if tokens.is_empty() {
        return Err("Query expression cannot be empty.".to_string());
    }

    struct Parser<RawLeaf, F> {
        tokens: Vec<Option<BoolToken<RawLeaf>>>,
        pos: usize,
        build_leaf: F,
    }

    impl<RawLeaf, Leaf, F> Parser<RawLeaf, F>
    where
        F: FnMut(RawLeaf) -> Result<Leaf, String>,
    {
        fn peek(&self) -> Option<&BoolToken<RawLeaf>> {
            self.tokens.get(self.pos).and_then(|t| t.as_ref())
        }

        fn next_tok(&mut self) -> Option<BoolToken<RawLeaf>> {
            if self.pos < self.tokens.len() {
                let t = self.tokens[self.pos].take();
                self.pos += 1;
                t
            } else {
                None
            }
        }

        fn starts_unary(&self) -> bool {
            matches!(
                self.peek(),
                Some(BoolToken::Leaf(_)) | Some(BoolToken::LParen) | Some(BoolToken::Not)
            )
        }

        fn parse_or(&mut self) -> Result<TextExpr<Leaf>, String> {
            let mut left = self.parse_and()?;
            while matches!(self.peek(), Some(BoolToken::Or)) {
                self.next_tok();
                if self.peek().is_none() {
                    return Err("Operator 'OR' is missing a right-hand term.".to_string());
                }
                let right = self.parse_and()?;
                left = TextExpr::Or(Box::new(left), Box::new(right));
            }
            Ok(left)
        }

        fn parse_and(&mut self) -> Result<TextExpr<Leaf>, String> {
            let mut left = self.parse_not()?;
            loop {
                if matches!(self.peek(), Some(BoolToken::And)) {
                    self.next_tok();
                    if self.peek().is_none() {
                        return Err("Operator 'AND' is missing a right-hand term.".to_string());
                    }
                    let right = self.parse_not()?;
                    left = TextExpr::And(Box::new(left), Box::new(right));
                } else if self.starts_unary() {
                    // Implicit AND between adjacent terms/groups
                    let right = self.parse_not()?;
                    left = TextExpr::And(Box::new(left), Box::new(right));
                } else {
                    break;
                }
            }
            Ok(left)
        }

        fn parse_not(&mut self) -> Result<TextExpr<Leaf>, String> {
            if matches!(self.peek(), Some(BoolToken::Not)) {
                self.next_tok();
                if self.peek().is_none() {
                    return Err("Operator 'NOT' is missing a term after it.".to_string());
                }
                let inner = self.parse_not()?;
                Ok(TextExpr::Not(Box::new(inner)))
            } else {
                self.parse_primary()
            }
        }

        fn parse_primary(&mut self) -> Result<TextExpr<Leaf>, String> {
            match self.next_tok() {
                Some(BoolToken::LParen) => {
                    if matches!(self.peek(), Some(BoolToken::RParen)) {
                        return Err("Empty parentheses '()' are not allowed in query.".to_string());
                    }
                    let expr = self.parse_or()?;
                    match self.next_tok() {
                        Some(BoolToken::RParen) => Ok(expr),
                        _ => Err("Unclosed '(' in query expression.".to_string()),
                    }
                }
                Some(BoolToken::RParen) => {
                    Err("Unexpected ')' without a matching '(' in query expression.".to_string())
                }
                Some(BoolToken::And) => {
                    Err("Operator 'AND' is missing a left-hand term.".to_string())
                }
                Some(BoolToken::Or) => {
                    Err("Operator 'OR' is missing a left-hand term.".to_string())
                }
                Some(BoolToken::Not) => Err("Operator 'NOT' is missing a term.".to_string()),
                Some(BoolToken::Leaf(raw)) => {
                    let built = (self.build_leaf)(raw)?;
                    Ok(TextExpr::Leaf(built))
                }
                None => Err("Unexpected end of query expression.".to_string()),
            }
        }
    }

    let mut parser = Parser {
        tokens: tokens.into_iter().map(Some).collect(),
        pos: 0,
        build_leaf,
    };
    let expr = parser.parse_or()?;
    if parser.peek().is_some() {
        return Err("Unexpected trailing token or unmatched ')' in query expression.".to_string());
    }
    Ok(expr)
}

// ============================================================================
// 1. Title / Abstract Query Engine (`text_title_abstract`)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct TitleAbstractTerm {
    pub raw_display: String,
    /// Sequence of 1 or more word/wildcard patterns that must appear consecutively.
    pub word_patterns: Vec<String>,
}

#[derive(Debug, Clone)]
enum RawTaLeaf {
    Bare(String),
    Quoted(String),
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric()
}

/// Tokenizes normalized text into word tokens for Title/Abstract matching.
pub fn tokenize_text_words(input: &str) -> Vec<String> {
    let folded = fold_diacritics_lower(input);
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in folded.chars() {
        if is_word_char(ch) {
            cur.push(ch);
        } else if !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Tokenizes a search term or phrase while preserving `*` wildcards inside word tokens.
fn tokenize_pattern_words(raw: &str) -> Result<Vec<String>, String> {
    let folded = fold_diacritics_lower(raw);
    let mut parts = Vec::new();
    let mut cur = String::new();
    for ch in folded.chars() {
        if is_word_char(ch) || ch == '*' {
            cur.push(ch);
        } else if !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return Err(format!(
            "Search term '{}' contains no letters or numbers.",
            raw.trim()
        ));
    }
    for p in &parts {
        if !p.chars().any(is_word_char) {
            return Err(
                "Wildcard '*' must be attached to at least one letter or number (e.g. neur*)."
                    .to_string(),
            );
        }
    }
    Ok(parts)
}

fn lex_title_abstract_query(query_str: &str) -> Result<Vec<BoolToken<RawTaLeaf>>, String> {
    let normalized_quotes: String = query_str
        .chars()
        .map(|c| match c {
            '“' | '”' | '„' | '‟' => '"',
            other => other,
        })
        .collect();
    let chars: Vec<char> = normalized_quotes.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < n {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '(' {
            out.push(BoolToken::LParen);
            i += 1;
            continue;
        }
        if ch == ')' {
            out.push(BoolToken::RParen);
            i += 1;
            continue;
        }
        if ch == '"' {
            i += 1;
            let start = i;
            while i < n && chars[i] != '"' {
                i += 1;
            }
            if i >= n {
                return Err("Unclosed quotation mark '\"' in query expression.".to_string());
            }
            let inner: String = chars[start..i].iter().collect();
            if inner.trim().is_empty() {
                return Err("Empty quoted phrase '\"\"' is not allowed.".to_string());
            }
            out.push(BoolToken::Leaf(RawTaLeaf::Quoted(inner)));
            i += 1;
            continue;
        }
        if ch == '&' && i + 1 < n && chars[i + 1] == '&' {
            out.push(BoolToken::And);
            i += 2;
            continue;
        }
        if ch == '|' && i + 1 < n && chars[i + 1] == '|' {
            out.push(BoolToken::Or);
            i += 2;
            continue;
        }
        if (ch == '-' || ch == '–' || ch == '—')
            && i + 1 < n
            && (chars[i + 1] == '('
                || chars[i + 1] == '"'
                || chars[i + 1].is_alphanumeric()
                || chars[i + 1] == '*')
        {
            out.push(BoolToken::Not);
            i += 1;
            continue;
        }

        let start = i;
        while i < n && !chars[i].is_whitespace() && !matches!(chars[i], '(' | ')' | '"') {
            if (chars[i] == '&' && i + 1 < n && chars[i + 1] == '&')
                || (chars[i] == '|' && i + 1 < n && chars[i + 1] == '|')
            {
                break;
            }
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        match word.to_ascii_lowercase().as_str() {
            "and" => out.push(BoolToken::And),
            "or" => out.push(BoolToken::Or),
            "not" => out.push(BoolToken::Not),
            _ => out.push(BoolToken::Leaf(RawTaLeaf::Bare(word))),
        }
    }

    Ok(out)
}

pub fn parse_title_abstract_query(raw_query: &str) -> Result<TextExpr<TitleAbstractTerm>, String> {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        return Err("Title/Abstract query cannot be empty.".to_string());
    }
    let lexed = lex_title_abstract_query(trimmed)?;
    parse_bool_tokens(lexed, |raw_leaf| match raw_leaf {
        RawTaLeaf::Bare(s) => {
            let word_patterns = tokenize_pattern_words(&s)?;
            Ok(TitleAbstractTerm {
                raw_display: s,
                word_patterns,
            })
        }
        RawTaLeaf::Quoted(s) => {
            let word_patterns = tokenize_pattern_words(&s)?;
            Ok(TitleAbstractTerm {
                raw_display: format!("\"{}\"", s.trim()),
                word_patterns,
            })
        }
    })
}

pub fn validate_title_abstract_query(raw_query: &str) -> Result<(), String> {
    parse_title_abstract_query(raw_query).map(|_| ())
}

fn match_term_in_word_slice(term: &TitleAbstractTerm, doc_words: &[String]) -> Option<String> {
    let k = term.word_patterns.len();
    if k == 0 || doc_words.len() < k {
        return None;
    }
    if k == 1 {
        let pat = &term.word_patterns[0];
        for w in doc_words {
            if wildcard_match(pat, w) {
                return Some(w.clone());
            }
        }
        return None;
    }
    for win in doc_words.windows(k) {
        if term
            .word_patterns
            .iter()
            .zip(win.iter())
            .all(|(pat, w)| wildcard_match(pat, w))
        {
            return Some(win.join(" "));
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct TitleAbstractEvalOutcome {
    pub matched: bool,
    pub matched_in_title: bool,
    pub matched_in_abstract: bool,
    pub matched_terms: Vec<String>,
}

pub fn evaluate_title_abstract_query(
    expr: &TextExpr<TitleAbstractTerm>,
    title: &str,
    summary: &str,
) -> TitleAbstractEvalOutcome {
    let title_words = tokenize_text_words(title);
    let abstract_words = tokenize_text_words(summary);

    let mut hit_title = false;
    let mut hit_abstract = false;
    let mut matched_terms: Vec<String> = Vec::new();

    let matched = expr.evaluate_with_polarity(false, &mut |term, negated| {
        let t_hit = match_term_in_word_slice(term, &title_words);
        let a_hit = match_term_in_word_slice(term, &abstract_words);
        if t_hit.is_some() || a_hit.is_some() {
            if !negated {
                if t_hit.is_some() {
                    hit_title = true;
                }
                if a_hit.is_some() {
                    hit_abstract = true;
                }
                if let Some(sample) = t_hit.or(a_hit) {
                    if !matched_terms.contains(&sample) && matched_terms.len() < 4 {
                        matched_terms.push(sample);
                    }
                }
            }
            true
        } else {
            false
        }
    });

    if !matched {
        return TitleAbstractEvalOutcome {
            matched: false,
            matched_in_title: false,
            matched_in_abstract: false,
            matched_terms: Vec::new(),
        };
    }

    TitleAbstractEvalOutcome {
        matched: true,
        matched_in_title: hit_title,
        matched_in_abstract: hit_abstract,
        matched_terms,
    }
}

// ============================================================================
// 2. Author Query Engine (`text_author`)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
struct CandidateNameToken {
    text: String,
    is_surname_part: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedCandidateAuthor {
    pub raw: String,
    tokens: Vec<CandidateNameToken>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuthorPattern {
    pub raw_display: String,
    /// Ordered query tokens in `[given/middle..., surname...]` order.
    tokens: Vec<String>,
}

fn looks_like_initials_segment(seg: &str) -> bool {
    let trimmed = seg.trim();
    if trimmed.is_empty() || trimmed.len() > 10 {
        return false;
    }
    // Examples: "D.", "D", "D. M.", "D.M.", "DM", "J.-P."
    let mut letter_count = 0usize;
    for part in trimmed.split(|c: char| c.is_whitespace() || c == '.' || c == '-') {
        if part.is_empty() {
            continue;
        }
        let chars: Vec<char> = part.chars().collect();
        if chars.len() > 3 || !chars.iter().all(|c| c.is_alphabetic()) {
            return false;
        }
        if chars.len() >= 2 && !chars.iter().all(|c| c.is_uppercase()) {
            return false;
        }
        letter_count += chars.len();
    }
    (1..=4).contains(&letter_count)
}

fn strip_et_al(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in [", et al.", " et al.", ", et al", " et al"] {
        if lower.ends_with(suffix) {
            return trimmed[..trimmed.len() - suffix.len()].trim().to_string();
        }
    }
    trimmed.to_string()
}

fn replace_html_amp_insensitive(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 5 <= bytes.len() && bytes[i..i + 5].eq_ignore_ascii_case(b"&amp;") {
            out.push_str(" & ");
            i += 5;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Normalizes RSS 2.0 `email@domain (Author Name)` into `Author Name` and strips balanced
/// parenthetical `(Affiliation, City)` and bracketed `[1, 2]` institutional/footnote blocks
/// before author splitting so commas or words inside affiliations never corrupt author names.
fn strip_affiliations_and_unwrap_rss_emails(input: &str) -> String {
    if !input.contains(['(', '[']) {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < n {
        let ch = chars[i];
        if ch == '[' {
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < n && depth > 0 {
                if chars[j] == '[' {
                    depth += 1;
                } else if chars[j] == ']' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 {
                out.push(' ');
                i = j;
                continue;
            }
        } else if ch == '(' {
            let mut depth = 1usize;
            let mut j = i + 1;
            while j < n && depth > 0 {
                if chars[j] == '(' {
                    depth += 1;
                } else if chars[j] == ')' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 {
                let inner: String = chars[i + 1..j - 1].iter().collect();
                let trimmed_len = out.trim_end().len();
                let word_start = out[..trimmed_len]
                    .rfind(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '&'))
                    .map(|pos| pos + out[pos..].chars().next().unwrap().len_utf8())
                    .unwrap_or(0);
                let prev_token = &out[word_start..trimmed_len];
                if prev_token.contains('@') && inner.chars().any(|c| c.is_alphabetic()) {
                    out.truncate(word_start);
                    out.push_str(inner.trim());
                } else {
                    out.push(' ');
                }
                i = j;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }

    if out.chars().any(|c| c.is_alphabetic()) {
        out
    } else {
        input.to_string()
    }
}

fn strip_leading_by_prefix(input: &str) -> &str {
    let trimmed = input.trim_start();
    if trimmed.len() > 3 && trimmed.as_bytes()[..2].eq_ignore_ascii_case(b"by") {
        let rest = &trimmed[2..];
        if rest.starts_with(char::is_whitespace) {
            return rest.trim_start();
        }
    }
    trimmed
}

fn is_group_author_word(word_lower: &str) -> bool {
    matches!(
        word_lower,
        "consortium"
            | "collaboration"
            | "collaborators"
            | "group"
            | "team"
            | "committee"
            | "board"
            | "editors"
            | "editorial"
            | "staff"
            | "authors"
            | "society"
            | "association"
            | "council"
            | "institute"
            | "initiative"
            | "network"
            | "project"
    )
}

fn is_standalone_generational_suffix(seg: &str) -> bool {
    let trimmed = seg.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let clean = clean_author_subword(trimmed, false);
    matches!(clean.as_str(), "jr" | "sr" | "ii" | "iii" | "iv")
}

fn looks_like_given_name_segment(seg: &str, allow_multi_word_given: bool) -> bool {
    let trimmed = seg.trim();
    if trimmed.is_empty() || !trimmed.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    if looks_like_initials_segment(trimmed) {
        return true;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.is_empty() || words.len() > 4 {
        return false;
    }
    for w in &words {
        let cw = clean_author_subword(w, false);
        if cw.is_empty() || is_group_author_word(&cw) {
            return false;
        }
    }
    if words.len() == 1 {
        return true;
    }
    // Full given name followed by 1+ middle initials (e.g. "Jane M.", "Emma C. W.")
    if !looks_like_initials_segment(words[0])
        && words[1..].iter().all(|w| looks_like_initials_segment(w))
    {
        return true;
    }
    allow_multi_word_given && words.len() <= 3
}

fn filter_comma_parts_without_gen_suffix(seg: &str) -> Vec<&str> {
    let raw_comma_parts: Vec<&str> = seg
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let mut parts: Vec<&str> = Vec::with_capacity(raw_comma_parts.len());
    for part in raw_comma_parts {
        // Drop standalone generational suffixes ("Jr.", "III") and pure affiliation footnote numbers ("1", "2")
        if !part.chars().any(|c| c.is_alphabetic()) {
            continue;
        }
        if is_standalone_generational_suffix(part) && !parts.is_empty() {
            continue;
        }
        parts.push(part);
    }
    parts
}

fn split_comma_author_segment(raw_parts: &[&str], all_and_segments_two_part: bool) -> Vec<String> {
    let mut merged = Vec::new();
    let mut idx = 0usize;
    while idx < raw_parts.len() {
        let cur = raw_parts[idx];
        if idx + 1 < raw_parts.len() {
            let next = raw_parts[idx + 1];
            let cur_word_count = cur.split_whitespace().count();
            let cur_first_clean = cur
                .split_whitespace()
                .next()
                .map(|w| clean_author_subword(w, false))
                .unwrap_or_default();
            let cur_has_group_word = cur
                .split_whitespace()
                .any(|w| is_group_author_word(&clean_author_subword(w, false)));
            let cur_is_dotted_initials = cur.contains('.') && looks_like_initials_segment(cur);
            let cur_is_surname_chunk = (1..=4).contains(&cur_word_count)
                && !cur_is_dotted_initials
                && !cur_has_group_word
                && cur.chars().any(|c| c.is_alphabetic());

            let cur_starts_lower = cur.chars().next().is_some_and(|c| c.is_lowercase());
            let cur_can_start_inverted_pair = cur_word_count == 1
                || (starts_with_surname_particle(cur)
                    && (all_and_segments_two_part
                        || cur_starts_lower
                        || looks_like_given_name_segment(next, false)));

            // Alternating `Surname, Initials`: e.g. `Doe, J., van Dijk, E. C. W., Müller, S.`
            if cur_is_surname_chunk
                && cur_can_start_inverted_pair
                && looks_like_initials_segment(next)
            {
                merged.push(format!("{cur}, {next}"));
                idx += 2;
                continue;
            }

            // `Lastname, Firstname [Middle]`:
            // - A 1-word surname chunk ("Doe, Jane Marie") safely allows multi-word given names
            //   across 2+ author lists while never merging `First Last, First Last` ("Di Zhang, Jane Doe").
            // - A multi-word particle surname ("van Dijk, Emma Clara") allows multi-word given names
            //   when disambiguated by `and`/`&` or a lowercase particle prefix ("van ").
            let allow_multi_given =
                cur_word_count == 1 || all_and_segments_two_part || cur_starts_lower;
            if cur_is_surname_chunk
                && !cur_first_clean.is_empty()
                && cur_can_start_inverted_pair
                && looks_like_given_name_segment(next, allow_multi_given)
            {
                merged.push(format!("{cur}, {next}"));
                idx += 2;
                continue;
            }
        }
        merged.push(cur.to_string());
        idx += 1;
    }
    merged
}

fn split_and_and_comma_chunk(chunk: &str) -> Vec<String> {
    let cleaned = strip_et_al(chunk.trim_matches(',').trim());
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("et al") {
        return Vec::new();
    }

    // Split on standalone `and` or `&` first while preserving intra-author commas inside each
    // segment so `"Doe, Jane and Müller, Sofia"` stays `["Doe, Jane", "Müller, Sofia"]`.
    let spaced_amps = cleaned.replace('&', " & ");
    let mut and_segments: Vec<String> = Vec::new();
    let mut cur_words: Vec<&str> = Vec::new();
    for word in spaced_amps.split_whitespace() {
        if word.eq_ignore_ascii_case("and") || word == "&" {
            let seg = strip_et_al(cur_words.join(" ").trim_matches(',').trim());
            if !seg.is_empty() {
                and_segments.push(seg);
            }
            cur_words.clear();
        } else {
            cur_words.push(word);
        }
    }
    let tail_seg = strip_et_al(cur_words.join(" ").trim_matches(',').trim());
    if !tail_seg.is_empty() {
        and_segments.push(tail_seg);
    }

    if and_segments.is_empty() {
        return Vec::new();
    }

    let segment_parts: Vec<Vec<&str>> = and_segments
        .iter()
        .map(|seg| filter_comma_parts_without_gen_suffix(seg))
        .filter(|p| !p.is_empty())
        .collect();
    let all_and_segments_two_part =
        segment_parts.len() >= 2 && segment_parts.iter().all(|p| p.len() == 2);

    let mut out = Vec::new();
    for parts in &segment_parts {
        for item in split_comma_author_segment(parts, all_and_segments_two_part) {
            let clean_item = strip_et_al(&item);
            if !clean_item.is_empty() && !clean_item.eq_ignore_ascii_case("et al") {
                out.push(clean_item);
            }
        }
    }
    out
}

/// Splits an RSS `entry.authors` string into individual author strings without splitting
/// `"Lastname, D."` or `"Lastname, Firstname"` pairs (including when joined by `and`, `&`, `;`, or line wraps).
pub fn split_author_list(authors_raw: &str) -> Vec<String> {
    let decoded = replace_html_amp_insensitive(authors_raw);
    let unwrapped = strip_affiliations_and_unwrap_rss_emails(&decoded);
    // Keep XML line-wrapped comma lists ("Jane Doe,\nSofia Müller") as comma continuations
    // while preserving standalone newline-delimited author lists ("Doe, Jane\nMüller, Sofia").
    let joined_comma_lines = unwrapped.replace(",\r\n", ", ").replace(",\n", ", ");
    let without_by = strip_leading_by_prefix(&joined_comma_lines);
    let cleaned = strip_et_al(without_by);
    if cleaned.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for major_chunk in cleaned.split([';', '\n']) {
        out.extend(split_and_and_comma_chunk(major_chunk));
    }
    out
}

fn is_surname_particle(word_lower: &str) -> bool {
    matches!(
        word_lower,
        "van"
            | "von"
            | "der"
            | "den"
            | "de"
            | "del"
            | "della"
            | "di"
            | "da"
            | "dos"
            | "das"
            | "du"
            | "la"
            | "le"
            | "st"
            | "saint"
            | "al"
            | "el"
            | "bin"
            | "ibn"
    )
}

fn starts_with_surname_particle(segment: &str) -> bool {
    segment
        .split_whitespace()
        .next()
        .map(|w| clean_author_subword(w, false))
        .map(|w| is_surname_particle(&w))
        .unwrap_or(false)
}

fn clean_author_subword(raw: &str, allow_wildcard: bool) -> String {
    let folded = fold_diacritics_lower(raw);
    folded
        .chars()
        .filter(|&c| (c.is_alphabetic() && !matches!(c, 'ª' | 'º')) || (allow_wildcard && c == '*'))
        .collect()
}

fn strip_generational_suffix(tokens: &mut Vec<String>) {
    if tokens.len() >= 2 {
        if let Some(last) = tokens.last() {
            if matches!(last.as_str(), "jr" | "sr" | "ii" | "iii" | "iv") {
                tokens.pop();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TwoWordUpperHint {
    Auto,
    PubMedInitials,
    GivenUpperSurname,
}

fn parse_standard_first_middle_last(trimmed: &str) -> Option<ParsedCandidateAuthor> {
    let ws: Vec<&str> = trimmed.split_whitespace().collect();
    if ws.is_empty() {
        return None;
    }
    if ws.len() == 1 {
        return build_candidate_from_parts(trimmed, "", ws[0]);
    }

    // Handle trailing Jr./Sr./III so surname remains the actual surname
    let last_folded = clean_author_subword(ws[ws.len() - 1], false);
    let effective_ws =
        if ws.len() >= 3 && matches!(last_folded.as_str(), "jr" | "sr" | "ii" | "iii" | "iv") {
            &ws[..ws.len() - 1]
        } else {
            &ws[..]
        };

    // Include lowercase nobility particles immediately before the surname ("Emma C. W. van Dijk",
    // "Laura de Vries") as part of `surname_part` while keeping at least `effective_ws[0]` as given name.
    let mut surname_start = effective_ws.len() - 1;
    while surname_start > 1 {
        let prev = effective_ws[surname_start - 1];
        let prev_starts_lower = prev.chars().next().is_some_and(|c| c.is_lowercase());
        let prev_clean = clean_author_subword(prev, false);
        if prev_starts_lower && is_surname_particle(&prev_clean) {
            surname_start -= 1;
        } else {
            break;
        }
    }

    let given_joined = effective_ws[..surname_start].join(" ");
    let surname_joined = effective_ws[surname_start..].join(" ");
    build_candidate_from_parts(trimmed, &given_joined, &surname_joined)
}

fn parse_candidate_author_variants(
    raw_author: &str,
    hint: TwoWordUpperHint,
) -> Vec<ParsedCandidateAuthor> {
    let trimmed = raw_author.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    // Handle "Lastname, Firstname M." (or "Doe, JM" / "LI, MEI") -> reorder so surname word is last
    if let Some((last_raw, first_raw)) = trimmed.split_once(',') {
        let surname_part = last_raw.trim();
        let first_trimmed = first_raw.trim();
        let first_clean_letters: String = first_trimmed
            .chars()
            .filter(|c| c.is_alphabetic())
            .collect();
        // Expand PubMed comma-initials ("Doe, JM" -> "J M") only when surname has mixed case;
        // keep ALL-CAPS given names ("LI, MEI") intact as "MEI".
        let given_cow = if surname_part.chars().any(|c| c.is_lowercase())
            && !first_trimmed.contains('.')
            && !first_trimmed.contains(char::is_whitespace)
            && (2..=3).contains(&first_clean_letters.chars().count())
            && first_clean_letters.chars().all(|c| c.is_uppercase())
        {
            first_clean_letters
                .chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            first_trimmed.to_string()
        };
        return build_candidate_from_parts(trimmed, &given_cow, surname_part)
            .into_iter()
            .collect();
    }

    // Check 2-word comma-less case: PubMed "Doe JM" / "Doe J" vs European "Mei LI" / "Jane DOE"
    let ws_parts: Vec<&str> = trimmed.split_whitespace().collect();
    if ws_parts.len() == 2 {
        let second_clean: String = ws_parts[1].chars().filter(|c| c.is_alphabetic()).collect();
        let first_has_lower = ws_parts[0].chars().any(|c| c.is_lowercase());
        let second_len = second_clean.chars().count();
        let second_all_upper = !second_clean.is_empty()
            && second_len <= 3
            && second_clean.chars().all(|c| c.is_uppercase());

        if first_has_lower && second_all_upper {
            let is_unambiguous_pubmed = ws_parts[1].contains('.') || second_len == 1;
            let expanded_initials: String = if !ws_parts[1].contains('.') && second_len >= 2 {
                second_clean
                    .chars()
                    .map(|c| c.to_string())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                ws_parts[1].to_string()
            };
            let pubmed_cand = build_candidate_from_parts(trimmed, &expanded_initials, ws_parts[0]);

            if is_unambiguous_pubmed || hint == TwoWordUpperHint::PubMedInitials {
                return pubmed_cand.into_iter().collect();
            }
            if hint == TwoWordUpperHint::GivenUpperSurname {
                return parse_standard_first_middle_last(trimmed)
                    .into_iter()
                    .collect();
            }
            // Isolated 2-3 char uppercase second word ("Doe JM" vs "Mei LI"): accept either convention
            let mut both: Vec<ParsedCandidateAuthor> = pubmed_cand.into_iter().collect();
            if let Some(std_cand) = parse_standard_first_middle_last(trimmed) {
                if !both.contains(&std_cand) {
                    both.push(std_cand);
                }
            }
            return both;
        }
    }

    parse_standard_first_middle_last(trimmed)
        .into_iter()
        .collect()
}

pub fn parse_candidate_author(raw_author: &str) -> Option<ParsedCandidateAuthor> {
    parse_candidate_author_variants(raw_author, TwoWordUpperHint::PubMedInitials)
        .into_iter()
        .next()
}

fn build_candidate_from_parts(
    raw_display: &str,
    given_part: &str,
    surname_part: &str,
) -> Option<ParsedCandidateAuthor> {
    let mut tokens = Vec::new();

    for piece in given_part.split(|c: char| c.is_whitespace() || c == '.' || c == '-') {
        let cleaned = clean_author_subword(piece, false);
        if !cleaned.is_empty() {
            tokens.push(CandidateNameToken {
                text: cleaned,
                is_surname_part: false,
            });
        }
    }

    let mut surname_tokens = Vec::new();
    for piece in surname_part.split(|c: char| c.is_whitespace() || c == '.' || c == '-') {
        let cleaned = clean_author_subword(piece, false);
        if !cleaned.is_empty() {
            surname_tokens.push(cleaned);
        }
    }
    strip_generational_suffix(&mut surname_tokens);

    for st in surname_tokens {
        tokens.push(CandidateNameToken {
            text: st,
            is_surname_part: true,
        });
    }

    if tokens.is_empty() {
        None
    } else {
        Some(ParsedCandidateAuthor {
            raw: raw_display.to_string(),
            tokens,
        })
    }
}

fn build_author_pattern(raw_clause: &str) -> Result<AuthorPattern, String> {
    let trimmed = raw_clause.trim();
    if trimmed.is_empty() {
        return Err("Author name in query cannot be empty.".to_string());
    }

    let reordered = if let Some((last_raw, first_raw)) = trimmed.split_once(',') {
        if first_raw.contains(',') {
            return Err(format!(
                "Ambiguous commas in author clause '{}'. Use 'OR' or ';' between multiple authors (e.g. J Doe OR Sofia Muller).",
                trimmed
            ));
        }
        let last_trimmed = last_raw.trim();
        let first_trimmed = first_raw.trim();
        let last_words = last_trimmed.split_whitespace().count();
        let first_words = first_trimmed.split_whitespace().count();
        if last_words >= 2
            && !starts_with_surname_particle(last_trimmed)
            && first_words >= 2
            && !looks_like_initials_segment(first_trimmed)
        {
            return Err(format!(
                "Multiple authors in '{}' should be separated with 'OR', 'AND', or ';' rather than ',' (e.g. {} OR {}).",
                trimmed, last_trimmed, first_trimmed
            ));
        }
        format!("{} {}", first_trimmed, last_trimmed)
    } else {
        trimmed.to_string()
    };

    let mut tokens = Vec::new();
    for piece in reordered.split(|c: char| c.is_whitespace() || c == '.' || c == '-') {
        let cleaned = clean_author_subword(piece, true);
        if !cleaned.is_empty() {
            if !cleaned.chars().any(|c| c.is_alphabetic()) {
                return Err(
                    "Wildcard '*' in author query must be attached to at least one letter (e.g. Ross*)."
                        .to_string(),
                );
            }
            tokens.push(cleaned);
        }
    }
    strip_generational_suffix(&mut tokens);

    if tokens.is_empty() {
        return Err(format!(
            "Author pattern '{}' contains no searchable letters.",
            trimmed
        ));
    }

    Ok(AuthorPattern {
        raw_display: trimmed.to_string(),
        tokens,
    })
}

fn author_token_matches(
    q_tok: &str,
    c_tok: &str,
    is_final_surname_query_tok: bool,
    allow_query_initial_expansion: bool,
    allow_candidate_initial_expansion: bool,
) -> bool {
    if q_tok.contains('*') {
        return wildcard_match(q_tok, c_tok);
    }
    // Symmetric given/middle initial matching:
    // - Query initial "j" in "J Doe" matches candidate "j" or "jane" (without falsely expanding
    //   first-initial `q[0]` onto surname particles/parts like "van" in "Emma van Dijk").
    // - Query full name "jane" in "Jane Doe" matches abbreviated feed initial "j" in "J. Doe"
    //   while never skipping a candidate's first name to falsely expand a middle initial
    //   ("Marie Doe" != "Jane M. Doe").
    if !is_final_surname_query_tok {
        if allow_query_initial_expansion && q_tok.chars().count() == 1 {
            return c_tok.starts_with(q_tok);
        }
        if allow_candidate_initial_expansion && c_tok.chars().count() == 1 {
            return q_tok.starts_with(c_tok);
        }
    }
    q_tok == c_tok
}

pub fn author_pattern_matches_candidate(
    pattern: &AuthorPattern,
    candidate: &ParsedCandidateAuthor,
) -> bool {
    let q = &pattern.tokens;
    let c = &candidate.tokens;
    if q.is_empty() || c.is_empty() {
        return false;
    }

    // Single-token query (e.g. "Doe", "Muller", "Ross*"): match any name token (especially surname)
    if q.len() == 1 {
        let qt = &q[0];
        return c.iter().any(|ct| wildcard_match(qt, &ct.text));
    }

    if q.len() > c.len() {
        return false;
    }

    let has_given_tokens = c.iter().any(|ct| !ct.is_surname_part);

    // Multi-token query `q[0..m]`:
    // Must match an ordered subsequence of `c[0..n]` such that the final query token `q[m-1]`
    // lands on a surname token (`c[idx].is_surname_part == true`)!
    fn match_subseq(
        q: &[String],
        c: &[CandidateNameToken],
        has_given_tokens: bool,
        qi: usize,
        ci: usize,
    ) -> bool {
        if qi == q.len() {
            return true;
        }
        let remaining_q = q.len() - qi;
        if c.len().saturating_sub(ci) < remaining_q {
            return false;
        }
        let is_last_q = qi + 1 == q.len();
        for idx in ci..c.len() {
            if is_last_q && !c[idx].is_surname_part {
                continue;
            }
            let allow_q_init = qi > 0 || !has_given_tokens || !c[idx].is_surname_part;
            let allow_cand_init = (qi > 0 || idx == 0) && !c[idx].is_surname_part;
            if author_token_matches(
                &q[qi],
                &c[idx].text,
                is_last_q,
                allow_q_init,
                allow_cand_init,
            ) && match_subseq(q, c, has_given_tokens, qi + 1, idx + 1)
            {
                return true;
            }
        }
        false
    }

    match_subseq(q, c, has_given_tokens, 0, 0)
}

fn lex_author_query(query_str: &str) -> Result<Vec<BoolToken<String>>, String> {
    let normalized_quotes: String = query_str
        .chars()
        .map(|c| match c {
            '“' | '”' | '„' | '‟' => '"',
            other => other,
        })
        .collect();
    let chars: Vec<char> = normalized_quotes.chars().collect();
    let n = chars.len();
    let mut i = 0usize;
    let mut out: Vec<BoolToken<String>> = Vec::new();
    let mut current_name_words: Vec<String> = Vec::new();

    let flush_name = |words: &mut Vec<String>, out_vec: &mut Vec<BoolToken<String>>| {
        if !words.is_empty() {
            out_vec.push(BoolToken::Leaf(words.join(" ")));
            words.clear();
        }
    };

    while i < n {
        let ch = chars[i];
        // Semicolons or newlines act as explicit OR separators between authors
        if ch == ';' || ch == '\n' {
            flush_name(&mut current_name_words, &mut out);
            if matches!(
                out.last(),
                Some(BoolToken::Leaf(_)) | Some(BoolToken::RParen)
            ) {
                out.push(BoolToken::Or);
            }
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '(' {
            flush_name(&mut current_name_words, &mut out);
            out.push(BoolToken::LParen);
            i += 1;
            continue;
        }
        if ch == ')' {
            flush_name(&mut current_name_words, &mut out);
            out.push(BoolToken::RParen);
            i += 1;
            continue;
        }
        if ch == '"' {
            flush_name(&mut current_name_words, &mut out);
            i += 1;
            let start = i;
            while i < n && chars[i] != '"' {
                i += 1;
            }
            if i >= n {
                return Err("Unclosed quotation mark '\"' in author query.".to_string());
            }
            let inner: String = chars[start..i].iter().collect();
            if inner.trim().is_empty() {
                return Err("Empty quoted author '\"\"' is not allowed.".to_string());
            }
            out.push(BoolToken::Leaf(inner));
            i += 1;
            continue;
        }
        if ch == '&' && i + 1 < n && chars[i + 1] == '&' {
            flush_name(&mut current_name_words, &mut out);
            out.push(BoolToken::And);
            i += 2;
            continue;
        }
        if ch == '|' && i + 1 < n && chars[i + 1] == '|' {
            flush_name(&mut current_name_words, &mut out);
            out.push(BoolToken::Or);
            i += 2;
            continue;
        }

        let start = i;
        while i < n
            && !chars[i].is_whitespace()
            && !matches!(chars[i], '(' | ')' | '"' | ';' | '\n')
        {
            if (chars[i] == '&' && i + 1 < n && chars[i + 1] == '&')
                || (chars[i] == '|' && i + 1 < n && chars[i + 1] == '|')
            {
                break;
            }
            i += 1;
        }
        let word: String = chars[start..i].iter().collect();
        let has_left_operand = !current_name_words.is_empty()
            || matches!(
                out.last(),
                Some(BoolToken::Leaf(_)) | Some(BoolToken::RParen)
            );
        match word.to_ascii_lowercase().as_str() {
            "and" => {
                flush_name(&mut current_name_words, &mut out);
                out.push(BoolToken::And);
            }
            "or" if has_left_operand || word != "Or" => {
                flush_name(&mut current_name_words, &mut out);
                out.push(BoolToken::Or);
            }
            "not" => {
                flush_name(&mut current_name_words, &mut out);
                out.push(BoolToken::Not);
            }
            _ => {
                current_name_words.push(word);
            }
        }
    }

    flush_name(&mut current_name_words, &mut out);
    // Strip trailing semicolon-generated OR if someone ended with `;`
    if matches!(out.last(), Some(BoolToken::Or)) && query_str.trim_end().ends_with(';') {
        out.pop();
    }
    Ok(out)
}

pub fn parse_author_query(raw_query: &str) -> Result<TextExpr<AuthorPattern>, String> {
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        return Err("Author query cannot be empty.".to_string());
    }
    let lexed = lex_author_query(trimmed)?;
    parse_bool_tokens(lexed, |raw_clause| build_author_pattern(&raw_clause))
}

pub fn validate_author_query(raw_query: &str) -> Result<(), String> {
    parse_author_query(raw_query).map(|_| ())
}

#[derive(Debug, Clone)]
pub struct AuthorEvalOutcome {
    pub matched: bool,
    pub matched_authors: Vec<String>,
}

fn infer_two_word_upper_hint(split_authors: &[String]) -> TwoWordUpperHint {
    let mut saw_long_upper_surname = false;
    let mut saw_unambiguous_pubmed = false;

    for s in split_authors {
        if s.contains(',') {
            continue;
        }
        let ws: Vec<&str> = s.split_whitespace().collect();
        if ws.len() != 2 || !ws[0].chars().any(|c| c.is_lowercase()) {
            continue;
        }
        let second_letters: String = ws[1].chars().filter(|c| c.is_alphabetic()).collect();
        if second_letters.is_empty() || !second_letters.chars().all(|c| c.is_uppercase()) {
            continue;
        }
        let n = second_letters.chars().count();
        if ws[1].contains('.') || n == 1 {
            saw_unambiguous_pubmed = true;
        } else if n >= 4 {
            saw_long_upper_surname = true;
        }
    }

    if saw_long_upper_surname && !saw_unambiguous_pubmed {
        TwoWordUpperHint::GivenUpperSurname
    } else if saw_unambiguous_pubmed && !saw_long_upper_surname {
        TwoWordUpperHint::PubMedInitials
    } else {
        TwoWordUpperHint::Auto
    }
}

pub fn evaluate_author_query(
    expr: &TextExpr<AuthorPattern>,
    authors_raw: &str,
) -> AuthorEvalOutcome {
    let split = split_author_list(authors_raw);
    let hint = infer_two_word_upper_hint(&split);
    let candidates: Vec<ParsedCandidateAuthor> = split
        .iter()
        .flat_map(|s| parse_candidate_author_variants(s, hint))
        .collect();

    let mut matched_authors: Vec<String> = Vec::new();
    let matched = expr.evaluate_with_polarity(false, &mut |pat, negated| {
        let mut found = false;
        for cand in &candidates {
            if author_pattern_matches_candidate(pat, cand) {
                found = true;
                if !negated && !matched_authors.contains(&cand.raw) && matched_authors.len() < 4 {
                    matched_authors.push(cand.raw.clone());
                }
            }
        }
        found
    });

    if !matched {
        return AuthorEvalOutcome {
            matched: false,
            matched_authors: Vec::new(),
        };
    }
    AuthorEvalOutcome {
        matched: true,
        matched_authors,
    }
}

// ============================================================================
// 3. Entry-Level Evaluation & Single-Query Tester Output
// ============================================================================

pub fn validate_text_query_by_type(query_type: &str, instructions: &str) -> Result<(), String> {
    match query_type {
        QUERY_TYPE_TEXT_AUTHOR => validate_author_query(instructions),
        QUERY_TYPE_TEXT_TITLE_ABSTRACT => validate_title_abstract_query(instructions),
        other => Err(format!("Unsupported text query type: {other}")),
    }
}

pub fn evaluate_text_query_on_entry(entry: &Value, query: &Value) -> Result<Value, String> {
    let qtype = query
        .get("query_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let qname = query
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Text Query")
        .to_string();
    let qweight = query.get("weight").and_then(|v| v.as_f64()).unwrap_or(1.0);
    let qinstructions = query
        .get("instructions")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let criteria = query.get("criteria").cloned().unwrap_or_else(|| json!({}));

    let (is_match, raw_outcome_text, raw_response) = match qtype {
        QUERY_TYPE_TEXT_AUTHOR => {
            let expr = parse_author_query(&qinstructions)?;
            let authors_str = entry.get("authors").and_then(|v| v.as_str()).unwrap_or("");
            let out = evaluate_author_query(&expr, authors_str);
            let text = if out.matched {
                if out.matched_authors.is_empty() {
                    "Match (Author)".to_string()
                } else {
                    format!("Match — {}", out.matched_authors.join(", "))
                }
            } else {
                "No match".to_string()
            };
            (
                out.matched,
                text,
                json!({
                    "type": QUERY_TYPE_TEXT_AUTHOR,
                    "matched": out.matched,
                    "matched_authors": out.matched_authors,
                }),
            )
        }
        QUERY_TYPE_TEXT_TITLE_ABSTRACT => {
            let expr = parse_title_abstract_query(&qinstructions)?;
            let title_str = entry.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let summary_str = entry.get("summary").and_then(|v| v.as_str()).unwrap_or("");
            let out = evaluate_title_abstract_query(&expr, title_str, summary_str);
            let where_label = match (out.matched_in_title, out.matched_in_abstract) {
                (true, true) => "Title & Abstract",
                (true, false) => "Title",
                (false, true) => "Abstract",
                (false, false) => "Rule",
            };
            let text = if out.matched {
                if out.matched_terms.is_empty() {
                    format!("Match ({where_label})")
                } else {
                    format!("Match ({where_label}: {})", out.matched_terms.join(", "))
                }
            } else {
                "No match".to_string()
            };
            (
                out.matched,
                text,
                json!({
                    "type": QUERY_TYPE_TEXT_TITLE_ABSTRACT,
                    "matched": out.matched,
                    "matched_in_title": out.matched_in_title,
                    "matched_in_abstract": out.matched_in_abstract,
                    "matched_terms": out.matched_terms,
                }),
            )
        }
        other => return Err(format!("Unsupported text query type: {other}")),
    };

    let norm_score = if is_match { 1.0 } else { 0.0 };
    let weighted_val = round4(qweight * norm_score);

    let query_snapshot = json!({
        "id": query.get("id").cloned().unwrap_or(Value::Null),
        "name": qname,
        "query_type": qtype,
        "weight": qweight,
        "instructions": qinstructions,
        "criteria": criteria,
    });

    Ok(json!({
        "query_name_snapshot": qname,
        "query_type_snapshot": qtype,
        "weight_snapshot": qweight,
        "normalized_score": norm_score,
        "weighted_score_snapshot": weighted_val,
        "confidence": 1.0,
        "raw_outcome_text": raw_outcome_text,
        "display_value": raw_outcome_text,
        "query_snapshot": query_snapshot,
        "raw_response": raw_response,
    }))
}

pub fn test_single_text_query(entry: &Value, query: &Value) -> Result<Value, String> {
    let eval = evaluate_text_query_on_entry(entry, query)?;
    let qtype = query
        .get("query_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let weight = query.get("weight").and_then(|v| v.as_f64()).unwrap_or(1.0);
    let norm_score = eval
        .get("normalized_score")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let weighted_contrib = round4(weight * norm_score);

    Ok(json!({
        "provider_id": "local-text",
        "provider_name": "Local Text Matcher (No AI Call)",
        "api_url": "local://text-matcher",
        "wire_format": "local_text",
        "model": "deterministic-boolean-matcher",
        "query_name": query.get("name").and_then(|v| v.as_str()).unwrap_or("Text Query"),
        "query_type": qtype,
        "weight": weight,
        "normalized_score": norm_score,
        "weighted_contribution": weighted_contrib,
        "display_value": eval.get("display_value").cloned().unwrap_or(Value::Null),
        "raw_response": eval.get("raw_response").cloned().unwrap_or(Value::Null),
        "request_preview": {
            "engine": "local_text_matcher",
            "query_type": qtype,
            "expression": query.get("instructions").cloned().unwrap_or(Value::Null),
            "evaluated_fields": if qtype == QUERY_TYPE_TEXT_AUTHOR {
                json!({
                    "authors": entry.get("authors").and_then(|v| v.as_str()).unwrap_or("")
                })
            } else {
                json!({
                    "title": entry.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                    "abstract": entry.get("summary").and_then(|v| v.as_str()).unwrap_or("")
                })
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diacritic_folding_nfc_and_nfd() {
        assert_eq!(fold_diacritics_lower("Müller"), "muller");
        assert_eq!(fold_diacritics_lower("Mu\u{0308}ller"), "muller");
        assert_eq!(fold_diacritics_lower("Muller"), "muller");
        assert_eq!(fold_diacritics_lower("Éva Kovács"), "eva kovacs");
        assert_eq!(
            fold_diacritics_lower("E\u{0301}va Kova\u{0301}cs"),
            "eva kovacs"
        );
        assert_eq!(fold_diacritics_lower("Łucja Nowak"), "lucja nowak");
        assert_eq!(fold_diacritics_lower("Freja Sørensen"), "freja sorensen");
        assert_eq!(fold_diacritics_lower("Klara Weiß"), "klara weiss");
        assert_eq!(fold_diacritics_lower("Otto Müller"), "otto muller");
    }

    #[test]
    fn test_author_matching_variants_and_cross_author_isolation() {
        let authors =
            "Claire Martin, Jane M. Doe, Sofia Müller, Lucía García-López, Sarah O’Connor";

        for matching in [
            "Doe",
            "J Doe",
            "J. Doe",
            "J.M. Doe",
            "Jane Doe",
            "Jane M Doe",
            "Doe, J.",
            "Doe, Jane",
            "Sofia Muller",
            "S Muller",
            "Sofia Müller",
            "Muller",
            "Garcia-Lopez",
            "L Garcia-Lopez",
            "L Garcia",
            "L Lopez",
            "O'Connor",
            "Oconnor",
            "S O'Connor",
            "C Martin AND J Doe",
            "Nonexistent Author OR Sofia Muller",
            "J Doe AND NOT Nonexistent",
        ] {
            let expr = parse_author_query(matching).expect(matching);
            let res = evaluate_author_query(&expr, authors);
            assert!(res.matched, "Expected '{matching}' to match '{authors}'");
        }

        for non_matching in [
            "C Doe",      // Must NOT mix Claire's 'C' with Jane Doe's 'Doe'!
            "L Doe",      // Must NOT mix Lucía's 'L' with Doe!
            "Julia Doe",  // Different first name
            "Jane Marie", // Middle name is not surname (when surname is Doe)
            "Martin AND Nonexistent",
            "J Doe AND NOT Sofia Muller",
        ] {
            let expr = parse_author_query(non_matching).expect(non_matching);
            let res = evaluate_author_query(&expr, authors);
            assert!(
                !res.matched,
                "Expected '{non_matching}' NOT to match '{authors}'"
            );
        }

        // PubMed initials format ("Doe JM, Müller S") and semicolon format ("Doe, Jane; Müller, Sofia")
        let pubmed_authors = "Doe JM, Müller S";
        assert!(
            evaluate_author_query(&parse_author_query("J Doe").unwrap(), pubmed_authors).matched
        );
        assert!(
            evaluate_author_query(&parse_author_query("J.M. Doe").unwrap(), pubmed_authors).matched
        );
        assert!(
            evaluate_author_query(&parse_author_query("S Muller").unwrap(), pubmed_authors).matched
        );

        let semi_authors = "Doe, Jane; Müller, Sofia";
        assert!(
            evaluate_author_query(&parse_author_query("Jane Doe").unwrap(), semi_authors).matched
        );
        assert!(
            evaluate_author_query(&parse_author_query("Sofia Muller").unwrap(), semi_authors)
                .matched
        );

        // Quoted author whose given name collides with boolean keyword ("Or Levy")
        let levy_authors = "Or Levy, Mario Rossi";
        assert!(
            evaluate_author_query(&parse_author_query("\"Or Levy\"").unwrap(), levy_authors)
                .matched
        );
    }

    #[test]
    fn test_title_abstract_wildcards_phrases_hyphens_and_booleans() {
        let title = "Spike-Timing-Dependent Plasticity in Cortical Neurons";
        let summary = "We analyze naïve attractor dynamics in Müller’s recurrent network without fMRI recordings.";

        for matching in [
            "neur*",
            "neur* AND plasticity",
            "spik* plasticity",
            "\"spike timing\"",
            "spike-timing",
            "\"cortical neur*\"",
            "naive AND muller*",
            "(primate* OR cortical) AND attractor*",
            "neur* AND NOT eeg",
            "neur* -eeg",
        ] {
            let expr = parse_title_abstract_query(matching).expect(matching);
            let res = evaluate_title_abstract_query(&expr, title, summary);
            assert!(res.matched, "Expected '{matching}' to match");
        }

        for non_matching in [
            "neur* AND NOT fmri", // summary mentions "fMRI"
            "\"neurons we\"",     // must NOT bridge across title -> abstract boundary!
            "aneurysm",
            "primate* AND macaque*",
        ] {
            let expr = parse_title_abstract_query(non_matching).expect(non_matching);
            let res = evaluate_title_abstract_query(&expr, title, summary);
            assert!(!res.matched, "Expected '{non_matching}' NOT to match");
        }

        // Prefix wildcard `neur*` must NOT match internal substring `aneurysm`
        let med_expr = parse_title_abstract_query("neur*").unwrap();
        assert!(
            !evaluate_title_abstract_query(
                &med_expr,
                "Cerebral Aneurysm Repair",
                "Vascular surgery."
            )
            .matched
        );

        // Syntax validation catches errors cleanly
        assert!(validate_title_abstract_query("").is_err());
        assert!(validate_title_abstract_query("*").is_err());
        assert!(validate_title_abstract_query("(neur* OR synap*").is_err());
        assert!(validate_title_abstract_query("neur* AND").is_err());
        assert!(validate_title_abstract_query("\"unclosed phrase").is_err());

        // Negated leaves in `NOT fmri OR neur*` must NOT pollute `matched_terms`
        let pol_expr = parse_title_abstract_query("NOT fmri OR neur*").unwrap();
        let pol_out = evaluate_title_abstract_query(
            &pol_expr,
            "Cortical Neurons in Action",
            "Recorded simultaneously with fMRI.",
        );
        assert!(pol_out.matched);
        assert_eq!(pol_out.matched_terms, vec!["neurons".to_string()]);
        assert!(pol_out.matched_in_title);
        assert!(!pol_out.matched_in_abstract);
    }

    #[test]
    fn test_author_nobility_particles_symmetric_initials_and_comma_guard() {
        let authors = "van Dijk, E. C. W., de Vries, L., Doe, J.";
        for q in [
            "van Dijk",
            "E van Dijk",
            "Emma van Dijk",
            "de Vries",
            "Laura de Vries",
            "Jane Doe",
            "J Doe",
            "Doe",
        ] {
            let expr = parse_author_query(q).expect(q);
            assert!(
                evaluate_author_query(&expr, authors).matched,
                "Expected '{q}' to match '{authors}'"
            );
        }

        // Full given name "Jane Doe" still rejects full given name "Julia Doe" and wrong initial "C. Doe"
        let expr_jane = parse_author_query("Jane Doe").unwrap();
        assert!(!evaluate_author_query(&expr_jane, "Julia Doe").matched);
        assert!(!evaluate_author_query(&expr_jane, "C. Doe").matched);

        // Comma between two full names gives a helpful validation error instead of a broken 4-token author
        assert!(validate_author_query("Jane Doe, Sofia Muller").is_err());

        // Negated author in `NOT C Doe OR J Doe` does not pollute `matched_authors`
        let pol_auth = parse_author_query("(NOT C Doe) OR J Doe").unwrap();
        let pol_res = evaluate_author_query(&pol_auth, "C. Doe, J. Doe");
        assert!(pol_res.matched);
        assert_eq!(pol_res.matched_authors, vec!["J. Doe".to_string()]);
    }

    #[test]
    fn test_last_first_authors_joined_by_and_ampersand_and_mixed_citations() {
        for raw_authors in [
            "Doe, Jane and Müller, Sofia",
            "Doe, Jane & Müller, Sofia",
            "Doe, Jane, and Müller, Sofia",
            "Doe, Jane, & Müller, Sofia",
            "Doe, Jane &amp; Müller, Sofia",
            "Doe, Jane M. and van Dijk, Emma C. W. and Müller, Sofia",
            "Doe, Jane Marie and Müller, Sofia",
            "Doe, Jane, Müller, Sofia",
            "Doe, Jane, Claire Martin, and Sofia Müller",
            "Doe, Jane, Jr. and Müller, Sofia",
        ] {
            for matching in ["Jane Doe", "J Doe", "Doe", "Sofia Muller", "S Muller"] {
                let expr = parse_author_query(matching).expect(matching);
                let out = evaluate_author_query(&expr, raw_authors);
                assert!(
                    out.matched,
                    "Expected '{matching}' to match '{raw_authors}' (split={:?})",
                    split_author_list(raw_authors)
                );
            }

            // Must NOT mix given name from one author with surname of another
            for non_matching in ["Jane Muller", "Sofia Doe", "Julia Doe"] {
                let expr = parse_author_query(non_matching).expect(non_matching);
                let out = evaluate_author_query(&expr, raw_authors);
                assert!(
                    !out.matched,
                    "Expected '{non_matching}' NOT to match '{raw_authors}' (split={:?})",
                    split_author_list(raw_authors)
                );
            }
        }

        // Group/consortium prefix before `First Last` must not merge into a bogus surname
        let group_authors = "Consortium, Jane Doe, Sofia Müller";
        assert!(
            evaluate_author_query(&parse_author_query("Jane Doe").unwrap(), group_authors).matched
        );
        assert!(
            !evaluate_author_query(
                &parse_author_query("Jane Consortium").unwrap(),
                group_authors
            )
            .matched
        );

        // Names containing "and" as a substring (e.g. Miranda Sanders, Amanda Holland) stay intact
        let substring_and = "Miranda Sanders and Amanda Holland";
        assert_eq!(
            split_author_list(substring_and),
            vec!["Miranda Sanders".to_string(), "Amanda Holland".to_string()]
        );
    }

    #[test]
    fn test_particle_given_names_affiliations_linewraps_allcaps_and_given_upper_surname() {
        // 1. Given names matching particle words ("Di Zhang, Jane Doe", "Le Wang, Sofia Müller", "Al Smith, Jane Doe")
        //    must NOT merge into a chimeric single author!
        for pair in [
            "Di Zhang, Jane Doe",
            "Le Wang, Jane Doe",
            "Al Smith, Jane Doe",
            "La Chen, Jane Doe",
        ] {
            assert!(
                evaluate_author_query(&parse_author_query("Jane Doe").unwrap(), pair).matched,
                "Expected 'Jane Doe' to match '{pair}' (split={:?})",
                split_author_list(pair)
            );
            assert!(
                !evaluate_author_query(&parse_author_query("Jane Zhang").unwrap(), pair).matched,
                "Expected 'Jane Zhang' NOT to match '{pair}'"
            );
        }

        // 2. Multi-line XML line-wrapped comma/semicolon lists must still split commas cleanly
        let wrapped = "Jane Doe, Claire Martin,\nSofia Müller";
        assert!(
            evaluate_author_query(&parse_author_query("Claire Martin").unwrap(), wrapped).matched
        );
        assert!(
            evaluate_author_query(&parse_author_query("Sofia Muller").unwrap(), wrapped).matched
        );
        assert!(
            !evaluate_author_query(&parse_author_query("Claire Doe").unwrap(), wrapped).matched
        );

        let wrapped_last_first = "Doe,\nJane and Müller,\nSofia";
        assert!(
            evaluate_author_query(&parse_author_query("Jane Doe").unwrap(), wrapped_last_first)
                .matched
        );

        let newline_delimited = "Doe, Jane\nMüller, Sofia";
        assert!(
            evaluate_author_query(&parse_author_query("Jane Doe").unwrap(), newline_delimited)
                .matched
        );
        assert!(
            evaluate_author_query(
                &parse_author_query("Sofia Muller").unwrap(),
                newline_delimited
            )
            .matched
        );

        // 3. 3+ authors in `Last, First Middle` order without `and` between every pair
        for multi_given_list in [
            "Doe, Jane Marie, Müller, Sofia",
            "Doe, Jane Marie, Martin, Claire, and Müller, Sofia",
            "García-López, Lucía Carmen, Müller, Sofia",
        ] {
            assert!(
                evaluate_author_query(
                    &parse_author_query("Jane Doe OR Lucia Garcia-Lopez").unwrap(),
                    multi_given_list
                )
                .matched,
                "Failed on '{multi_given_list}' (split={:?})",
                split_author_list(multi_given_list)
            );
            assert!(
                evaluate_author_query(
                    &parse_author_query("Sofia Muller").unwrap(),
                    multi_given_list
                )
                .matched
            );
        }

        // 4. ALL-CAPS short surnames ("LI, MEI and WANG, JING"), single-letter surnames ("O, Jin"),
        //    and European `Given SURNAME` capitalization ("Mei LI, Elena ROSSI")
        let all_caps = "LI, MEI and WANG, JING";
        assert!(evaluate_author_query(&parse_author_query("Mei Li").unwrap(), all_caps).matched);
        assert!(evaluate_author_query(&parse_author_query("M Li").unwrap(), all_caps).matched);
        assert!(!evaluate_author_query(&parse_author_query("Mei Wang").unwrap(), all_caps).matched);

        let single_letter_surname = "O, Jin and Doe, Jane";
        assert!(
            evaluate_author_query(&parse_author_query("Jin O").unwrap(), single_letter_surname)
                .matched
        );
        assert!(
            evaluate_author_query(
                &parse_author_query("Jane Doe").unwrap(),
                single_letter_surname
            )
            .matched
        );

        let euro_caps = "Mei LI, Elena ROSSI";
        assert!(evaluate_author_query(&parse_author_query("Mei Li").unwrap(), euro_caps).matched);
        assert!(
            evaluate_author_query(&parse_author_query("Elena Rossi").unwrap(), euro_caps).matched
        );
        assert!(!evaluate_author_query(&parse_author_query("L Mei").unwrap(), euro_caps).matched);

        // 5. RSS 2.0 `email (Name)`, arXiv `(Institution, City)` affiliations, `[1,2]` brackets,
        //    superscript/trailing footnote digits, and leading `By ` prefix
        for rss_authors in [
            "Jane Doe (Dept. of Biology, State University), Sofia Müller (City Institute)",
            "Doe, Jane (1, 2) and Müller, Sofia (2)",
            "Jane Doe [1, 2], Sofia Müller [2]",
            "jdoe@example.edu (Jane Doe), smuller@example.org (Sofia Müller)",
            "Jane Doe1,2, Sofia Müller2",
            "Jane Doe¹,², Sofia Müller²",
            "By J. Doe and Sofia Müller",
        ] {
            assert!(
                evaluate_author_query(&parse_author_query("Jane Doe").unwrap(), rss_authors)
                    .matched,
                "Expected 'Jane Doe' to match '{rss_authors}' (split={:?})",
                split_author_list(rss_authors)
            );
            assert!(
                evaluate_author_query(&parse_author_query("Sofia Muller").unwrap(), rss_authors)
                    .matched,
                "Expected 'Sofia Muller' to match '{rss_authors}'"
            );
            assert!(
                !evaluate_author_query(
                    &parse_author_query("Jane University").unwrap(),
                    rss_authors
                )
                .matched
            );
            assert!(
                !evaluate_author_query(&parse_author_query("B Doe").unwrap(), rss_authors).matched
            );
        }

        // 6. First-initial query must NOT falsely expand onto surname particles/parts
        for nob_authors in ["Emma van Dijk", "van Dijk, Emma"] {
            assert!(
                evaluate_author_query(&parse_author_query("E van Dijk").unwrap(), nob_authors)
                    .matched
            );
            assert!(
                !evaluate_author_query(&parse_author_query("V Dijk").unwrap(), nob_authors).matched,
                "Expected 'V Dijk' NOT to match '{nob_authors}'"
            );
        }
        assert!(
            !evaluate_author_query(
                &parse_author_query("G Lopez").unwrap(),
                "García-López, Lucía"
            )
            .matched
        );
        assert!(
            evaluate_author_query(
                &parse_author_query("Lucia G Lopez").unwrap(),
                "García-López, Lucía"
            )
            .matched
        );
    }
}
