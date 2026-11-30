use anyhow::{Context, Result, anyhow};
use percent_encoding::percent_decode_str;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

/// File extensions the papers collection is made of. "gz" covers .tar.gz.
pub const DEFAULT_EXTENSIONS: &[&str] = &[
    "pdf", "zip", "7z", "rar", "epub", "mobi", "djvu", "chm", "tar", "gz", "tgz", "bz2", "xz",
    "cbr", "cbz", "doc", "docx", "ppt", "pptx", "xls", "xlsx",
];

/// Cross-platform default download root (`%USERPROFILE%\Downloads` on Windows,
/// `~/Downloads` on Unix, or `./Downloads` when no home directory is set).
/// `VXUG_DOWNLOAD_DIR` overrides this; `--output-dir` overrides both.
pub fn default_output_dir() -> PathBuf {
    if let Some(value) = std::env::var_os("VXUG_DOWNLOAD_DIR")
        && !value.is_empty()
    {
        return PathBuf::from(value);
    }
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    default_output_dir_for(home, std::env::current_dir().ok())
}

fn default_output_dir_for(
    home: Option<std::ffi::OsString>,
    current_dir: Option<PathBuf>,
) -> PathBuf {
    if let Some(home) = home
        && !home.is_empty()
    {
        return PathBuf::from(home).join("Downloads");
    }
    current_dir
        .map(|dir| dir.join("Downloads"))
        .unwrap_or_else(|| PathBuf::from("Downloads"))
}

/// Cross-platform default path for caching Cloudflare session cookies across runs.
/// `VXUG_SESSION_FILE` overrides this location.
pub fn default_session_cache_path() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("VXUG_SESSION_FILE")
        && !value.is_empty()
    {
        return Some(PathBuf::from(value));
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return Some(
                PathBuf::from(local)
                    .join("vxug-scraper")
                    .join("session.json"),
            );
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return Some(
                PathBuf::from(profile)
                    .join(".vxug-scraper")
                    .join("session.json"),
            );
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return Some(
                PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("vxug-scraper")
                    .join("session.json"),
            );
        }
        None
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join("vxug-scraper").join("session.json"));
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return Some(
                PathBuf::from(home)
                    .join(".cache")
                    .join("vxug-scraper")
                    .join("session.json"),
            );
        }
        None
    }
}

pub fn is_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    lower == "localhost" || lower == "::1" || lower == "127.0.0.1" || lower.starts_with("127.")
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Parse the human-readable sizes used by FancyIndex and Apache indexes.
pub fn parse_size(text: &str) -> Option<u64> {
    let raw = text.trim().replace(',', "");
    if raw.is_empty() || raw == "-" {
        return None;
    }
    if let Ok(v) = raw.parse::<u64>() {
        return Some(v);
    }
    let split = raw
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(raw.len());
    let (num, suffix) = raw.split_at(split);
    let num: f64 = num.trim().parse().ok()?;
    let suffix = suffix.trim().to_ascii_lowercase();
    let multiplier = match suffix.as_str() {
        "" | "b" | "bytes" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((num * multiplier).round() as u64)
}

pub fn percent_decode_segment(segment: &str) -> String {
    percent_decode_str(segment).decode_utf8_lossy().into_owned()
}

pub fn extension_of(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or(&lower);
    let file = path.rsplit('/').next().unwrap_or(path);
    if file.ends_with(".tar.gz") && file.len() > ".tar.gz".len() {
        return Some("gz".into());
    }
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty()
        || ext.is_empty()
        || ext.len() > 12
        || !ext
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'_'))
    {
        return None;
    }
    Some(ext.to_string())
}

pub fn extension_allowed(name_or_url: &str, allowed: &[String]) -> bool {
    if allowed.is_empty() {
        return true;
    }
    match extension_of(name_or_url) {
        Some(ext) => allowed.iter().any(|a| a.eq_ignore_ascii_case(&ext)),
        None => false,
    }
}

