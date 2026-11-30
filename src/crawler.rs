use anyhow::{Context, Result, anyhow};
use percent_encoding::percent_decode_str;
use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use url::Url;

use crate::cf::CfMode;
use crate::http::Fetcher;
use crate::manifest::FileEntry;
use crate::util::{
    canonical_url, extension_allowed, extension_of, origin_root, parse_size, resolve_url,
    rewrite_file_host, sanitize_segment, url_path_to_relative,
};
use crate::wayback::WaybackClient;

static SEL_ANCHORS: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a[href]").expect("anchor selector"));
static SEL_TABLE_ROWS: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("table#list tbody tr, table tbody tr, table tr").expect("row selector")
});
static SEL_TD_SIZE: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("td.size").expect("size cell selector"));
static SEL_TD_DATE: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("td.date").expect("date cell selector"));
static SEL_PHX: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("[phx-click]").expect("phx selector"));
static SEL_LIVE_ROWS: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("#file-display tr, #file-display > div, div.grid.content-around")
        .expect("live row selector")
});
static SEL_LIVE_CONTAINER: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("#file-display, #directory-tree").expect("live container selector")
});
static SEL_OLD_FOLDER: LazyLock<Selector> = LazyLock::new(|| {
    Selector::parse("div.cursor-pointer span.text-white.text-xs.truncate").expect("folder selector")
});
static RE_SIZE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Size:\s*([0-9][0-9.,]*\s*(?:[KMGT]i?B|B|bytes?))").expect("size regex")
});
static RE_MODIFIED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Last modified:\s*([0-9][0-9/.: -]*)").expect("modified regex")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    FancyIndex,
    LiveView,
    Generic,
}

#[derive(Debug, Clone)]
pub struct RawFile {
    pub url: Url,
    pub name: String,
    pub size: Option<u64>,
    pub modified: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedPage {
    pub kind: Option<PageKind>,
    pub directories: Vec<Url>,
    pub files: Vec<RawFile>,
}

#[derive(Debug, Clone)]
pub struct ParseOptions {
    pub extensions: Vec<String>,
    pub host_rewrites: Vec<(String, String)>,
    pub rewrite_samples: bool,
}

#[derive(Debug, Clone)]
pub struct CrawlOptions {
    pub start_url: Url,
    pub output_dir: PathBuf,
    pub extensions: Vec<String>,
    pub host_rewrites: Vec<(String, String)>,
    pub rewrite_samples: bool,
    pub max_depth: usize,
    pub max_pages: usize,
    pub include: Option<String>,
    pub exclude: Option<String>,
    pub layout: Layout,
    pub fallback_wayback: bool,
    pub verbose: bool,
    pub quiet: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Layout {
    /// Keep the path relative to the start URL, prepending the leaf folder for convenience.
    Auto,
    /// Preserve the full site path below the start URL.
    Mirror,
    /// Strip the start directory entirely.
    Relative,
}

#[derive(Debug, Default)]
pub struct CrawlResult {
    pub files: Vec<FileEntry>,
    pub pages: usize,
    pub errors: Vec<String>,
    pub used_wayback: bool,
    pub visited: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CrawlProgress {
    pub pages: usize,
    pub files: usize,
    pub current: Url,
    pub archived: bool,
}

pub type CrawlProgressFn = Arc<dyn Fn(CrawlProgress) + Send + Sync>;

pub struct Crawler {
    fetcher: Option<Fetcher>,
    wayback: WaybackClient,
    options: CrawlOptions,
    include: Option<Regex>,
    exclude: Option<Regex>,
    progress: Option<CrawlProgressFn>,
}

impl Crawler {
    pub fn new(
        fetcher: Option<Fetcher>,
        wayback: WaybackClient,
        options: CrawlOptions,
    ) -> Result<Self> {
        let include = options
            .include
            .as_deref()
            .map(Regex::new)
            .transpose()
            .context("invalid --include regex")?;
        let exclude = options
            .exclude
            .as_deref()
            .map(Regex::new)
            .transpose()
            .context("invalid --exclude regex")?;
        Ok(Self {
            fetcher,
            wayback,
            options,
            include,
            exclude,
            progress: None,
        })
    }

    pub fn with_progress<F>(mut self, callback: F) -> Self
    where
        F: Fn(CrawlProgress) + Send + Sync + 'static,
    {
        self.progress = Some(Arc::new(callback));
        self
    }

