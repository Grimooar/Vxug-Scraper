use anyhow::{Context, Result, bail};
use clap::Parser;
use std::path::PathBuf;
use url::Url;

use crate::cf::CfMode;
use crate::crawler::Layout;
use crate::download::Engine;

const SHORT_EXAMPLES: &str = "\
Quick start:
  vxug-scraper --tui                                 Browse all 7 collections interactively
  vxug-scraper site -o ~/vxug-papers                 Download Papers without the TUI
  vxug-scraper 'Papers/Windows/AMSI' -o ~/vxug-amsi  Download a specific subfolder
  vxug-scraper --check                               Test live/archive access

Run 'vxug-scraper --help' for all presets, Cloudflare modes, and examples.";

const LONG_EXAMPLES: &str = "\
Target presets:
  all (home/root)   https://vx-underground.org/                All 7 collections (TUI default)
  site              https://vx-underground.org/Papers          Main Papers UI (CLI default)
  papers            https://papers.vx-underground.org/papers/  Static directory index
  builders          https://vx-underground.org/Builders        Builders collection
  samples           https://vx-underground.org/Samples         Samples collection
  malware-analysis  https://vx-underground.org/Malware%20Analysis
  art / archive / updates                                      Matching site collections
  <path> or <URL>   e.g. 'Papers/Windows/AMSI' or direct https://.../file.pdf

Common workflows:
  # Interactive TUI (browse, search metadata, pick files, or press D for a whole folder)
  vxug-scraper --tui
  vxug-scraper builders --tui

  # Direct CLI downloads (no TUI; defaults to ~/Downloads or %USERPROFILE%\\Downloads)
  vxug-scraper site -o ~/vxug-papers -c 4 -r 1
  vxug-scraper 'Papers/Windows/AMSI' -o ~/vxug-amsi
  vxug-scraper 'Builders/AnonymousRat' --extensions all -o ~/vxug-rat
  vxug-scraper 'https://papers.vx-underground.org/papers/VXUG/Exclusive/HellsGate.pdf'

  # Filter without downloading the whole collection
  vxug-scraper site --include 'duqu|stuxnet|amsi' -o ~/vxug-filtered
  vxug-scraper site --extensions pdf,zip --max-pages 50 -o ~/vxug-papers

  # Two-step workflow: index first, inspect, then download from the manifest
  vxug-scraper 'Papers/Windows/AMSI' --list -o ~/vxug-amsi
  vxug-scraper --download-manifest ~/vxug-amsi/.vxug-manifest.json -o ~/vxug-amsi

  # Faster multi-connection downloads with aria2c
  vxug-scraper papers --aria -c 4 -o ~/vxug-papers

Cloudflare & session reuse:
  The default --cf-mode auto tries live access first (TLS impersonation ->
  FlareSolverr/Byparr if configured -> headful Chromium -> manual TTY entry),
  falling back to Internet Archive only if live access fails.

  Solved sessions (cf_clearance + matching User-Agent) are cached automatically
  in your per-user cache directory and reused across runs until they expire.
  Use --no-session-cache to disable caching or --session-cache <PATH> to move it.

  # Import cookies from a real browser session
  vxug-scraper site --cf-mode cookies --cookies cookies.txt --user-agent 'Mozilla/5.0 ...'

  # Use FlareSolverr or Byparr (both expose /v1 on port 8191)
  vxug-scraper site --cf-mode flaresolverr --solver-url http://127.0.0.1:8191/v1

  # Use Internet Archive snapshots only (no Cloudflare)
  vxug-scraper papers --cf-mode wayback -o ~/vxug-papers-wayback

Safety:
  Builders and Samples contain malware-adjacent research material.
  Download them only inside an isolated VM and never execute downloaded files.";

const H_MODES: &str = "Modes & Actions";
const H_OUTPUT: &str = "Output & Filtering";
const H_CF: &str = "Cloudflare & Session";
const H_BROWSER: &str = "Browser Solver";
const H_DOWNLOAD: &str = "Download Engine & Pacing";
const H_MISC: &str = "Host Rewriting & Diagnostics";