/// True when a URL points directly at a downloadable file rather than a page.
pub fn is_direct_file_target(url: &Url, allowed: &[String]) -> bool {
    !url.path().ends_with('/')
        && extension_of(url.path()).is_some()
        && extension_allowed(url.path(), allowed)
}

/// True when a URL points at a known binary/archive/document file whose origin
/// should be opened instead of the file itself when solving Cloudflare.
pub fn is_known_file_url(url: &Url) -> bool {
    let Some(ext) = extension_of(url.path()) else {
        return false;
    };
    DEFAULT_EXTENSIONS.contains(&ext.as_str())
}

/// Return the scheme + host + port root (`/`) for `url`.
pub fn origin_root(url: &Url) -> Url {
    let mut root = url.clone();
    root.set_path("/");
    root.set_query(None);
    root.set_fragment(None);
    root
}

/// Turn a URL path segment into a safe file-system segment on Windows and Unix.
pub fn sanitize_segment(input: &str) -> String {
    let decoded = percent_decode_str(input).decode_utf8_lossy();
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        let bad = matches!(
            ch,
            '\0' | '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
        ) || ch.is_control();
        out.push(if bad { '_' } else { ch });
    }
    let mut out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() || out == "." || out == ".." {
        out = "_".into();
    }
    // Keep each component below common 255-byte limits while preserving short extensions.
    if out.len() > 200 {
        let ext = Path::new(&out)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty() && e.len() <= 20)
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let keep = 200usize.saturating_sub(ext.len());
        let mut truncated = String::new();
        for ch in out.chars() {
            if truncated.len() + ch.len_utf8() > keep {
                break;
            }
            truncated.push(ch);
        }
        let truncated = truncated.trim_end_matches(['.', ' ']);
        out = format!("{truncated}{ext}");
        out = out.trim().trim_end_matches(['.', ' ']).to_string();
        if out.is_empty() || out == "." || out == ".." {
            out = "_".into();
        }
    }
    // Windows reserved device names (including "CON .txt").
    let stem = out
        .split('.')
        .next()
        .unwrap_or(&out)
        .trim_end()
        .to_ascii_lowercase();
    if matches!(
        stem.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    ) {
        out.insert(0, '_');
    }
    out
}

/// Convert an URL path into a relative, sanitized path.
pub fn url_path_to_relative(path: &str) -> PathBuf {
    let mut rel = PathBuf::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        let safe = sanitize_segment(segment);
        if safe.is_empty() {
            continue;
        }
        rel.push(safe);
    }
    rel
}

/// Prevent path traversal when joining manifest-controlled paths.
pub fn safe_join(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut out = root.to_path_buf();
    for comp in relative.components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(anyhow!("unsafe relative path: {}", relative.display())),
        }
    }
    Ok(out)
}

pub fn canonical_url(input: &str) -> Result<Url> {
    let mut url = Url::parse(input).with_context(|| format!("invalid URL: {input}"))?;
    url.set_fragment(None);
    if url.host_str() == Some("www.vx-underground.org") {
        let _ = url.set_host(Some("vx-underground.org"));
    }
    Ok(url)
}

pub fn resolve_url(base: &Url, href: &str) -> Option<Url> {
    let cleaned = href.trim();
    if cleaned.is_empty()
        || cleaned == "#"
        || cleaned.starts_with("javascript:")
        || cleaned.starts_with("mailto:")
        || cleaned.starts_with("data:")
    {
        return None;
    }
    match base.join(cleaned) {
        Ok(mut url) => {
            url.set_fragment(None);
            Some(url)
        }
        Err(_) => {
            // Some indexes emit raw spaces or brackets; encode them and retry.
            let encoded: String = cleaned
                .chars()
                .map(|c| match c {
                    ' ' => "%20".to_string(),
                    '[' => "%5B".to_string(),
                    ']' => "%5D".to_string(),
                    _ => c.to_string(),
                })
                .collect();
            base.join(&encoded).ok().map(|mut url| {
                url.set_fragment(None);
                url
            })
        }
    }
}

