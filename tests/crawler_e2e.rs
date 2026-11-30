mod common;

use common::{TestServer, pdf_fixture};
use std::time::Duration;
use vxug_scraper::browser::BrowserOptions;
use vxug_scraper::cf::{CfMode, SolverConfig};
use vxug_scraper::crawler::{CrawlOptions, Crawler, Layout};
use vxug_scraper::download::{DownloadOptions, Downloader, Engine};
use vxug_scraper::http::{Fetcher, FetcherOptions};
use vxug_scraper::wayback::WaybackClient;

fn html(body: &str) -> String {
    format!(
        r#"<!DOCTYPE html><html><head><title>vx-underground - Directory</title></head><body>
<h1>Directory</h1><table id="list"><thead><tr><th>File Name</th><th>File Size</th><th>Date</th></tr></thead>
<tbody>{body}</tbody></table></body></html>"#
    )
}

#[tokio::test]
async fn crawl_fancy_index_then_download() {
    let pdf = pdf_fixture(2048);
    let server = {
        let pdf = pdf.clone();
        TestServer::start(move |request| match request.path.as_str() {
            "/papers" => common::Response::new(302, "").with_header("Location", "/papers/"),
            "/papers/" => common::Response::html(
                200,
                html(
                    r#"<tr><td class="link"><a href="../">Parent directory/</a></td><td class="size">-</td><td class="date">-</td></tr>
<tr><td class="link"><a href="Sub%20Folder/">Sub Folder</a></td><td class="size">0</td><td class="date">2024-01-01</td></tr>
<tr><td class="link"><a href="root.pdf">root.pdf</a></td><td class="size">2.00 KB</td><td class="date">2024-01-02</td></tr>"#,
                ),
            ),
            "/papers/Sub%20Folder/" => common::Response::html(
                200,
                html(
                    r#"<tr><td class="link"><a href="../">Parent directory/</a></td><td class="size">-</td><td class="date">-</td></tr>
<tr><td class="link"><a href="A%20Paper.pdf">A Paper.pdf</a></td><td class="size">2.00 KB</td><td class="date">2024-02-02</td></tr>"#,
                ),
            ),
            "/papers/root.pdf" | "/papers/Sub%20Folder/A%20Paper.pdf" => {
                common::Response::new(200, pdf.clone()).with_header("Content-Type", "application/pdf")
            }
            _ => common::Response::new(404, "not found"),
        })
        .await
    };

    let output = tempfile::tempdir().unwrap();
    let fetcher = Fetcher::new(FetcherOptions {
        user_agent: "TestUA/1.0".into(),
        emulation: "none".into(),
        timeout: Duration::from_secs(10),
        proxy: None,
        retries: 2,
        rate_limit: Duration::ZERO,
        save_cookies: None,
        solver: SolverConfig {
            mode: CfMode::Direct,
            browser: BrowserOptions::default(),
            flaresolverr_url: None,
            solve_timeout: Duration::from_secs(5),
            browser_enabled: false,
            allow_manual: true,
        },
        initial_cookies: Vec::new(),
        verbose: false,
    })
    .unwrap();
    let wayback = WaybackClient::new(None, Duration::from_secs(5)).unwrap();
    let mut crawler = Crawler::new(
        Some(fetcher.clone()),
        wayback.clone(),
        CrawlOptions {
            start_url: url::Url::parse(&server.url("/papers")).unwrap(),
            output_dir: output.path().to_path_buf(),
            extensions: vec!["pdf".into()],
            host_rewrites: Vec::new(),
            rewrite_samples: true,
            max_depth: 4,
            max_pages: 20,
            include: None,
            exclude: None,
            layout: Layout::Auto,
            fallback_wayback: false,
            verbose: false,
            quiet: true,
        },
    )
    .unwrap();
    let result = crawler.run().await.unwrap();
    assert_eq!(result.pages, 2, "errors: {:?}", result.errors);
    let paths: Vec<&str> = result.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"root.pdf"), "{paths:?}");
    assert!(paths.contains(&"Sub Folder/A Paper.pdf"), "{paths:?}");
    assert!(
        result
            .files
            .iter()
            .any(|f| f.url.ends_with("/papers/root.pdf")),
        "{:?}",
        result.files.iter().map(|f| &f.url).collect::<Vec<_>>()
    );

    let downloader = Downloader::new(
        fetcher,
        wayback,
        DownloadOptions {
            output_dir: output.path().to_path_buf(),
            engine: Engine::Http,
            concurrency: 2,
            retries: 2,
            aria_opts: String::new(),
            aria_threshold: None,
            overwrite: false,
            verify_size: false,
            wayback_fallback: false,
            quiet: true,
        },
    );
    let (files, summary) = downloader.download_all(result.files).await;
    assert_eq!(summary.downloaded, 2, "summary: {summary:?}");
    assert_eq!(summary.failed, 0);
    assert_eq!(files.len(), 2);
    assert_eq!(
        std::fs::read(output.path().join("Sub Folder/A Paper.pdf")).unwrap(),
        pdf
    );
}
