use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::time::Duration;
use url::Url;
use wreq::header::HeaderMap;

use crate::browser::{BrowserOptions, BrowserSolver};
use crate::cookies::{CookieData, parse_cookie_header};
use crate::util::{is_known_file_url, origin_root};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum CfMode {
    /// Try a direct impersonated request, then FlareSolverr/browser/manual, then Wayback.
    Auto,
    /// Only direct requests with Chrome TLS/HTTP2 impersonation.
    Direct,
    /// Only use cookies loaded with --cookies/--cookie.
    Cookies,
    /// Solve the challenge with a local Chrome/Chromium instance.
    Browser,
    /// Solve the challenge through a FlareSolverr or Byparr instance.
    #[value(alias = "solver", alias = "byparr", alias = "flare")]
    Flaresolverr,
    /// Open a browser and ask you to paste the cf_clearance cookie.
    Manual,
    /// Do not touch the live site; use Internet Archive snapshots only.
    Wayback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeKind {
    None,
    Managed,
    WaitingRoom,
    AccessDenied,
    RateLimited,
}

impl ChallengeKind {
    pub fn is_challenge(self) -> bool {
        matches!(self, Self::Managed | Self::WaitingRoom | Self::AccessDenied)
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::None => "no challenge",
            Self::Managed => "Cloudflare managed/JS challenge",
            Self::WaitingRoom => "Cloudflare Waiting Room",
            Self::AccessDenied => "Cloudflare access denied (1020/1015)",
            Self::RateLimited => "HTTP 429 rate limit",
        }
    }
}

pub fn classify(status: u16, headers: &HeaderMap, body: &str) -> ChallengeKind {
    let cf_mitigated = headers
        .get("cf-mitigated")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if cf_mitigated.contains("challenge") {
        return ChallengeKind::Managed;
    }
    let lower = body.to_ascii_lowercase();
    let blocked_status = matches!(status, 403 | 503);
    if lower.contains("error 1020")
        || lower.contains("error 1015")
        || (blocked_status
            && ((lower.contains("access denied") && lower.contains("cloudflare"))
                || lower.contains("you have been blocked")))
    {
        return ChallengeKind::AccessDenied;
    }
    if lower.contains("waiting room powered by cloudflare")
        || lower.contains("you are now in line")
        || lower.contains("__cfwaitingroom")
    {
        return ChallengeKind::WaitingRoom;
    }
    let looks_cf = lower.contains("just a moment")
        || lower.contains("_cf_chl_opt")
        || lower.contains("cf-chl")
        || lower.contains("enable javascript and cookies to continue")
        || lower.contains("verifying you are human")
        || lower.contains("checking your browser before accessing");
    if looks_cf {
        return ChallengeKind::Managed;
    }
    // A Turnstile widget or "Attention Required" text on a normal 200 page is
    // not necessarily a challenge.
    if blocked_status
        && (lower.contains("challenges.cloudflare.com") || lower.contains("attention required"))
    {
        return ChallengeKind::Managed;
    }
    if status == 429 {
        return ChallengeKind::RateLimited;
    }
    if status == 403 && headers.contains_key("cf-ray") {
        return ChallengeKind::Managed;
    }
    ChallengeKind::None
}

pub fn guidance(kind: ChallengeKind) -> String {
    let mut text = String::new();
    text.push_str(&format!("Detected: {}\n", kind.describe()));
    text.push_str("This mode cannot get through. Options that work, in order of reliability:\n");
    text.push_str(
        "  1. Use cookies from a real browser session:\n\
         \x20    vxug-scraper papers --cf-mode cookies --cookies cookies.txt --user-agent \"<same UA>\"\n\
         \x20 2. Run FlareSolverr (or the maintained Byparr drop-in), then:\n\
         \x20    docker run -d --name flaresolverr -p 127.0.0.1:8191:8191 ghcr.io/flaresolverr/flaresolverr:latest\n\
         \x20    docker run -d --name byparr -p 127.0.0.1:8191:8191 ghcr.io/thephaseless/byparr:latest\n\
         \x20    vxug-scraper papers --cf-mode flaresolverr --solver-url http://127.0.0.1:8191/v1\n\
         \x20 3. Use the built-in browser solver (headful is more reliable):\n\
         \x20    vxug-scraper papers --cf-mode browser --headful --solve-timeout 300\n\
         \x20 4. Use archived copies when the live site is unreachable:\n\
         \x20    vxug-scraper papers --cf-mode wayback\n",
    );
    if kind == ChallengeKind::WaitingRoom {
        text.push_str(
            "\nThe Waiting Room can take several minutes. A real browser cookie or FlareSolverr \
             is usually the only practical option for a long queue.\n",
        );
    }
    if kind == ChallengeKind::AccessDenied {
        text.push_str(
            "\nThe IP itself is blocked. Use a residential proxy/VPN or choose --cf-mode wayback.\n",
        );
    }
    text
}

