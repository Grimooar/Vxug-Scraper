use anyhow::{Context, Result, anyhow};
use futures::{StreamExt, stream};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;
use wreq::header::{
    ACCEPT, ACCEPT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE,
    REFERER, USER_AGENT,
};

use crate::cf::CfMode;
use crate::http::{Fetcher, apply_client_hints, retry_after};
use crate::manifest::{FileEntry, FileStatus};
use crate::util::{
    DEFAULT_EXTENSIONS, extension_of, human_bytes, is_html_like, magic_ok, safe_join, sleep_jitter,
};
use crate::wayback::WaybackClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Engine {
    Auto,
    Http,
    Aria,
}

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub output_dir: PathBuf,
    pub engine: Engine,
    pub concurrency: usize,
    pub retries: u32,
    pub aria_opts: String,
    pub aria_threshold: Option<u64>,
    pub overwrite: bool,
    pub verify_size: bool,
    pub wayback_fallback: bool,
    pub quiet: bool,
}

#[derive(Debug, Default)]
pub struct DownloadSummary {
    pub downloaded: usize,
    pub archived: usize,
    pub skipped: usize,
    pub failed: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub completed: usize,
    pub total: usize,
    pub failed: usize,
    pub current: Option<String>,
}

pub type DownloadProgressFn = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

#[derive(Debug)]
enum DownloadOutcome {
    Done,
    Archived,
    Skipped,
    Failed,
}

/// Small sidecar next to a .part file. It prevents resuming bytes that belong
/// to a different URL or a different version of the remote file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PartMeta {
    url: String,
    #[serde(default)]
    validator: Option<String>,
    #[serde(default)]
    total: Option<u64>,
}

fn meta_path(part_path: &Path) -> PathBuf {
    let mut value = part_path.as_os_str().to_owned();
    value.push(".meta");
    PathBuf::from(value)
}