#[derive(Parser, Debug)]
#[command(
    name = "vxug-scraper",
    version,
    about = "Resilient whole-site downloader and interactive TUI for vx-underground.org",
    long_about = "Resilient whole-site downloader and interactive TUI for vx-underground.org.\n\n\
                  Supports Papers, Builders, Samples, Malware Analysis, Art, Archive, Updates,\n\
                  arbitrary subfolders, and direct file URLs on both Windows and Linux.",
    after_help = SHORT_EXAMPLES,
    after_long_help = LONG_EXAMPLES
)]
pub struct Cli {
    /// Collection preset (all, site, papers, builders, samples, malware-analysis,
    /// art, archive, updates), site path (e.g. Papers/Windows/AMSI), or full URL.
    /// Defaults to 'site' in CLI mode and 'all' with --tui.
    pub target: Option<String>,

    // --- Modes & Actions ---------------------------------------------------
    /// Open the interactive terminal browser (browse, search, select, or press D for folders)
    #[arg(long, help_heading = H_MODES)]
    pub tui: bool,

    /// Crawl metadata and print the file list without downloading
    #[arg(short = 'l', long, help_heading = H_MODES)]
    pub list: bool,

    /// Test live/archive connectivity, print the page title or file size, and exit
    #[arg(long, help_heading = H_MODES)]
    pub check: bool,

    /// Download files listed in an existing manifest JSON instead of crawling
    #[arg(long, value_name = "FILE", help_heading = H_MODES)]
    pub download_manifest: Option<PathBuf>,

    /// Custom manifest output path (default: <output>/.vxug-manifest.json)
    #[arg(long, value_name = "FILE", help_heading = H_MODES)]
    pub manifest: Option<PathBuf>,

    // --- Output & Filtering ------------------------------------------------
    /// Destination directory (default: ~/Downloads or %USERPROFILE%\Downloads; env: VXUG_DOWNLOAD_DIR)
    #[arg(short = 'o', long, value_name = "DIR", help_heading = H_OUTPUT)]
    pub output_dir: Option<PathBuf>,

    /// File extensions to keep (comma-separated) or "all".
    /// CLI default: documents & archives. TUI browses all and D defaults to all unless set.
    #[arg(long, value_delimiter = ',', value_name = "EXTS", help_heading = H_OUTPUT)]
    pub extensions: Option<Vec<String>>,

    /// Only keep files whose URL or name matches this regex
    #[arg(long, value_name = "REGEX", help_heading = H_OUTPUT)]
    pub include: Option<String>,

    /// Skip files whose URL or name matches this regex
    #[arg(long, value_name = "REGEX", help_heading = H_OUTPUT)]
    pub exclude: Option<String>,

    /// Maximum subdirectory depth to crawl
    #[arg(long, default_value_t = 32, help_heading = H_OUTPUT)]
    pub max_depth: usize,

    /// Maximum directory pages to crawl in CLI mode (0 = unlimited)
    #[arg(long, default_value_t = 0, help_heading = H_OUTPUT)]
    pub max_pages: usize,

    /// Maximum pages for TUI metadata search and recursive folder (D) tasks (0 = unlimited)
    #[arg(long, default_value_t = 1000, help_heading = H_OUTPUT)]
    pub tui_max_pages: usize,

    /// Directory layout beneath the output root: auto, mirror, or relative
    #[arg(long, value_enum, default_value_t = Layout::Auto, help_heading = H_OUTPUT)]
    pub layout: Layout,

    /// Shortcut for --layout mirror (preserve full site path)
    #[arg(long, help_heading = H_OUTPUT)]
    pub mirror: bool,

    /// Output layout alias
    #[arg(long, hide = true)]
    pub flat: bool,

    /// Re-download files that already exist locally
    #[arg(long, help_heading = H_OUTPUT)]
    pub overwrite: bool,

    /// Re-download existing files whose size differs from the indexed size
    #[arg(long, help_heading = H_OUTPUT)]
    pub verify_size: bool,

    // --- Cloudflare & Session ----------------------------------------------
    /// Cloudflare access strategy
    #[arg(long, value_enum, default_value_t = CfMode::Auto, help_heading = H_CF)]
    pub cf_mode: CfMode,

    /// Import cookies from a Netscape cookies.txt or JSON export file
    #[arg(long, value_name = "FILE", help_heading = H_CF)]
    pub cookies: Option<PathBuf>,

    /// Pass a raw Cookie header, e.g. "cf_clearance=..."
    #[arg(long, value_name = "HEADER", help_heading = H_CF)]
    pub cookie: Option<String>,

