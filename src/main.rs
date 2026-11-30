//! VX Underground whole-site scraper and interactive TUI.

use anyhow::{Result, bail};
use clap::Parser;
use percent_encoding::percent_decode_str;
use std::path::Path;
use std::time::Duration;
use url::Url;

use vxug_scraper::browser;
use vxug_scraper::cf::{CfMode, SolverConfig};
use vxug_scraper::cli::{Cli, default_target, parse_rate_limit, parse_rewrites, resolve_target};
use vxug_scraper::cookies::{
    self, cookie_header, merge_cookies, parse_cookie_header, prune_expired,
};
use vxug_scraper::crawler::{CrawlOptions, Crawler, Layout};
use vxug_scraper::download::{DownloadOptions, DownloadSummary, Downloader, Engine};
use vxug_scraper::http::{Fetcher, FetcherOptions, default_ua_for};
use vxug_scraper::manifest::{self, FileEntry, Manifest, default_manifest_path};
use vxug_scraper::tui::{self, TuiConfig};
use vxug_scraper::util::{
    default_output_dir, default_session_cache_path, human_bytes, is_direct_file_target,
    is_loopback_host, origin_root, rewrite_file_host, sanitize_segment,
};
use vxug_scraper::wayback::WaybackClient;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("\n[!] {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    let target_name = cli
        .target
        .clone()
        .unwrap_or_else(|| default_target(cli.tui).to_string());
    let target = resolve_target(&target_name)?;
    let output_dir = cli.output_dir.clone().unwrap_or_else(default_output_dir);
    let http_timeout = cli.timeout.clamp(1, 3600);
    let solve_timeout = cli.solve_timeout.clamp(1, 3600);
    let extensions_explicit = cli.extensions.is_some();
    let requested_extensions: Vec<String> = cli
        .extensions
        .clone()
        .unwrap_or_else(|| {
            if cli.tui {
                Vec::new()
            } else {
                vxug_scraper::util::DEFAULT_EXTENSIONS
                    .iter()
                    .map(|extension| extension.to_string())
                    .collect()
            }
        })
        .iter()
        .flat_map(|value| value.split(','))
        .map(|value| value.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect();
    let all_extensions = (!extensions_explicit && cli.tui)
        || requested_extensions
            .iter()
            .any(|value| value == "all" || value == "*");
    let extensions: Vec<String> = if all_extensions {
        Vec::new()
    } else {
        requested_extensions
    };
    if !all_extensions && extensions.is_empty() {
        bail!("--extensions must contain at least one file suffix, or 'all'");
    }
    let direct_file = is_direct_file_target(&target.url, &extensions);
    let solver_arg_explicit = std::env::args().any(|arg| {
        arg == "--flaresolverr-url"
            || arg.starts_with("--flaresolverr-url=")
            || arg == "--solver-url"
            || arg.starts_with("--solver-url=")
    });
    let env_non_empty = |name: &str| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let env_solver_url = env_non_empty("SOLVER_URL");
    let flaresolverr_explicit = solver_arg_explicit
        || env_solver_url.is_some()
        || env_non_empty("FLARESOLVERR_URL").is_some();
    // CLI wins over SOLVER_URL, which wins over FLARESOLVERR_URL (applied by clap).
    let solver_url = if solver_arg_explicit {
        cli.flaresolverr_url.clone()
    } else {
        env_solver_url.unwrap_or_else(|| cli.flaresolverr_url.clone())
    };

    if !cli.quiet {
        banner();
        println!("[+] Target: {}", target.label);
        println!("[+] URL:    {}", target.url);
    }

    if cli.cf_mode == CfMode::Wayback && cli.no_wayback {
        bail!("--cf-mode wayback cannot be combined with --no-wayback");
    }
    if cli.cf_mode == CfMode::Browser && cli.no_browser {
        bail!("--cf-mode browser cannot be combined with --no-browser");
    }
    if cli.cf_mode == CfMode::Cookies && cli.cookies.is_none() && cli.cookie.is_none() {
        bail!("--cf-mode cookies requires --cookies <file> or --cookie '<header>'");
    }
    if cli.check && cli.download_manifest.is_some() {
        bail!("--check cannot be combined with --download-manifest; use --list instead");
    }
    let browser_headless = cli.headless && !cli.headful;
    if cli.interactive && browser_headless {
        eprintln!(
            "[!] --interactive with --headless has no visible window; use the default headful \
             browser on a desktop, or FlareSolverr/Byparr."
        );
    }

    // --- Cookies and User-Agent -------------------------------------------
    let mut initial_cookies = Vec::new();
    let mut cookie_ua = None;
    let mut cookie_ua_known = false;
    let mut explicit_cookie_ua_known = false;
    let auto_cache_enabled = !cli.no_session_cache
        && matches!(
            cli.cf_mode,
            CfMode::Auto | CfMode::Browser | CfMode::Flaresolverr | CfMode::Manual
        )
        && cli.cookies.is_none()
        && cli.cookie.is_none()
        && (cli.session_cache.is_some() || !is_loopback_host(&target.url));
    let auto_cache_path = if auto_cache_enabled {
        cli.session_cache
            .clone()
            .or_else(default_session_cache_path)
    } else {
        None
    };

    if let Some(path) = &cli.cookies {
        let file = cookies::load_cookie_file(path)?;
        let active = prune_expired(file.cookies);
        if active.is_empty() {
            bail!(
                "cookie file {} contains no active (non-expired) cookies",
                path.display()
            );
        }
        merge_cookies(&mut initial_cookies, active);
        if let Some(ua) = file.user_agent {
            cookie_ua = Some(ua);
            cookie_ua_known = true;
            explicit_cookie_ua_known = true;
        }
        if !cli.quiet {
            println!(
                "[+] Loaded {} cookies from {}",
                initial_cookies.len(),
                path.display()
            );
        }
    }
    if let Some(raw) = &cli.cookie {
        let host = target.url.host_str().unwrap_or("vx-underground.org");
        let domain = if host.ends_with("vx-underground.org") {
            ".vx-underground.org".to_string()
        } else {
            host.to_string()
        };
        let mut parsed = parse_cookie_header(raw, &domain);
        if parsed.is_empty() {
            bail!("could not parse --cookie value");
        }
        let secure = target.url.scheme() == "https";
        for cookie in &mut parsed {
            cookie.secure = secure;
        }
        merge_cookies(&mut initial_cookies, parsed);
    }
    if initial_cookies.is_empty()
        && let Some(cache_path) = &auto_cache_path
        && cache_path.is_file()
        && let Ok(file) = cookies::load_cookie_file(cache_path)
    {
        let active = prune_expired(file.cookies);
        let ua_compatible = match (&cli.user_agent, &file.user_agent) {
            (Some(requested), Some(cached)) => requested == cached,
            _ => true,
        };
        if ua_compatible
            && !active.is_empty()
            && cookie_header(&active, target.url.as_str()).is_some()
        {
            merge_cookies(&mut initial_cookies, active);
            if let Some(ua) = file.user_agent {
                cookie_ua = Some(ua);
                cookie_ua_known = true;
            }
            if !cli.quiet {
                println!(
                    "[+] Reusing cached session from {} ({} cookies)",
                    cache_path.display(),
                    initial_cookies.len()
                );
            }
        }
    }
    let user_agent = cli
        .user_agent
        .clone()
        .or(cookie_ua)
        .unwrap_or_else(|| default_ua_for(&cli.emulation));
    if !initial_cookies.is_empty() && cli.user_agent.is_none() && !cookie_ua_known {
        eprintln!(
            "[!] Cookies were loaded without a matching User-Agent. cf_clearance is bound to the \
             browser UA and IP; pass --user-agent with the exact value if requests still fail."
        );
    }
    let save_cookies_path = cli.save_cookies.clone().or(auto_cache_path);

    // --- Cloudflare solver -------------------------------------------------
    let solver_mode = cli.cf_mode;
    let browser_enabled = !cli.no_browser && solver_mode != CfMode::Wayback;
    let flaresolverr_url = match solver_mode {
        CfMode::Flaresolverr => Some(solver_url),
        CfMode::Auto if flaresolverr_explicit => Some(solver_url),
        _ => None,
    };
    let solver = SolverConfig {
        mode: solver_mode,
        browser: browser::BrowserOptions {
            binary: cli.browser_path.clone(),
            headless: browser_headless,
            xvfb: cli.xvfb,
            timeout: Duration::from_secs(solve_timeout),
            proxy: cli.proxy.clone(),
            user_agent: user_agent.clone(),
            override_user_agent: cli.user_agent.is_some() || explicit_cookie_ua_known,
            profile_dir: cli.browser_profile.clone(),
            interactive: cli.interactive,
            extra_args: cli.browser_arg.clone(),
            verbose: cli.verbose,
        },
        flaresolverr_url,
        solve_timeout: Duration::from_secs(solve_timeout),
        browser_enabled,
        allow_manual: !cli.tui,
    };

    let rate_limit = parse_rate_limit(&cli.rate_limit)?;
    let host_rewrites = parse_rewrites(&cli.rewrite_host)?;
    let fallback_wayback = !cli.no_wayback || solver_mode == CfMode::Wayback;

    let fetcher = Fetcher::new(FetcherOptions {
        user_agent,
        emulation: cli.emulation.clone(),
        timeout: Duration::from_secs(http_timeout),
        proxy: cli.proxy.clone(),
        retries: cli.retries.clamp(1, 20),
        rate_limit,
        save_cookies: save_cookies_path,
        solver,
        initial_cookies: initial_cookies.clone(),
        verbose: cli.verbose,
    })?;
    let wayback_timeout = Duration::from_secs(http_timeout.max(60));
    let wayback = WaybackClient::new(cli.proxy.as_deref(), wayback_timeout)?;

    if !cli.quiet {
        println!("[+] Cloudflare mode: {:?}", cli.cf_mode);
        println!("[+] Session: {}", fetcher.describe_session());
        if cli.cf_mode == CfMode::Cookies || !initial_cookies.is_empty() {
            println!(
                "    (cookies are IP + User-Agent bound; a VPN/proxy change invalidates them)"
            );
        }
    }

    // --- Interactive terminal browser --------------------------------------
    if cli.tui {
        if cli.check {
            bail!("--tui cannot be combined with --check");
        }
        if cli.cf_mode == CfMode::Manual {
            bail!(
                "--tui cannot use --cf-mode manual (both own the terminal); \
                 use --cf-mode cookies, browser, or flaresolverr"
            );
        }
        if direct_file {
            bail!("--tui requires a collection/directory target, not a direct file URL");
        }
        let tui_output_dir = if cli.output_dir.is_none() {
            cli.download_manifest
                .as_ref()
                .and_then(|path| path.parent())
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| output_dir.clone())
        } else {
            output_dir.clone()
        };
        let tui_download = DownloadOptions {
            output_dir: tui_output_dir.clone(),
            engine: if cli.aria { Engine::Aria } else { cli.engine },
            concurrency: cli.concurrency.clamp(1, 128),
            retries: cli.retries.clamp(1, 20),
            aria_opts: cli
                .aria_opts
                .clone()
                .unwrap_or_else(|| "-x 4 -s 4".to_string()),
            aria_threshold: cli.aria_threshold,
            overwrite: cli.overwrite,
            verify_size: cli.verify_size,
            wayback_fallback: !cli.no_wayback,
            quiet: true,
        };
        let catalog_path = cli
            .download_manifest
            .clone()
            .or_else(|| cli.manifest.clone())
            .unwrap_or_else(|| default_manifest_path(&tui_output_dir));
        let catalog_max_pages = cli.tui_max_pages;
        let mut tui_root = target.url.clone();
        if let Some(path) = &cli.download_manifest {
            let manifest = Manifest::load(path)?;
            if let Ok(url) = Url::parse(&manifest.start_url) {
                tui_root = url;
            }
        }
        let tui_config = TuiConfig {
            fetcher: fetcher.clone(),
            wayback: wayback.clone(),
            root_url: tui_root,
            output_dir: tui_output_dir.clone(),
            extensions: extensions.clone(),
            host_rewrites: host_rewrites.clone(),
            rewrite_samples: !cli.no_host_rewrite,
            max_depth: cli.max_depth,
            catalog_max_pages,
            fallback_wayback,
            download_options: tui_download,
            catalog_path,
            selection_manifest: tui_output_dir.join(".vxug-selection.json"),
            log_path: tui_output_dir.join(".vxug-tui.log"),
        };
        tui::run(tui_config).await?;
        fetcher.save_cookies_now(cli.quiet).await;
        return Ok(());
    }

    // --- Check-only mode ---------------------------------------------------
    if cli.check {
        println!("[*] Checking access to {}", target.url);
        let mut check_url = target.url.clone();
        if direct_file {
            rewrite_file_host(&mut check_url, &host_rewrites, !cli.no_host_rewrite);
        }
        if direct_file && solver_mode != CfMode::Wayback {
            let mut size = fetcher.probe_size(check_url.as_str()).await;
            if size.is_none() && !matches!(solver_mode, CfMode::Direct | CfMode::Cookies) {
                if let Err(error) = fetcher.refresh_for(check_url.as_str()).await {
                    eprintln!("[!] Could not refresh the Cloudflare session: {error:#}");
                }
                size = fetcher.probe_size(check_url.as_str()).await;
            }
            match size {
                Some(size) => {
                    println!("[+] File is reachable ({})", human_bytes(size));
                    fetcher.save_cookies_now(cli.quiet).await;
                    return Ok(());
                }
                None => {
                    if fallback_wayback
                        && let Some(size) = wayback.probe_size(check_url.as_str()).await
                    {
                        println!("[+] Archive fallback is reachable ({})", human_bytes(size));
                        fetcher.save_cookies_now(cli.quiet).await;
                        return Ok(());
                    }
                    fetcher.save_cookies_now(cli.quiet).await;
                    bail!(
                        "file probe failed (challenge, 404, or the server rejects both HEAD and \
                         a ranged GET), and no archived copy was reachable"
                    );
                }
            }
        }
        if direct_file && solver_mode == CfMode::Wayback {
            match wayback.probe_size(check_url.as_str()).await {
                Some(size) => {
                    println!("[+] Archived file is reachable ({})", human_bytes(size));
                    return Ok(());
                }
                None => bail!(
                    "no archived copy was reachable for this file; try a different snapshot year"
                ),
            }
        }
        if solver_mode == CfMode::Wayback {
            let page = wayback.fetch_page(target.url.as_str()).await?;
            println!(
                "[+] Archive OK: {} (snapshot year {}, {} bytes)",
                target.url,
                page.year,
                page.html.len()
            );
            println!("    snapshot: {}", page.final_url);
            println!(
                "    title: {}",
                title_of(&page.html).unwrap_or_else(|| "(none)".into())
            );
            return Ok(());
        }
        let mut success = false;
        match fetcher.fetch(target.url.as_str()).await {
            Ok(page) => {
                success = true;
                println!("[+] HTTP {} - {} bytes", page.status, page.html.len());
                println!(
                    "    title: {}",
                    title_of(&page.html).unwrap_or_else(|| "(none)".into())
                );
                println!("    final: {}", page.final_url);
                println!("    {}", fetcher.describe_session());
            }
            Err(error) => {
                eprintln!("[!] Live access failed: {error:#}");
                if fallback_wayback {
                    match wayback.fetch_page(target.url.as_str()).await {
                        Ok(page) => {
                            success = true;
                            println!(
                                "[+] Archive fallback works: snapshot year {}, {} bytes\n    {}",
                                page.year,
                                page.html.len(),
                                page.final_url
                            );
                        }
                        Err(archive_error) => {
                            eprintln!("[!] Archive fallback also failed: {archive_error:#}")
                        }
                    }
                }
            }
        }
        fetcher.save_cookies_now(cli.quiet).await;
        if !success {
            bail!("no live or archived access path worked for {}", target.url);
        }
        return Ok(());
    }

    // --- Download an existing manifest ------------------------------------
    if let Some(path) = &cli.download_manifest {
        let mut manifest = Manifest::load(path)?;
        let root = cli
            .output_dir
            .clone()
            .or_else(|| {
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
            })
            .unwrap_or_else(default_output_dir);
        if cli.list {
            print_file_list(&manifest.files);
            return Ok(());
        }
        if !cli.quiet {
            println!(
                "[+] Downloading {} files from {} into {}",
                manifest.files.len(),
                path.display(),
                root.display()
            );
        }
        let summary = download_files(&cli, &fetcher, &wayback, &root, &mut manifest).await?;
        manifest.save(path)?;
        print_summary(&summary, &cli);
        fetcher.save_cookies_now(cli.quiet).await;
        if summary.failed > 0 {
            bail!(
                "{} download(s) failed; completed files were saved and the manifest records the errors",
                summary.failed
            );
        }
        return Ok(());
    }

    // --- A direct file URL -------------------------------------------------
    if direct_file {
        let mut file_url = target.url.clone();
        rewrite_file_host(&mut file_url, &host_rewrites, !cli.no_host_rewrite);
        let name = file_url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .map(|segment| percent_decode_str(segment).decode_utf8_lossy().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "download.bin".into());
        let origin = origin_root(&file_url);
        let manifest_path = cli
            .manifest
            .clone()
            .unwrap_or_else(|| output_dir.join(".vxug-file-manifest.json"));
        let mut manifest = Manifest::new(
            file_url.as_str(),
            vec![FileEntry {
                url: file_url.to_string(),
                path: sanitize_segment(&name),
                name,
                size: None,
                modified: None,
                source_page: origin.to_string(),
                status: manifest::FileStatus::Pending,
                error: None,
                archived: false,
            }],
        );
        manifest.save(&manifest_path)?;
        if cli.list {
            print_file_list(&manifest.files);
            fetcher.save_cookies_now(cli.quiet).await;
            return Ok(());
        }
        let summary = download_files(&cli, &fetcher, &wayback, &output_dir, &mut manifest).await?;
        manifest.save(&manifest_path)?;
        print_summary(&summary, &cli);
        fetcher.save_cookies_now(cli.quiet).await;
        if summary.failed > 0 {
            bail!(
                "{} download(s) failed; completed files were saved and the manifest records the errors",
                summary.failed
            );
        }
        return Ok(());
    }

    // --- Crawl -------------------------------------------------------------
    let layout = if cli.mirror {
        Layout::Mirror
    } else if cli.flat {
        Layout::Relative
    } else {
        cli.layout
    };
    let crawl_options = CrawlOptions {
        start_url: target.url.clone(),
        output_dir: output_dir.clone(),
        extensions: extensions.clone(),
        host_rewrites: host_rewrites.clone(),
        rewrite_samples: !cli.no_host_rewrite,
        max_depth: cli.max_depth,
        max_pages: cli.max_pages,
        include: cli.include.clone(),
        exclude: cli.exclude.clone(),
        layout,
        fallback_wayback,
        verbose: cli.verbose,
        quiet: cli.quiet,
    };
    let mut crawler = Crawler::new(Some(fetcher.clone()), wayback.clone(), crawl_options)?;
    let result = crawler.run().await?;
    let manifest_path = cli
        .manifest
        .clone()
        .unwrap_or_else(|| default_manifest_path(&output_dir));
    let mut manifest = Manifest::new(target.url.as_str(), result.files);
    manifest.pages_crawled = result.pages;
    manifest.errors = result.errors.clone();
    manifest.save(&manifest_path)?;

    let known_bytes: u64 = manifest.files.iter().filter_map(|f| f.size).sum();
    if !cli.quiet {
        println!();
        println!(
            "[+] Crawl complete: {} pages, {} files{}",
            result.pages,
            manifest.files.len(),
            if known_bytes > 0 {
                format!(", ~{} known", human_bytes(known_bytes))
            } else {
                String::new()
            }
        );
        if result.used_wayback {
            println!("[!] Some pages came from the Internet Archive.");
        }
        if !result.errors.is_empty() {
            println!("[!] {} page(s) could not be read.", result.errors.len());
        }
        println!("[+] Manifest: {}", manifest_path.display());
    }

    if cli.list {
        print_file_list(&manifest.files);
        fetcher.save_cookies_now(cli.quiet).await;
        return Ok(());
    }
    if manifest.files.is_empty() {
        bail!(
            "no downloadable files were found. Try --check, a different --cf-mode, \
             or --cf-mode wayback."
        );
    }

    // --- Download ----------------------------------------------------------
    let summary = download_files(&cli, &fetcher, &wayback, &output_dir, &mut manifest).await?;
    manifest.save(&manifest_path)?;
    print_summary(&summary, &cli);
    fetcher.save_cookies_now(cli.quiet).await;
    if summary.failed > 0 {
        bail!(
            "{} download(s) failed; completed files were saved and the manifest records the errors",
            summary.failed
        );
    }
    Ok(())
}