fn read_meta(part_path: &Path) -> Option<PartMeta> {
    let text = std::fs::read_to_string(meta_path(part_path)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_meta(part_path: &Path, meta: &PartMeta) {
    if let Ok(json) = serde_json::to_vec(meta) {
        let _ = crate::util::atomic_write(&meta_path(part_path), &json);
    }
}

async fn remove_part_files(part_path: &Path) {
    let _ = tokio::fs::remove_file(part_path).await;
    let _ = tokio::fs::remove_file(meta_path(part_path)).await;
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_owned();
    value.push(suffix);
    PathBuf::from(value)
}

pub struct Downloader {
    fetcher: Fetcher,
    wayback: WaybackClient,
    options: DownloadOptions,
    progress: MultiProgress,
    progress_cb: Option<DownloadProgressFn>,
    /// source_page -> (storage path -> fresh presigned URL)
    storage_refresh: Arc<tokio::sync::Mutex<HashMap<String, HashMap<String, String>>>>,
}

#[derive(Debug)]
enum FetchError {
    Challenge,
    Expired,
    RateLimited(Duration),
    NotFound,
    Restart(String),
    Retry(String),
    Fatal(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Challenge => write!(f, "Cloudflare challenge"),
            Self::Expired => write!(f, "presigned storage URL expired"),
            Self::RateLimited(d) => write!(f, "rate limited for {:.1}s", d.as_secs_f64()),
            Self::NotFound => write!(f, "not found"),
            Self::Restart(message) | Self::Retry(message) | Self::Fatal(message) => {
                write!(f, "{message}")
            }
        }
    }
}

impl Downloader {
    pub fn new(fetcher: Fetcher, wayback: WaybackClient, options: DownloadOptions) -> Self {
        Self {
            fetcher,
            wayback,
            options,
            progress: MultiProgress::new(),
            progress_cb: None,
            storage_refresh: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
        }
    }

    pub fn with_progress<F>(mut self, callback: F) -> Self
    where
        F: Fn(DownloadProgress) + Send + Sync + 'static,
    {
        self.progress_cb = Some(Arc::new(callback));
        self
    }

    /// Backblaze/S3 presigned URLs expire (normally after one hour). Re-fetch
    /// the source directory page and map the old storage path to a fresh URL.
    async fn refresh_storage_url(&self, entry: &FileEntry) -> Option<String> {
        let old = Url::parse(&entry.url).ok()?;
        let old_path = old.path().to_string();
        if entry.source_page.is_empty() {
            return None;
        }
        let mut cache = self.storage_refresh.lock().await;
        if let Some(by_path) = cache.get(&entry.source_page)
            && let Some(url) = by_path.get(&old_path)
        {
            return Some(url.clone());
        }
        let page = self.fetcher.fetch(&entry.source_page).await.ok()?;
        let base = Url::parse(&page.final_url).unwrap_or_else(|_| {
            entry
                .source_page
                .clone()
                .parse()
                .unwrap_or_else(|_| old.clone())
        });
        let document = Html::parse_document(&page.html);
        let selector = Selector::parse("a[href]").ok()?;
        let mut by_path = HashMap::new();
        for anchor in document.select(&selector) {
            let Some(href) = anchor.value().attr("href") else {
                continue;
            };
            let Some(url) = crate::util::resolve_url(&base, href) else {
                continue;
            };
            by_path.insert(url.path().to_string(), url.to_string());
        }
        let found = by_path.get(&old_path).cloned();
        cache.insert(entry.source_page.clone(), by_path);
        found
    }

    pub async fn download_all(&self, files: Vec<FileEntry>) -> (Vec<FileEntry>, DownloadSummary) {
        let concurrency = self.options.concurrency.max(1);
        let mut summary = DownloadSummary::default();
        let mut seen_paths = std::collections::HashSet::new();
        let files: Vec<FileEntry> = files
            .into_iter()
            .filter(|entry| {
                let key = entry.path.replace('\\', "/").to_ascii_lowercase();
                if seen_paths.insert(key) {
                    true
                } else {
                    eprintln!(
                        "[!] manifest contains duplicate output path {}; skipping {}",
                        entry.path, entry.url
                    );
                    false
                }
            })
            .collect();
        let total = files.len();
        let mut completed_count = 0usize;
        let mut completed = Vec::with_capacity(files.len());
        let mut results = stream::iter(
            files
                .into_iter()
                .map(|entry| async move { self.download_one(entry).await }),
        )
        .buffer_unordered(concurrency);
        while let Some((entry, outcome, bytes)) = results.next().await {
            match outcome {
                DownloadOutcome::Done => summary.downloaded += 1,
                DownloadOutcome::Archived => {
                    summary.downloaded += 1;
                    summary.archived += 1;
                }
                DownloadOutcome::Skipped => summary.skipped += 1,
                DownloadOutcome::Failed => summary.failed += 1,
            }
            summary.bytes += bytes;
            completed_count += 1;
            if let Some(callback) = &self.progress_cb {
                callback(DownloadProgress {
                    completed: completed_count,
                    total,
                    failed: summary.failed,
                    current: Some(entry.name.clone()),
                });
            }
            completed.push(entry);
        }
        (completed, summary)
    }

    async fn download_one(&self, mut entry: FileEntry) -> (FileEntry, DownloadOutcome, u64) {
        let final_path = match safe_join(&self.options.output_dir, Path::new(&entry.path)) {
            Ok(path) => path,
            Err(error) => {
                entry.status = FileStatus::Failed;
                entry.error = Some(format!("unsafe output path: {error}"));
                eprintln!(
                    "[!] {}: {}",
                    entry.name,
                    entry.error.as_deref().unwrap_or("")
                );
                return (entry, DownloadOutcome::Failed, 0);
            }
        };
        if let Some(parent) = final_path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(error) = tokio::fs::create_dir_all(parent).await
        {
            entry.status = FileStatus::Failed;
            entry.error = Some(format!("cannot create {}: {error}", parent.display()));
            return (entry, DownloadOutcome::Failed, 0);
        }
        if final_path.exists() && !self.options.overwrite {
            let size_ok = match (self.options.verify_size, entry.size) {
                (true, Some(expected)) => tokio::fs::metadata(&final_path)
                    .await
                    .map(|m| size_close(expected, m.len()))
                    .unwrap_or(false),
                _ => true,
            };
            if size_ok {
                entry.status = FileStatus::Skipped;
                entry.error = None;
                let stale_part = part_path(&final_path);
                remove_part_files(&stale_part).await;
                if !self.options.quiet {
                    eprintln!("[=] exists: {}", entry.path);
                }
                return (entry, DownloadOutcome::Skipped, 0);
            }
            if !self.options.quiet {
                eprintln!("[!] size mismatch for {}; re-downloading", entry.path);
            }
        }

        if self.options.overwrite {
            let stale = part_path(&final_path);
            remove_part_files(&stale).await;
        }
        let part_path = part_path(&final_path);
        let expected_ext = extension_of(&entry.name)
            .or_else(|| extension_of(&entry.url))
            .unwrap_or_else(|| "bin".into());
        // An archived source page does not mean the file itself is only in the
        // archive; still try the live file host first unless --cf-mode wayback
        // was selected.
        let archive_only = self.fetcher.mode() == CfMode::Wayback;
        let mut last_error = String::new();

        if archive_only {
            match self
                .fetch_from_wayback(&entry, &part_path, &final_path, &expected_ext)
                .await
            {
                Ok(bytes) => {
                    entry.status = FileStatus::Archived;
                    entry.archived = true;
                    entry.error = None;
                    return (entry, DownloadOutcome::Archived, bytes);
                }
                Err(error) => {
                    // fetch_from_wayback cleans its own temporary file.
                    entry.status = FileStatus::Failed;
                    entry.error = Some(format!("{error:#}"));
                    eprintln!("[!] archive download failed for {}: {error:#}", entry.name);
                    return (entry, DownloadOutcome::Failed, 0);
                }
            }
        }

        let engine = self.pick_engine(&entry).await;
        let mut tried_alternate_host = false;
        let mut storage_refreshed = false;
        let mut transient_attempts = 0u32;
        let max_retries = self.options.retries.max(1);
        // Leave headroom for challenge refreshes, expired-URL refreshes,
        // alternate-host fallbacks, and clean range restarts.
        let max_iterations = max_retries + 4;
        for _ in 0..max_iterations {
            let result = match engine {
                Engine::Aria => self.download_aria(&entry, &part_path, &final_path).await,
                _ => {
                    self.download_http(&entry, &part_path, &final_path, &expected_ext)
                        .await
                }
            };
            match result {
                Ok(bytes) => {
                    match validate_and_finish(&part_path, &final_path, &expected_ext, entry.size)
                        .await
                    {
                        Ok(()) => {
                            entry.status = FileStatus::Done;
                            entry.archived = false;
                            entry.error = None;
                            if !self.options.quiet {
                                eprintln!("[+] saved {} ({})", entry.path, human_bytes(bytes));
                            }
                            return (entry, DownloadOutcome::Done, bytes);
                        }
                        Err(error) => {
                            last_error = format!("{error:#}");
                            remove_part_files(&part_path).await;
                            eprintln!("[!] invalid download for {}: {error:#}", entry.name);
                            break;
                        }
                    }
                }
                Err(FetchError::Challenge) => {
                    last_error = "Cloudflare challenge during download".into();
                    if self.fetcher.mode() == CfMode::Direct
                        || self.fetcher.mode() == CfMode::Cookies
                    {
                        break;
                    }
                    eprintln!(
                        "[!] Cloudflare challenge while downloading {}; refreshing session",
                        entry.name
                    );
                    match self.fetcher.refresh_for(&entry.url).await {
                        Ok(()) => continue,
                        Err(error) => {
                            last_error = format!("Cloudflare refresh failed: {error:#}");
                            break;
                        }
                    }
                }
                Err(FetchError::Expired) => {
                    last_error = "presigned storage URL expired".into();
                    if !storage_refreshed
                        && let Some(fresh) = self.refresh_storage_url(&entry).await
                        && fresh != entry.url
                    {
                        eprintln!("[!] Refreshed expired storage URL for {}", entry.name);
                        entry.url = fresh;
                        storage_refreshed = true;
                        continue;
                    }
                    break;
                }
                Err(FetchError::RateLimited(wait)) => {
                    last_error = "rate limited".into();
                    transient_attempts += 1;
                    if transient_attempts >= max_retries {
                        break;
                    }
                    tokio::time::sleep(wait).await;
                }
                Err(FetchError::NotFound) => {
                    last_error = "HTTP 404/410".into();
                    if !tried_alternate_host
                        && let Some(alternate) = crate::util::alternate_live_url(&entry.url)
                        && alternate != entry.url
                    {
                        eprintln!(
                            "[!] {} was not found; trying alternate host {}",
                            entry.name, alternate
                        );
                        entry.url = alternate;
                        tried_alternate_host = true;
                        continue;
                    }
                    break;
                }
                Err(FetchError::Restart(message)) => {
                    last_error = message;
                    continue;
                }
                Err(FetchError::Retry(message)) => {
                    last_error = message;
                    transient_attempts += 1;
                    if transient_attempts >= max_retries {
                        break;
                    }
                    sleep_jitter(Duration::from_millis(800), transient_attempts).await;
                }
                Err(FetchError::Fatal(message)) => {
                    last_error = message;
                    break;
                }
            }
        }

        if self.options.wayback_fallback {
            eprintln!(
                "[!] live download failed for {}; trying Internet Archive",
                entry.name
            );
            match self
                .fetch_from_wayback(&entry, &part_path, &final_path, &expected_ext)
                .await
            {
                Ok(bytes) => {
                    entry.status = FileStatus::Archived;
                    entry.archived = true;
                    entry.error = None;
                    return (entry, DownloadOutcome::Archived, bytes);
                }
                Err(error) => {
                    // The archive writer uses a separate temporary path, so
                    // do not destroy a resumable live .part here.
                    last_error = format!("{last_error}; archive: {error:#}");
                }
            }
        }

        // A live/network failure keeps the .part file so the next run can
        // resume with a Range request. Validation failures already removed it.
        entry.status = FileStatus::Failed;
        entry.error = Some(last_error.clone());
        eprintln!("[!] failed {}: {last_error}", entry.name);
        (entry, DownloadOutcome::Failed, 0)
    }

    async fn fetch_from_wayback(
        &self,
        entry: &FileEntry,
        part_path: &Path,
        final_path: &Path,
        expected_ext: &str,
    ) -> Result<u64> {
        // Keep archive bytes separate from a resumable live .part.
        let archive_part = with_suffix(part_path, ".wayback.part");
        let _ = tokio::fs::remove_file(&archive_part).await;
        let bytes = match self
            .wayback
            .download_to(&entry.url, &archive_part, expected_ext)
            .await
        {
            Ok(bytes) => bytes,
            Err(first_error) => {
                if let Some(alternate) = crate::util::alternate_archive_url(&entry.url) {
                    match self
                        .wayback
                        .download_to(&alternate, &archive_part, expected_ext)
                        .await
                    {
                        Ok(bytes) => bytes,
                        Err(second_error) => {
                            let _ = tokio::fs::remove_file(&archive_part).await;
                            return Err(anyhow!(
                                "{first_error:#}; alternate host {alternate}: {second_error:#}"
                            ));
                        }
                    }
                } else {
                    let _ = tokio::fs::remove_file(&archive_part).await;
                    return Err(first_error);
                }
            }
        };
        if let Err(error) =
            validate_and_finish(&archive_part, final_path, expected_ext, entry.size).await
        {
            let _ = tokio::fs::remove_file(&archive_part).await;
            return Err(error);
        }
        // The archive copy is now complete; discard any live partial.
        remove_part_files(part_path).await;
        if !self.options.quiet {
            eprintln!(
                "[+] saved from archive: {} ({})",
                entry.path,
                human_bytes(bytes)
            );
        }
        Ok(bytes)
    }

    async fn pick_engine(&self, entry: &FileEntry) -> Engine {
        match self.options.engine {
            Engine::Http => Engine::Http,
            Engine::Aria => {
                if aria_available() {
                    Engine::Aria
                } else {
                    eprintln!("[!] aria2c not found; falling back to the HTTP downloader");
                    Engine::Http
                }
            }
            Engine::Auto => {
                if !aria_available() {
                    return Engine::Http;
                }
                let threshold = self.options.aria_threshold;
                let size = match (entry.size, threshold) {
                    (Some(size), _) => Some(size),
                    (None, Some(_)) => self.fetcher.probe_size(&entry.url).await,
                    (None, None) => None,
                };
                match (size, threshold) {
                    (Some(size), Some(threshold)) if size <= threshold => Engine::Http,
                    (None, Some(_)) => Engine::Http,
                    _ => Engine::Aria,
                }
            }
        }
    }

    async fn download_http(
        &self,
        entry: &FileEntry,
        part_path: &Path,
        _final_path: &Path,
        expected_ext: &str,
    ) -> std::result::Result<u64, FetchError> {
        self.fetcher.rate_wait().await;
        let mut start = tokio::fs::metadata(part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let mut meta = read_meta(part_path).unwrap_or_default();
        if start > 0 && (meta.url.is_empty() || meta.url != entry.url) {
            // Never resume bytes that were not written for this URL.
            remove_part_files(part_path).await;
            start = 0;
            meta = PartMeta::default();
        }
        let ua = self.fetcher.user_agent();
        let request = self.fetcher.client().get(&entry.url);
        let mut request = apply_client_hints(request, &ua)
            .header(USER_AGENT, ua)
            .header(ACCEPT, "*/*")
            .header(ACCEPT_ENCODING, "identity")
            .header(REFERER, &entry.source_page);
        if start > 0 {
            if let Some(validator) = &meta.validator {
                request = request.header(IF_RANGE, validator);
            }
            request = request.header(RANGE, format!("bytes={start}-"));
        }
        let response = request
            .send()
            .await
            .map_err(|error| FetchError::Retry(format!("{error}")))?;
        let status = response.status().as_u16();
        let final_url = response.uri().to_string();
        let headers = response.headers().clone();
        let remote_validator = headers
            .get(ETAG)
            .or_else(|| headers.get(LAST_MODIFIED))
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let remote_range = headers
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        self.fetcher.sync_cookies_from_jar_for(&final_url, &headers);
        match status {
            200 => {
                start = 0;
            }
            206 => {
                match remote_range {
                    Some((range_start, _)) if range_start == start => {}
                    _ => {
                        // Server ignored our offset; discard partial and restart from byte 0.
                        remove_part_files(part_path).await;
                        return Err(FetchError::Restart(
                            "server returned an unexpected range; restarting".into(),
                        ));
                    }
                }
                if start > 0 {
                    if let (Some(old), Some(new)) = (&meta.validator, &remote_validator)
                        && old != new
                    {
                        remove_part_files(part_path).await;
                        return Err(FetchError::Restart(
                            "remote file changed while resuming; restarting".into(),
                        ));
                    }
                    if let (Some(old_total), Some((_, Some(new_total)))) =
                        (meta.total, remote_range)
                        && old_total != new_total
                    {
                        remove_part_files(part_path).await;
                        return Err(FetchError::Restart(
                            "remote size changed while resuming; restarting".into(),
                        ));
                    }
                }
            }
            416 => {
                let total = remote_range.and_then(|(_, total)| total);
                if let (Some(total), Ok(on_disk)) = (total, tokio::fs::metadata(part_path).await)
                    && on_disk.len() == total
                {
                    return Ok(total);
                }
                remove_part_files(part_path).await;
                return Err(FetchError::Restart("range rejected; restarting".into()));
            }
            429 => {
                let wait = retry_after(&headers).unwrap_or_else(|| Duration::from_secs(10));
                return Err(FetchError::RateLimited(wait));
            }
            401 | 403 if is_storage_url(&entry.url) => {
                return Err(FetchError::Expired);
            }
            403 | 503 => {
                let body = response.text().await.unwrap_or_default();
                let kind = crate::cf::classify(status, &headers, &body);
                if kind.is_challenge() {
                    return Err(FetchError::Challenge);
                }
                return Err(FetchError::Retry(format!("HTTP {status}")));
            }
            404 | 410 => return Err(FetchError::NotFound),
            _ => return Err(FetchError::Retry(format!("HTTP {status}"))),
        }

        let html_expected = matches!(expected_ext, "html" | "htm" | "xhtml");
        if matches!(status, 200 | 206)
            && let Some(content_type) = headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
        {
            let content_type = content_type.to_ascii_lowercase();
            if content_type.contains("text/html") && !html_expected {
                return Err(FetchError::Challenge);
            }
            let json_expected = matches!(
                expected_ext,
                "json" | "jsonl" | "ndjson" | "har" | "map" | "ipynb"
            );
            if content_type.contains("application/json") && !json_expected {
                return Err(FetchError::Retry(format!(
                    "server returned {content_type}, not a .{expected_ext} file"
                )));
            }
            if content_type.starts_with("text/") && is_binary_extension(expected_ext) {
                return Err(FetchError::Retry(format!(
                    "server returned {content_type}, not a .{expected_ext} file"
                )));
            }
        }
        let total = match status {
            200 => response.content_length(),
            206 => remote_range
                .and_then(|(_, total)| total)
                .or_else(|| response.content_length().map(|len| len + start)),
            _ => None,
        };
        let validator = if status == 206 {
            remote_validator.or_else(|| meta.validator.clone())
        } else {
            remote_validator
        };
        write_meta(
            part_path,
            &PartMeta {
                url: entry.url.clone(),
                validator,
                total,
            },
        );
        let mut file = if start > 0 {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(part_path)
                .await
                .map_err(|e| {
                    FetchError::Retry(format!("cannot open {}: {e}", part_path.display()))
                })?
        } else {
            tokio::fs::File::create(part_path).await.map_err(|e| {
                FetchError::Retry(format!("cannot create {}: {e}", part_path.display()))
            })?
        };
        let bar = self.make_bar(total, &entry.name);
        if start > 0 {
            bar.set_position(start);
        }
        let mut stream = response.bytes_stream();
        let mut written = 0u64;
        let mut first = start == 0;
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    bar.abandon();
                    return Err(FetchError::Retry(format!("stream error: {error}")));
                }
            };
            if first {
                first = false;
                if !html_expected && is_html_like(&chunk) {
                    bar.abandon();
                    drop(file);
                    remove_part_files(part_path).await;
                    return Err(FetchError::Challenge);
                }
            }
            if let Err(error) = file.write_all(&chunk).await {
                bar.abandon();
                return Err(FetchError::Retry(format!("write error: {error}")));
            }
            written += chunk.len() as u64;
            bar.inc(chunk.len() as u64);
        }
        if let Err(error) = file.flush().await {
            bar.abandon();
            return Err(FetchError::Retry(format!("flush error: {error}")));
        }
        bar.finish_and_clear();
        let actual = start + written;
        if let Some(total) = total
            && actual < total
        {
            return Err(FetchError::Retry(format!(
                "truncated download ({actual}/{total} bytes)"
            )));
        }
        Ok(actual)
    }

    async fn download_aria(
        &self,
        entry: &FileEntry,
        part_path: &Path,
        _final_path: &Path,
    ) -> std::result::Result<u64, FetchError> {
        let parent = part_path.parent().unwrap_or(Path::new("."));
        let part_name = part_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| FetchError::Fatal("invalid output file name".into()))?;
        self.fetcher.rate_wait().await;
        write_meta(
            part_path,
            &PartMeta {
                url: entry.url.clone(),
                validator: None,
                total: None,
            },
        );
        let user_agent = self.fetcher.user_agent();
        let mut cmd = tokio::process::Command::new(aria2_binary());
        cmd.arg("-c")
            .arg("--auto-file-renaming=false")
            .arg("--allow-overwrite=true")
            .arg("--remote-time=true")
            .arg("--file-allocation=none")
            .arg("--summary-interval=0")
            .arg("--console-log-level=warn")
            .arg("--max-tries=3")
            .arg("--retry-wait=3")
            .arg("--timeout=60")
            .arg("--connect-timeout=30")
            .arg("--check-certificate=true")
            .arg("--user-agent")
            .arg(&user_agent)
            .arg("-d")
            .arg(parent)
            .arg("-o")
            .arg(part_name);
        for (name, value) in crate::http::client_hint_headers(&user_agent) {
            cmd.arg("--header").arg(format!("{name}: {value}"));
        }
        if let Some(proxy) = self.fetcher.proxy() {
            cmd.arg("--all-proxy").arg(proxy);
        }
        if let Some(cookie) = self.fetcher.cookie_header_for(&entry.url) {
            cmd.arg("--header").arg(format!("Cookie: {cookie}"));
        }
        if !entry.source_page.is_empty() {
            cmd.arg("--header")
                .arg(format!("Referer: {}", entry.source_page));
        }
        for token in self.options.aria_opts.split_whitespace() {
            cmd.arg(token);
        }
        cmd.arg(&entry.url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let output = cmd
            .output()
            .await
            .map_err(|e| FetchError::Fatal(format!("could not start aria2c: {e}")))?;
        if output.status.success() {
            let size = tokio::fs::metadata(part_path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            return Ok(size);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lower = stderr.to_ascii_lowercase();
        if is_storage_url(&entry.url) && (lower.contains("401") || lower.contains("403")) {
            return Err(FetchError::Expired);
        }
        if lower.contains("403") || lower.contains("cloudflare") || lower.contains("just a moment")
        {
            return Err(FetchError::Challenge);
        }
        if lower.contains("404") {
            return Err(FetchError::NotFound);
        }
        Err(FetchError::Retry(format!(
            "aria2c exited {}: {}",
            output.status,
            stderr.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
        )))
    }

    fn make_bar(&self, total: Option<u64>, label: &str) -> ProgressBar {
        if self.options.quiet {
            return ProgressBar::hidden();
        }
        let bar = match total {
            Some(total) if total > 0 => {
                let bar = ProgressBar::new(total);
                bar.set_style(
                    ProgressStyle::with_template(
                        "{prefix:28} [{bar:28.cyan/blue}] {bytes}/{total_bytes} ({percent}%)",
                    )
                    .unwrap()
                    .progress_chars("=>-"),
                );
                bar
            }
            _ => {
                let bar = ProgressBar::new(0);
                bar.set_style(
                    ProgressStyle::with_template("{prefix:28} {spinner} {bytes}").unwrap(),
                );
                bar
            }
        };
        bar.set_prefix(label.chars().take(28).collect::<String>());
        self.progress.add(bar)
    }

    /// Resume aria2c control files left in the output directory.
    pub async fn resume_pending_aria(&self) -> Result<usize> {
        if !aria_available() {
            return Ok(0);
        }
        let mut controls = Vec::new();
        collect_files(&self.options.output_dir, &mut controls);
        let mut resumed = 0;
        for control in controls {
            if control.extension().and_then(|e| e.to_str()) != Some("aria2") {
                continue;
            }
            let mut output = control.clone();
            output.set_extension("");
            let meta = read_meta(&output).or_else(|| read_meta(&with_suffix(&output, ".part")));
            let Some(url) = meta.map(|meta| meta.url).filter(|url| !url.is_empty()) else {
                eprintln!(
                    "[!] aria2 control file {} has no URL sidecar; skipping",
                    control.display()
                );
                continue;
            };
            let Some(parent) = output.parent() else {
                continue;
            };
            let Some(name) = output.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let user_agent = self.fetcher.user_agent();
            let mut cmd = tokio::process::Command::new(aria2_binary());
            cmd.arg("-c")
                .arg("--auto-file-renaming=false")
                .arg("--user-agent")
                .arg(&user_agent)
                .arg("-d")
                .arg(parent)
                .arg("-o")
                .arg(name);
            for (hint, value) in crate::http::client_hint_headers(&user_agent) {
                cmd.arg("--header").arg(format!("{hint}: {value}"));
            }
            if let Some(proxy) = self.fetcher.proxy() {
                cmd.arg("--all-proxy").arg(proxy);
            }
            if let Some(cookie) = self.fetcher.cookie_header_for(&url) {
                cmd.arg("--header").arg(format!("Cookie: {cookie}"));
            }
            for token in self.options.aria_opts.split_whitespace() {
                cmd.arg(token);
            }
            cmd.arg(&url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if cmd.status().await.map(|s| s.success()).unwrap_or(false) {
                if output.extension().and_then(|e| e.to_str()) == Some("part") {
                    let final_path = output.with_extension("");
                    let ext = final_path
                        .file_name()
                        .and_then(|name| extension_of(&name.to_string_lossy()))
                        .unwrap_or_else(|| "bin".into());
                    match validate_and_finish(&output, &final_path, &ext, None).await {
                        Ok(()) => {
                            let _ = tokio::fs::remove_file(&control).await;
                            resumed += 1;
                        }
                        Err(error) => {
                            remove_part_files(&output).await;
                            eprintln!(
                                "[!] aria2c resumed {} but validation failed: {error:#}",
                                output.display()
                            );
                        }
                    }
                } else {
                    let _ = tokio::fs::remove_file(&control).await;
                    resumed += 1;
                }
            }
        }
        Ok(resumed)
    }
}

fn is_binary_extension(ext: &str) -> bool {
    let lower = ext.to_ascii_lowercase();
    DEFAULT_EXTENSIONS.contains(&lower.as_str())
        || matches!(
            lower.as_str(),
            "exe"
                | "dll"
                | "bin"
                | "so"
                | "elf"
                | "msi"
                | "iso"
                | "img"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
                | "bmp"
                | "ico"
                | "mp3"
                | "mp4"
                | "avi"
                | "mkv"
                | "wav"
                | "flac"
                | "wasm"
                | "jar"
                | "apk"
                | "deb"
                | "rpm"
                | "dmg"
                | "pyc"
                | "class"
                | "o"
                | "obj"
                | "lib"
                | "a"
                | "pdb"
                | "sqlite"
                | "db"
                | "dat"
                | "pcap"
                | "pcapng"
                | "dmp"
        )
}

fn is_storage_url(url: &str) -> bool {
    Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(crate::util::is_storage_host))
        .unwrap_or(false)
}

fn size_close(expected: u64, actual: u64) -> bool {
    if expected == 0 {
        return true;
    }
    let diff = expected.abs_diff(actual);
    diff <= 64 * 1024 || (diff as f64 / expected as f64) <= 0.02
}

fn part_path(final_path: &Path) -> PathBuf {
    let mut value = final_path.as_os_str().to_owned();
    value.push(".part");
    PathBuf::from(value)
}

async fn validate_and_finish(
    part_path: &Path,
    final_path: &Path,
    expected_ext: &str,
    expected_size: Option<u64>,
) -> Result<()> {
    let metadata = tokio::fs::metadata(part_path)
        .await
        .with_context(|| format!("downloaded file is missing: {}", part_path.display()))?;
    if metadata.len() == 0 {
        return Err(anyhow!("downloaded file is empty"));
    }
    // Directory indexes only show rounded sizes ("10.75 MB"), so use them as a
    // sanity check rather than an exact byte count.
    if let Some(expected) = expected_size
        && !size_close(expected, metadata.len())
    {
        eprintln!(
            "[!] size differs from index for {}: {} vs {}",
            final_path.display(),
            metadata.len(),
            expected
        );
    }
    let mut file = tokio::fs::File::open(part_path).await?;
    let mut header = [0u8; 512];
    let read = file.read(&mut header).await?;
    // Close the file handle before renaming; Windows rejects renaming open files.
    drop(file);
    if !magic_ok(expected_ext, &header[..read]) {
        return Err(anyhow!(
            "content does not match .{expected_ext} (first bytes: {:?})",
            String::from_utf8_lossy(&header[..read.min(16)])
        ));
    }
    if final_path.exists() {
        let _ = tokio::fs::remove_file(final_path).await;
    }
    tokio::fs::rename(part_path, final_path)
        .await
        .with_context(|| format!("cannot move download into place: {}", final_path.display()))?;
    let _ = tokio::fs::remove_file(meta_path(part_path)).await;
    Ok(())
}

fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    if range.trim() == "*" {
        return Some((0, total));
    }
    let start = range.split_once('-')?.0.trim().parse().ok()?;
    Some((start, total))
}

fn find_aria2() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("aria2c");
            if candidate.is_file() {
                return Some(candidate);
            }
            #[cfg(target_os = "windows")]
            {
                let candidate = dir.join("aria2c.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn aria2_binary() -> PathBuf {
    find_aria2().unwrap_or_else(|| {
        if cfg!(windows) {
            PathBuf::from("aria2c.exe")
        } else {
            PathBuf::from("aria2c")
        }
    })
}

fn aria_available() -> bool {
    find_aria2().is_some()
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(
            parse_content_range("bytes 100-199/200"),
            Some((100, Some(200)))
        );
        assert_eq!(parse_content_range("bytes */123"), Some((0, Some(123))));
        assert_eq!(parse_content_range("garbage"), None);
    }

    #[test]
    fn part_names() {
        assert_eq!(
            part_path(Path::new("a/b/file.pdf")),
            PathBuf::from("a/b/file.pdf.part")
        );
    }
}
