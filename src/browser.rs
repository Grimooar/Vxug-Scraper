use anyhow::{Context, Result, anyhow, bail};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use url::Url;

use crate::cookies::CookieData;
use crate::util::{DEFAULT_UA, is_known_file_url, origin_root};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum XvfbMode {
    /// Use DISPLAY if set, otherwise start Xvfb when needed.
    Auto,
    /// Always start a private Xvfb display for headful Linux.
    On,
    /// Never start Xvfb; require a pre-existing DISPLAY.
    Off,
}

#[derive(Debug, Clone)]
pub struct BrowserOptions {
    pub binary: Option<PathBuf>,
    pub headless: bool,
    pub xvfb: XvfbMode,
    pub timeout: Duration,
    pub proxy: Option<String>,
    pub user_agent: String,
    /// Only override navigator.userAgent when the caller explicitly imported
    /// a cookie/UA pair. A headful Chrome should keep its real UA.
    pub override_user_agent: bool,
    pub profile_dir: Option<PathBuf>,
    pub interactive: bool,
    pub extra_args: Vec<String>,
    pub verbose: bool,
}

impl Default for BrowserOptions {
    fn default() -> Self {
        Self {
            binary: None,
            headless: true,
            xvfb: XvfbMode::Auto,
            timeout: Duration::from_secs(120),
            proxy: None,
            user_agent: DEFAULT_UA.to_string(),
            override_user_agent: false,
            profile_dir: None,
            interactive: false,
            extra_args: Vec::new(),
            verbose: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BrowserSolution {
    pub cookies: Vec<CookieData>,
    pub user_agent: String,
    pub html: String,
    pub title: String,
    pub final_url: String,
    pub solved_for_file_origin: bool,
}

struct XvfbGuard {
    child: Child,
    display: String,
}

impl XvfbGuard {
    fn cleanup_files(&self) {
        let number = self.display.trim_start_matches(':');
        let _ = std::fs::remove_file(format!("/tmp/.X{number}-lock"));
        let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{number}"));
    }

    async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
        self.cleanup_files();
    }
}

impl Drop for XvfbGuard {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        self.cleanup_files();
    }
}

struct BrowserGuard {
    child: Child,
    _profile: Option<tempfile::TempDir>,
    _xvfb: Option<XvfbGuard>,
}

impl BrowserGuard {
    async fn shutdown(mut self) {
        if tokio::time::timeout(Duration::from_secs(3), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.start_kill();
            let _ = self.child.wait().await;
        }
        if let Some(xvfb) = self._xvfb.take() {
            xvfb.stop().await;
        }
    }
}

impl Drop for BrowserGuard {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

type CdpResponse = Result<Value, String>;
type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<CdpResponse>>>>;

struct CdpClient {
    out: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    next_id: AtomicU64,
    reader: tokio::task::JoinHandle<()>,
    writer: tokio::task::JoinHandle<()>,
}

impl CdpClient {
    async fn connect(ws_url: &str) -> Result<Self> {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .with_context(|| format!("unable to connect to Chrome DevTools at {ws_url}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            while let Some(text) = out_rx.recv().await {
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_for_reader = pending.clone();
        let reader = tokio::spawn(async move {
            while let Some(message) = stream.next().await {
                let Ok(message) = message else { break };
                let text = match message {
                    Message::Text(text) => text.to_string(),
                    Message::Binary(data) => match String::from_utf8(data.to_vec()) {
                        Ok(text) => text,
                        Err(_) => continue,
                    },
                    Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = value.get("id").and_then(Value::as_u64)
                    && let Some(tx) = pending_for_reader.lock().await.remove(&id)
                {
                    let result = if let Some(error) = value.get("error") {
                        Err(format!("CDP error: {error}"))
                    } else {
                        Ok(value.get("result").cloned().unwrap_or(Value::Null))
                    };
                    let _ = tx.send(result);
                }
            }
            // Wake every waiter so callers do not hang when Chrome closes.
            let mut waiters = pending_for_reader.lock().await;
            for (_, tx) in waiters.drain() {
                let _ = tx.send(Err("Chrome DevTools connection closed".into()));
            }
        });
        Ok(Self {
            out,
            pending,
            next_id: AtomicU64::new(1),
            reader,
            writer,
        })
    }

    async fn send(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        let mut message = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.out
            .send(message.to_string())
            .map_err(|_| anyhow!("Chrome DevTools writer stopped"))?;
        let received = match tokio::time::timeout(Duration::from_secs(60), rx).await {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => bail!("CDP connection closed while waiting for {method}"),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                bail!("timed out waiting for CDP response to {method}");
            }
        };
        received.map_err(|error| anyhow!(error))
    }

    async fn evaluate(&self, session: &str, expression: &str) -> Result<Value> {
        let value = self
            .send(
                Some(session),
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true,
                }),
            )
            .await?;
        if let Some(details) = value.get("exceptionDetails") {
            bail!("page JavaScript error: {details}");
        }
        Ok(value
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn shutdown(&self) {
        self.reader.abort();
        self.writer.abort();
    }
}

pub struct BrowserSolver {
    opts: BrowserOptions,
}

impl BrowserSolver {
    pub fn new(opts: BrowserOptions) -> Self {
        Self { opts }
    }

    /// Solve a Cloudflare challenge in a real Chromium instance and return the
    /// cookies, the final HTML, and the browser's User-Agent. For file URLs the
    /// browser is pointed at the origin so a PDF is not rendered instead.
    pub async fn solve(&self, url: &str) -> Result<BrowserSolution> {
        let parsed = Url::parse(url).with_context(|| format!("invalid URL: {url}"))?;
        let file_like = is_known_file_url(&parsed);
        let navigate_url = if file_like {
            origin_root(&parsed).to_string()
        } else {
            parsed.to_string()
        };

        if let Some(proxy) = &self.opts.proxy
            && let Ok(parsed) = Url::parse(proxy)
            && (!parsed.username().is_empty() || parsed.password().is_some())
        {
            bail!(
                "Chromium cannot use an authenticated proxy from --proxy; use an \
                 unauthenticated local proxy/PAC, --cf-mode cookies/direct for HTTP proxy auth, \
                 or configure the proxy inside the FlareSolverr/Byparr container"
            );
        }
        let binary = find_browser(self.opts.binary.as_deref())?;
        let port = free_port()?;
        if self.opts.verbose {
            eprintln!(
                "[browser] using {} on DevTools port {port}",
                binary.display()
            );
        }
        let (profile, profile_path): (Option<tempfile::TempDir>, PathBuf) =
            match &self.opts.profile_dir {
                Some(path) => {
                    std::fs::create_dir_all(path)?;
                    (None, path.clone())
                }
                None => {
                    let dir = tempfile::Builder::new()
                        .prefix("vxug-chrome-")
                        .tempdir()
                        .context("unable to create temporary Chrome profile")?;
                    let path = dir.path().to_path_buf();
                    (Some(dir), path)
                }
            };

        let use_headful = !self.opts.headless;
        let (xvfb, display) = if !use_headful {
            (None, None)
        } else if !cfg!(target_os = "linux") {
            // Windows and macOS have a native window server; no Xvfb needed.
            (None, None)
        } else {
            match self.opts.xvfb {
                XvfbMode::Off => {
                    let display = std::env::var("DISPLAY").ok();
                    if display.is_none() {
                        bail!(
                            "--headful on Linux requires DISPLAY or Xvfb; use --xvfb auto \
                             (default) or run without --headful"
                        );
                    }
                    (None, display)
                }
                XvfbMode::On => {
                    let guard = start_xvfb().await?;
                    let display = guard.display.clone();
                    (Some(guard), Some(display))
                }
                XvfbMode::Auto => {
                    if let Ok(display) = std::env::var("DISPLAY") {
                        (None, Some(display))
                    } else {
                        match start_xvfb().await {
                            Ok(guard) => {
                                let display = guard.display.clone();
                                (Some(guard), Some(display))
                            }
                            Err(error) => {
                                eprintln!(
                                    "[!] Headful mode requested but no DISPLAY and Xvfb failed: {error}"
                                );
                                eprintln!("[!] Falling back to Chrome headless mode.");
                                (None, None)
                            }
                        }
                    }
                }
            }
        };

        // Keep this launch profile close to nodriver/undetected-chromedriver:
        // extra switches change the renderer/process model and are detectable.
        let mut cmd = Command::new(&binary);
        cmd.arg("--show-component-extension-options")
            .arg("--enable-gpu-rasterization")
            .arg("--media-router=0")
            .arg("--enable-remote-extensions")
            .arg("--remote-allow-origins=*")
            .arg("--remote-debugging-host=127.0.0.1")
            .arg(format!("--remote-debugging-port={port}"))
            .arg(format!("--user-data-dir={}", profile_path.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--no-service-autorun")
            .arg("--homepage=about:blank")
            .arg("--no-pings")
            .arg("--password-store=basic")
            .arg("--disable-infobars")
            .arg("--disable-breakpad")
            .arg("--disable-dev-shm-usage")
            .arg("--disable-session-crashed-bubble")
            .arg("--disable-search-engine-choice-screen")
            .arg("--disable-features=IsolateOrigins,site-per-process")
            .arg("--disable-blink-features=AutomationControlled")
            .arg("--enable-unsafe-swiftshader")
            .arg("--ignore-gpu-blocklist")
            .arg("--use-gl=angle")
            .arg("--use-angle=swiftshader")
            .arg("--lang=en-US")
            .arg("--window-size=1920,1080");
        let headless_run = !use_headful || (cfg!(target_os = "linux") && display.is_none());
        if headless_run {
            cmd.arg("--headless=new").arg("--disable-gpu");
        }
        if let Some(proxy) = &self.opts.proxy {
            cmd.arg(format!("--proxy-server={proxy}"));
        }
        #[cfg(unix)]
        {
            // Match the undetected-browser launch profile; setuid sandboxing is
            // also unavailable in most containers, and keeping XDG dirs inside
            // the profile lets Chromium start when $HOME is read-only.
            cmd.arg("--no-sandbox")
                .env("XDG_CONFIG_HOME", profile_path.join(".config"))
                .env("XDG_CACHE_HOME", profile_path.join(".cache"));
        }
        if let Some(display) = &display {
            cmd.env("DISPLAY", display);
        }
        for arg in &self.opts.extra_args {
            cmd.arg(arg);
        }
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        if self.opts.verbose {
            cmd.stderr(Stdio::inherit());
        } else {
            cmd.stderr(Stdio::null());
        }
        cmd.kill_on_drop(true);
        let child = cmd
            .spawn()
            .with_context(|| format!("unable to start browser {}", binary.display()))?;
        if self.opts.verbose {
            eprintln!("[browser] launched Chrome (pid {:?})", child.id());
        }
        let guard = BrowserGuard {
            child,
            _profile: profile,
            _xvfb: xvfb,
        };

        let ws_url = match wait_for_devtools(port, Duration::from_secs(20)).await {
            Ok(url) => url,
            Err(error) => {
                guard.shutdown().await;
                return Err(error);
            }
        };
        if self.opts.verbose {
            eprintln!("[browser] Chrome DevTools: {ws_url}");
        }
        let cdp = match tokio::time::timeout(Duration::from_secs(10), CdpClient::connect(&ws_url))
            .await
        {
            Ok(Ok(cdp)) => cdp,
            Ok(Err(error)) => {
                guard.shutdown().await;
                return Err(error);
            }
            Err(_) => {
                guard.shutdown().await;
                bail!("timed out connecting to Chrome DevTools");
            }
        };
        if self.opts.verbose {
            eprintln!("[browser] CDP WebSocket connected; opening page");
        }

        // Keep the entire solve (navigation, polling, extraction) inside the
        // advertised timeout plus a small allowance for startup/teardown.
        let solve_deadline = self.opts.timeout + Duration::from_secs(20);
        let result = match tokio::time::timeout(
            solve_deadline,
            self.run_cdp(&cdp, &navigate_url, &parsed, file_like, headless_run),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(anyhow!(
                "browser solve exceeded {:?} (startup + solve + teardown)",
                solve_deadline
            )),
        };
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            cdp.send(None, "Browser.close", json!({})),
        )
        .await;
        cdp.shutdown();
        guard.shutdown().await;
        result
    }

    async fn run_cdp(
        &self,
        cdp: &CdpClient,
        navigate_url: &str,
        requested: &Url,
        file_like: bool,
        headless_run: bool,
    ) -> Result<BrowserSolution> {
        // Prefer the page target Chrome already created. Creating a brand-new
        // target changes the CDP trace and is unnecessary for a single page.
        let existing_target = cdp
            .send(None, "Target.getTargets", json!({}))
            .await
            .ok()
            .and_then(|value| {
                value
                    .get("targetInfos")
                    .and_then(Value::as_array)
                    .and_then(|targets| {
                        targets.iter().find_map(|target| {
                            (target.get("type").and_then(Value::as_str) == Some("page"))
                                .then(|| target.get("targetId").and_then(Value::as_str))
                                .flatten()
                                .map(str::to_string)
                        })
                    })
            });
        let target_id = match existing_target {
            Some(target_id) => target_id,
            None => {
                let created = cdp
                    .send(None, "Target.createTarget", json!({ "url": "about:blank" }))
                    .await?;
                created
                    .get("targetId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!("Chrome did not return a targetId"))?
                    .to_string()
            }
        };
        if self.opts.verbose {
            eprintln!("[browser] using target {target_id}");
        }
        let attached = cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        let session = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Chrome did not return a sessionId"))?
            .to_string();

        // Keep the CDP footprint minimal. Enabling Page/Runtime/Network or
        // injecting a large stealth script is itself detectable by modern
        // challenges; Runtime.evaluate and Page.navigate work without enables.
        if self.opts.override_user_agent || headless_run {
            let ua = self.opts.user_agent.clone();
            let mut ua_override = json!({
                "userAgent": ua,
                "acceptLanguage": "en-US,en;q=0.9",
                "platform": platform_for_ua(&ua),
            });
            let metadata = ua_metadata(&ua);
            if !metadata.is_null() {
                ua_override["userAgentMetadata"] = metadata;
            }
            let _ = cdp
                .send(
                    Some(&session),
                    "Emulation.setUserAgentOverride",
                    ua_override,
                )
                .await;
        }

        if self.opts.verbose {
            eprintln!("[browser] navigating to {navigate_url}");
        }
        let _ = cdp
            .send(
                Some(&session),
                "Page.navigate",
                json!({ "url": navigate_url }),
            )
            .await;

        if self.opts.interactive {
            eprintln!(
                "[*] Browser opened. Solve the challenge manually if Cloudflare asks for interaction."
            );
            eprintln!("[*] The scraper will continue automatically once the page is usable.");
        }

        let started = Instant::now();
        let mut stable = 0u32;
        let mut last_report = Instant::now();
        let mut last_url = String::new();
        loop {
            let state = match cdp
                .evaluate(
                    &session,
                    r#"JSON.stringify({
                        title: document.title || "",
                        url: location.href || "",
                        ready: document.readyState || "",
                        body: document.body ? (document.body.innerText || "").slice(0, 4000) : ""
                    })"#,
                )
                .await
            {
                Ok(state) => state,
                Err(error) => {
                    // Navigation can destroy the execution context for a
                    // moment; keep polling until the solve timeout.
                    if started.elapsed() > self.opts.timeout {
                        bail!(
                            "Cloudflare challenge was not solved within {}s: {error:#}",
                            self.opts.timeout.as_secs()
                        );
                    }
                    if self.opts.verbose {
                        eprintln!("[browser] page context not ready yet: {error:#}");
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let state: Value = match state.as_str() {
                Some(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                None => Value::Null,
            };
            let title = state.get("title").and_then(Value::as_str).unwrap_or("");
            let current_url = state.get("url").and_then(Value::as_str).unwrap_or("");
            let body = state.get("body").and_then(Value::as_str).unwrap_or("");
            let ready = state.get("ready").and_then(Value::as_str).unwrap_or("");
            if current_url != last_url {
                last_url = current_url.to_string();
                if self.opts.verbose && !current_url.is_empty() {
                    eprintln!("[*] Browser URL: {current_url}");
                }
            }

            if is_hard_block(title, body) {
                bail!(
                    "Cloudflare blocked this IP (access denied page). A different IP or proxy is required."
                );
            }

            if ready == "complete"
                && !is_challenge_page(title, body, current_url)
                && (!body.trim().is_empty() || !title.trim().is_empty())
            {
                stable += 1;
                if stable >= 2 {
                    break;
                }
            } else {
                stable = 0;
            }

            if started.elapsed() > self.opts.timeout {
                if current_url.contains("__cfwaitingroom")
                    || body.to_ascii_lowercase().contains("waiting room")
                {
                    bail!(
                        "Cloudflare Waiting Room did not let this request through within {}s. \
                         Try a longer --solve-timeout (for example 600), a real browser cookie export, \
                         or FlareSolverr.",
                        self.opts.timeout.as_secs()
                    );
                }
                bail!(
                    "Cloudflare challenge was not solved within {}s (title: {:?}). \
                     Try --headful, a longer --solve-timeout, --cf-mode flaresolverr, or an imported cookie.",
                    self.opts.timeout.as_secs(),
                    title
                );
            }
            if last_report.elapsed() >= Duration::from_secs(15) {
                last_report = Instant::now();
                let lower = body.to_ascii_lowercase();
                let stage =
                    if lower.contains("waiting room") || current_url.contains("__cfwaitingroom") {
                        "Cloudflare Waiting Room"
                    } else {
                        "Cloudflare challenge"
                    };
                eprintln!(
                    "[*] Still waiting on {stage} ({:.0}s / {:.0}s, title: {:?})",
                    started.elapsed().as_secs_f64(),
                    self.opts.timeout.as_secs_f64(),
                    title
                );
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        let cookies_value = match cdp
            .send(Some(&session), "Storage.getCookies", json!({}))
            .await
        {
            Ok(value) => value,
            Err(_) => cdp
                .send(Some(&session), "Network.getAllCookies", json!({}))
                .await
                .unwrap_or(Value::Null),
        };
        let cookies = cookies_value
            .get("cookies")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(cookie_from_cdp).collect())
            .unwrap_or_default();
        let final_url = cdp
            .evaluate(&session, "location.href")
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| navigate_url.to_string());
        let title = cdp
            .evaluate(&session, "document.title")
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let browser_ua = cdp
            .evaluate(&session, "navigator.userAgent")
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| self.opts.user_agent.clone());
        let html = if file_like {
            String::new()
        } else {
            cdp.evaluate(
                &session,
                "document.documentElement ? document.documentElement.outerHTML : ''",
            )
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default()
        };

        // Only hand back HTML if the browser actually reached the requested page.
        let html = if !file_like && same_resource(&final_url, requested.as_str()) {
            html
        } else {
            String::new()
        };

        Ok(BrowserSolution {
            cookies,
            user_agent: browser_ua,
            html,
            title,
            final_url,
            solved_for_file_origin: file_like,
        })
    }
}

fn same_resource(final_url: &str, requested: &str) -> bool {
    let (Ok(mut a), Ok(mut b)) = (Url::parse(final_url), Url::parse(requested)) else {
        return false;
    };
    a.set_fragment(None);
    b.set_fragment(None);
    a.as_str().trim_end_matches('/') == b.as_str().trim_end_matches('/')
}

fn find_browser(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        bail!("browser binary not found at {}", path.display());
    }
    for env in ["VXUG_CHROME", "CHROME", "CHROME_PATH"] {
        if let Ok(value) = std::env::var(env) {
            let path = PathBuf::from(value);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    let candidates: &[&str] = if cfg!(target_os = "windows") {
        &[
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
            r"C:\Program Files (x86)\BraveSoftware\Brave-Browser\Application\brave.exe",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ]
    } else {
        &[
            "/usr/bin/google-chrome-stable",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
        ]
    };
    for candidate in candidates {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Ok(path);
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        for rel in [
            r"Google\Chrome\Application\chrome.exe",
            r"Chromium\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
        ] {
            let path = local.join(rel);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    let names: &[&str] = if cfg!(target_os = "windows") {
        &[
            "chrome",
            "msedge",
            "brave",
            "chromium",
            "google-chrome",
            "google-chrome-stable",
        ]
    } else {
        &[
            "google-chrome-stable",
            "google-chrome",
            "chromium",
            "chromium-browser",
        ]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
                #[cfg(target_os = "windows")]
                {
                    let exe = dir.join(format!("{name}.exe"));
                    if exe.is_file() {
                        return Ok(exe);
                    }
                }
            }
        }
    }
    bail!(
        "no Chrome/Chromium found. Install one, pass --browser-path, or set VXUG_CHROME. \
         Alternatively use --cf-mode flaresolverr, --cookies, or --cf-mode wayback."
    )
}

async fn start_xvfb() -> Result<XvfbGuard> {
    for number in 90..130 {
        let lock = format!("/tmp/.X{number}-lock");
        if Path::new(&lock).exists() {
            // Reclaim stale lock files left by a killed Xvfb process.
            #[cfg(unix)]
            let stale = std::fs::read_to_string(&lock)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .map(|pid| unsafe { libc::kill(pid, 0) } != 0)
                .unwrap_or(true);
            #[cfg(not(unix))]
            let stale = true;
            if stale {
                let _ = std::fs::remove_file(&lock);
                let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{number}"));
            } else {
                continue;
            }
        }
        let display = format!(":{number}");
        let mut cmd = Command::new("Xvfb");
        cmd.arg(&display)
            .args(["-screen", "0", "1920x1080x24", "-nolisten", "tcp"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                return Err(anyhow!(
                    "Xvfb is not available ({error}); install xvfb or use headless mode"
                ));
            }
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        if child.try_wait().ok().flatten().is_some() {
            continue;
        }
        return Ok(XvfbGuard { child, display });
    }
    bail!("unable to find a free Xvfb display")
}

fn free_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

async fn wait_for_devtools(port: u16, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let mut last_error = None;
    while Instant::now() < deadline {
        match devtools_version(port).await {
            Ok(value) => {
                if let Some(ws) = value.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                    return Ok(ws.to_string());
                }
            }
            Err(error) => last_error = Some(error),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(anyhow!(
        "Chrome DevTools did not start on port {port}: {}",
        last_error
            .map(|e| e.to_string())
            .unwrap_or_else(|| "timeout".into())
    ))
}

async fn devtools_version(port: u16) -> Result<Value> {
    let exchange = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        stream.set_nodelay(true)?;
        stream
            .write_all(
                format!(
                    "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
        // DevTools keeps the HTTP connection alive even when we ask for
        // "Connection: close", so read headers + Content-Length instead of
        // waiting for EOF (which never arrives).
        let mut buffer = Vec::new();
        let header_end = loop {
            let mut chunk = [0u8; 4096];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                return Err(anyhow!("DevTools closed the connection before replying"));
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
                break position + 4;
            }
            if buffer.len() > 64 * 1024 {
                return Err(anyhow!("DevTools response headers are too large"));
            }
        };
        let headers = String::from_utf8_lossy(&buffer[..header_end]);
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buffer.len() < header_end + content_length {
            let mut chunk = [0u8; 4096];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let body = &buffer[header_end..buffer.len().min(header_end + content_length)];
        Ok::<_, anyhow::Error>(serde_json::from_slice(body)?)
    };
    tokio::time::timeout(Duration::from_secs(2), exchange)
        .await
        .map_err(|_| anyhow!("DevTools HTTP probe timed out"))?
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn cookie_from_cdp(value: &Value) -> Option<CookieData> {
    let name = value.get("name")?.as_str()?.to_string();
    let cookie_value = value.get("value")?.as_str()?.to_string();
    let expires = value
        .get("expires")
        .and_then(Value::as_f64)
        .filter(|e| *e > 0.0);
    Some(CookieData {
        name,
        value: cookie_value,
        domain: value
            .get("domain")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        path: value
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("/")
            .to_string(),
        secure: value
            .get("secure")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        http_only: value
            .get("httpOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        expires,
        same_site: value
            .get("sameSite")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn platform_for_ua(ua: &str) -> &'static str {
    if ua.contains("Windows") {
        "Win32"
    } else if ua.contains("Macintosh") {
        "MacIntel"
    } else {
        "Linux x86_64"
    }
}

fn ua_metadata(ua: &str) -> Value {
    let is_edge = ua.contains("Edg/");
    if !ua.contains("Chrome/") && !is_edge {
        return Value::Null;
    }
    let version = ua
        .split("Chrome/")
        .nth(1)
        .or_else(|| ua.split("Edg/").nth(1))
        .and_then(|s| s.split('.').next())
        .unwrap_or("149");
    let full = format!("{version}.0.0.0");
    let platform = if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Macintosh") {
        "macOS"
    } else {
        "Linux"
    };
    let product = if is_edge {
        "Microsoft Edge"
    } else {
        "Google Chrome"
    };
    json!({
        "brands": [
            {"brand": "Not_A Brand", "version": "24"},
            {"brand": "Chromium", "version": version},
            {"brand": product, "version": version}
        ],
        "fullVersionList": [
            {"brand": "Not_A Brand", "version": "24.0.0.0"},
            {"brand": "Chromium", "version": full},
            {"brand": product, "version": full}
        ],
        "fullVersion": full,
        "platform": platform,
        "platformVersion": match platform {
            "Windows" => "10.0.0",
            "macOS" => "15.0.0",
            _ => "6.5.0",
        },
        "architecture": "x86",
        "model": "",
        "mobile": false,
        "bitness": "64",
        "wow64": false
    })
}

fn is_hard_block(title: &str, body: &str) -> bool {
    let haystack = format!("{title}\n{body}").to_ascii_lowercase();
    haystack.contains("error 1020")
        || haystack.contains("error 1015")
        || haystack.contains("access denied") && haystack.contains("cloudflare")
        || haystack.contains("you have been blocked")
}

fn is_challenge_page(title: &str, body: &str, url: &str) -> bool {
    let title = title.to_ascii_lowercase();
    let body = body.to_ascii_lowercase();
    if title.contains("just a moment")
        || title.contains("attention required")
        || title.contains("checking your browser")
    {
        return true;
    }
    body.contains("enable javascript and cookies to continue")
        || body.contains("waiting room powered by cloudflare")
        || body.contains("you are now in line")
        || body.contains("verifying you are human")
        || body.contains("checking your browser before accessing")
        || body.contains("ddos protection by cloudflare")
        || body.contains("cf-chl")
        || url.contains("__cf_chl_")
        || url.contains("__cfwaitingroom")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_detection() {
        assert!(is_challenge_page(
            "Just a moment...",
            "Enable JavaScript and cookies to continue",
            "https://x/"
        ));
        assert!(is_challenge_page(
            "Waiting Room powered by Cloudflare",
            "You are now in line.",
            "https://x/"
        ));
        assert!(!is_challenge_page(
            "Vx Underground",
            "Home / Papers ICS SCADA Linux Windows",
            "https://x/Papers"
        ));
    }

    #[test]
    fn metadata() {
        let meta = ua_metadata(DEFAULT_UA);
        assert_eq!(meta["brands"][1]["version"], "149");
        assert_eq!(meta["platform"], "Linux");
    }
}