    pub async fn run(&mut self) -> Result<CrawlResult> {
        let mut result = CrawlResult::default();
        let mut scope = Scope::new(&self.options.start_url, &self.options.host_rewrites);
        let mut queue = VecDeque::from([(self.options.start_url.clone(), 0usize)]);
        let mut visited = HashSet::new();
        let mut seen_files = HashSet::new();
        let mut seen_paths = HashSet::new();
        let mut page_limit_reached = false;

        while let Some((directory, depth)) = queue.pop_front() {
            if self.options.max_pages > 0 && result.pages >= self.options.max_pages {
                page_limit_reached = true;
                break;
            }
            let key = directory_key(&directory);
            if !visited.insert(key.clone()) {
                continue;
            }
            if !self.options.quiet {
                eprintln!("[crawl] {directory}");
            }
            let fetched = match self.fetch_page(&directory).await {
                Ok(fetched) => fetched,
                Err(error) => {
                    let message = format!("{directory}: {error:#}");
                    if !self.options.quiet {
                        eprintln!("[!] {message}");
                    }
                    result.errors.push(message);
                    continue;
                }
            };
            if fetched.archived {
                result.used_wayback = true;
            }
            if depth == 0 && !fetched.archived {
                scope.rebase(&fetched.base_url);
            }
            result.pages += 1;
            result.visited.push(key);
            let parsed = parse_page(
                &fetched.html,
                &fetched.base_url,
                &ParseOptions {
                    extensions: self.options.extensions.clone(),
                    host_rewrites: self.options.host_rewrites.clone(),
                    rewrite_samples: self.options.rewrite_samples,
                },
            );
            if parsed.kind.is_none() {
                let message = format!("{directory}: could not recognize the page layout");
                result.errors.push(message);
                continue;
            }
            if !self.options.quiet && (!parsed.files.is_empty() || !parsed.directories.is_empty()) {
                eprintln!(
                    "[crawl]   {} dirs, {} files{}",
                    parsed.directories.len(),
                    parsed.files.len(),
                    if fetched.archived { " (archived)" } else { "" }
                );
            }

            if depth < self.options.max_depth {
                for child in parsed.directories {
                    if !scope.contains_dir(&child) {
                        continue;
                    }
                    if visited.contains(&directory_key(&child)) {
                        continue;
                    }
                    queue.push_back((child, depth + 1));
                }
            }

            for file in parsed.files {
                if !scope.allows_file(&file.url) {
                    continue;
                }
                let name = if file.name.trim().is_empty() {
                    file.url
                        .path_segments()
                        .and_then(|mut s| s.next_back())
                        .map(|s| percent_decode_str(s).decode_utf8_lossy().to_string())
                        .unwrap_or_else(|| "download.bin".into())
                } else {
                    file.name.clone()
                };
                if !extension_allowed(&name, &self.options.extensions) {
                    continue;
                }
                let searchable = format!("{}{}", file.url, name);
                if let Some(include) = &self.include
                    && !include.is_match(&searchable)
                {
                    continue;
                }
                if let Some(exclude) = &self.exclude
                    && exclude.is_match(&searchable)
                {
                    continue;
                }
                let url_key = normalize_file_url(&file.url);
                if !seen_files.insert(url_key) {
                    continue;
                }
                let mut relative = self.relative_path(&file.url);
                if relative.as_os_str().is_empty() {
                    relative = PathBuf::from(sanitize_segment(&name));
                }
                relative = unique_path(relative, &mut seen_paths);
                result.files.push(FileEntry {
                    url: file.url.to_string(),
                    path: relative.to_string_lossy().replace('\\', "/"),
                    name,
                    size: file.size,
                    modified: file.modified,
                    source_page: fetched.base_url.to_string(),
                    status: crate::manifest::FileStatus::Pending,
                    error: None,
                    archived: fetched.archived,
                });
            }
            if let Some(callback) = &self.progress {
                callback(CrawlProgress {
                    pages: result.pages,
                    files: result.files.len(),
                    current: directory.clone(),
                    archived: fetched.archived,
                });
            }
        }

        if page_limit_reached && !self.options.quiet {
            eprintln!(
                "[*] Reached --max-pages limit ({} pages)",
                self.options.max_pages
            );
        }
        Ok(result)
    }