#[derive(Debug, Clone)]
pub struct SolverConfig {
    pub mode: CfMode,
    pub browser: BrowserOptions,
    pub flaresolverr_url: Option<String>,
    pub solve_timeout: Duration,
    pub browser_enabled: bool,
    /// Manual cookie entry reads stdin; disable it when a full-screen TUI owns
    /// the terminal.
    pub allow_manual: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Solved {
    pub cookies: Vec<CookieData>,
    pub user_agent: Option<String>,
    pub html: Option<String>,
    pub final_url: Option<String>,
    pub title: Option<String>,
    pub via: String,
}

pub struct CfSolver {
    cfg: SolverConfig,
    browser: BrowserSolver,
    flaresolverr: Option<wreq::Client>,
}

impl CfSolver {
    pub fn new(cfg: SolverConfig) -> Result<Self> {
        let browser = BrowserSolver::new(cfg.browser.clone());
        let flaresolverr = if matches!(cfg.mode, CfMode::Flaresolverr | CfMode::Auto) {
            Some(
                wreq::Client::builder()
                    .timeout(cfg.solve_timeout + Duration::from_secs(30))
                    .user_agent("vxug-scraper/0.2")
                    .build()?,
            )
        } else {
            None
        };
        Ok(Self {
            cfg,
            browser,
            flaresolverr,
        })
    }

    pub fn mode(&self) -> CfMode {
        self.cfg.mode
    }

    pub async fn solve(&self, url: &str) -> Result<Solved> {
        match self.cfg.mode {
            CfMode::Direct | CfMode::Cookies | CfMode::Wayback => {
                bail!(
                    "Cloudflare solving is disabled in --cf-mode {:?}; {}",
                    self.cfg.mode,
                    guidance(ChallengeKind::Managed)
                )
            }
            CfMode::Browser => self.solve_browser(url).await,
            CfMode::Flaresolverr => self.solve_flaresolverr(url).await,
            CfMode::Manual => {
                if !self.cfg.allow_manual {
                    bail!(
                        "manual cookie entry is disabled inside --tui; use --cf-mode cookies, \
                         browser, or flaresolverr"
                    );
                }
                self.solve_manual(url).await
            }
            CfMode::Auto => self.solve_auto(url).await,
        }
    }

    async fn solve_auto(&self, url: &str) -> Result<Solved> {
        let mut errors: Vec<String> = Vec::new();
        if self.cfg.flaresolverr_url.is_some() {
            match self.solve_flaresolverr(url).await {
                Ok(solution) if solution_usable(&solution) => return Ok(solution),
                Ok(_) => {
                    let message = "FlareSolverr returned no usable clearance cookie or HTML";
                    eprintln!("[!] {message}");
                    errors.push(message.into());
                }
                Err(error) => {
                    eprintln!("[!] FlareSolverr failed: {error:#}");
                    errors.push(format!("FlareSolverr: {error:#}"));
                }
            }
        }
        if self.cfg.browser_enabled {
            match self.solve_browser(url).await {
                Ok(solution) if solution_usable(&solution) => return Ok(solution),
                Ok(_) => {
                    let message = "browser solver returned no usable clearance cookie or HTML";
                    eprintln!("[!] {message}");
                    errors.push(message.into());
                }
                Err(error) => {
                    eprintln!("[!] Browser solver failed: {error:#}");
                    errors.push(format!("browser: {error:#}"));
                }
            }
        }
        if self.cfg.allow_manual && std::io::stdin().is_terminal() {
            match self.solve_manual(url).await {
                Ok(solution) => return Ok(solution),
                Err(error) => {
                    eprintln!("[!] Manual cookie entry failed: {error:#}");
                    errors.push(format!("manual: {error:#}"));
                }
            }
        }
        if errors.is_empty() {
            bail!(
                "no Cloudflare solver is available. {}",
                guidance(ChallengeKind::Managed)
            );
        }
        bail!(
            "all Cloudflare solvers failed for {url}:\n  - {}\n\n{}",
            errors.join("\n  - "),
            guidance(ChallengeKind::Managed)
        )
    }