/// Cloud object stores used for file downloads; presigned queries must stay intact.
pub fn is_storage_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host.ends_with(".backblazeb2.com")
        || host.ends_with(".amazonaws.com")
        || host.ends_with(".digitaloceanspaces.com")
        || host.ends_with(".r2.cloudflarestorage.com")
        || host.ends_with(".blob.core.windows.net")
        || host == "storage.googleapis.com"
}

/// Strip the Backblaze/S3 bucket prefix so storage URLs map onto the site
/// path used for local output ("/vx-underground-main/Papers/..." -> "/Papers/...").
pub fn storage_site_path(url: &Url) -> String {
    let path = url.path();
    if let Some(host) = url.host_str()
        && is_storage_host(host)
    {
        for prefix in ["/vx-underground-main", "/vx-underground"] {
            if let Some(rest) = path.strip_prefix(prefix) {
                return rest.to_string();
            }
        }
    }
    path.to_string()
}

pub fn host_matches(host: &str, cookie_domain: &str) -> bool {
    let domain = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    host == domain || host.ends_with(&format!(".{domain}"))
}

pub fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if cookie_path.is_empty() || cookie_path == "/" {
        return true;
    }
    request_path == cookie_path
        || request_path.starts_with(&format!("{}/", cookie_path.trim_end_matches('/')))
}