async fn download_files(
    cli: &Cli,
    fetcher: &Fetcher,
    wayback: &WaybackClient,
    output_dir: &Path,
    manifest: &mut Manifest,
) -> Result<DownloadSummary> {
    let engine = if cli.aria { Engine::Aria } else { cli.engine };
    let options = DownloadOptions {
        output_dir: output_dir.to_path_buf(),
        engine,
        concurrency: cli.concurrency.clamp(1, 128),
        retries: cli.retries.clamp(1, 20),
        aria_opts: cli
            .aria_opts
            .clone()
            .unwrap_or_else(|| "-x 4 -s 4".to_string()),
        aria_threshold: cli.aria_threshold,
        overwrite: cli.overwrite,
        verify_size: cli.verify_size,
        wayback_fallback: !cli.no_wayback,
        quiet: cli.quiet,
    };
    let downloader = Downloader::new(fetcher.clone(), wayback.clone(), options);
    if !cli.quiet {
        println!();
        println!(
            "[+] Downloading {} files with {} worker(s) into {}",
            manifest.files.len(),
            cli.concurrency.clamp(1, 128),
            output_dir.display()
        );
    }
    if matches!(engine, Engine::Aria | Engine::Auto) {
        match downloader.resume_pending_aria().await {
            Ok(0) => {}
            Ok(count) => eprintln!("[+] Resumed {count} pending aria2c download(s)"),
            Err(error) => eprintln!("[!] Could not resume aria2c downloads: {error:#}"),
        }
    }
    let files = std::mem::take(&mut manifest.files);
    let (files, summary) = downloader.download_all(files).await;
    manifest.files = files;
    Ok(summary)
}

