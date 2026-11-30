use anyhow::{Result, anyhow};
use futures::StreamExt;
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// Fetch public archived copies through the Internet Archive. This is the last
/// resort when Cloudflare will not let a request through, and it is also a
/// fully independent download engine (`--cf-mode wayback`).
#[derive(Clone)]
pub struct WaybackClient {
    client: wreq::Client,
    years: Vec<i32>,
}

#[derive(Debug, Clone)]
pub struct ArchivePage {
    pub html: String,
    pub final_url: String,
    pub year: i32,
}

impl WaybackClient {
    pub fn new(proxy: Option<&str>, timeout: Duration) -> Result<Self> {
        let mut builder = wreq::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(timeout)
            .redirect(wreq::redirect::Policy::limited(10))
            .user_agent(
                "vxug-scraper/0.2 (paper archiver; +https://github.com/Whitecat18/vxug-scraper)",
            );
        if let Some(proxy) = proxy {
            builder = builder.proxy(wreq::Proxy::all(proxy)?);
        }
        let now = current_year();
        let mut years = vec![now, now - 1, now - 2, 2024, 2023, 2022];
        years.sort_unstable_by(|a, b| b.cmp(a));
        years.dedup();
        Ok(Self {
            client: builder.build()?,
            years,
        })
    }

    fn snapshot_url(&self, year: i32, url: &str) -> String {
        format!("https://web.archive.org/web/{year}id_/{url}")
    }

    pub async fn probe_size(&self, url: &str) -> Option<u64> {
        for year in &self.years {
            let snapshot = self.snapshot_url(*year, url);
            if let Ok(response) = self.client.head(&snapshot).send().await
                && response.status().is_success()
                && let Some(size) = response
                    .headers()
                    .get(wreq::header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .or_else(|| response.content_length())
            {
                return Some(size);
            }
            if let Ok(response) = self
                .client
                .get(&snapshot)
                .header(wreq::header::RANGE, "bytes=0-0")
                .send()
                .await
                && response.status().is_success()
            {
                if let Some(size) = response
                    .headers()
                    .get(wreq::header::CONTENT_RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| {
                        let (_, total) = value.split_once('/')?;
                        total.trim().parse::<u64>().ok()
                    })
                {
                    return Some(size);
                }
                if let Some(size) = response.content_length() {
                    return Some(size);
                }
            }
        }
        None
    }

    pub async fn fetch_page(&self, url: &str) -> Result<ArchivePage> {
        let mut last_error = None;
        for year in &self.years {
            let snapshot = self.snapshot_url(*year, url);
            let response = match self.client.get(&snapshot).send().await {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(anyhow!("{error}"));
                    continue;
                }
            };
            let status = response.status();
            let final_url = response.uri().to_string();
            const MAX_PAGE_BYTES: usize = 16 * 1024 * 1024;
            if let Some(length) = response
                .headers()
                .get(wreq::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<usize>().ok())
                && length > MAX_PAGE_BYTES
            {
                last_error = Some(anyhow!("archived page is too large ({length} bytes)"));
                continue;
            }
            let mut body_bytes = Vec::new();
            let mut stream = response.bytes_stream();
            let mut stream_error = None;
            let mut too_large = false;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => {
                        if body_bytes.len() + chunk.len() > MAX_PAGE_BYTES {
                            too_large = true;
                            break;
                        }
                        body_bytes.extend_from_slice(&chunk);
                    }
                    Err(error) => {
                        stream_error = Some(anyhow!("{error}"));
                        break;
                    }
                }
            }
            if too_large {
                last_error = Some(anyhow!("archived page exceeded {MAX_PAGE_BYTES} bytes"));
                continue;
            }
            if let Some(error) = stream_error {
                last_error = Some(error);
                continue;
            }
            let body = String::from_utf8_lossy(&body_bytes).to_string();
            if !status.is_success() || looks_like_archive_error(&body) {
                last_error = Some(anyhow!("HTTP {status} for {snapshot}"));
                continue;
            }
            if !looks_like_html(&body) {
                last_error = Some(anyhow!("archive returned non-HTML content for {snapshot}"));
                continue;
            }
            if looks_like_cf_snapshot(&body) {
                last_error = Some(anyhow!(
                    "snapshot {snapshot} captured a Cloudflare challenge/waiting room"
                ));
                continue;
            }
            let actual_year = snapshot_year(&final_url).unwrap_or(*year);
            return Ok(ArchivePage {
                html: body,
                final_url,
                year: actual_year,
            });
        }
        Err(last_error.unwrap_or_else(|| anyhow!("no archived copy found for {url}")))
    }

    /// Download an archived file into `part_path`. Magic validation and the
    /// final rename are handled by the caller so both live and archived
    /// downloads share the same resume/verification path.
    pub async fn download_to(
        &self,
        url: &str,
        part_path: &Path,
        expected_ext: &str,
    ) -> Result<u64> {
        let mut last_error = None;
        for year in &self.years {
            let snapshot = self.snapshot_url(*year, url);
            let response = match self.client.get(&snapshot).send().await {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(anyhow!("{error}"));
                    continue;
                }
            };
            if !response.status().is_success() {
                last_error = Some(anyhow!("HTTP {} for {snapshot}", response.status()));
                continue;
            }
            if let Some(content_type) = response.headers().get(wreq::header::CONTENT_TYPE) {
                let content_type = content_type.to_str().unwrap_or("");
                if content_type.contains("text/html") {
                    last_error = Some(anyhow!("archive returned HTML instead of a file"));
                    continue;
                }
            }
            if let Some(parent) = part_path.parent()
                && !parent.as_os_str().is_empty()
            {
                tokio::fs::create_dir_all(parent).await?;
            }
            let mut file = tokio::fs::File::create(part_path).await?;
            let mut stream = response.bytes_stream();
            let mut written = 0u64;
            let mut head = Vec::with_capacity(512);
            let mut magic_checked = false;
            let mut bad_magic = false;
            let mut stream_error = None;
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        stream_error = Some(anyhow!("{error}"));
                        break;
                    }
                };
                if !magic_checked {
                    let need = 512usize.saturating_sub(head.len());
                    head.extend_from_slice(&chunk[..chunk.len().min(need)]);
                    if head.len() >= 512 {
                        magic_checked = true;
                        if !crate::util::magic_ok(expected_ext, &head) {
                            bad_magic = true;
                            break;
                        }
                    }
                }
                file.write_all(&chunk).await?;
                written += chunk.len() as u64;
            }
            if stream_error.is_none() && !bad_magic {
                file.flush().await?;
            }
            drop(file);
            if bad_magic
                || (!magic_checked && written > 0 && !crate::util::magic_ok(expected_ext, &head))
            {
                last_error = Some(anyhow!(
                    "archive response does not look like a .{expected_ext} file"
                ));
                let _ = tokio::fs::remove_file(part_path).await;
                continue;
            }
            if let Some(error) = stream_error {
                let _ = tokio::fs::remove_file(part_path).await;
                last_error = Some(error);
                continue;
            }
            if written > 0 && part_path.exists() {
                return Ok(written);
            }
            let _ = tokio::fs::remove_file(part_path).await;
        }
        Err(last_error.unwrap_or_else(|| anyhow!("no archived file found for {url}")))
    }
}

