use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};
use url::Url;
use wreq::header::{
    ACCEPT, ACCEPT_LANGUAGE, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderMap, RANGE,
    REFERER, RETRY_AFTER, SET_COOKIE, USER_AGENT,
};
use wreq::redirect::Policy;

use crate::cf::{CfMode, CfSolver, ChallengeKind, SolverConfig, classify, guidance};
use crate::cookies::{
    CookieData, apply_to_jar, cookie_header, jar_cookies, merge_cookies, prune_expired,
    save_cookie_file,
};
use crate::util::{extension_of, origin_root, sleep_jitter};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_uas_match_profiles() {
        assert!(default_ua_for("chrome149").contains("Chrome/149"));
        assert!(default_ua_for("firefox").contains("Firefox/151"));
        assert!(default_ua_for("safari").contains("Version/26.4"));
        assert!(default_ua_for("edge").contains("Edg/148"));
    }

    #[test]
    fn client_hints_track_ua() {
        let chrome = client_hint_headers(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36",
        );
        let hint = |name: &str| {
            chrome
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_str())
                .unwrap_or("")
        };
        assert!(hint("sec-ch-ua").contains("v=\"150\""), "{chrome:?}");
        assert_eq!(hint("sec-ch-ua-platform"), "\"Windows\"");
        assert!(
            client_hint_headers("Mozilla/5.0 (X11; Linux) Gecko/20100101 Firefox/151.0").is_empty()
        );
    }
}

#[derive(Clone)]
pub struct Fetcher {
    client: wreq::Client,
    jar: Arc<wreq::cookie::Jar>,
    ua: Arc<RwLock<String>>,
    cookies: Arc<RwLock<Vec<CookieData>>>,
    solver: Arc<CfSolver>,
    rate: Arc<RateLimiter>,
    retries: u32,
    save_cookies: Option<PathBuf>,
    proxy: Option<String>,
    verbose: bool,
    solve_lock: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug, Clone)]
pub struct FetchedPage {
    pub status: u16,
    pub final_url: String,
    pub html: String,
}

pub struct FetcherOptions {
    pub user_agent: String,
    pub emulation: String,
    pub timeout: Duration,
    pub proxy: Option<String>,
    pub retries: u32,
    pub rate_limit: Duration,
    pub save_cookies: Option<PathBuf>,
    pub solver: SolverConfig,
    pub initial_cookies: Vec<CookieData>,
    pub verbose: bool,
}