    /// User-Agent string matching the browser that produced cf_clearance
    #[arg(long, value_name = "UA", help_heading = H_CF)]
    pub user_agent: Option<String>,

    /// Save acquired/refreshed session cookies to this JSON file
    #[arg(long, value_name = "FILE", help_heading = H_CF)]
    pub save_cookies: Option<PathBuf>,

    /// Path to the automatic cross-run session cache (default: per-user cache dir)
    #[arg(long, env = "VXUG_SESSION_FILE", value_name = "FILE", help_heading = H_CF)]
    pub session_cache: Option<PathBuf>,

    /// Disable automatic loading and saving of the cached Cloudflare session
    #[arg(long, help_heading = H_CF)]
    pub no_session_cache: bool,

    /// FlareSolverr or Byparr v1 API endpoint (env: SOLVER_URL or FLARESOLVERR_URL)
    #[arg(
        long,
        env = "FLARESOLVERR_URL",
        visible_alias = "solver-url",
        value_name = "URL",
        default_value = "http://127.0.0.1:8191/v1",
        help_heading = H_CF
    )]
    pub flaresolverr_url: String,

    /// Max seconds a browser or FlareSolverr may wait on a challenge or Waiting Room
    #[arg(long, default_value_t = 120, value_name = "SECS", help_heading = H_CF)]
    pub solve_timeout: u64,

    /// Do not fall back to Internet Archive when live access fails
    #[arg(long, help_heading = H_CF)]
    pub no_wayback: bool,

    /// TLS/HTTP2 fingerprint profile: chrome149, chrome148, firefox, safari, edge, none
    #[arg(long, default_value = "chrome149", value_name = "PROFILE", help_heading = H_CF)]
    pub emulation: String,

    /// HTTP(S)/SOCKS proxy URL for HTTP requests, aria2c, and Chrome
    #[arg(long, value_name = "URL", help_heading = H_CF)]
    pub proxy: Option<String>,

    // --- Browser Solver ----------------------------------------------------
    /// Use a visible/headful browser (default; kept for flag compatibility)
    #[arg(long, help_heading = H_BROWSER)]
    pub headful: bool,

    /// Run Chromium headless (faster startup, but more likely to be challenged)
    #[arg(long, help_heading = H_BROWSER)]
    pub headless: bool,

    /// Wait for manual Turnstile/challenge interaction in a visible browser window
    #[arg(long, help_heading = H_BROWSER)]
    pub interactive: bool,

    /// Linux virtual display (Xvfb) behavior for headful Chromium
    #[arg(long, value_enum, default_value_t = crate::browser::XvfbMode::Auto, help_heading = H_BROWSER)]
    pub xvfb: crate::browser::XvfbMode,

    /// Path to Chrome, Chromium, Edge, or Brave executable (auto-detected if omitted)
    #[arg(long, value_name = "PATH", help_heading = H_BROWSER)]
    pub browser_path: Option<PathBuf>,

    /// Persistent Chromium profile directory (default: fresh temporary profile)
    #[arg(long, value_name = "DIR", help_heading = H_BROWSER)]
    pub browser_profile: Option<PathBuf>,

    /// Extra command-line argument passed to Chromium (repeatable)
    #[arg(long, value_name = "ARG", help_heading = H_BROWSER)]
    pub browser_arg: Vec<String>,

    /// Disable the built-in browser solver in auto mode
    #[arg(long, help_heading = H_BROWSER)]
    pub no_browser: bool,

    // --- Download Engine & Pacing ------------------------------------------
    /// Download backend: auto (uses aria2c if installed), http, or aria
    #[arg(long, value_enum, default_value_t = Engine::Auto, help_heading = H_DOWNLOAD)]
    pub engine: Engine,

    /// Shortcut for --engine aria (requires aria2c on PATH)
    #[arg(short = 'a', long, help_heading = H_DOWNLOAD)]
    pub aria: bool,

    /// Extra options passed to aria2c, e.g. "-x 8 -s 4"
    #[arg(long, value_name = "OPTS", help_heading = H_DOWNLOAD)]
    pub aria_opts: Option<String>,

    /// With --engine auto, only use aria2c for files larger than this size in bytes
    #[arg(long, value_name = "BYTES", help_heading = H_DOWNLOAD)]
    pub aria_threshold: Option<u64>,

    /// Number of simultaneous file downloads (1-128)
    #[arg(short = 'c', long, default_value_t = 4, value_name = "N", help_heading = H_DOWNLOAD)]
    pub concurrency: usize,

    /// Minimum delay in seconds between requests (supports decimals, e.g. 0.5)
    #[arg(short = 'r', long, default_value = "1", value_name = "SECS", help_heading = H_DOWNLOAD)]
    pub rate_limit: String,

    /// HTTP idle-read timeout in seconds (large downloads may run longer overall)
    #[arg(long, default_value_t = 60, value_name = "SECS", help_heading = H_DOWNLOAD)]
    pub timeout: u64,

    /// Retry attempts per page or file on transient errors (1-20)
    #[arg(long, default_value_t = 3, value_name = "N", help_heading = H_DOWNLOAD)]
    pub retries: u32,

    // --- Host Rewriting & Diagnostics --------------------------------------
    /// Disable automatic host rewriting for the defunct samples.vx-underground.org host
    #[arg(long, help_heading = H_MISC)]
    pub no_host_rewrite: bool,

    /// Add a custom host rewrite rule FROM=TO (repeatable)
    #[arg(long, value_name = "FROM=TO", help_heading = H_MISC)]
    pub rewrite_host: Vec<String>,

    /// Suppress banner, progress bars, and per-file status messages
    #[arg(short = 'q', long, help_heading = H_MISC)]
    pub quiet: bool,

    /// Print detailed HTTP, redirect, and browser CDP diagnostics to stderr
    #[arg(long, help_heading = H_MISC)]
    pub verbose: bool,
}