    async fn fetch_page(&self, directory: &Url) -> Result<Fetched> {
        let url = directory.as_str();
        let is_wayback_mode = self
            .fetcher
            .as_ref()
            .is_some_and(|f| f.mode() == CfMode::Wayback);
        if is_wayback_mode || (self.fetcher.is_none() && self.options.fallback_wayback) {
            let page = self.wayback.fetch_page(url).await?;
            return Ok(Fetched {
                html: page.html,
                archived: true,
                base_url: directory.clone(),
            });
        }
        let fetcher = self
            .fetcher
            .as_ref()
            .ok_or_else(|| anyhow!("no live HTTP session configured"))?;
        match fetcher.fetch(url).await {
            Ok(page) => {
                let base_url = Url::parse(&page.final_url).unwrap_or_else(|_| directory.clone());
                Ok(Fetched {
                    html: page.html,
                    archived: false,
                    base_url,
                })
            }
            Err(error) => {
                if self.options.fallback_wayback {
                    match self.wayback.fetch_page(url).await {
                        Ok(page) => {
                            eprintln!(
                                "[!] Live fetch failed; using archived copy from {}: {error:#}",
                                page.year
                            );
                            Ok(Fetched {
                                html: page.html,
                                archived: true,
                                base_url: directory.clone(),
                            })
                        }
                        Err(archive_error) => Err(anyhow!(
                            "live fetch failed ({error:#}); archive fallback failed ({archive_error:#})"
                        )),
                    }
                } else {
                    Err(error)
                }
            }
        }
    }

    fn relative_path(&self, file_url: &Url) -> PathBuf {
        relative_output_path(&self.options.start_url, file_url, self.options.layout)
    }
}

/// Compute the local path for a downloaded file. Shared by the crawler and the
/// interactive TUI so both produce the same directory layout.
pub fn relative_output_path(start_url: &Url, file_url: &Url, layout: Layout) -> PathBuf {
    let original_base = start_url.path().trim_end_matches('/');
    // The main UI uses /Papers while the file host uses /papers. Normalize
    // the first segment so a site crawl still writes "ICS SCADA/...".
    let base_path = normalized_papers_path(original_base);
    let storage_path = crate::util::storage_site_path(file_url);
    let file_path = normalized_papers_path(&storage_path);
    let stripped = if base_path.is_empty() || base_path == "/" {
        file_path.as_str()
    } else {
        file_path
            .strip_prefix(&base_path)
            .unwrap_or(file_path.as_str())
    };
    let mut relative = url_path_to_relative(stripped);
    if layout == Layout::Mirror {
        return url_path_to_relative(&storage_path);
    }
    if layout == Layout::Auto {
        let segments: Vec<&str> = base_path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() > 1 {
            let leaf = segments.last().copied().unwrap_or("");
            let known_root = matches!(
                leaf.to_ascii_lowercase().as_str(),
                "papers" | "archive" | "translations" | "vxug" | "h2hc" | "vb"
            );
            if !known_root {
                let mut prefixed = PathBuf::from(sanitize_segment(leaf));
                prefixed.push(relative);
                relative = prefixed;
            }
        }
    }
    relative
}

struct Fetched {
    html: String,
    archived: bool,
    /// Final URL after redirects. Archived pages keep the original URL because
    /// their links are rewritten to the original site, not to web.archive.org.
    base_url: Url,
}

struct Scope {
    host: String,
    path: String,
    rewrite_hosts: HashSet<String>,
}

impl Scope {
    fn new(start: &Url, rewrites: &[(String, String)]) -> Self {
        let mut rewrite_hosts = HashSet::new();
        for (from, to) in rewrites {
            rewrite_hosts.insert(from.to_ascii_lowercase());
            rewrite_hosts.insert(to.to_ascii_lowercase());
        }
        Self {
            host: start.host_str().unwrap_or("").to_ascii_lowercase(),
            path: start.path().trim_end_matches('/').to_string(),
            rewrite_hosts,
        }
    }

    fn rebase(&mut self, url: &Url) {
        if let Some(host) = url.host_str() {
            self.host = host.to_ascii_lowercase();
        }
        let path = url.path().trim_end_matches('/');
        if !path.is_empty() {
            self.path = path.to_string();
        }
    }

    fn contains_dir(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        if host != self.host && !self.rewrite_hosts.contains(&host) {
            return false;
        }
        let path = url.path();
        if self.path.is_empty() || self.path == "/" {
            return true;
        }
        path == self.path || path.starts_with(&format!("{}/", self.path))
    }