impl Fetcher {
    pub fn new(options: FetcherOptions) -> Result<Self> {
        let jar = Arc::new(wreq::cookie::Jar::default());
        for cookie in &options.initial_cookies {
            apply_to_jar(
                &jar,
                std::slice::from_ref(cookie),
                "https://vx-underground.org/",
            );
        }
        let mut builder = wreq::Client::builder()
            .cookie_provider(jar.clone())
            // Do not put a total timeout on a multi-gigabyte PDF: use an idle
            // read timeout so slow-but-progressing downloads can finish while
            // stalled connections still fail and resume.
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(options.timeout)
            .redirect(Policy::limited(12));
        if let Some(emulation) = emulation(&options.emulation)? {
            builder = builder.emulation(emulation);
        }
        // Set the UA after emulation: emulation installs a default Chrome UA,
        // and an imported cf_clearance must be paired with the original UA.
        builder = builder.user_agent(options.user_agent.clone());
        if let Some(proxy) = &options.proxy {
            builder = builder.proxy(
                wreq::Proxy::all(proxy).with_context(|| format!("invalid proxy URL: {proxy}"))?,
            );
        }
        let client = builder.build().context("unable to build HTTP client")?;
        let solver = Arc::new(CfSolver::new(options.solver)?);
        Ok(Self {
            client,
            jar,
            ua: Arc::new(RwLock::new(options.user_agent)),
            cookies: Arc::new(RwLock::new(options.initial_cookies)),
            solver,
            rate: Arc::new(RateLimiter::new(options.rate_limit)),
            retries: options.retries.max(1),
            save_cookies: options.save_cookies,
            proxy: options.proxy,
            verbose: options.verbose,
            solve_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub fn client(&self) -> &wreq::Client {
        &self.client
    }

    pub fn user_agent(&self) -> String {
        self.ua.read().unwrap().clone()
    }

    pub fn proxy(&self) -> Option<&str> {
        self.proxy.as_deref()
    }

    pub fn mode(&self) -> CfMode {
        self.solver.mode()
    }

    pub async fn rate_wait(&self) {
        self.rate.wait().await;
    }

    pub fn cookies(&self) -> Vec<CookieData> {
        self.cookies.read().unwrap().clone()
    }

    pub fn cookie_header_for(&self, url: &str) -> Option<String> {
        let known = self.cookies.read().unwrap();
        let from_known = cookie_header(&known, url);
        if from_known.is_some() {
            return from_known;
        }
        let all = jar_cookies(&self.jar);
        cookie_header(&all, url)
    }

    /// Sync cookies set by `headers` into the known cookie list so aria2c and
    /// `--save-cookies` see them without re-binding unrelated host-only cookies
    /// to other hosts (such as Backblaze/S3).
    pub fn sync_cookies_from_jar_for(&self, url: &str, headers: &HeaderMap) {
        let mut set_names = std::collections::HashSet::new();
        for value in headers.get_all(SET_COOKIE) {
            if let Ok(raw) = value.to_str()
                && let Some((name, _)) = raw.split_once('=')
            {
                let name = name.trim().to_ascii_lowercase();
                if !name.is_empty() {
                    set_names.insert(name);
                }
            }
        }
        if set_names.is_empty() {
            return;
        }
        let host = Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string));
        let from_jar: Vec<CookieData> = jar_cookies(&self.jar)
            .into_iter()
            .filter_map(|mut cookie| {
                if !set_names.contains(&cookie.name.to_ascii_lowercase()) {
                    return None;
                }
                if cookie.domain.is_empty() {
                    cookie.domain = host.clone()?;
                }
                Some(cookie)
            })
            .collect();
        if from_jar.is_empty() {
            return;
        }
        merge_cookies(&mut self.cookies.write().unwrap(), from_jar);
    }

    pub async fn fetch(&self, url: &str) -> Result<FetchedPage> {
        self.fetch_with(url, None).await
    }

    pub async fn fetch_with(&self, url: &str, referer: Option<&str>) -> Result<FetchedPage> {
        if matches!(self.mode(), CfMode::Wayback) {
            bail!("--cf-mode wayback does not send live requests");
        }
        let mut last_error: Option<anyhow::Error> = None;
        let mut last_kind = ChallengeKind::None;
        let mut already_solved = false;
        // Solver HTML is a fallback only. It can be a partial Phoenix
        // LiveView shell (document ready but the collection tree has not been
        // rendered yet), so always retry over HTTP with the new cookies first.
        let mut solved_html: Option<(String, String)> = None;

        // One extra request leaves room for the retry after a successful
        // Cloudflare solve, even with --retries 1.
        let max_attempts = self.retries.max(1) + 1;
        for attempt in 1..=max_attempts {
            self.rate.wait().await;
            let ua = self.user_agent();
            let request = self.client.get(url);
            let mut request = apply_client_hints(request, &ua)
                .header(USER_AGENT, ua)
                .header(
                    ACCEPT,
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
                )
                .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9");
            if let Some(referer) = referer {
                request = request.header(REFERER, referer);
            }
            if self.verbose {
                eprintln!("[http] GET {url} (attempt {attempt}/{max_attempts})");
            }
            let response = match request.send().await {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(anyhow!(error));
                    if attempt < self.retries {
                        sleep_jitter(Duration::from_millis(600), attempt).await;
                    }
                    continue;
                }
            };
            let status = response.status().as_u16();
            let final_url = response.uri().to_string();
            let headers = response.headers().clone();
            self.sync_cookies_from_jar_for(&final_url, &headers);
            const MAX_PAGE_BYTES: usize = 16 * 1024 * 1024;
            if let Some(length) = headers
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<usize>().ok())
                && length > MAX_PAGE_BYTES
            {
                last_error = Some(anyhow!(
                    "page body is too large ({length} bytes > {MAX_PAGE_BYTES})"
                ));
                continue;
            }
            if let Some(content_type) = headers
                .get(wreq::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
            {
                let content_type = content_type.to_ascii_lowercase();
                let text_like = content_type.starts_with("text/")
                    || content_type.contains("html")
                    || content_type.contains("xml");
                if !text_like {
                    last_error = Some(anyhow!("expected an HTML page, got {content_type}"));
                    continue;
                }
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
                        stream_error = Some(anyhow!(error));
                        break;
                    }
                }
            }
            if too_large {
                last_error = Some(anyhow!("page body exceeded {MAX_PAGE_BYTES} bytes"));
                continue;
            }
            if let Some(error) = stream_error {
                last_error = Some(error);
                if attempt < self.retries {
                    sleep_jitter(Duration::from_millis(600), attempt).await;
                }
                continue;
            }
            let body = String::from_utf8_lossy(&body_bytes).to_string();
            let kind = classify(status, &headers, &body);
            last_kind = kind;