#[derive(Debug, Clone)]
pub struct Target {
    pub url: Url,
    pub label: String,
}

/// Non-TUI scraping defaults to Papers (safer and much smaller); the
/// interactive browser defaults to the whole site because browsing is cheap.
pub fn default_target(tui: bool) -> &'static str {
    if tui { "all" } else { "site" }
}

pub fn resolve_target(target: &str) -> Result<Target> {
    let raw = target.trim();
    if raw.is_empty() {
        bail!("target must not be empty");
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        let url = Url::parse(raw).with_context(|| format!("invalid URL: {raw}"))?;
        return Ok(Target {
            label: url.to_string(),
            url,
        });
    }
    let lower = raw.to_ascii_lowercase();
    if lower == "papers" {
        return Ok(Target {
            label: "Papers (papers host)".into(),
            url: Url::parse("https://papers.vx-underground.org/papers/")?,
        });
    }
    if lower == "site" {
        return Ok(Target {
            label: "Papers (main site)".into(),
            url: Url::parse("https://vx-underground.org/Papers")?,
        });
    }
    if matches!(
        lower.as_str(),
        "all" | "home" | "root" | "website" | "everything"
    ) {
        return Ok(Target {
            label: "Whole site (root)".into(),
            url: Url::parse("https://vx-underground.org/")?,
        });
    }
    if lower == "builders" {
        return Ok(Target {
            label: "Builders".into(),
            url: Url::parse("https://vx-underground.org/Builders")?,
        });
    }
    if lower == "samples" {
        return Ok(Target {
            label: "Samples".into(),
            url: Url::parse("https://vx-underground.org/Samples")?,
        });
    }
    if lower == "art" {
        return Ok(Target {
            label: "Art".into(),
            url: Url::parse("https://vx-underground.org/Art")?,
        });
    }
    if lower == "archive" {
        return Ok(Target {
            label: "Archive".into(),
            url: Url::parse("https://vx-underground.org/Archive")?,
        });
    }
    if lower == "updates" {
        return Ok(Target {
            label: "Updates".into(),
            url: Url::parse("https://vx-underground.org/Updates")?,
        });
    }
    if matches!(
        lower.as_str(),
        "malware" | "malware-analysis" | "malware analysis"
    ) {
        return Ok(Target {
            label: "Malware Analysis".into(),
            url: Url::parse("https://vx-underground.org/Malware%20Analysis")?,
        });
    }
    let path = raw.trim_start_matches('/');
    if path.eq_ignore_ascii_case("papers") {
        return Ok(Target {
            label: "Papers (papers host)".into(),
            url: Url::parse("https://papers.vx-underground.org/papers/")?,
        });
    }
    let papers_prefix = path
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("papers/"));
    if let Some(prefix) = papers_prefix {
        let rest = &path[prefix.len()..];
        return Ok(Target {
            label: format!("Papers/{rest} (main site)"),
            url: Url::parse(&format!("https://vx-underground.org/Papers/{rest}"))
                .with_context(|| format!("invalid Papers path: {raw}"))?,
        });
    }
    Ok(Target {
        label: raw.to_string(),
        url: Url::parse(&format!("https://vx-underground.org/{path}"))
            .with_context(|| format!("invalid target path: {raw}"))?,
    })
}