    async fn solve_browser(&self, url: &str) -> Result<Solved> {
        let target = solve_target(url)?;
        let host = Url::parse(&target)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string));
        let solution = self.browser.solve(url).await?;
        // A persistent Chrome profile can contain cookies for unrelated
        // domains. Keep only cookies that apply to the target (or its parent
        // domain), and bind host-only cookies to the target host.
        let cookies = solution
            .cookies
            .into_iter()
            .filter_map(|mut cookie| {
                let Some(host) = &host else {
                    return Some(cookie);
                };
                if cookie.domain.is_empty() {
                    cookie.domain = host.clone();
                }
                if cookie.domain.eq_ignore_ascii_case(host)
                    || crate::util::host_matches(host, &cookie.domain)
                {
                    Some(cookie)
                } else {
                    None
                }
            })
            .collect();
        let html = if solution.html.is_empty() {
            None
        } else {
            Some(solution.html)
        };
        Ok(Solved {
            cookies,
            user_agent: Some(solution.user_agent),
            html,
            final_url: Some(solution.final_url),
            title: Some(solution.title),
            via: "browser".into(),
        })
    }

    async fn solve_flaresolverr(&self, url: &str) -> Result<Solved> {
        let endpoint = self
            .cfg
            .flaresolverr_url
            .as_deref()
            .unwrap_or("http://127.0.0.1:8191/v1")
            .to_string();
        let client = self
            .flaresolverr
            .as_ref()
            .ok_or_else(|| anyhow!("FlareSolverr client is not initialized"))?;
        let target = solve_target(url)?;
        let file_refresh = target != url;
        // FlareSolverr and Byparr both cap maxTimeout at 60s. Longer Waiting
        // Room queues are better handled by a real browser or imported cookie.
        let max_timeout = self.cfg.solve_timeout.as_millis().clamp(5_000, 60_000) as i64;
        if self.cfg.solve_timeout > Duration::from_secs(60) {
            eprintln!(
                "[!] FlareSolverr/Byparr caps a single solve at 60s; use --cf-mode browser \
                 --solve-timeout {} for a long Waiting Room.",
                self.cfg.solve_timeout.as_secs()
            );
        }
        let payload = json!({
            "cmd": "request.get",
            "url": target,
            "maxTimeout": max_timeout,
            // FlareSolverr calls it disableMedia, Byparr calls it blockMedia.
            // Both ignore the other key.
            "disableMedia": true,
            "blockMedia": true,
            "returnOnlyCookies": file_refresh,
        });
        let response = client
            .post(&endpoint)
            .json(&payload)
            .send()
            .await
            .with_context(|| {
                format!(
                    "could not reach FlareSolverr at {endpoint}. Start it with: \
                     docker run -d --name flaresolverr -p 127.0.0.1:8191:8191 \
                     ghcr.io/flaresolverr/flaresolverr:latest"
                )
            })?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&body).with_context(|| {
            format!("FlareSolverr returned HTTP {status} and a non-JSON body: {body}")
        })?;
        if value.get("status").and_then(Value::as_str) != Some("ok") {
            bail!(
                "FlareSolverr error: {}",
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or(body.as_str())
            );
        }
        let solution = value
            .get("solution")
            .ok_or_else(|| anyhow!("FlareSolverr response has no solution object"))?;
        let html = solution
            .get("response")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(html) = &html {
            let kind = classify(200, &HeaderMap::new(), html);
            if kind.is_challenge() {
                bail!(
                    "FlareSolverr returned a page that still contains a {}",
                    kind.describe()
                );
            }
        }
        let cookies = solution
            .get("cookies")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|item| serde_json::from_value::<CookieData>(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        let user_agent = solution
            .get("userAgent")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(Solved {
            cookies,
            user_agent,
            html,
            final_url: solution
                .get("url")
                .and_then(Value::as_str)
                .map(str::to_string),
            title: None,
            via: "flaresolverr".into(),
        })
    }

    async fn solve_manual(&self, url: &str) -> Result<Solved> {
        if !std::io::stdin().is_terminal() {
            bail!("manual mode requires an interactive terminal");
        }
        let target = solve_target(url)?;
        eprintln!();
        eprintln!("[*] Open this URL in your normal browser and solve the Cloudflare check:");
        eprintln!("    {target}");
        let _ = open_browser(&target);
        eprintln!();
        eprintln!("[*] In the browser press F12 -> Application -> Cookies, or use a");
        eprintln!("    'Get cookies.txt' extension, and copy the cf_clearance cookie.");
        eprintln!("[*] Paste either `cf_clearance=...` or a full Cookie header below.");
        let cookie_line = tokio::task::spawn_blocking(|| {
            use std::io::Write;
            eprint!("Cookie> ");
            let _ = std::io::stderr().flush();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            Ok::<String, std::io::Error>(line.trim().to_string())
        })
        .await??;
        if cookie_line.is_empty() {
            bail!("no cookie was provided");
        }
        let host = Url::parse(&target)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "vx-underground.org".into());
        let domain = if host.ends_with("vx-underground.org") {
            ".vx-underground.org".to_string()
        } else {
            host
        };
        let mut cookies = parse_cookie_header(&cookie_line, &domain);
        if cookies.is_empty() {
            bail!("could not parse a cookie from the input");
        }
        let secure = Url::parse(&target)
            .map(|url| url.scheme() == "https")
            .unwrap_or(true);
        for cookie in &mut cookies {
            cookie.secure = secure;
        }
        let default_ua = self.cfg.browser.user_agent.clone();
        let ua = tokio::task::spawn_blocking(move || {
            use std::io::Write;
            eprint!("User-Agent [{}]> ", default_ua);
            let _ = std::io::stderr().flush();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            Ok::<String, std::io::Error>(line.trim().to_string())
        })
        .await??;
        Ok(Solved {
            cookies,
            user_agent: if ua.is_empty() { None } else { Some(ua) },
            html: None,
            final_url: Some(target),
            title: None,
            via: "manual".into(),
        })
    }
}