    fn allows_file(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or("").to_ascii_lowercase();
        host == self.host
            || self.rewrite_hosts.contains(&host)
            || host == "papers.vx-underground.org"
            || host == "samples.vx-underground.org"
            || host == "vx-underground.org"
            || host.ends_with(".vx-underground.org")
            || crate::util::is_storage_host(&host)
    }
}

pub fn parse_page(html: &str, page_url: &Url, options: &ParseOptions) -> ParsedPage {
    let document = Html::parse_document(html);
    let lower = html.to_ascii_lowercase();
    let is_fancy = document.select(&SEL_TABLE_ROWS).next().is_some()
        && (html.contains("File Name") || html.contains("Parent directory"));
    let is_live = html.contains("phx-click")
        || html.contains("id=\"file-display\"")
        || html.contains("data-phx-main");
    if is_fancy {
        let mut parsed = parse_fancy_index(&document, page_url, options);
        parsed.kind = Some(PageKind::FancyIndex);
        return parsed;
    }
    if is_live {
        let mut parsed = parse_liveview(&document, page_url, options);
        parsed.kind = Some(PageKind::LiveView);
        return parsed;
    }
    let mut parsed = parse_generic(&document, page_url, options);
    if !parsed.files.is_empty()
        || !parsed.directories.is_empty()
        || lower.contains("directory")
        || lower.contains("papers")
    {
        parsed.kind = Some(PageKind::Generic);
    }
    parsed
}

fn parse_fancy_index(document: &Html, page_url: &Url, options: &ParseOptions) -> ParsedPage {
    let mut parsed = ParsedPage::default();
    for row in document.select(&SEL_TABLE_ROWS) {
        let Some(anchor) = row.select(&SEL_ANCHORS).next() else {
            continue;
        };
        let Some(href) = anchor.value().attr("href") else {
            continue;
        };
        let text = clean_text(anchor.text().collect::<Vec<_>>().join(" "));
        if text.eq_ignore_ascii_case("parent directory/") || href == "../" || href == ".." {
            continue;
        }
        if href.starts_with('?') || href.starts_with('#') {
            continue;
        }
        let Some(mut url) = resolve_url(page_url, href) else {
            continue;
        };
        rewrite_file_host(&mut url, &options.host_rewrites, options.rewrite_samples);
        let is_dir = href.ends_with('/')
            || text.ends_with('/')
            || (text.is_empty() && extension_of(url.path()).is_none());
        if is_dir {
            if url.as_str() != page_url.as_str() {
                parsed.directories.push(url);
            }
            continue;
        }
        let name = if text.is_empty() {
            file_name_from_url(&url)
        } else {
            text.trim_end_matches('/').to_string()
        };
        if !extension_allowed(&name, &options.extensions)
            && !extension_allowed(url.as_str(), &options.extensions)
        {
            continue;
        }
        let size = row
            .select(&SEL_TD_SIZE)
            .next()
            .map(|e| clean_text(e.text().collect::<Vec<_>>().join(" ")))
            .and_then(|s| parse_size(&s));
        let modified = row
            .select(&SEL_TD_DATE)
            .next()
            .map(|e| clean_text(e.text().collect::<Vec<_>>().join(" ")))
            .filter(|s| !s.is_empty() && s != "-");
        parsed.files.push(RawFile {
            url,
            name,
            size,
            modified,
        });
    }
    parsed
}

fn parse_liveview(document: &Html, page_url: &Url, options: &ParseOptions) -> ParsedPage {
    let mut parsed = ParsedPage::default();
    let mut seen_files = HashSet::new();
    let mut seen_dirs = HashSet::new();

    // 1. Folder links are Phoenix LiveView events carrying the directory path.
    for element in document.select(&SEL_PHX) {
        let Some(attribute) = element.value().attr("phx-click") else {
            continue;
        };
        let Some(path) = extract_change_directory(attribute) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        // Phoenix sends a site-root-relative path (for example
        // "Papers/ICS SCADA/" or "Papers/C#/"). Push segments directly so `#`
        // and `?` in folder names are percent-encoded instead of treated as
        // URL fragments or query strings.
        let mut url = origin_root(page_url);
        let trailing_slash = path.ends_with('/');
        let Ok(mut segments) = url.path_segments_mut() else {
            continue;
        };
        segments.clear();
        for segment in path.trim_matches('/').split('/').filter(|s| !s.is_empty()) {
            segments.push(segment);
        }
        if trailing_slash {
            segments.push("");
        }
        drop(segments);
        if url.as_str().trim_end_matches('/') == page_url.as_str().trim_end_matches('/') {
            continue;
        }
        if seen_dirs.insert(directory_key(&url)) {
            parsed.directories.push(url);
        }
    }

    // 2. Older static folder markup. The current LiveView sidebar also uses
    // these Tailwind classes for breadcrumbs, so only use this fallback when
    // there were no phx-click directory events at all.
    if parsed.directories.is_empty() {
        for element in document.select(&SEL_OLD_FOLDER) {
            let text = clean_text(element.text().collect::<Vec<_>>().join(" "));
            if text.is_empty() {
                continue;
            }
            if let Some(url) = resolve_url(page_url, &format!("{}/", text.trim_end_matches('/')))
                && seen_dirs.insert(directory_key(&url))
            {
                parsed.directories.push(url);
            }
        }
    }

    // 3. File links, including the icon-only download buttons.
    let mut rows: Vec<ElementRef> = document.select(&SEL_LIVE_ROWS).collect();
    // Only scan the whole document for file anchors on old LiveView pages
    // without the current file/directory containers. The modern landing page
    // has an empty #file-display; scanning it would collect CSS/JS assets as
    // downloadable files when --extensions all is used.
    let fallback_rows = rows.is_empty() && document.select(&SEL_LIVE_CONTAINER).next().is_none();
    if fallback_rows {
        rows = vec![document.root_element()];
    }
    for row in rows {
        let (size, modified) = if fallback_rows {
            (None, None)
        } else {
            let row_text = clean_text(row.text().collect::<Vec<_>>().join(" "));
            let size = RE_SIZE
                .captures(&row_text)
                .and_then(|c| c.get(1))
                .and_then(|m| parse_size(m.as_str()));
            let modified = RE_MODIFIED
                .captures(&row_text)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().trim().to_string());
            (size, modified)
        };
        for anchor in row.select(&SEL_ANCHORS) {
            let Some(href) = anchor.value().attr("href") else {
                continue;
            };
            let Some(mut url) = resolve_url(page_url, href) else {
                continue;
            };
            // With --extensions all, only anchors that actually look like files
            // are files; otherwise navigation/breadcrumb links would be
            // downloaded as HTML.
            if extension_of(url.path()).is_none() {
                continue;
            }
            if !extension_allowed(url.path(), &options.extensions) {
                continue;
            }
            rewrite_file_host(&mut url, &options.host_rewrites, options.rewrite_samples);
            if !seen_files.insert(url.to_string()) {
                continue;
            }
            let name = {
                let text = clean_text(anchor.text().collect::<Vec<_>>().join(" "));
                if text.is_empty() || text.eq_ignore_ascii_case("download") {
                    file_name_from_url(&url)
                } else {
                    text
                }
            };
            parsed.files.push(RawFile {
                url,
                name,
                size,
                modified: modified.clone(),
            });
        }
    }