            if kind == ChallengeKind::RateLimited {
                let wait = retry_after(&headers)
                    .unwrap_or_else(|| Duration::from_secs(5 * attempt.min(6) as u64));
                eprintln!(
                    "[!] HTTP 429 from {url}; waiting {:.1}s before retrying",
                    wait.as_secs_f64()
                );
                tokio::time::sleep(wait).await;
                last_error = Some(anyhow!("rate limited (HTTP 429)"));
                continue;
            }

            if kind.is_challenge() {
                if kind == ChallengeKind::AccessDenied {
                    bail!("{}\nURL: {url}", guidance(kind));
                }
                if matches!(self.mode(), CfMode::Direct | CfMode::Cookies) {
                    bail!("{}\nURL: {url}", guidance(kind));
                }
                if already_solved {
                    if let Some((html, solved_url)) = solved_html.take() {
                        return Ok(FetchedPage {
                            status: 200,
                            final_url: solved_url,
                            html,
                        });
                    }
                    bail!(
                        "Cloudflare still returns a {} after a successful solve.\n{}\nURL: {url}",
                        kind.describe(),
                        guidance(kind)
                    );
                }
                let html = self.solve_and_apply(url).await?;
                already_solved = true;
                if self.verbose {
                    eprintln!(
                        "[http] solver finished for {url}; page_html={}",
                        html.as_ref().map(|(html, _)| html.len()).unwrap_or(0)
                    );
                }
                solved_html = html;
                if self.verbose {
                    eprintln!("[http] retrying {url} with the new session");
                }
                continue;
            }

            if (200..300).contains(&status) {
                return Ok(FetchedPage {
                    status,
                    final_url,
                    html: body,
                });
            }

