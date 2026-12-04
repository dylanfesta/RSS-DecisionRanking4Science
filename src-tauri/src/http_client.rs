use crate::skills_provisioner::expand_tilde;
use base64::Engine as _;
use std::collections::HashSet;
use std::ffi::OsString;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

const CA_FILE_ENV_VARS: &[&str] = &[
    "RSS_DR4S_CA_BUNDLE",
    "SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
    "HTTPS_CA_BUNDLE",
    "HTTP_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "NIX_SSL_CERT_FILE",
    "PIP_CERT",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
    "npm_config_cafile",
];

const CA_DIR_ENV_VARS: &[&str] = &["RSS_DR4S_CA_PATH", "SSL_CERT_DIR", "GIT_SSL_CAPATH"];

const SYSTEM_CA_BUNDLE_PATHS: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs/ca-bundle.crt",
    "/usr/local/etc/openssl/cert.pem",
    "/opt/homebrew/etc/openssl@3/cert.pem",
];

const LOOPBACK_NO_PROXY_LIST: &str = "127.0.0.1,127.0.0.0/8,localhost,.localhost,::1,[::1]";
const MAX_CA_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CA_DIR_FILES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyEnvSnapshot {
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub all_proxy: Option<String>,
    pub no_proxy: Option<String>,
}

impl ProxyEnvSnapshot {
    pub fn from_env() -> Self {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn from_lookup<F>(mut get_var: F) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let cgi_mode = get_var("REQUEST_METHOD").is_some();
        let http_keys: &[&str] = if cgi_mode {
            &["http_proxy"]
        } else {
            &["http_proxy", "HTTP_PROXY"]
        };
        let http_proxy = first_valid_proxy(http_keys, &mut get_var);
        let https_proxy = first_valid_proxy(&["https_proxy", "HTTPS_PROXY"], &mut get_var);
        let all_proxy = first_valid_proxy(&["all_proxy", "ALL_PROXY"], &mut get_var);
        let no_proxy = first_non_empty(&["no_proxy", "NO_PROXY"], &mut get_var);

        Self {
            http_proxy,
            https_proxy,
            all_proxy,
            no_proxy,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    len: Option<u64>,
    modified: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaEnvFingerprint {
    env_vars: Vec<(&'static str, Option<OsString>)>,
    referenced_stamps: Vec<FileStamp>,
}

impl CaEnvFingerprint {
    pub fn from_env() -> Self {
        let mut env_vars = Vec::with_capacity(CA_FILE_ENV_VARS.len() + CA_DIR_ENV_VARS.len());
        let mut referenced_stamps = Vec::new();

        for &var in CA_FILE_ENV_VARS {
            let val = std::env::var_os(var);
            if let Some(ref os_val) = val {
                for p in resolve_ca_file_var_paths(&os_val.to_string_lossy()) {
                    referenced_stamps.push(stamp_for_path(&p));
                }
            }
            env_vars.push((var, val));
        }

        for &var in CA_DIR_ENV_VARS {
            let val = std::env::var_os(var);
            if let Some(ref os_val) = val {
                for p in std::env::split_paths(os_val) {
                    if !p.as_os_str().is_empty() {
                        let expanded = expand_tilde(&p.to_string_lossy());
                        referenced_stamps.push(stamp_for_path(&expanded));
                    }
                }
            }
            env_vars.push((var, val));
        }

        // Allow tests to disable implicit OS/curlrc bundle loading so custom-CA rejection can be verified deterministically
        let skip_sys = std::env::var_os("RSS_DR4S_SKIP_SYSTEM_CA_BUNDLE");
        let skip_sys_bool = skip_sys
            .as_ref()
            .map(|v| {
                let s = v.to_string_lossy();
                s == "1" || s.eq_ignore_ascii_case("true")
            })
            .unwrap_or(false);
        env_vars.push(("RSS_DR4S_SKIP_SYSTEM_CA_BUNDLE", skip_sys));

        let curl_home = std::env::var_os("CURL_HOME");
        if !skip_sys_bool {
            for rc in curlrc_candidate_paths() {
                if rc.is_file() {
                    referenced_stamps.push(stamp_for_path(&rc));
                    for p in parse_curlrc_ca_files(&rc) {
                        referenced_stamps.push(stamp_for_path(&p));
                    }
                    for d in parse_curlrc_ca_dirs(&rc) {
                        referenced_stamps.push(stamp_for_path(&d));
                    }
                }
            }
            for &sys_str in SYSTEM_CA_BUNDLE_PATHS {
                let sp = Path::new(sys_str);
                if sp.is_file() {
                    referenced_stamps.push(stamp_for_path(sp));
                    break;
                }
            }
        }
        env_vars.push(("CURL_HOME", curl_home));

        Self {
            env_vars,
            referenced_stamps,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkEnvFingerprint {
    proxy: ProxyEnvSnapshot,
    ca: CaEnvFingerprint,
}

impl NetworkEnvFingerprint {
    pub fn from_env() -> Self {
        Self {
            proxy: ProxyEnvSnapshot::from_env(),
            ca: CaEnvFingerprint::from_env(),
        }
    }
}

fn stamp_for_path(path: &Path) -> FileStamp {
    match std::fs::metadata(path) {
        Ok(meta) => FileStamp {
            path: path.to_path_buf(),
            len: Some(meta.len()),
            modified: meta.modified().ok(),
        },
        Err(_) => FileStamp {
            path: path.to_path_buf(),
            len: None,
            modified: None,
        },
    }
}

fn first_non_empty<F>(keys: &[&str], get_var: &mut F) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    for &k in keys {
        if let Some(val) = get_var(k) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn first_valid_proxy<F>(keys: &[&str], get_var: &mut F) -> Option<String>
where
    F: FnMut(&str) -> Option<String>,
{
    for &k in keys {
        if let Some(val) = get_var(k) {
            if let Some(clean) = sanitize_http_proxy_url(&val) {
                return Some(clean);
            }
        }
    }
    None
}

/// Normalizes and validates an HTTP/HTTPS proxy URL string.
/// Scheme-less `host:port` values default to `http://host:port` (matching curl/reqwest).
/// Unsupported schemes (such as `socks5://` when SOCKS support is not compiled in)
/// or malformed URLs return `None` so they never break outbound requests.
pub fn sanitize_http_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let candidate = if let Some((scheme, _rest)) = trimmed.split_once("://") {
        if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
            trimmed.to_string()
        } else {
            return None;
        }
    } else {
        format!("http://{trimmed}")
    };

    let parsed = reqwest::Url::parse(&candidate).ok()?;
    let host = parsed.host_str()?;
    if host.is_empty() {
        return None;
    }
    Some(candidate)
}

/// Returns `true` if `url` targets a loopback address (`127.0.0.0/8`, `[::1]`, `localhost`, `*.localhost`).
pub fn is_loopback_url(url: &str) -> bool {
    let trimmed = url.trim();
    if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        if let Some(host_raw) = parsed.host_str() {
            let unbracketed = host_raw
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host_raw);
            if let Ok(ip) = unbracketed.parse::<IpAddr>() {
                return ip.is_loopback();
            }
            let lower = unbracketed.to_ascii_lowercase();
            return lower == "localhost" || lower.ends_with(".localhost");
        }
    }

    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://[::1]")
        || lower == "http://localhost"
        || lower == "https://localhost"
        || lower.starts_with("http://localhost:")
        || lower.starts_with("https://localhost:")
        || lower.starts_with("http://localhost/")
        || lower.starts_with("https://localhost/")
}

fn normalize_no_proxy_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn no_proxy_bypasses_all(user_no_proxy: Option<&str>) -> bool {
    user_no_proxy
        .map(|s| normalize_no_proxy_tokens(s).iter().any(|tok| tok == "*"))
        .unwrap_or(false)
}

pub fn build_no_proxy_rule(user_no_proxy: Option<&str>) -> Option<reqwest::NoProxy> {
    if no_proxy_bypasses_all(user_no_proxy) {
        return reqwest::NoProxy::from_string("*");
    }
    let tokens = user_no_proxy
        .map(normalize_no_proxy_tokens)
        .unwrap_or_default();
    if tokens.is_empty() {
        reqwest::NoProxy::from_string(LOOPBACK_NO_PROXY_LIST)
    } else {
        let combined = format!("{},{LOOPBACK_NO_PROXY_LIST}", tokens.join(","));
        reqwest::NoProxy::from_string(&combined)
    }
}

pub fn curlrc_candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(ch) = std::env::var_os("CURL_HOME") {
        let dir = PathBuf::from(ch);
        out.push(dir.join(".curlrc"));
        out.push(dir.join("_curlrc"));
    }
    if let Some(xdg) = dirs::config_dir() {
        out.push(xdg.join("curlrc"));
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".curlrc"));
        out.push(home.join("_curlrc"));
    }
    out
}

pub fn parse_curlrc_directives(content: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let stripped = trimmed.trim_start_matches('-').trim();
        let (key, raw_val) = if let Some((k, v)) = stripped.split_once('=') {
            (k.trim(), v.trim())
        } else if let Some((k, v)) = stripped.split_once(char::is_whitespace) {
            (k.trim(), v.trim())
        } else {
            continue;
        };
        let unquoted = raw_val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                raw_val
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .unwrap_or(raw_val)
            .trim();
        if unquoted.is_empty() {
            continue;
        }
        if key.eq_ignore_ascii_case("cacert") {
            files.push(expand_tilde(unquoted));
        } else if key.eq_ignore_ascii_case("capath") {
            dirs.push(expand_tilde(unquoted));
        }
    }

