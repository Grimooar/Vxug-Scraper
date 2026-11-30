#![cfg(unix)]

mod common;

use common::{TestServer, pdf_fixture};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use vxug_scraper::browser::BrowserOptions;
use vxug_scraper::cf::{CfMode, SolverConfig};
use vxug_scraper::cookies::CookieData;
use vxug_scraper::download::{DownloadOptions, Downloader, Engine};
use vxug_scraper::http::{Fetcher, FetcherOptions};
use vxug_scraper::manifest::FileEntry;
use vxug_scraper::wayback::WaybackClient;

#[tokio::test]
async fn aria_engine_passes_cookie_and_finishes_atomically() {
    let bindir = tempfile::tempdir().unwrap();
    let body = pdf_fixture(3000);
    let source = bindir.path().join("source.pdf");
    std::fs::write(&source, &body).unwrap();
    let log = bindir.path().join("aria.log");
    let script = bindir.path().join("aria2c");
    std::fs::write(
        &script,
        r#"#!/bin/sh
echo "$@" > "$ARIA_LOG"
dir=.
out=download.part
prev=""
for a in "$@"; do
  if [ "$prev" = "-d" ]; then dir="$a"; fi
  if [ "$prev" = "-o" ]; then out="$a"; fi
  prev="$a"
done
mkdir -p "$dir"
cp "$ARIA_SRC" "$dir/$out"
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let server = TestServer::start(|_| common::Response::new(404, "not used")).await;
    let output = tempfile::tempdir().unwrap();

    unsafe {
        let old = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bindir.path().display(), old));
        std::env::set_var("ARIA_LOG", &log);
        std::env::set_var("ARIA_SRC", &source);
    }

    let fetcher = Fetcher::new(FetcherOptions {
        user_agent: "TestUA/1.0".into(),
        emulation: "none".into(),
        timeout: Duration::from_secs(5),
        proxy: Some("http://127.0.0.1:9".into()),
        retries: 1,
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
        initial_cookies: vec![CookieData {
            name: "cf_clearance".into(),
            value: "ariaok".into(),
            domain: "127.0.0.1".into(),
            path: "/".into(),
            secure: false,
            http_only: true,
            expires: None,
            same_site: None,
        }],
        verbose: false,
    })
    .unwrap();

    let wayback = WaybackClient::new(None, Duration::from_secs(5)).unwrap();
    let resume_fetcher = fetcher.clone();
    let downloader = Downloader::new(
        fetcher,
        wayback.clone(),
        DownloadOptions {
            output_dir: output.path().to_path_buf(),
            engine: Engine::Aria,
            concurrency: 1,
            retries: 1,
            aria_opts: "-x 4 -s 4".into(),
            aria_threshold: None,
            overwrite: false,
            verify_size: false,
            wayback_fallback: false,
            quiet: true,
        },
    );
    let entry = FileEntry {
        url: server.url("/file.pdf"),
        path: "file.pdf".into(),
        name: "file.pdf".into(),
        size: Some(3000),
        modified: None,
        source_page: server.url("/"),
        status: vxug_scraper::manifest::FileStatus::Pending,
        error: None,
        archived: false,
    };
    let (files, summary) = downloader.download_all(vec![entry]).await;
    assert_eq!(summary.failed, 0, "summary: {summary:?}");
    assert_eq!(files[0].status, vxug_scraper::manifest::FileStatus::Done);
    assert_eq!(std::fs::read(output.path().join("file.pdf")).unwrap(), body);

    let args = std::fs::read_to_string(&log).unwrap();
    assert!(
        args.contains("--header Cookie: cf_clearance=ariaok"),
        "{args}"
    );
    assert!(args.contains("--user-agent TestUA/1.0"), "{args}");
    assert!(args.contains("--all-proxy http://127.0.0.1:9"), "{args}");
    assert!(args.contains("-x 4 -s 4"), "{args}");
    assert!(args.contains("file.pdf.part"), "{args}");

    // .aria2 control files are binary and do not contain the URL. The resume
    // path relies on the sibling .part.meta sidecar.
    let resume_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        resume_dir.path().join("file2.pdf.part.aria2"),
        b"binary control file",
    )
    .unwrap();
    std::fs::write(
        resume_dir.path().join("file2.pdf.part.meta"),
        serde_json::to_vec(&serde_json::json!({
            "url": server.url("/file2.pdf"),
            "validator": null,
            "total": null
        }))
        .unwrap(),
    )
    .unwrap();
    let resume_downloader = Downloader::new(
        resume_fetcher,
        wayback,
        DownloadOptions {
            output_dir: resume_dir.path().to_path_buf(),
            engine: Engine::Aria,
            concurrency: 1,
            retries: 1,
            aria_opts: "-x 4 -s 4".into(),
            aria_threshold: None,
            overwrite: false,
            verify_size: false,
            wayback_fallback: false,
            quiet: true,
        },
    );
    let resumed = resume_downloader.resume_pending_aria().await.unwrap();
    assert_eq!(resumed, 1);
    assert_eq!(
        std::fs::read(resume_dir.path().join("file2.pdf")).unwrap(),
        body
    );
    assert!(!resume_dir.path().join("file2.pdf.part.aria2").exists());
}