fn solution_usable(solution: &Solved) -> bool {
    if solution.via == "manual" {
        return !solution.cookies.is_empty();
    }
    let has_clearance = solution
        .cookies
        .iter()
        .any(|cookie| cookie.name.eq_ignore_ascii_case("cf_clearance"));
    let html_ok = solution.html.as_deref().is_some_and(|html| {
        !html.trim().is_empty() && !classify(200, &HeaderMap::new(), html).is_challenge()
    });
    has_clearance || html_ok
}

fn solve_target(url: &str) -> Result<String> {
    let parsed = Url::parse(url).with_context(|| format!("invalid URL: {url}"))?;
    if is_known_file_url(&parsed) {
        Ok(origin_root(&parsed).to_string())
    } else {
        Ok(url.to_string())
    }
}

fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        // Avoid cmd.exe so URL metacharacters cannot become a command.
        let mut c = std::process::Command::new("rundll32.exe");
        c.args(["url.dll,FileProtocolHandler", url]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("could not launch a browser")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wreq::header::{HeaderMap, HeaderValue};

    #[test]
    fn detect_managed() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-mitigated", HeaderValue::from_static("challenge"));
        assert_eq!(classify(403, &headers, ""), ChallengeKind::Managed);
        assert_eq!(
            classify(403, &HeaderMap::new(), "<title>Just a moment...</title>"),
            ChallengeKind::Managed
        );
    }

    #[test]
    fn detect_waiting_room() {
        assert_eq!(
            classify(
                200,
                &HeaderMap::new(),
                "Waiting Room powered by Cloudflare. You are now in line."
            ),
            ChallengeKind::WaitingRoom
        );
    }

    #[test]
    fn detect_block() {
        assert_eq!(
            classify(403, &HeaderMap::new(), "Error 1020 Access denied"),
            ChallengeKind::AccessDenied
        );
    }

    #[test]
    fn no_false_positive() {
        assert_eq!(
            classify(
                200,
                &HeaderMap::new(),
                "<title>Vx Underground</title>Papers Linux"
            ),
            ChallengeKind::None
        );
    }

    #[test]
    fn unusable_solver_results_are_rejected() {
        let mut solved = Solved {
            cookies: vec![],
            html: Some("<html><title>Just a moment...</title></html>".into()),
            via: "flaresolverr".into(),
            ..Solved::default()
        };
        assert!(!solution_usable(&solved));
        solved.html = Some("<html><title>Vx Underground</title></html>".into());
        assert!(solution_usable(&solved));
        solved.html = None;
        solved.cookies.push(CookieData {
            name: "cf_clearance".into(),
            value: "x".into(),
            domain: ".vx-underground.org".into(),
            path: "/".into(),
            secure: true,
            http_only: true,
            expires: None,
            same_site: None,
        });
        assert!(solution_usable(&solved));
    }
}