    (files, dirs)
}

fn parse_curlrc_ca_files(rc_path: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(rc_path)
        .ok()
        .map(|s| parse_curlrc_directives(&s).0)
        .unwrap_or_default()
}

fn parse_curlrc_ca_dirs(rc_path: &Path) -> Vec<PathBuf> {
    std::fs::read_to_string(rc_path)
        .ok()
        .map(|s| parse_curlrc_directives(&s).1)
        .unwrap_or_default()
}

fn resolve_ca_file_var_paths(raw: &str) -> Vec<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let single = expand_tilde(trimmed);
    if single.is_file() {
        return vec![single];
    }
    let mut out = Vec::new();
    for part in std::env::split_paths(trimmed) {
        if !part.as_os_str().is_empty() {
            let expanded = expand_tilde(&part.to_string_lossy());
            out.push(expanded);
        }
    }
    if out.is_empty() {
        out.push(single);
    }
    out
}

fn is_likely_cert_file_name(name: &str) -> bool {
    if let Some((_stem, ext)) = name.rsplit_once('.') {
        if ext.eq_ignore_ascii_case("pem")
            || ext.eq_ignore_ascii_case("crt")
            || ext.eq_ignore_ascii_case("cer")
            || ext.eq_ignore_ascii_case("der")
        {
            return true;
        }
        if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

fn canonical_dedup_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn read_bounded_cert_file(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CA_FILE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn der_sequence_total_len(der: &[u8]) -> Option<usize> {
    if der.len() < 4 || der[0] != 0x30 {
        return None;
    }
    let len_byte = der[1];
    if len_byte & 0x80 == 0 {
        let content_len = len_byte as usize;
        let total = 2usize.checked_add(content_len)?;
        (total <= der.len()).then_some(total)
    } else {
        let num_octets = (len_byte & 0x7f) as usize;
        if num_octets == 0 || num_octets > 4 || der.len() < 2 + num_octets {
            return None;
        }
        let mut content_len = 0usize;
        for &b in &der[2..2 + num_octets] {
            content_len = (content_len << 8) | (b as usize);
        }
        let total = (2 + num_octets).checked_add(content_len)?;
        (total <= der.len()).then_some(total)
    }
}

/// Extracts valid `reqwest::Certificate` entries from PEM bundles (including OpenSSL
/// `TRUSTED CERTIFICATE` blocks with trailing trust auxiliary ASN.1) or single DER files.
/// Scanning individual blocks (including recovery when an earlier block is truncated without
/// an `END` marker) ensures a malformed block or OpenSSL `Bag Attributes` header never poisons
/// valid certificates in a bundle.
pub fn extract_certificates_from_bytes(
    bytes: &[u8],
    seen_raw: &mut HashSet<Vec<u8>>,
    out: &mut Vec<reqwest::Certificate>,
) {
    const PEM_MARKERS: &[(&[u8], &[u8], bool)] = &[
        (
            b"-----BEGIN CERTIFICATE-----",
            b"-----END CERTIFICATE-----",
            false,
        ),
        (
            b"-----BEGIN TRUSTED CERTIFICATE-----",
            b"-----END TRUSTED CERTIFICATE-----",
            true,
        ),
    ];

    let mut found_pem_marker = false;

    for &(begin_marker, end_marker, is_trusted_aux) in PEM_MARKERS {
        let mut cursor = 0usize;
        while cursor < bytes.len() {
            let Some(rel_start) = find_subslice(&bytes[cursor..], begin_marker) else {
                break;
            };
            found_pem_marker = true;
            let block_start = cursor + rel_start;
            let after_begin = block_start + begin_marker.len();
            let Some(rel_end) = find_subslice(&bytes[after_begin..], end_marker) else {
                break;
            };
            if let Some(next_begin_rel) =
                find_subslice(&bytes[after_begin..after_begin + rel_end], begin_marker)
            {
                cursor = after_begin + next_begin_rel;
                continue;
            }
            let inner_b64 = &bytes[after_begin..after_begin + rel_end];
            let block_end = after_begin + rel_end + end_marker.len();
            cursor = block_end;

            if is_trusted_aux {
                let compact: Vec<u8> = inner_b64
                    .iter()
                    .copied()
                    .filter(|b| !b.is_ascii_whitespace())
                    .collect();
                if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&compact) {
                    if let Some(x509_len) = der_sequence_total_len(&decoded) {
                        let x509_der = &decoded[..x509_len];
                        if seen_raw.insert(x509_der.to_vec()) {
                            if let Ok(cert) = reqwest::Certificate::from_der(x509_der) {
                                out.push(cert);
                            }
                        }
                    }
                }
            } else {
                let mut pem_block = Vec::with_capacity((block_end - block_start) + 1);
                pem_block.extend_from_slice(&bytes[block_start..block_end]);
                pem_block.push(b'\n');

                if seen_raw.insert(pem_block.clone()) {
                    if let Ok(certs) = reqwest::Certificate::from_pem_bundle(&pem_block) {
                        out.extend(certs);
                    } else if let Ok(cert) = reqwest::Certificate::from_pem(&pem_block) {
                        out.push(cert);
                    }
                }
            }
        }
    }

    // Binary DER fallback (ASN.1 SEQUENCE tag 0x30) when no PEM markers exist
    if !found_pem_marker && bytes.first() == Some(&0x30) && seen_raw.insert(bytes.to_vec()) {
        if let Ok(cert) = reqwest::Certificate::from_der(bytes) {
            out.push(cert);
        }
    }
}

/// Verifies candidate root certificates against `rustls`'s `RootCertStore` via `reqwest`.
/// Fast path validates the entire batch in one `.build()` call; fallback isolates and
/// drops only individual legacy/malformed certificates that `rustls` rejects.
pub fn validate_rustls_certificates(
    mut candidates: Vec<reqwest::Certificate>,
) -> Vec<reqwest::Certificate> {
    if candidates.is_empty() {
        return candidates;
    }

    let mut batch_probe = reqwest::Client::builder()
        .no_proxy()
        .tls_built_in_root_certs(false);
    for cert in &candidates {
        batch_probe = batch_probe.add_root_certificate(cert.clone());
    }
    if batch_probe.build().is_ok() {
        return candidates;
    }

    candidates.retain(|cert| {
        reqwest::Client::builder()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(cert.clone())
            .build()
            .is_ok()
    });
    candidates
}

pub fn load_certificates_from_paths(
    explicit_files: &[PathBuf],
    explicit_dirs: &[PathBuf],
    system_bundle_candidates: &[&str],
) -> Vec<reqwest::Certificate> {
    let mut visited_non_empty_files: HashSet<PathBuf> = HashSet::new();
    let mut seen_raw: HashSet<Vec<u8>> = HashSet::new();
    let mut certs: Vec<reqwest::Certificate> = Vec::new();

    for file_path in explicit_files {
        let key = canonical_dedup_key(file_path);
        if visited_non_empty_files.contains(&key) {
            continue;
        }
        if let Some(bytes) = read_bounded_cert_file(file_path) {
            let before = certs.len();
            extract_certificates_from_bytes(&bytes, &mut seen_raw, &mut certs);
            if certs.len() > before {
                visited_non_empty_files.insert(key);
            }
        }
    }

    for dir_path in explicit_dirs {
        let Ok(entries) = std::fs::read_dir(dir_path) else {
            continue;
        };
        let mut dir_files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let p = e.path();
                let fname = p.file_name()?.to_str()?;
                if is_likely_cert_file_name(fname) {
                    Some(p)
                } else {
                    None
                }
            })
            .collect();
        dir_files.sort();
        dir_files.truncate(MAX_CA_DIR_FILES);

        for file_path in dir_files {
            let key = canonical_dedup_key(&file_path);
            if visited_non_empty_files.contains(&key) {
                continue;
            }
            if let Some(bytes) = read_bounded_cert_file(&file_path) {
                let before = certs.len();
                extract_certificates_from_bytes(&bytes, &mut seen_raw, &mut certs);
                if certs.len() > before {
                    visited_non_empty_files.insert(key);
                }
            }
        }
    }

    for &sys_path_str in system_bundle_candidates {
        let sys_path = Path::new(sys_path_str);
        if !sys_path.is_file() {
            continue;
        }
        let key = canonical_dedup_key(sys_path);
        if visited_non_empty_files.contains(&key) {
            // Already loaded via an explicit env var pointing to the system bundle
            break;
        }
        if let Some(bytes) = read_bounded_cert_file(sys_path) {
            let before = certs.len();
            extract_certificates_from_bytes(&bytes, &mut seen_raw, &mut certs);
            if certs.len() > before {
                visited_non_empty_files.insert(key);
                break;
            }
        }
    }

    validate_rustls_certificates(certs)
}