    // 4. A few historical pages used plain anchors for folders.
    if parsed.directories.is_empty() {
        let prefix = page_url.path().trim_end_matches('/');
        for anchor in document.select(&SEL_ANCHORS) {
            let Some(href) = anchor.value().attr("href") else {
                continue;
            };
            let Some(url) = resolve_url(page_url, href) else {
                continue;
            };
            if url.host_str() != page_url.host_str() {
                continue;
            }
            if extension_of(url.path()).is_some() || !url.path().starts_with(prefix) {
                continue;
            }
            if seen_dirs.insert(directory_key(&url)) {
                parsed.directories.push(url);
            }
        }
    }

    parsed
}

fn parse_generic(document: &Html, page_url: &Url, options: &ParseOptions) -> ParsedPage {
    let mut parsed = ParsedPage::default();
    let mut seen_files = HashSet::new();
    let mut seen_dirs = HashSet::new();
    let prefix = page_url.path().trim_end_matches('/').to_string();
    for anchor in document.select(&SEL_ANCHORS) {
        let Some(href) = anchor.value().attr("href") else {
            continue;
        };
        let Some(mut url) = resolve_url(page_url, href) else {
            continue;
        };
        if url.host_str() != page_url.host_str() {
            continue;
        }
        if url.as_str().trim_end_matches('/') == page_url.as_str().trim_end_matches('/') {
            continue;
        }
        let looks_like_file = extension_of(url.path()).is_some();
        if looks_like_file && extension_allowed(url.path(), &options.extensions) {
            rewrite_file_host(&mut url, &options.host_rewrites, options.rewrite_samples);
            if seen_files.insert(url.to_string()) {
                let text = clean_text(anchor.text().collect::<Vec<_>>().join(" "));
                parsed.files.push(RawFile {
                    name: if text.is_empty() || text.eq_ignore_ascii_case("download") {
                        file_name_from_url(&url)
                    } else {
                        text
                    },
                    url,
                    size: None,
                    modified: None,
                });
            }
        } else if !looks_like_file
            && url.path().starts_with(&format!("{prefix}/"))
            && seen_dirs.insert(directory_key(&url))
        {
            parsed.directories.push(url);
        }
    }
    parsed
}

fn extract_change_directory(attribute: &str) -> Option<String> {
    let value: Value = serde_json::from_str(attribute).ok()?;
    find_change_directory(&value)
}

fn find_change_directory(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            if map.get("event").and_then(Value::as_str) == Some("change-directory")
                && let Some(path) = map
                    .get("value")
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
            {
                return Some(path.to_string());
            }
            map.values().find_map(find_change_directory)
        }
        Value::Array(array) => array.iter().find_map(find_change_directory),
        _ => None,
    }
}

