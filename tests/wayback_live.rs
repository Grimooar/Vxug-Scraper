mod common;

use std::path::PathBuf;
use std::time::Duration;
use vxug_scraper::browser::BrowserOptions;
use vxug_scraper::cf::{CfMode, SolverConfig};
use vxug_scraper::crawler::{CrawlOptions, Crawler, Layout, PageKind, ParseOptions, parse_page};
use vxug_scraper::download::{DownloadOptions, Downloader, Engine};
use vxug_scraper::http::{Fetcher, FetcherOptions};
use vxug_scraper::util::DEFAULT_EXTENSIONS;
use vxug_scraper::wayback::WaybackClient;

const ARCHIVE_DIR: &str = "https://papers.vx-underground.org/papers/VXUG/Exclusive/";
const ARCHIVE_PDF: &str = "https://papers.vx-underground.org/papers/VXUG/Exclusive/AbusingtheWindowsPowerManagementAPI.pdf";

#[tokio::test]
#[ignore = "requires live Internet Archive access"]
async fn archived_index_is_parsed() {
    let wayback = WaybackClient::new(None, Duration::from_secs(120)).unwrap();
    let page = wayback.fetch_page(ARCHIVE_DIR).await.unwrap();
    assert!(page.html.len() > 1000);
    let url = url::Url::parse(ARCHIVE_DIR).unwrap();
    let parsed = parse_page(
        &page.html,
        &url,
        &ParseOptions {
            extensions: DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
            host_rewrites: Vec::new(),
            rewrite_samples: true,
        },
    );
    assert_eq!(parsed.kind, Some(PageKind::FancyIndex));
    assert!(!parsed.files.is_empty(), "archived index had no files");
    assert!(
        parsed
            .files
            .iter()
            .any(|f| f.name.contains("PowerManagement"))
    );
}

#[tokio::test]
#[ignore = "requires live Internet Archive access"]
async fn archived_pdf_downloads() {
    let wayback = WaybackClient::new(None, Duration::from_secs(120)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("paper.pdf.part");
    let bytes = wayback
        .download_to(ARCHIVE_PDF, &part, "pdf")
        .await
        .unwrap();
    assert!(bytes > 10_000, "unexpected file size: {bytes}");
    let data = std::fs::read(&part).unwrap();
    assert!(data.starts_with(b"%PDF-"));
}

#[tokio::test]
#[ignore = "requires live Internet Archive access"]
async fn full_crawl_and_download_via_wayback() {
    let wayback = WaybackClient::new(None, Duration::from_secs(120)).unwrap();
    let output = tempfile::tempdir().unwrap();
    let fetcher = Fetcher::new(FetcherOptions {
        user_agent: "TestUA/1.0".into(),
        emulation: "none".into(),
        timeout: Duration::from_secs(30),
        proxy: None,
        retries: 1,
        rate_limit: Duration::ZERO,
        save_cookies: None,
        solver: SolverConfig {
            mode: CfMode::Wayback,
            browser: BrowserOptions::default(),
            flaresolverr_url: None,
            solve_timeout: Duration::from_secs(10),
            browser_enabled: false,
            allow_manual: true,
        },
        initial_cookies: Vec::new(),
        verbose: false,
    })
    .unwrap();

    let mut crawler = Crawler::new(
        None,
        wayback.clone(),
        CrawlOptions {
            start_url: url::Url::parse(ARCHIVE_DIR).unwrap(),
            output_dir: PathBuf::from(output.path()),
            extensions: vec!["pdf".into()],
            host_rewrites: Vec::new(),
            rewrite_samples: true,
            max_depth: 0,
            max_pages: 1,
            include: None,
            exclude: None,
            layout: Layout::Auto,
            fallback_wayback: true,
            verbose: false,
            quiet: true,
        },
    )
    .unwrap();
    let result = crawler.run().await.unwrap();
    assert!(!result.files.is_empty());
    assert!(result.used_wayback);

    let downloader = Downloader::new(
        fetcher,
        wayback,
        DownloadOptions {
            output_dir: output.path().to_path_buf(),
            engine: Engine::Http,
            concurrency: 1,
            retries: 2,
            aria_opts: String::new(),
            aria_threshold: None,
            overwrite: false,
            verify_size: false,
            wayback_fallback: true,
            quiet: true,
        },
    );
    let first = result.files.into_iter().next().unwrap();
    let target = output.path().join(&first.path);
    let (files, summary) = downloader.download_all(vec![first]).await;
    assert_eq!(summary.failed, 0, "summary: {summary:?}");
    assert!(summary.archived >= 1);
    assert_eq!(
        files[0].status,
        vxug_scraper::manifest::FileStatus::Archived
    );
    let data = std::fs::read(&target).unwrap();
    assert!(
        data.starts_with(b"%PDF-"),
        "not a PDF: {}",
        target.display()
    );
}