            last_error = Some(anyhow!("HTTP {status} from {url}"));
            if status == 404 || status == 410 {
                break;
            }
            if attempt < self.retries {
                sleep_jitter(Duration::from_millis(750), attempt).await;
            }
        }

        if let Some((html, solved_url)) = solved_html.take() {
            if self.verbose {
                eprintln!("[http] falling back to solver HTML for {url}");
            }
            return Ok(FetchedPage {
                status: 200,
                final_url: solved_url,
                html,
            });
        }
        if last_kind.is_challenge() {
            bail!("{}\nURL: {url}", guidance(last_kind));
        }
        Err(last_error.unwrap_or_else(|| anyhow!("failed to fetch {url}")))
    }

    /// Ask a solver for fresh Cloudflare cookies, apply them, and return solved
    /// HTML when it corresponds to the requested URL.
    async fn solve_and_apply(&self, url: &str) -> Result<Option<(String, String)>> {
        let _guard = self.solve_lock.lock().await;
        eprintln!("[*] Requesting a Cloudflare session for {url} ...");
        let solved = self.solver.solve(url).await?;
        if solved.cookies.is_empty() && solved.html.is_none() {
            bail!(
                "the {} solver returned neither cookies nor HTML",
                solved.via
            );
        }
        // Drop stale cookies with the same names before installing the new
        // session, otherwise a host-only cf_clearance and a domain cf_clearance
        // can both be sent in the same Cookie header.
        let replaced: std::collections::HashSet<String> = solved
            .cookies
            .iter()
            .map(|cookie| cookie.name.to_ascii_lowercase())
            .collect();
        {
            let mut known = self.cookies.write().unwrap();
            known.retain(|cookie| !replaced.contains(&cookie.name.to_ascii_lowercase()));
            merge_cookies(&mut known, solved.cookies.iter().cloned());
        }
        let request_origin = Url::parse(url).ok().map(|u| origin_root(&u).to_string());
        for cookie in &solved.cookies {
            let scope = cookie.scope_url(url);
            self.jar.remove(cookie.name.clone(), scope.as_str());
            for host in [
                "https://vx-underground.org/",
                "https://papers.vx-underground.org/",
                "https://www.vx-underground.org/",
            ] {
                self.jar.remove(cookie.name.clone(), host);
            }
            if let Some(origin) = &request_origin {
                self.jar.remove(cookie.name.clone(), origin.as_str());
            }
        }
        apply_to_jar(&self.jar, &solved.cookies, url);
        if let Some(ua) = &solved.user_agent {
            *self.ua.write().unwrap() = ua.clone();
        }
        if let Some(path) = &self.save_cookies {
            let cookies = self.cookies.read().unwrap().clone();
            let ua = self.user_agent();
            if let Err(error) = save_cookie_file(path, &cookies, &ua) {
                eprintln!("[!] Could not save cookies to {}: {error}", path.display());
            }
        }
        let names: Vec<&str> = solved.cookies.iter().map(|c| c.name.as_str()).collect();
        eprintln!(
            "[+] Cloudflare session acquired via {} ({} cookies: {})",
            solved.via,
            names.len(),
            names.join(", ")
        );
        if !solved.cookies.iter().any(|c| c.name == "cf_clearance") {
            eprintln!(
                "[!] No cf_clearance cookie was returned. The solver may still be in a queue."
            );
        }
        let solved_url = solved.final_url.unwrap_or_else(|| url.to_string());
        let html = solved
            .html
            .filter(|html| !html.is_empty() && same_page(&solved_url, url))
            .map(|html| (html, solved_url));
        Ok(html)
    }

    /// Refresh Cloudflare cookies after a download receives a challenge page.
    pub async fn refresh_for(&self, url: &str) -> Result<()> {
        let _ = self.solve_and_apply(url).await?;
        Ok(())
    }

    pub async fn probe_size(&self, url: &str) -> Option<u64> {
        let html_expected = matches!(extension_of(url).as_deref(), Some("html" | "htm"));
        self.rate.wait().await;
        let ua = self.user_agent();
        let request = self.client.head(url);
        let response = apply_client_hints(request, &ua)
            .header(USER_AGENT, ua.clone())
            .header(ACCEPT, "*/*")
            .send()
            .await
            .ok()?;
        let final_url = response.uri().to_string();
        self.sync_cookies_from_jar_for(&final_url, response.headers());
        let status = response.status().as_u16();
        let is_html = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
        if response.status().is_success() {
            if is_html && !html_expected {
                return None;
            }
            if let Some(size) = response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .or_else(|| response.content_length())
            {
                return Some(size);
            }
        }
        if !matches!(status, 200 | 400 | 403 | 405 | 501) {
            return None;
        }
        // Some file hosts reject HEAD or omit Content-Length on HEAD.
        self.rate.wait().await;
        let request = self.client.get(url);
        let response = apply_client_hints(request, &ua)
            .header(USER_AGENT, ua)
            .header(ACCEPT, "*/*")
            .header(RANGE, "bytes=0-0")
            .send()
            .await
            .ok()?;
        let final_url = response.uri().to_string();
        self.sync_cookies_from_jar_for(&final_url, response.headers());
        if !response.status().is_success() {
            return None;
        }
        let is_html = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"));
        if is_html && !html_expected {
            return None;
        }
        response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|value| {
                let (_, total) = value.split_once('/')?;
                total.trim().parse::<u64>().ok()
            })
            .or_else(|| response.content_length())
    }

    pub async fn save_cookies_now(&self, quiet: bool) {
        if let Some(path) = &self.save_cookies {
            let cookies = prune_expired(self.cookies.read().unwrap().clone());
            if cookies.is_empty() {
                return;
            }
            let ua = self.user_agent();
            if let Err(error) = save_cookie_file(path, &cookies, &ua) {
                eprintln!("[!] Could not save cookies to {}: {error}", path.display());
            } else if !quiet {
                eprintln!("[+] Session saved to {}", path.display());
            }
        }
    }

    pub fn describe_session(&self) -> String {
        let cookies = self.cookies.read().unwrap();
        let names: Vec<&str> = cookies.iter().map(|c| c.name.as_str()).collect();
        let cf = cookies
            .iter()
            .find(|c| c.name == "cf_clearance")
            .map(|c| {
                c.expires
                    .map(|e| {
                        let remaining = e as i64 - crate::util::now_unix() as i64;
                        if remaining <= 0 {
                            "expired".into()
                        } else {
                            format!("expires in {remaining}s")
                        }
                    })
                    .unwrap_or_else(|| "session cookie".into())
            })
            .unwrap_or_else(|| "none".into());
        format!(
            "{} cookies ({}), cf_clearance: {}",
            names.len(),
            if names.is_empty() {
                "empty".into()
            } else {
                names.join(", ")
            },
            cf
        )
    }
}

struct RateLimiter {
    interval: Duration,
    last: tokio::sync::Mutex<Option<Instant>>,
}

impl RateLimiter {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            last: tokio::sync::Mutex::new(None),
        }
    }

    async fn wait(&self) {
        if self.interval.is_zero() {
            return;
        }
        let mut last = self.last.lock().await;
        if let Some(previous) = *last {
            let elapsed = previous.elapsed();
            if elapsed < self.interval {
                tokio::time::sleep(self.interval - elapsed).await;
            }
        }
        *last = Some(Instant::now());
    }
}