fn clean_text(text: String) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn file_name_from_url(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut segments| segments.next_back())
        .map(|s| percent_decode_str(s).decode_utf8_lossy().to_string())
        .unwrap_or_else(|| "download.bin".into())
}

fn normalized_papers_path(path: &str) -> String {
    if path
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("/papers"))
    {
        let rest = &path[7..];
        if rest.is_empty() || rest.starts_with('/') {
            return format!("/papers{rest}");
        }
    }
    path.to_string()
}

fn directory_key(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    url.set_query(None);
    let mut text = canonical_url(url.as_str())
        .map(|u| u.to_string())
        .unwrap_or_else(|_| url.to_string());
    while text.ends_with('/') && Url::parse(&text).map(|u| u.path() != "/").unwrap_or(false) {
        text.pop();
    }
    text
}

fn normalize_file_url(url: &Url) -> String {
    let mut url = url.clone();
    url.set_fragment(None);
    let text = url.to_string();
    // Case of the directory tree is meaningful, but the host is not.
    if let Some(scheme_end) = text.find("://") {
        let rest = &text[scheme_end + 3..];
        if let Some(slash) = rest.find('/') {
            let host = rest[..slash].to_ascii_lowercase();
            return format!("{}{}{}", &text[..scheme_end + 3], host, &rest[slash..]);
        }
    }
    text
}