type CachedRootCerts = Option<(CaEnvFingerprint, Vec<reqwest::Certificate>)>;

pub fn cached_extra_root_certificates() -> Vec<reqwest::Certificate> {
    static CERT_CACHE: OnceLock<Mutex<CachedRootCerts>> = OnceLock::new();
    let cache_mutex = CERT_CACHE.get_or_init(|| Mutex::new(None));
    let fingerprint = CaEnvFingerprint::from_env();

    if let Ok(guard) = cache_mutex.lock() {
        if let Some((ref cached_fp, ref cached_certs)) = *guard {
            if *cached_fp == fingerprint {
                return cached_certs.clone();
            }
        }
    }

    let mut explicit_files = Vec::new();
    for &var in CA_FILE_ENV_VARS {
        if let Some(os_val) = std::env::var_os(var) {
            explicit_files.extend(resolve_ca_file_var_paths(&os_val.to_string_lossy()));
        }
    }

    let mut explicit_dirs = Vec::new();
    for &var in CA_DIR_ENV_VARS {
        if let Some(os_val) = std::env::var_os(var) {
            for p in std::env::split_paths(&os_val) {
                if !p.as_os_str().is_empty() {
                    explicit_dirs.push(expand_tilde(&p.to_string_lossy()));
                }
            }
        }
    }

    let skip_sys = std::env::var("RSS_DR4S_SKIP_SYSTEM_CA_BUNDLE")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !skip_sys {
        for rc in curlrc_candidate_paths() {
            if rc.is_file() {
                explicit_files.extend(parse_curlrc_ca_files(&rc));
                explicit_dirs.extend(parse_curlrc_ca_dirs(&rc));
            }
        }
    }
    let sys_candidates: &[&str] = if skip_sys {
        &[]
    } else {
        SYSTEM_CA_BUNDLE_PATHS
    };

    let loaded = load_certificates_from_paths(&explicit_files, &explicit_dirs, sys_candidates);

    if let Ok(mut guard) = cache_mutex.lock() {
        *guard = Some((fingerprint, loaded.clone()));
    }
    loaded
}

pub fn configure_http_client_builder_with(
    mut builder: reqwest::ClientBuilder,
    force_no_proxy: bool,
    proxy_snap: &ProxyEnvSnapshot,
    extra_certs: &[reqwest::Certificate],
) -> reqwest::ClientBuilder {
    builder = builder.no_proxy();

    if !force_no_proxy && !no_proxy_bypasses_all(proxy_snap.no_proxy.as_deref()) {
        let no_proxy_rule = build_no_proxy_rule(proxy_snap.no_proxy.as_deref());
        if let Some(ref http_url) = proxy_snap.http_proxy {
            if let Ok(proxy) = reqwest::Proxy::http(http_url) {
                builder = builder.proxy(proxy.no_proxy(no_proxy_rule.clone()));
            }
        }
        if let Some(ref https_url) = proxy_snap.https_proxy {
            if let Ok(proxy) = reqwest::Proxy::https(https_url) {
                builder = builder.proxy(proxy.no_proxy(no_proxy_rule.clone()));
            }
        }
        if let Some(ref all_url) = proxy_snap.all_proxy {
            if let Ok(proxy) = reqwest::Proxy::all(all_url) {
                builder = builder.proxy(proxy.no_proxy(no_proxy_rule));
            }
        }
    }

    for cert in extra_certs {
        builder = builder.add_root_certificate(cert.clone());
    }

    builder
}