fn print_summary(summary: &DownloadSummary, cli: &Cli) {
    if cli.quiet {
        return;
    }
    println!();
    println!(
        "[+] Done: {} downloaded ({} archived), {} skipped, {} failed, {} transferred",
        summary.downloaded,
        summary.archived,
        summary.skipped,
        summary.failed,
        human_bytes(summary.bytes)
    );
    if summary.failed > 0 {
        println!("[!] Re-run the same command to retry failed files; completed files are skipped.");
    }
}

fn print_file_list(files: &[FileEntry]) {
    for file in files {
        println!(
            "{}\t{}\t{}",
            file.path,
            file.size
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".into()),
            file.url
        );
    }
}

fn title_of(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = lower[start..].find('>')? + start + 1;
    let end = lower[open_end..].find("</title>")? + open_end;
    let title = html[open_end..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!title.is_empty()).then_some(title)
}

fn banner() {
    println!(
        r#"
██╗   ██╗██╗  ██╗      ██╗   ██╗ ██████╗     ███████╗ ██████╗██████╗  █████╗ ██████╗ ███████╗██████╗
██║   ██║╚██╗██╔╝      ██║   ██║██╔════╝     ██╔════╝██╔════╝██╔══██╗██╔══██╗██╔══██╗██╔════╝██╔══██╗
██║   ██║ ╚███╔╝ █████╗██║   ██║██║  ███╗    ███████╗██║     ██████╔╝███████║██████╔╝█████╗  ██████╔╝
╚██╗ ██╔╝ ██╔██╗ ╚════╝██║   ██║██║   ██║    ╚════██║██║     ██╔══██╗██╔══██║██╔═══╝ ██╔══╝  ██╔══██╗
 ╚████╔╝ ██╔╝ ██╗      ╚██████╔╝╚██████╔╝    ███████║╚██████╗██║  ██║██║  ██║██║     ███████╗██║  ██║
  ╚═══╝  ╚═╝  ╚═╝       ╚═════╝  ╚═════╝     ╚══════╝ ╚═════╝╚═╝  ╚═╝╚═╝  ╚═╝╚═╝     ╚══════╝╚═╝  ╚═╝

   v0.2 - whole-site collections, TUI, recursive folders, Cloudflare, resumes.
   Presets: all | site | papers | builders | samples       Original: @5mukx
"#
    );
}