pub fn parse_rate_limit(value: &str) -> Result<std::time::Duration> {
    let seconds = crate::util::parse_duration_secs(value)?;
    if seconds > 3600.0 {
        bail!("rate limit is too large (maximum 3600 seconds)");
    }
    Ok(std::time::Duration::from_secs_f64(seconds))
}

pub fn parse_rewrites(values: &[String]) -> Result<Vec<(String, String)>> {
    let mut rewrites = Vec::new();
    for value in values {
        let (from, to) = value
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("--rewrite-host expects FROM=TO, got {value:?}"))?;
        if from.trim().is_empty() || to.trim().is_empty() {
            bail!("--rewrite-host expects non-empty FROM and TO");
        }
        rewrites.push((from.trim().to_string(), to.trim().to_string()));
    }
    Ok(rewrites)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_targets_are_safe_and_whole_site() {
        let cli = Cli::try_parse_from(["vxug-scraper"]).unwrap();
        assert_eq!(cli.target, None);
        assert_eq!(default_target(false), "site");
        assert_eq!(default_target(true), "all");
    }

    #[test]
    fn presets() {
        assert_eq!(
            resolve_target("papers").unwrap().url.as_str(),
            "https://papers.vx-underground.org/papers/"
        );
        assert_eq!(
            resolve_target("Papers/Windows/AMSI").unwrap().url.as_str(),
            "https://vx-underground.org/Papers/Windows/AMSI"
        );
        assert_eq!(
            resolve_target("Papers/Malware%20Defense")
                .unwrap()
                .url
                .as_str(),
            "https://vx-underground.org/Papers/Malware%20Defense"
        );
        assert_eq!(
            resolve_target("PAPERS/Windows").unwrap().url.as_str(),
            "https://vx-underground.org/Papers/Windows"
        );
        assert_eq!(
            resolve_target("site").unwrap().url.as_str(),
            "https://vx-underground.org/Papers"
        );
        assert_eq!(
            resolve_target("all").unwrap().url.as_str(),
            "https://vx-underground.org/"
        );
        assert_eq!(
            resolve_target("root").unwrap().url.as_str(),
            "https://vx-underground.org/"
        );
        assert_eq!(
            resolve_target("builders").unwrap().url.as_str(),
            "https://vx-underground.org/Builders"
        );
        assert_eq!(
            resolve_target("samples").unwrap().url.as_str(),
            "https://vx-underground.org/Samples"
        );
        assert_eq!(
            resolve_target("malware-analysis").unwrap().url.as_str(),
            "https://vx-underground.org/Malware%20Analysis"
        );
        assert_eq!(
            resolve_target("Malware Analysis").unwrap().url.as_str(),
            "https://vx-underground.org/Malware%20Analysis"
        );
        assert_eq!(
            resolve_target("updates").unwrap().url.as_str(),
            "https://vx-underground.org/Updates"
        );
        assert_eq!(
            resolve_target("art").unwrap().url.as_str(),
            "https://vx-underground.org/Art"
        );
        assert_eq!(
            resolve_target("archive").unwrap().url.as_str(),
            "https://vx-underground.org/Archive"
        );
    }

    #[test]
    fn rate() {
        assert_eq!(parse_rate_limit("0.5").unwrap().as_millis(), 500);
    }

    #[test]
    fn solver_aliases() {
        let cli = Cli::try_parse_from([
            "vxug-scraper",
            "papers",
            "--cf-mode",
            "byparr",
            "--solver-url",
            "http://127.0.0.1:8191/v1",
        ])
        .unwrap();
        assert_eq!(cli.cf_mode, CfMode::Flaresolverr);
        assert_eq!(cli.flaresolverr_url, "http://127.0.0.1:8191/v1");
    }
}