fn snapshot_year(url: &str) -> Option<i32> {
    let rest = url.split_once("/web/")?.1;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 {
        digits[..4].parse().ok()
    } else {
        None
    }
}

fn current_year() -> i32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    // Good enough; 1970 + seconds / average year length.
    1970 + (now / 31_556_952) as i32
}

fn looks_like_archive_error(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("internet archive: temporarily offline")
        || lower.contains("wayback machine has not archived that url")
        || lower.contains("the wayback machine is temporarily offline")
        || lower.contains("this url has been excluded from the wayback machine")
        || lower.contains("<title>404 not found</title>")
        || lower.contains("page not found")
}

fn looks_like_cf_snapshot(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("waiting room powered by cloudflare")
        || lower.contains("you are now in line")
        || lower.contains("_cf_chl_opt")
        || lower.contains("enable javascript and cookies to continue")
        || (lower.contains("just a moment") && lower.contains("challenge"))
}

fn looks_like_html(body: &str) -> bool {
    let head = body.trim_start().to_ascii_lowercase();
    head.starts_with("<!doctype html") || head.starts_with("<html") || head.contains("<title>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_pages() {
        assert!(looks_like_archive_error(
            "<title>Internet Archive: Temporarily Offline</title>"
        ));
        assert!(looks_like_archive_error(
            "The Wayback Machine has not archived that URL."
        ));
        assert!(!looks_like_archive_error(
            "<html><title>Vx Underground</title>"
        ));
    }

    #[test]
    fn years_are_sane() {
        let year = current_year();
        assert!((2025..=2030).contains(&year));
    }

    #[test]
    fn snapshot_year_from_final_url() {
        assert_eq!(
            snapshot_year("https://web.archive.org/web/20220126011251id_/https://x/"),
            Some(2022)
        );
        assert_eq!(snapshot_year("https://example.com/"), None);
    }
}