/// Applies environment HTTP/HTTPS/ALL proxy rules (with loopback + `NO_PROXY` exclusions)
/// and loads custom + system root CA certificates (`SSL_CERT_FILE`, `CURL_CA_BUNDLE`,
/// `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `SSL_CERT_DIR`, OS trust bundles, etc.)
/// alongside `reqwest`'s built-in `webpki-roots`.
pub fn configure_http_client_builder(
    builder: reqwest::ClientBuilder,
    force_no_proxy: bool,
) -> reqwest::ClientBuilder {
    let proxy_snap = ProxyEnvSnapshot::from_env();
    let extra_certs = cached_extra_root_certificates();
    configure_http_client_builder_with(builder, force_no_proxy, &proxy_snap, &extra_certs)
}

/// Formats a `reqwest::Error` with its full `std::error::Error::source()` cause chain
/// so TLS certificate issues, proxy failures, DNS errors, and connect timeouts are
/// surfaced clearly instead of bare `error sending request for url (...)`.
pub fn format_reqwest_error(err: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut out = err.to_string();
    let mut current = err.source();
    while let Some(cause) = current {
        let cause_str = cause.to_string();
        if !cause_str.is_empty() && !out.contains(&cause_str) {
            out.push_str(": ");
            out.push_str(&cause_str);
        }
        current = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static HTTP_TEST_COUNTER: AtomicUsize = AtomicUsize::new(1);

    fn make_temp_dir(label: &str) -> PathBuf {
        let id = HTTP_TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "rss_dr4s_http_client_test_{}_{}_{}",
            std::process::id(),
            id,
            label
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_is_loopback_url_strict_host_matching() {
        assert!(is_loopback_url("http://127.0.0.1:8765/api/feeds"));
        assert!(is_loopback_url("https://127.0.0.1/rss"));
        assert!(is_loopback_url("http://127.0.0.42:9000/test"));
        assert!(is_loopback_url("http://localhost:11434/v1/decisions"));
        assert!(is_loopback_url("https://LOCALHOST/feed.xml"));
        assert!(is_loopback_url("http://sub.localhost:8080/feed"));
        assert!(is_loopback_url("http://[::1]:8080/rss"));
        assert!(is_loopback_url("https://[::1]/rss"));

        // Must NOT treat domains starting with "localhost." or "127." as loopback
        assert!(!is_loopback_url("https://localhost.university.edu/rss.xml"));
        assert!(!is_loopback_url("http://localhost-mirror.org/feed"));
        assert!(!is_loopback_url("https://127.example.com/rss"));
        assert!(!is_loopback_url("https://rss.arxiv.org/rss/q-bio"));
    }

    #[test]
    fn test_proxy_env_snapshot_precedence_sanitization_and_cgi_guard() {
        let mut map = HashMap::new();
        map.insert("http_proxy", "  127.0.0.1:3128  ");
        map.insert("HTTPS_PROXY", "http://user:pass@127.0.0.1:44911");
        map.insert("all_proxy", "socks5://127.0.0.1:1080"); // unsupported scheme -> skipped
        map.insert("ALL_PROXY", "http://fallback.proxy.local:8080");
        map.insert("NO_PROXY", "internal.lab.org, .university.edu,");

        let snap = ProxyEnvSnapshot::from_lookup(|k| map.get(k).map(|v| (*v).to_string()));
        assert_eq!(snap.http_proxy.as_deref(), Some("http://127.0.0.1:3128"));
        assert_eq!(
            snap.https_proxy.as_deref(),
            Some("http://user:pass@127.0.0.1:44911")
        );
        assert_eq!(
            snap.all_proxy.as_deref(),
            Some("http://fallback.proxy.local:8080")
        );
        assert!(build_no_proxy_rule(snap.no_proxy.as_deref()).is_some());
        assert!(no_proxy_bypasses_all(Some("*")));
        assert!(no_proxy_bypasses_all(Some("localhost, * , .internal")));
        assert!(no_proxy_bypasses_all(Some("localhost   *   .internal")));
        assert!(!no_proxy_bypasses_all(Some("localhost,.internal")));
        assert_eq!(
            parse_curlrc_directives("# comment\n--cacert = \"/tmp/a.pem\"\ncapath '/tmp/certs'\n"),
            (
                vec![PathBuf::from("/tmp/a.pem")],
                vec![PathBuf::from("/tmp/certs")]
            )
        );

        // CGI Httpoxy guard ignores uppercase HTTP_PROXY when REQUEST_METHOD is present
        let mut cgi_map = HashMap::new();
        cgi_map.insert("REQUEST_METHOD", "GET");
        cgi_map.insert("HTTP_PROXY", "http://attacker.example:8080");
        let cgi_snap = ProxyEnvSnapshot::from_lookup(|k| cgi_map.get(k).map(|v| (*v).to_string()));
        assert_eq!(cgi_snap.http_proxy, None);

        // Malformed and unsupported proxy URLs return None gracefully
        assert_eq!(sanitize_http_proxy_url(""), None);
        assert_eq!(sanitize_http_proxy_url("   "), None);
        assert_eq!(sanitize_http_proxy_url("http://"), None);
        assert_eq!(sanitize_http_proxy_url("://bad url"), None);
        assert_eq!(sanitize_http_proxy_url("socks5h://127.0.0.1:9050"), None);
        assert_eq!(
            sanitize_http_proxy_url("[::1]:44911"),
            Some("http://[::1]:44911".to_string())
        );
        assert_eq!(
            sanitize_http_proxy_url("https://proxy.corp.org:8443"),
            Some("https://proxy.corp.org:8443".to_string())
        );
    }

    #[test]
    fn test_pem_bundle_resilience_truncated_blocks_and_empty_system_bundle_fallthrough() {
        let dir = make_temp_dir("pem_resilience");

        let valid_pem_opt = SYSTEM_CA_BUNDLE_PATHS
            .iter()
            .filter_map(|p| std::fs::read_to_string(p).ok())
            .find_map(|s| {
                let start = s.find("-----BEGIN CERTIFICATE-----")?;
                let end = s[start..].find("-----END CERTIFICATE-----")?;
                Some(s[start..start + end + "-----END CERTIFICATE-----".len()].to_string())
            });

        if let Some(valid_pem) = valid_pem_opt {
            // Includes:
            // 1. OpenSSL Bag Attributes comments
            // 2. A TRUNCATED PEM block missing `-----END CERTIFICATE-----` right before valid_pem!
            // 3. Corrupt base64 block
            // 4. TRUSTED CERTIFICATE block
            // 5. Duplicate valid_pem
            let adversarial_bundle = format!(
                "# Antigravity proxy bundle\nBag Attributes\n    friendlyName: Custom CA\n-----BEGIN CERTIFICATE-----\nTRUNCATED_BLOCK_WITHOUT_END_MARKER\n{valid_pem}\n-----BEGIN CERTIFICATE-----\nTHIS_IS_CORRUPT_BASE64_!!!\n-----END CERTIFICATE-----\n-----BEGIN TRUSTED CERTIFICATE-----\nAAAA\n-----END TRUSTED CERTIFICATE-----\n{valid_pem}\n"
            );

            let mut seen = HashSet::new();
            let mut extracted = Vec::new();
            extract_certificates_from_bytes(
                adversarial_bundle.as_bytes(),
                &mut seen,
                &mut extracted,
            );
            let validated = validate_rustls_certificates(extracted);
            assert_eq!(
                validated.len(),
                1,
                "Truncated or corrupt PEM blocks must not swallow or poison subsequent valid certificates"
            );

            // Empty system bundle candidate #1 must fall through to non-empty candidate #2
            let empty_sys = dir.join("empty_ca.crt");
            let real_sys = dir.join("real_ca.crt");
            std::fs::write(&empty_sys, b"").unwrap();
            std::fs::write(&real_sys, adversarial_bundle.as_bytes()).unwrap();
            let sys_list = [empty_sys.to_str().unwrap(), real_sys.to_str().unwrap()];
            let from_sys = load_certificates_from_paths(&[], &[], &sys_list);
            assert_eq!(from_sys.len(), 1);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Child-process worker entry point used by `test_end_to_end_https_connect_proxy_and_custom_ca_pipeline`.
    /// Runs in a fresh subprocess with strictly controlled proxy & CA environment variables so
    /// parallel tests in the parent process never experience environment races.
    #[tokio::test]
    async fn proxy_ca_subprocess_worker() {
        let Ok(mode) = std::env::var("RSS_DR4S_PROXY_TEST_MODE") else {
            return;
        };
        let ws_dir = PathBuf::from(std::env::var("RSS_DR4S_PROXY_TEST_WS").unwrap());

        match mode.as_str() {
            "expect_tls_reject" => {
                let api = crate::agent_cli::AgentAPI::new(Some(ws_dir), false).unwrap();
                let res = api
                    .test_feed_with_options("https://rss.arxiv.example/rss/q-bio", 2, false)
                    .await;
                let err = res
                    .expect_err("Untrusted custom CA must be rejected when no CA env var is set");
                let lower = err.to_ascii_lowercase();
                assert!(
                    lower.contains("certificate")
                        || lower.contains("unknownissuer")
                        || lower.contains("tls")
                        || lower.contains("handshake"),
                    "Expected detailed TLS certificate error cause chain, got: {err}"
                );
            }
            "feeds_test_https" => {
                let target_url = std::env::var("RSS_DR4S_PROXY_TEST_URL")
                    .unwrap_or_else(|_| "https://rss.arxiv.example/rss/q-bio".to_string());
                let api = crate::agent_cli::AgentAPI::new(Some(ws_dir), false).unwrap();
                let out = api
                    .test_feed_with_options(&target_url, 5, false)
                    .await
                    .expect("HTTPS feed through CONNECT proxy + custom CA should succeed");
                assert_eq!(out["entry_count"].as_u64(), Some(2));
                assert_eq!(
                    out["feed_title"].as_str(),
                    Some("arXiv Quantitative Biology (Proxy Test)")
                );
            }
            "feeds_test_http_redirect_to_https" => {
                let api = crate::agent_cli::AgentAPI::new(Some(ws_dir), false).unwrap();
                let out = api
                    .test_feed_with_options(
                        "http://feeds.nature.example/ncomms/rss/current",
                        5,
                        false,
                    )
                    .await
                    .expect("HTTP 301 redirect over http_proxy -> HTTPS over https_proxy + custom CA should succeed");
                assert_eq!(out["entry_count"].as_u64(), Some(2));
            }
            "full_pipeline_refresh_enrich_and_jev" => {
                use axum::{routing::get, Router};

                // Spawn a local loopback RSS server to verify loopback feeds STILL bypass http_proxy/https_proxy
                let local_rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Local Loopback Journal</title>
<item>
  <title>Dendritic spike timing plasticity in cortical circuits</title>
  <link>http://127.0.0.1/paper-local-1</link>
  <guid>uid-local-loopback-1</guid>
  <author>Jane Doe</author>
  <description>We demonstrate compartmental dendritic spike timing dependent plasticity across recurrent cortical microcircuits using biophysical modeling and recordings across multiple cortical layers in vivo.</description>
</item>
</channel></rss>"#;
                let app = Router::new().route(
                    "/local.rss",
                    get(move || async move {
                        (
                            [(axum::http::header::CONTENT_TYPE, "application/rss+xml")],
                            local_rss_xml,
                        )
                    }),
                );
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let local_addr = listener.local_addr().unwrap();
                tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                });

                let mut api = crate::agent_cli::AgentAPI::new(Some(ws_dir), false).unwrap();
                api.delegate_base_url = None;
                api.state.enricher_endpoints = crate::abstract_enricher::EnricherEndpoints {
                    arxiv_api_url: "https://api.crossref.example/unused-arxiv".to_string(),
                    crossref_api_url: "https://api.crossref.example/works".to_string(),
                    openalex_api_url: "https://api.crossref.example/unused-openalex".to_string(),
                    pubmed_api_url: "https://api.crossref.example/unused-pubmed".to_string(),
                    europepmc_api_url: "https://api.crossref.example/unused-epmc".to_string(),
                    semanticscholar_api_url: "https://api.crossref.example/unused-s2".to_string(),
                    allow_local_or_example_urls: true,
                };

                let tags = vec!["preprint".to_string()];
                api.upsert_feed(
                    "https://rss.arxiv.example/rss/q-bio",
                    Some("arXiv q-bio"),
                    Some("Neuroscience"),
                    Some(&tags),
                    Some(true),
                    true,
                )
                .await
                .unwrap();
                api.upsert_feed(
                    &format!("http://{local_addr}/local.rss"),
                    Some("Local Loopback Feed"),
                    Some("Local"),
                    None,
                    Some(true),
                    true,
                )
                .await
                .unwrap();

                // Configure custom Decision-Model gateway over HTTPS through the MITM proxy + custom CA
                let mut settings_updates = HashMap::new();
                settings_updates.insert("provider_id".to_string(), "custom".to_string());
                settings_updates.insert(
                    "provider_api_url".to_string(),
                    "https://decisions.typesafe.example/v1/systemone".to_string(),
                );
                settings_updates.insert(
                    "provider_model".to_string(),
                    "typesafe/jev-1.14".to_string(),
                );
                settings_updates
                    .insert("provider_wire_format".to_string(), "systemone".to_string());
                settings_updates.insert(
                    "custom_provider_name".to_string(),
                    "Proxied Test Gateway".to_string(),
                );
                api.db.update_settings(&settings_updates).unwrap();
                api.state
                    .crypto
                    .save_api_key_for_provider(Some("custom"), "test-api-key-123", "test-pass")
                    .unwrap();

                api.upsert_query(
                    Some("Plasticity Relevance"),
                    Some("noul"),
                    Some("Is this paper about synaptic or dendritic plasticity?"),
                    Some(&json!({
                        "true_description": "Focuses on synaptic or dendritic plasticity",
                        "false_description": "Unrelated topic"
                    })),
                    Some(2.0),
                    Some(true),
                    None,
                )
                .unwrap();

                let refresh_opts = crate::agent_cli::RefreshCliOptions {
                    password_stdin: Some("test-pass".to_string()),
                    no_popup: true,
                    ..Default::default()
                };
                let bundle = api
                    .refresh_and_rank(&refresh_opts, None)
                    .await
                    .expect("Full refresh + enrichment + Jev scoring over HTTPS proxy + custom CA should succeed");

                let refresh_res = &bundle["refresh"];
                assert_eq!(
                    refresh_res["feed_errors"].as_array().map(|a| a.len()),
                    Some(0),
                    "Expected 0 feed_errors, got: {}",
                    refresh_res["feed_errors"]
                );
                assert_eq!(refresh_res["newly_inserted"].as_u64(), Some(3));
                assert!(
                    refresh_res["abstracts_enriched"].as_u64().unwrap_or(0) >= 1,
                    "Expected >= 1 abstract enriched via Crossref over HTTPS proxy + custom CA, got: {refresh_res}"
                );
                assert_eq!(refresh_res["entries_evaluated"].as_u64(), Some(3));
                assert_eq!(
                    refresh_res["evaluation_errors"].as_array().map(|a| a.len()),
                    Some(0),
                    "Unexpected evaluation_errors: {}",
                    refresh_res["evaluation_errors"]
                );

                // Verify the enriched Crossref abstract was persisted into SQLite and returned in the bundle
                let entries_arr = bundle["entries"].as_array().unwrap();
                assert_eq!(entries_arr.len(), 3);
                assert!(entries_arr.iter().any(|e| {
                    e["summary"].as_str().unwrap_or("").contains(
                        "full biophysical synaptic plasticity abstract retrieved via Crossref",
                    )
                }));

                let md = crate::agent_cli::format_agent_bundle_as_markdown(&bundle, None);
                assert!(!md.contains("Feed Warning ("));
                assert!(md.contains("1.82")); // 2.0 * 0.91
            }
            "no_proxy_host_exclusion" => {
                let api = crate::agent_cli::AgentAPI::new(Some(ws_dir), false).unwrap();
                // With NO_PROXY containing rss.arxiv.example, reqwest bypasses the proxy and tries to resolve rss.arxiv.example directly (which fails DNS/connect without touching proxy)
                let _ = api
                    .test_feed_with_options("https://rss.arxiv.example/rss/q-bio", 2, false)
                    .await;
            }
            "in_process_ca_file_rotation" => {
                let ca_a = std::env::var("RSS_DR4S_TEST_CA_A").unwrap();
                let ca_b = std::env::var("RSS_DR4S_TEST_CA_B").unwrap();
                let rotate_target =
                    PathBuf::from(std::env::var("RSS_DR4S_TEST_ROTATE_PEM").unwrap());

                // 1. Write an unrelated CA_A first: request must fail TLS verification and populate static caches
                std::fs::copy(&ca_a, &rotate_target).unwrap();
                let api = crate::agent_cli::AgentAPI::new(Some(ws_dir), false).unwrap();
                let err_res = api
                    .test_feed_with_options("https://rss.arxiv.example/rss/q-bio", 2, false)
                    .await;
                assert!(
                    err_res.is_err(),
                    "Expected TLS failure when rotate_target holds wrong CA"
                );

                // 2. Rotate rotate_target in-place to the real proxy CA_B (advance mtime or size)
                let mut ca_b_bytes = std::fs::read(&ca_b).unwrap();
                ca_b_bytes.extend_from_slice(b"\n# rotated\n");
                std::fs::write(&rotate_target, &ca_b_bytes).unwrap();

                // 3. Same process must automatically invalidate cached cert + RSS client and succeed!
                let ok_res = api
                    .test_feed_with_options("https://rss.arxiv.example/rss/q-bio", 5, false)
                    .await
                    .expect("Same-process CA file rotation must invalidate cache and succeed");
                assert_eq!(ok_res["entry_count"].as_u64(), Some(2));
            }
            other => panic!("Unknown RSS_DR4S_PROXY_TEST_MODE: {other}"),
        }
    }

    #[test]
    fn test_end_to_end_https_connect_proxy_and_custom_ca_pipeline() {
        // Verify openssl and python3 are available on this test host
        let has_openssl = Command::new("openssl")
            .arg("version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let has_python3 = Command::new("python3")
            .arg("-c")
            .arg("import ssl, socket")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !has_openssl || !has_python3 {
            return;
        }

        let dir = make_temp_dir("e2e_mitm_proxy");
        let ca_key = dir.join("ca.key");
        let ca_pem = dir.join("proxy_cert_antigravity_test.pem");
        let ca_der = dir.join("proxy_cert_antigravity_test.der");
        let capath_dir = dir.join("capath");
        std::fs::create_dir_all(&capath_dir).unwrap();
        let leaf_key = dir.join("leaf.key");
        let leaf_csr = dir.join("leaf.csr");
        let leaf_pem = dir.join("leaf.pem");
        let openssl_cfg = dir.join("openssl_ext.cnf");

        std::fs::write(
            &openssl_cfg,
            r#"[req]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no
[dn]
CN = Antigravity Test Proxy CA
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[v3_leaf]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:rss.arxiv.example,DNS:feeds.nature.example,DNS:api.crossref.example,DNS:decisions.typesafe.example,DNS:proxy-auth-check.example
"#,
        )
        .unwrap();

        // 1. Generate custom Root CA (PEM + DER + SSL_CERT_DIR + mixed/corrupt bundle)
        assert!(Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "365",
                "-keyout",
                ca_key.to_str().unwrap(),
                "-out",
                ca_pem.to_str().unwrap(),
                "-config",
                openssl_cfg.to_str().unwrap(),
                "-extensions",
                "v3_ca",
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());

        assert!(Command::new("openssl")
            .args([
                "x509",
                "-in",
                ca_pem.to_str().unwrap(),
                "-outform",
                "DER",
                "-out",
                ca_der.to_str().unwrap(),
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());

        let ca_trusted_pem = dir.join("proxy_cert_trusted_aux.pem");
        assert!(Command::new("openssl")
            .args([
                "x509",
                "-in",
                ca_pem.to_str().unwrap(),
                "-trustout",
                "-out",
                ca_trusted_pem.to_str().unwrap(),
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());

        // Secondary unrelated CA used to test same-process CA rotation
        let other_ca_key = dir.join("other_ca.key");
        let other_ca_pem = dir.join("other_ca.pem");
        assert!(Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "365",
                "-keyout",
                other_ca_key.to_str().unwrap(),
                "-out",
                other_ca_pem.to_str().unwrap(),
                "-subj",
                "/CN=Unrelated Test CA",
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());

        let curl_home_dir = dir.join("curl_home");
        std::fs::create_dir_all(&curl_home_dir).unwrap();
        std::fs::write(
            curl_home_dir.join(".curlrc"),
            format!(
                "# Custom curlrc\ncacert = \"{}\"\n",
                ca_trusted_pem.display()
            ),
        )
        .unwrap();

        std::fs::copy(&ca_pem, capath_dir.join("antigravity_ca.0")).unwrap();

        let ca_pem_text = std::fs::read_to_string(&ca_pem).unwrap();
        let mixed_ca_bundle = dir.join("mixed_corrupt_and_valid.pem");
        std::fs::write(
            &mixed_ca_bundle,
            format!(
                "-----BEGIN CERTIFICATE-----\nTRUNCATED_BEFORE\n{ca_pem_text}\n-----BEGIN CERTIFICATE-----\nBAD_BASE64_@@@\n-----END CERTIFICATE-----\n"
            ),
        )
        .unwrap();

        // 2. Generate leaf cert signed by our custom Root CA
        assert!(Command::new("openssl")
            .args([
                "req",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                leaf_key.to_str().unwrap(),
                "-out",
                leaf_csr.to_str().unwrap(),
                "-subj",
                "/CN=rss.arxiv.example",
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());

        assert!(Command::new("openssl")
            .args([
                "x509",
                "-req",
                "-in",
                leaf_csr.to_str().unwrap(),
                "-CA",
                ca_pem.to_str().unwrap(),
                "-CAkey",
                ca_key.to_str().unwrap(),
                "-CAcreateserial",
                "-days",
                "365",
                "-out",
                leaf_pem.to_str().unwrap(),
                "-extfile",
                openssl_cfg.to_str().unwrap(),
                "-extensions",
                "v3_leaf",
            ])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success());

        // 3. Start local Python HTTPS Origin + HTTP/CONNECT Proxy Server
        let proxy_log = dir.join("proxy_requests.log");
        let py_server_script = dir.join("mitm_proxy_server.py");
        std::fs::write(
            &py_server_script,
            r#"import json, re, select, socket, ssl, sys, threading

leaf_pem, leaf_key, log_path = sys.argv[1], sys.argv[2], sys.argv[3]
log_lock = threading.Lock()

def record_log(line):
    with log_lock:
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(line + "\n")

RSS_BODY = b"""<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>arXiv Quantitative Biology (Proxy Test)</title>
    <link>https://rss.arxiv.example/rss/q-bio</link>
    <item>
      <title>Synaptic plasticity in recurrent spiking networks</title>
      <link>https://rss.arxiv.example/abs/2612.00001</link>
      <guid>doi:10.1038/s41593-026-99999-1</guid>
      <author>Alice Muller, Bob Rossi</author>
      <description>Short teaser.</description>
    </item>
    <item>
      <title>Cortical dynamics during sensory decision-making</title>
      <link>https://rss.arxiv.example/abs/2612.00002</link>
      <guid>arxiv:2612.00002v1</guid>
      <author>Clara Chen</author>
      <description>We analyze population neural trajectories across prefrontal and parietal cortex during perceptual decision-making in behaving mice using two-photon calcium imaging and dynamical systems models.</description>
    </item>
  </channel>
</rss>"""

CROSSREF_JSON = json.dumps({
    "status": "ok",
    "message": {
        "title": ["Synaptic plasticity in recurrent spiking networks"],
        "abstract": "<jats:p>Here we present a full biophysical synaptic plasticity abstract retrieved via Crossref over an HTTPS CONNECT proxy with a custom Root CA certificate, characterizing spike-timing-dependent plasticity and homeostatic stabilization across recurrent excitatory-inhibitory cortical networks in quantitative detail.</jats:p>"
    }
}).encode("utf-8")

def read_http_head(conn):
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = conn.recv(4096)
        if not chunk:
            break
        buf += chunk
    return buf

def handle_tls_origin_client(raw_conn):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(certfile=leaf_pem, keyfile=leaf_key)
    try:
        with ctx.wrap_socket(raw_conn, server_side=True) as sconn:
            data = read_http_head(sconn)
            if not data:
                return
            head, rest = data.split(b"\r\n\r\n", 1)
            lines = head.decode("iso-8859-1").split("\r\n")
            req_line = lines[0]
            parts = req_line.split(" ")
            method, path = parts[0], parts[1]
            clen = 0
            for h in lines[1:]:
                if h.lower().startswith("content-length:"):
                    clen = int(h.split(":", 1)[1].strip())
            body = rest
            while len(body) < clen:
                more = sconn.recv(4096)
                if not more:
                    break
                body += more

            if path.startswith("/rss/q-bio"):
                resp_body = RSS_BODY
                ct = "application/rss+xml; charset=utf-8"
            elif path.startswith("/works/"):
                resp_body = CROSSREF_JSON
                ct = "application/json"
            elif method == "POST" and path.startswith("/v1/systemone"):
                req_json = json.loads(body.decode("utf-8"))
                answers = {}
                for qk in req_json.get("questions", {}).keys():
                    answers[qk] = {"noul": 0.91, "probabilities": {"true": 0.91, "false": 0.09}}
                resp_body = json.dumps({"answers": answers}).encode("utf-8")
                ct = "application/json"
            else:
                sconn.sendall(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                return

            hdr = (
                f"HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {len(resp_body)}\r\nConnection: close\r\n\r\n"
            ).encode("ascii")
            sconn.sendall(hdr + resp_body)
    except Exception:
        pass
    finally:
        try:
            raw_conn.close()
        except Exception:
            pass

def relay_bidirectional(a, b):
    sockets = [a, b]
    try:
        while True:
            r, _, _ = select.select(sockets, [], [], 10.0)
            if not r:
                break
            for s in r:
                data = s.recv(16384)
                if not data:
                    return
                other = b if s is a else a
                other.sendall(data)
    except Exception:
        pass
    finally:
        for s in sockets:
            try:
                s.close()
            except Exception:
                pass

def handle_proxy_client(pconn, origin_port):
    try:
        data = read_http_head(pconn)
        if not data:
            pconn.close()
            return
        head = data.split(b"\r\n\r\n", 1)[0].decode("iso-8859-1")
        req_line = head.split("\r\n")[0]
        record_log(req_line)
        parts = req_line.split(" ")
        method, target = parts[0], parts[1]

        if method == "CONNECT":
            # Optional Proxy-Authorization check when proxy target port or header requires auth
            if "proxy-auth-check.example" in target:
                if "proxy-authorization: basic " not in head.lower():
                    pconn.sendall(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    pconn.close()
                    return
            upstream = socket.create_connection(("127.0.0.1", origin_port), timeout=5.0)
            pconn.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            relay_bidirectional(pconn, upstream)
        elif method == "GET" and "feeds.nature.example" in target:
            redir = (
                "HTTP/1.1 301 Moved Permanently\r\n"
                "Location: https://rss.arxiv.example/rss/q-bio\r\n"
                "Content-Length: 0\r\n"
                "Connection: close\r\n\r\n"
            ).encode("ascii")
            pconn.sendall(redir)
            pconn.close()
        else:
            pconn.sendall(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            pconn.close()
    except Exception:
        try:
            pconn.close()
        except Exception:
            pass

origin_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
origin_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
origin_srv.bind(("127.0.0.1", 0))
origin_srv.listen(64)
origin_port = origin_srv.getsockname()[1]

proxy_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
proxy_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
proxy_srv.bind(("127.0.0.1", 0))
proxy_srv.listen(64)
proxy_port = proxy_srv.getsockname()[1]

def accept_loop(srv, handler):
    while True:
        try:
            c, _ = srv.accept()
            threading.Thread(target=handler, args=(c,), daemon=True).start()
        except Exception:
            break

threading.Thread(target=accept_loop, args=(origin_srv, handle_tls_origin_client), daemon=True).start()
threading.Thread(target=accept_loop, args=(proxy_srv, lambda c: handle_proxy_client(c, origin_port)), daemon=True).start()

print(f"READY {proxy_port} {origin_port}", flush=True)
sys.stdin.read()
"#,
        )
        .unwrap();

        let mut proxy_proc = Command::new("python3")
            .arg(&py_server_script)
            .arg(&leaf_pem)
            .arg(&leaf_key)
            .arg(&proxy_log)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();

        struct ChildKillGuard(std::process::Child);
        impl Drop for ChildKillGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let stdout = proxy_proc.stdout.take().unwrap();
        let mut guard = ChildKillGuard(proxy_proc);
        let mut reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        reader.read_line(&mut ready_line).unwrap();
        assert!(
            ready_line.starts_with("READY "),
            "Unexpected proxy startup line: {ready_line}"
        );
        let parts: Vec<&str> = ready_line.split_whitespace().collect();
        let proxy_port: u16 = parts[1].parse().unwrap();
        let proxy_url = format!("http://127.0.0.1:{proxy_port}");
        let schemeless_proxy = format!("127.0.0.1:{proxy_port}");

        let current_test_bin = std::env::current_exe().unwrap();

        let run_worker = |mode: &str, extra_envs: &[(&str, &str)]| {
            let ws_sub = dir.join(format!(
                "ws_{mode}_{}",
                HTTP_TEST_COUNTER.fetch_add(1, Ordering::SeqCst)
            ));
            let mut cmd = Command::new(&current_test_bin);
            cmd.args([
                "--exact",
                "http_client::tests::proxy_ca_subprocess_worker",
                "--nocapture",
            ]);
            // Strip all inherited proxy & CA env vars so the child starts from a clean slate
            for &v in CA_FILE_ENV_VARS {
                cmd.env_remove(v);
            }
            for &v in CA_DIR_ENV_VARS {
                cmd.env_remove(v);
            }
            for v in [
                "http_proxy",
                "HTTP_PROXY",
                "https_proxy",
                "HTTPS_PROXY",
                "all_proxy",
                "ALL_PROXY",
                "no_proxy",
                "NO_PROXY",
                "REQUEST_METHOD",
                "CURL_HOME",
                "RSS_DR4S_PROXY_TEST_URL",
            ] {
                cmd.env_remove(v);
            }
            cmd.env("RSS_DR4S_SKIP_SYSTEM_CA_BUNDLE", "1");
            cmd.env("RSS_DR4S_PROXY_TEST_MODE", mode);
            cmd.env("RSS_DR4S_PROXY_TEST_WS", &ws_sub);
            for &(k, v) in extra_envs {
                cmd.env(k, v);
            }
            let output = cmd.output().unwrap();
            assert!(
                output.status.success(),
                "Worker mode '{mode}' failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };

        // Case A: Negative control — proxy configured, NO custom CA env var -> MUST reject untrusted cert with detailed TLS cause
        run_worker("expect_tls_reject", &[("https_proxy", &proxy_url)]);

        // Case B: Exact Antigravity/curl setup (`https_proxy` + `CURL_CA_BUNDLE=/tmp/proxy_cert_*.pem`, `SSL_CERT_FILE` unset)
        run_worker(
            "feeds_test_https",
            &[
                ("https_proxy", &proxy_url),
                ("CURL_CA_BUNDLE", ca_pem.to_str().unwrap()),
            ],
        );

        // Case C: HTTP 301 -> HTTPS redirect across scheme-less `http_proxy` + `https_proxy` + mixed/corrupted `SSL_CERT_FILE`
        run_worker(
            "feeds_test_http_redirect_to_https",
            &[
                ("http_proxy", &schemeless_proxy),
                ("https_proxy", &proxy_url),
                ("SSL_CERT_FILE", mixed_ca_bundle.to_str().unwrap()),
            ],
        );

        // Case D1: `SSL_CERT_DIR` directory support
        run_worker(
            "feeds_test_https",
            &[
                ("ALL_PROXY", &proxy_url),
                ("SSL_CERT_DIR", capath_dir.to_str().unwrap()),
            ],
        );

        // Case D2: Binary DER certificate in `NODE_EXTRA_CA_CERTS`
        run_worker(
            "feeds_test_https",
            &[
                ("HTTPS_PROXY", &proxy_url),
                ("NODE_EXTRA_CA_CERTS", ca_der.to_str().unwrap()),
            ],
        );

        // Case D3: OpenSSL `BEGIN TRUSTED CERTIFICATE` (with aux trust ASN.1) + `.curlrc` `cacert = "..."` discovery + percent-encoded proxy Basic Auth
        let authed_proxy_url = format!("http://lab%40user:p%3Ass%23word@127.0.0.1:{proxy_port}");
        run_worker(
            "feeds_test_https",
            &[
                ("RSS_DR4S_SKIP_SYSTEM_CA_BUNDLE", "0"),
                ("CURL_HOME", curl_home_dir.to_str().unwrap()),
                ("https_proxy", &authed_proxy_url),
                (
                    "RSS_DR4S_PROXY_TEST_URL",
                    "https://proxy-auth-check.example/rss/q-bio",
                ),
            ],
        );

        // Case D4: Same-process in-place CA file rotation invalidates static caches and succeeds
        let rotate_pem = dir.join("rotating_proxy_cert.pem");
        run_worker(
            "in_process_ca_file_rotation",
            &[
                ("https_proxy", &proxy_url),
                ("SSL_CERT_FILE", rotate_pem.to_str().unwrap()),
                ("RSS_DR4S_TEST_CA_A", other_ca_pem.to_str().unwrap()),
                ("RSS_DR4S_TEST_CA_B", ca_pem.to_str().unwrap()),
                ("RSS_DR4S_TEST_ROTATE_PEM", rotate_pem.to_str().unwrap()),
            ],
        );

        // Case E: Full end-to-end `refresh` + Crossref abstract enrichment + Decision-Model scoring + direct loopback feed
        run_worker(
            "full_pipeline_refresh_enrich_and_jev",
            &[
                ("http_proxy", &proxy_url),
                ("https_proxy", &proxy_url),
                ("SSL_CERT_FILE", ca_pem.to_str().unwrap()),
            ],
        );

        // Verify proxy log recorded HTTP GET redirect, RSS CONNECT, Crossref CONNECT, and Decision-Model CONNECT,
        // and NEVER received any loopback 127.0.0.1 `/local.rss` request!
        let log_before_noproxy = std::fs::read_to_string(&proxy_log).unwrap_or_default();
        assert!(log_before_noproxy.contains("CONNECT rss.arxiv.example:443"));
        assert!(log_before_noproxy.contains("GET http://feeds.nature.example/ncomms/rss/current"));
        assert!(log_before_noproxy.contains("CONNECT api.crossref.example:443"));
        assert!(log_before_noproxy.contains("CONNECT decisions.typesafe.example:443"));
        assert!(
            !log_before_noproxy.contains("/local.rss"),
            "Loopback target URLs must never be sent to http_proxy!"
        );

        // Case F: Whitespace-separated `NO_PROXY="internal.local rss.arxiv.example"` excludes `rss.arxiv.example` from the proxy
        let lines_before = log_before_noproxy.lines().count();
        run_worker(
            "no_proxy_host_exclusion",
            &[
                ("https_proxy", &proxy_url),
                ("SSL_CERT_FILE", ca_pem.to_str().unwrap()),
                ("NO_PROXY", "internal.local   rss.arxiv.example"),
            ],
        );
        let log_after_noproxy = std::fs::read_to_string(&proxy_log).unwrap_or_default();
        assert_eq!(
            log_after_noproxy.lines().count(),
            lines_before,
            "NO_PROXY=rss.arxiv.example must prevent proxy from receiving CONNECT rss.arxiv.example:443"
        );

        drop(guard.0.stdin.take());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