fn unique_path(path: PathBuf, seen: &mut HashSet<String>) -> PathBuf {
    let key = path.to_string_lossy().to_ascii_lowercase();
    if seen.insert(key) {
        return path;
    }
    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for index in 2..10_000 {
        let candidate = parent.join(format!("{stem} ({index}){ext}"));
        if seen.insert(candidate.to_string_lossy().to_ascii_lowercase()) {
            return candidate;
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::DEFAULT_EXTENSIONS;

    fn options() -> ParseOptions {
        ParseOptions {
            extensions: DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
            host_rewrites: Vec::new(),
            rewrite_samples: true,
        }
    }

    #[test]
    fn fancy_index_root() {
        let html = include_str!("../tests/fixtures/fancyindex_root.html");
        let url = Url::parse("https://papers.vx-underground.org/papers/").unwrap();
        let parsed = parse_page(html, &url, &options());
        assert_eq!(parsed.kind, Some(PageKind::FancyIndex));
        let names: Vec<String> = parsed
            .directories
            .iter()
            .map(|u| u.path().trim_end_matches('/').to_string())
            .collect();
        assert!(names.iter().any(|n| n.ends_with("VXUG")));
        assert!(names.iter().any(|n| n.ends_with("h2hc")));

        let html = include_str!("../tests/fixtures/fancyindex_root2.html");
        let url = Url::parse("https://papers.vx-underground.org/").unwrap();
        let parsed = parse_page(html, &url, &options());
        let names: Vec<String> = parsed
            .directories
            .iter()
            .map(|u| u.path().trim_end_matches('/').to_string())
            .collect();
        assert!(names.iter().any(|n| n.ends_with("archive")));
    }

    #[test]
    fn liveview_duqu() {
        let html = include_str!("../tests/fixtures/liveview_duqu.html");
        let url = Url::parse("https://vx-underground.org/Papers/ICS%20SCADA/Duqu").unwrap();
        let parsed = parse_page(html, &url, &options());
        assert_eq!(parsed.kind, Some(PageKind::LiveView));
        assert_eq!(parsed.files.len(), 10, "expected 10 Duqu PDFs");
        assert!(
            parsed
                .files
                .iter()
                .all(|f| f.url.host_str() == Some("papers.vx-underground.org"))
        );
        assert!(
            parsed
                .files
                .iter()
                .any(|f| f.url.as_str().contains("W32.Duqu%20v1.0.pdf"))
        );
        let dirs: Vec<&str> = parsed.directories.iter().map(|u| u.path()).collect();
        assert!(
            dirs.contains(&"/Papers/ICS%20SCADA/"),
            "directories: {dirs:?}"
        );
        assert!(
            !dirs
                .iter()
                .any(|u| u.contains("/Papers/ICS%20SCADA/Papers/")),
            "duplicated directory: {dirs:?}"
        );
    }

    #[test]
    fn fancy_index_synthetic() {
        let html = r#"
<html><body><table id="list"><thead><tr><th>File Name</th><th>File Size</th><th>Date</th></tr></thead>
<tbody>
<tr><td class="link"><a href="../">Parent directory/</a></td><td class="size">-</td><td class="date">-</td></tr>
<tr><td class="link"><a href="?C=N;O=D">Name</a></td><td class="size">-</td><td class="date">-</td></tr>
<tr><td class="link"><a href="Sub%20Folder/">Sub Folder</a></td><td class="size">0</td><td class="date">2024-01-01</td></tr>
<tr><td class="link"><a href="A%20Paper.pdf">A Paper.pdf</a></td><td class="size">10.75 MB</td><td class="date">2024-02-02</td></tr>
<tr><td class="link"><a href="archive.zip">archive.zip</a></td><td class="size">1.5 GB</td><td class="date">2024-03-03</td></tr>
</tbody></table></body></html>"#;
        let url = Url::parse("https://papers.vx-underground.org/papers/Test/").unwrap();
        let parsed = parse_page(html, &url, &options());
        assert_eq!(parsed.files.len(), 2);
        assert_eq!(parsed.directories.len(), 1);
        assert_eq!(parsed.files[0].name, "A Paper.pdf");
        assert_eq!(parsed.files[0].size, Some(11_272_192));
        assert_eq!(parsed.files[1].size, Some(1_610_612_736));
    }

    #[test]
    fn whole_site_root_collections() {
        let html = r#"
<html><body data-phx-main="true">
<button phx-click='[["push",{"value":{"value":"Samples/"},"event":"change-directory"}]]'>Samples</button>
<button phx-click='[["push",{"value":{"value":"Papers/"},"event":"change-directory"}]]'>Papers</button>
<button phx-click='[["push",{"value":{"value":"Malware Analysis/"},"event":"change-directory"}]]'>Malware Analysis</button>
<button phx-click='[["push",{"value":{"value":"Builders/"},"event":"change-directory"}]]'>Builders</button>
<button phx-click='[["push",{"value":{"value":"Art/"},"event":"change-directory"}]]'>Art</button>
<button phx-click='[["push",{"value":{"value":"Archive/"},"event":"change-directory"}]]'>Archive</button>
<div id="file-display"></div>
<a href="/assets/app.css">stylesheet</a>
<a href="/download">Download</a>
</body></html>"#;
        let mut all = options();
        all.extensions.clear();
        let url = Url::parse("https://vx-underground.org/").unwrap();
        let parsed = parse_page(html, &url, &all);
        let dirs: Vec<&str> = parsed.directories.iter().map(|u| u.path()).collect();
        assert_eq!(dirs.len(), 6, "directories: {dirs:?}");
        assert!(dirs.contains(&"/Samples/"));
        assert!(dirs.contains(&"/Builders/"));
        assert!(dirs.contains(&"/Malware%20Analysis/"));
        assert!(
            parsed.files.is_empty(),
            "the landing page's assets/navigation became files: {:?}",
            parsed.files
        );
    }

    #[test]
    fn liveview_table_rows_are_files() {
        let html = r#"
<html><body data-phx-main="true"><div id="file-display"><table><tbody>
<tr><td>MD</td><td>README.md</td><td>124 B</td><td>2025/08/13</td>
<td><a href="https://s3.us-east-005.backblazeb2.com/vx-underground-main/Builders/AnonymousRat/README.md?X-Amz-Signature=x">download</a></td></tr>
<tr><td>7Z</td><td>Anonymous Rat v1.0.7z</td><td>537.8 KB</td><td>2025/08/13</td>
<td><a href="https://s3.us-east-005.backblazeb2.com/vx-underground-main/Builders/AnonymousRat/Anonymous%20Rat%20v1.0.7z?X-Amz-Signature=y">download</a></td></tr>
</tbody></table></div></body></html>"#;
        let url = Url::parse("https://vx-underground.org/Builders/AnonymousRat").unwrap();
        let mut all = options();
        all.extensions.clear();
        let parsed = parse_page(html, &url, &all);
        assert_eq!(parsed.kind, Some(PageKind::LiveView));
        assert!(parsed.files.iter().any(|file| file.name == "README.md"));
        assert!(
            parsed
                .files
                .iter()
                .any(|file| file.name == "Anonymous Rat v1.0.7z")
        );
    }

    #[test]
    fn all_extensions_do_not_turn_generic_directories_into_files() {
        let html = r#"
<html><body>
<a href="Sub/">Sub</a>
<a href="sample.exe">sample.exe</a>
<a href="/">Home</a>
</body></html>"#;
        let mut all = options();
        all.extensions.clear();
        let url = Url::parse("https://example.test/collection/").unwrap();
        let parsed = parse_page(html, &url, &all);
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].name, "sample.exe");
        assert_eq!(parsed.directories.len(), 1);
        assert_eq!(parsed.directories[0].path(), "/collection/Sub/");
    }

    #[test]
    fn phx_json() {
        let attr = r#"[[ "push",{"value":{"value":"Papers/ICS SCADA/Duqu/"},"event":"change-directory"}]]"#;
        assert_eq!(
            extract_change_directory(attr).as_deref(),
            Some("Papers/ICS SCADA/Duqu/")
        );
    }

    #[test]
    fn liveview_encodes_hash_in_folder_names() {
        let html = r#"
<html><body data-phx-main="true">
<button phx-click='[["push",{"value":{"value":"Papers/C#/"},"event":"change-directory"}]]'>C#</button>
<div id="file-display"></div>
</body></html>"#;
        let url = Url::parse("https://vx-underground.org/Papers").unwrap();
        let parsed = parse_page(html, &url, &options());
        assert_eq!(parsed.directories.len(), 1);
        assert_eq!(parsed.directories[0].path(), "/Papers/C%23/");
    }

    #[test]
    fn site_layout_normalizes_papers_host() {
        let start = Url::parse("https://vx-underground.org/Papers").unwrap();
        let file =
            Url::parse("https://papers.vx-underground.org/papers/Windows/AMSI/a.pdf").unwrap();
        let crawler = Crawler::new(
            None,
            WaybackClient::new(None, std::time::Duration::from_secs(1)).unwrap(),
            CrawlOptions {
                start_url: start,
                output_dir: PathBuf::from("Downloads"),
                extensions: Vec::new(),
                host_rewrites: Vec::new(),
                rewrite_samples: true,
                max_depth: 1,
                max_pages: 1,
                include: None,
                exclude: None,
                layout: Layout::Auto,
                fallback_wayback: false,
                verbose: false,
                quiet: true,
            },
        )
        .unwrap();
        assert_eq!(
            crawler.relative_path(&file).to_string_lossy(),
            "Windows/AMSI/a.pdf"
        );
    }

    #[test]
    fn storage_paths_map_to_site_layout() {
        let start = Url::parse("https://vx-underground.org/Papers").unwrap();
        let file = Url::parse(
            "https://s3.us-east-005.backblazeb2.com/vx-underground-main/Papers/ICS%20SCADA/Duqu/x.pdf?X-Amz-Signature=abc",
        )
        .unwrap();
        assert_eq!(
            relative_output_path(&start, &file, Layout::Auto).to_string_lossy(),
            "ICS SCADA/Duqu/x.pdf"
        );
    }

    #[test]
    fn storage_hosts_are_in_scope() {
        let start = Url::parse("https://vx-underground.org/Papers").unwrap();
        let scope = Scope::new(&start, &[]);
        assert!(scope.allows_file(
            &Url::parse(
                "https://s3.us-east-005.backblazeb2.com/vx-underground-main/Papers/x.pdf?X-Amz-Signature=abc"
            )
            .unwrap()
        ));
    }

    #[test]
    fn rewrite_targets_are_in_scope() {
        let start = Url::parse("http://127.0.0.1/papers/").unwrap();
        let scope = Scope::new(&start, &[("127.0.0.1".into(), "localhost".into())]);
        assert!(scope.allows_file(&Url::parse("http://localhost/papers/a.pdf").unwrap()));
        assert!(scope.contains_dir(&Url::parse("http://localhost/papers/sub/").unwrap()));
    }

    #[test]
    fn relative_layout() {
        let start = Url::parse("https://papers.vx-underground.org/papers/").unwrap();
        let file =
            Url::parse("https://papers.vx-underground.org/papers/ICS%20SCADA/Duqu/a.pdf").unwrap();
        let crawler = Crawler::new(
            None,
            WaybackClient::new(None, std::time::Duration::from_secs(1)).unwrap(),
            CrawlOptions {
                start_url: start,
                output_dir: PathBuf::from("Downloads"),
                extensions: Vec::new(),
                host_rewrites: Vec::new(),
                rewrite_samples: true,
                max_depth: 1,
                max_pages: 1,
                include: None,
                exclude: None,
                layout: Layout::Auto,
                fallback_wayback: false,
                verbose: false,
                quiet: true,
            },
        )
        .unwrap();
        assert_eq!(
            crawler.relative_path(&file).to_string_lossy(),
            "ICS SCADA/Duqu/a.pdf"
        );
    }
}