pub(crate) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds.min(600)));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    date.duration_since(SystemTime::now())
        .ok()
        .map(|wait| wait.min(Duration::from_secs(600)))
}

fn same_page(a: &str, b: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    a.set_query(None);
    b.set_query(None);
    a.set_fragment(None);
    b.set_fragment(None);
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
        && a.path().trim_end_matches('/') == b.path().trim_end_matches('/')
}

/// Client Hints that match a given Chromium-style User-Agent. wreq's
/// emulation supplies Chrome 149 hints; when a user imports a cookie from a
/// different Chrome/Edge version we keep UA and sec-ch-ua consistent.
pub fn client_hint_headers(ua: &str) -> Vec<(&'static str, String)> {
    let is_edge = ua.contains("Edg/");
    let major = ua
        .split("Chrome/")
        .nth(1)
        .or_else(|| ua.split("Edg/").nth(1))
        .and_then(|rest| rest.split('.').next())
        .unwrap_or("");
    if major.is_empty() || !(ua.contains("Chrome/") || ua.contains("Chromium/") || is_edge) {
        return Vec::new();
    }
    let platform = if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Macintosh") {
        "macOS"
    } else {
        "Linux"
    };
    let brands = if is_edge {
        format!(
            "\"Not_A Brand\";v=\"24\", \"Chromium\";v=\"{major}\", \"Microsoft Edge\";v=\"{major}\""
        )
    } else {
        format!(
            "\"Not_A Brand\";v=\"24\", \"Chromium\";v=\"{major}\", \"Google Chrome\";v=\"{major}\""
        )
    };
    vec![
        ("sec-ch-ua", brands),
        ("sec-ch-ua-mobile", "?0".to_string()),
        ("sec-ch-ua-platform", format!("\"{platform}\"")),
    ]
}

pub fn apply_client_hints(
    mut request: wreq::RequestBuilder,
    user_agent: &str,
) -> wreq::RequestBuilder {
    for (name, value) in client_hint_headers(user_agent) {
        request = request.header(name, value);
    }
    request
}

/// A sensible User-Agent for each emulation profile. Keeping this in sync with
/// the TLS profile matters for Cloudflare, which binds cf_clearance to the UA.
pub fn default_ua_for(emulation_name: &str) -> String {
    match emulation_name.trim().to_ascii_lowercase().as_str() {
        "firefox" | "firefox151" | "firefox150" => {
            "Mozilla/5.0 (X11; Linux x86_64; rv:151.0) Gecko/20100101 Firefox/151.0".into()
        }
        "safari" | "safari26" | "safari26.4" => {
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 \
             (KHTML, like Gecko) Version/26.4 Safari/605.1.15"
                .into()
        }
        "edge" | "edge148" => "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/148.0.0.0 Safari/537.36 Edg/148.0.0.0"
            .into(),
        _ => crate::util::DEFAULT_UA.into(),
    }
}

fn emulation(name: &str) -> Result<Option<wreq_util::Profile>> {
    use wreq_util::Emulation;
    let normalized = name.trim().to_ascii_lowercase();
    let selected = match normalized.as_str() {
        "" | "none" | "off" => None,
        // wreq-util's newest profile is Chrome 149; accept chrome150 as an
        // alias so a newer UA request still gets the newest available TLS map.
        "chrome" | "chrome149" | "chrome150" | "149" | "150" => Some(Emulation::Chrome149),
        "chrome148" => Some(Emulation::Chrome148),
        "chrome147" => Some(Emulation::Chrome147),
        "chrome146" => Some(Emulation::Chrome146),
        "chrome145" => Some(Emulation::Chrome145),
        "chrome144" => Some(Emulation::Chrome144),
        "chrome143" => Some(Emulation::Chrome143),
        "chrome142" => Some(Emulation::Chrome142),
        "chrome141" => Some(Emulation::Chrome141),
        "chrome140" => Some(Emulation::Chrome140),
        "firefox" | "firefox151" => Some(Emulation::Firefox151),
        "firefox150" => Some(Emulation::Firefox150),
        "safari" | "safari26" | "safari26.4" | "safari26_4" => Some(Emulation::Safari26_4),
        "edge" | "edge148" => Some(Emulation::Edge148),
        other => bail!(
            "unknown emulation profile {other:?}; use chrome, chrome149, firefox, safari, edge, or none"
        ),
    };
    Ok(selected)
}