pub async fn sleep_jitter(base: Duration, attempt: u32) {
    if base.is_zero() {
        return;
    }
    let factor = 1u64 << attempt.min(6);
    let jitter = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos()
        % 500) as u64;
    tokio::time::sleep(base * factor as u32 + Duration::from_millis(jitter)).await;
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), nanos));
    let tmp = PathBuf::from(tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> Result<()> {
        let mut file = options
            .open(&tmp)
            .with_context(|| format!("cannot create temporary file {}", tmp.display()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    #[cfg(windows)]
    {
        let _ = std::fs::remove_file(path);
    }
    if let Err(error) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(())
}

pub fn parse_duration_secs(s: &str) -> Result<f64> {
    let value: f64 = s
        .trim()
        .parse()
        .with_context(|| format!("invalid number of seconds: {s}"))?;
    if value.is_sign_negative() || !value.is_finite() {
        return Err(anyhow!("seconds must be a non-negative number"));
    }
    Ok(value)
}

/// Default browser User-Agent, kept in sync with the default wreq emulation.
pub const DEFAULT_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

/// Rewrite the now-dead samples host to the papers host, and normalize the
/// path so that both sources share one directory tree.
pub fn rewrite_file_host(url: &mut Url, extra: &[(String, String)], rewrite_samples: bool) {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if rewrite_samples && host == "samples.vx-underground.org" {
        let path = url.path().to_string();
        for prefix in ["/Papers/", "/root/Papers/", "/samples/Papers/", "/papers/"] {
            if let Some(rest) = path.strip_prefix(prefix) {
                let _ = url.set_host(Some("papers.vx-underground.org"));
                url.set_path(&format!("/papers/{rest}"));
                return;
            }
        }
        if path == "/Papers" || path == "/root/Papers" {
            let _ = url.set_host(Some("papers.vx-underground.org"));
            url.set_path("/papers/");
            return;
        }
        // Builders/Samples/other collections: try the main host instead of
        // incorrectly sending them to the Papers-only host.
        let _ = url.set_host(Some("vx-underground.org"));
        if let Some(rest) = path.strip_prefix("/root/") {
            url.set_path(rest);
        }
        return;
    }
    for (from, to) in extra {
        if host == from.to_ascii_lowercase() {
            let port = url.port();
            let _ = url.set_host(Some(to));
            if url.port().is_none() && port.is_some() {
                let _ = url.set_port(port);
            }
        }
    }
}

/// The old indices linked to samples.vx-underground.org while current pages use
/// papers.vx-underground.org. Archives may only contain one of the two.
pub fn alternate_archive_url(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let path = parsed.path().to_string();
    match host.as_str() {
        "papers.vx-underground.org" if path.starts_with("/papers/") => {
            let _ = parsed.set_host(Some("samples.vx-underground.org"));
            parsed.set_path(&format!("/Papers/{}", &path["/papers/".len()..]));
            Some(parsed.to_string())
        }
        "samples.vx-underground.org" if path.starts_with("/Papers/") => {
            let _ = parsed.set_host(Some("papers.vx-underground.org"));
            parsed.set_path(&format!("/papers/{}", &path["/Papers/".len()..]));
            Some(parsed.to_string())
        }
        "vx-underground.org" | "www.vx-underground.org" if path.starts_with("/Papers/") => {
            let _ = parsed.set_host(Some("samples.vx-underground.org"));
            Some(parsed.to_string())
        }
        // Other collections were once served from the samples host too.
        "vx-underground.org" | "www.vx-underground.org" if !path.is_empty() && path != "/" => {
            let _ = parsed.set_host(Some("samples.vx-underground.org"));
            Some(parsed.to_string())
        }
        host if is_storage_host(host) => {
            // Try the corresponding archived site path for a dead presigned URL.
            let path = storage_site_path(&parsed);
            let _ = parsed.set_host(Some("vx-underground.org"));
            parsed.set_path(&path);
            parsed.set_query(None);
            Some(parsed.to_string())
        }
        _ => None,
    }
}

/// Try the other live host when a file 404s. The site has moved papers between
/// vx-underground.org/Papers, papers.vx-underground.org/papers, and the now
/// dead samples.vx-underground.org host.
pub fn alternate_live_url(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let path = parsed.path().to_string();
    match host.as_str() {
        "papers.vx-underground.org" if path.starts_with("/papers/") => {
            let _ = parsed.set_host(Some("vx-underground.org"));
            parsed.set_path(&format!("/Papers/{}", &path["/papers/".len()..]));
            Some(parsed.to_string())
        }
        "vx-underground.org" | "www.vx-underground.org" if path.starts_with("/Papers/") => {
            let _ = parsed.set_host(Some("papers.vx-underground.org"));
            parsed.set_path(&format!("/papers/{}", &path["/Papers/".len()..]));
            Some(parsed.to_string())
        }
        "samples.vx-underground.org" => {
            if let Some(rest) = path.strip_prefix("/Papers/") {
                let _ = parsed.set_host(Some("papers.vx-underground.org"));
                parsed.set_path(&format!("/papers/{rest}"));
                return Some(parsed.to_string());
            }
            if let Some(rest) = path.strip_prefix("/root/Papers/") {
                let _ = parsed.set_host(Some("papers.vx-underground.org"));
                parsed.set_path(&format!("/papers/{rest}"));
                return Some(parsed.to_string());
            }
            let _ = parsed.set_host(Some("vx-underground.org"));
            if let Some(rest) = path.strip_prefix("/root/") {
                parsed.set_path(rest);
            }
            Some(parsed.to_string())
        }
        _ => None,
    }
}

pub fn is_html_like(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(head)
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    text.starts_with("<!doctype html")
        || text.starts_with("<html")
        || text.contains("<title>just a moment")
        || text.contains("cf-mitigated")
}

pub fn magic_ok(expected_ext: &str, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    match expected_ext.to_ascii_lowercase().as_str() {
        "pdf" => bytes.starts_with(b"%PDF-"),
        "zip" | "docx" | "pptx" | "xlsx" | "epub" | "cbz" => {
            bytes.starts_with(b"PK\x03\x04")
                || bytes.starts_with(b"PK\x05\x06")
                || bytes.starts_with(b"PK\x07\x08")
        }
        "7z" => bytes.starts_with(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]),
        "rar" | "cbr" => bytes.starts_with(b"Rar!\x1a\x07"),
        "gz" | "tgz" => bytes.starts_with(&[0x1f, 0x8b]),
        "bz2" => bytes.starts_with(b"BZh"),
        "xz" => bytes.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]),
        "djvu" => bytes.starts_with(b"AT&TFORM"),
        "chm" => bytes.starts_with(b"ITSF"),
        "mobi" => bytes.len() >= 68 && &bytes[60..68] == b"BOOKMOBI",
        "tar" => bytes.len() >= 262 && &bytes[257..262] == b"ustar",
        "doc" | "ppt" | "xls" | "msi" => {
            bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("10.75 MB"), Some(11_272_192));
        assert_eq!(parse_size("1,024"), Some(1024));
        assert_eq!(parse_size("0"), Some(0));
        assert_eq!(parse_size("-"), None);
    }

    #[test]
    fn segments() {
        assert_eq!(sanitize_segment("a b.pdf"), "a b.pdf");
        assert_eq!(sanitize_segment("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(sanitize_segment("what?"), "what_");
    }

    #[test]
    fn url_join_spaces() {
        let base = Url::parse("https://vx-underground.org/Papers/Windows/").unwrap();
        let u = resolve_url(&base, "file name.pdf").unwrap();
        assert_eq!(
            u.as_str(),
            "https://vx-underground.org/Papers/Windows/file%20name.pdf"
        );
    }

    #[test]
    fn sample_rewrite() {
        let mut u =
            Url::parse("https://samples.vx-underground.org/Papers/ICS%20SCADA/x.pdf").unwrap();
        rewrite_file_host(&mut u, &[], true);
        assert_eq!(
            u.as_str(),
            "https://papers.vx-underground.org/papers/ICS%20SCADA/x.pdf"
        );

        let mut u = Url::parse("https://samples.vx-underground.org/root/Papers/x.pdf").unwrap();
        rewrite_file_host(&mut u, &[], true);
        assert_eq!(u.as_str(), "https://papers.vx-underground.org/papers/x.pdf");

        let mut u = Url::parse("https://samples.vx-underground.org/Papers/x.pdf").unwrap();
        rewrite_file_host(&mut u, &[], false);
        assert_eq!(
            u.as_str(),
            "https://samples.vx-underground.org/Papers/x.pdf"
        );

        let mut u = Url::parse("https://samples.vx-underground.org/Builders/x.zip").unwrap();
        rewrite_file_host(&mut u, &[], true);
        assert_eq!(u.as_str(), "https://vx-underground.org/Builders/x.zip");

        let mut u = Url::parse("https://samples.vx-underground.org/root/Builders/x.zip").unwrap();
        rewrite_file_host(&mut u, &[], true);
        assert_eq!(u.as_str(), "https://vx-underground.org/Builders/x.zip");
    }

    #[test]
    fn default_output_layout() {
        let home = default_output_dir_for(Some(std::ffi::OsString::from("/home/a")), None);
        assert_eq!(
            home.file_name().and_then(|name| name.to_str()),
            Some("Downloads")
        );

        let fallback = default_output_dir_for(None, Some(PathBuf::from("/work")));
        assert_eq!(fallback, PathBuf::from("/work").join("Downloads"));
        assert_eq!(
            default_output_dir_for(None, None),
            PathBuf::from("Downloads")
        );
    }

    #[test]
    fn direct_file_targets_need_a_suffix() {
        let all: Vec<String> = Vec::new();
        let docs = vec!["pdf".to_string()];
        let builders = Url::parse("https://vx-underground.org/Builders").unwrap();
        let pdf = Url::parse("https://vx-underground.org/Papers/a.pdf").unwrap();
        let exe = Url::parse("https://vx-underground.org/Builders/a.exe").unwrap();
        assert!(!is_direct_file_target(&builders, &all));
        assert!(is_direct_file_target(&pdf, &all));
        assert!(is_direct_file_target(&pdf, &docs));
        assert!(!is_direct_file_target(&exe, &docs));
    }

    #[test]
    fn windows_safe_segments() {
        assert_eq!(sanitize_segment("CON"), "_CON");
        assert_eq!(sanitize_segment("aux.txt"), "_aux.txt");
        assert_eq!(sanitize_segment("CON .txt"), "_CON .txt");
        assert_eq!(sanitize_segment("name. "), "name");
        assert_eq!(sanitize_segment("a:b|c?.pdf"), "a_b_c_.pdf");
        assert_eq!(sanitize_segment("a\\b"), "a_b");
        assert_eq!(sanitize_segment(".."), "_");

        let long_ext = format!("a.{}", "b".repeat(250));
        let sanitized = sanitize_segment(&long_ext);
        assert!(sanitized.len() <= 200, "len was {}", sanitized.len());

        let long_trailing_dots = format!("{}...{}", "a".repeat(198), "b".repeat(30));
        let sanitized = sanitize_segment(&long_trailing_dots);
        assert!(sanitized.len() <= 200);
        assert!(!sanitized.ends_with('.') && !sanitized.ends_with(' '));
    }

    #[test]
    fn extension_rejects_spaces_and_dotfiles() {
        assert_eq!(extension_of("paper.pdf").as_deref(), Some("pdf"));
        assert_eq!(extension_of("archive.tar.gz").as_deref(), Some("gz"));
        assert_eq!(extension_of(".hidden"), None);
        assert_eq!(extension_of("/Papers/Dr.%20Smith"), None);
        assert_eq!(extension_of("/Papers/Dr. Smith"), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_manifest_separators_and_traversal() {
        let root = Path::new(r"C:\vxug-downloads");
        assert!(safe_join(root, Path::new(r"Builders\README.md")).is_ok());
        assert!(safe_join(root, Path::new(r"..\escape.pdf")).is_err());
        assert!(safe_join(root, Path::new(r"C:\Windows\system32")).is_err());
    }

    #[test]
    fn path_escape_rejected() {
        let root = Path::new("/tmp/downloads");
        assert!(safe_join(root, Path::new("a/b.pdf")).is_ok());
        assert!(safe_join(root, Path::new("../escape.pdf")).is_err());
        assert!(safe_join(root, Path::new("/etc/passwd")).is_err());
    }

    #[test]
    fn live_host_alternates() {
        assert_eq!(
            alternate_live_url("https://papers.vx-underground.org/papers/a.pdf").as_deref(),
            Some("https://vx-underground.org/Papers/a.pdf")
        );
        assert_eq!(
            alternate_live_url("https://vx-underground.org/Papers/a.pdf").as_deref(),
            Some("https://papers.vx-underground.org/papers/a.pdf")
        );
        assert_eq!(
            alternate_live_url("https://samples.vx-underground.org/root/Papers/a.pdf").as_deref(),
            Some("https://papers.vx-underground.org/papers/a.pdf")
        );
        assert_eq!(
            alternate_live_url("https://samples.vx-underground.org/Builders/x.zip").as_deref(),
            Some("https://vx-underground.org/Builders/x.zip")
        );
        assert_eq!(alternate_live_url("https://example.com/a.pdf"), None);
    }

    #[test]
    fn archive_host_alternates() {
        assert_eq!(
            alternate_archive_url("https://papers.vx-underground.org/papers/a.pdf").as_deref(),
            Some("https://samples.vx-underground.org/Papers/a.pdf")
        );
        assert_eq!(
            alternate_archive_url("https://samples.vx-underground.org/Papers/a.pdf").as_deref(),
            Some("https://papers.vx-underground.org/papers/a.pdf")
        );
        assert_eq!(
            alternate_archive_url("https://vx-underground.org/Builders/x.zip").as_deref(),
            Some("https://samples.vx-underground.org/Builders/x.zip")
        );
        assert_eq!(
            alternate_archive_url(
                "https://s3.us-east-005.backblazeb2.com/vx-underground-main/Papers/x.pdf?X-Amz-Signature=abc"
            )
            .as_deref(),
            Some("https://vx-underground.org/Papers/x.pdf")
        );
        assert_eq!(alternate_archive_url("https://example.com/a.pdf"), None);
    }
}
