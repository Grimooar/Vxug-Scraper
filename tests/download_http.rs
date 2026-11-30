mod common;

use common::{Request, Response, TestServer, challenge_page, pdf_fixture};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use vxug_scraper::browser::BrowserOptions;
use vxug_scraper::cf::{CfMode, SolverConfig};
use vxug_scraper::download::{DownloadOptions, Downloader, Engine};
use vxug_scraper::http::{Fetcher, FetcherOptions};
use vxug_scraper::manifest::{FileEntry, FileStatus};
use vxug_scraper::wayback::WaybackClient;

fn fetcher(mode: CfMode, flaresolverr_url: Option<String>) -> Fetcher {
    Fetcher::new(FetcherOptions {
        user_agent: "TestUA/1.0".into(),
        emulation: "none".into(),
        timeout: Duration::from_secs(10),
        proxy: None,
        retries: 3,
        rate_limit: Duration::ZERO,
        save_cookies: None,
        solver: SolverConfig {
            mode,
            browser: BrowserOptions {
                timeout: Duration::from_secs(10),
                user_agent: "TestUA/1.0".into(),
                ..BrowserOptions::default()
            },
            flaresolverr_url,
            solve_timeout: Duration::from_secs(10),
            browser_enabled: false,
            allow_manual: true,
        },
        initial_cookies: Vec::new(),
        verbose: false,
    })
    .unwrap()
}

fn entry(url: String, size: u64) -> FileEntry {
    FileEntry {
        url: url.clone(),
        path: "file.pdf".into(),
        name: "file.pdf".into(),
        size: Some(size),
        modified: None,
        source_page: "http://example/".into(),
        status: FileStatus::Pending,
        error: None,
        archived: false,
    }
}

fn downloader(fetcher: Fetcher, dir: &std::path::Path) -> Downloader {
    Downloader::new(
        fetcher,
        WaybackClient::new(None, Duration::from_secs(5)).unwrap(),
        DownloadOptions {
            output_dir: dir.to_path_buf(),
            engine: Engine::Http,
            concurrency: 1,
            retries: 3,
            aria_opts: String::new(),
            aria_threshold: None,
            overwrite: false,
            verify_size: false,
            wayback_fallback: false,
            quiet: true,
        },
    )
}

fn write_meta(dir: &std::path::Path, url: &str, validator: Option<&str>, total: u64) {
    let meta = serde_json::json!({
        "url": url,
        "validator": validator,
        "total": total,
    });
    std::fs::write(
        dir.join("file.pdf.part.meta"),
        serde_json::to_vec(&meta).unwrap(),
    )
    .unwrap();
}

fn range_response(request: &Request, body: &[u8]) -> Response {
    if let Some(range) = request.header("range") {
        let start: usize = range
            .strip_prefix("bytes=")
            .and_then(|v| v.split('-').next())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let end = body.len();
        Response::new(206, body[start..].to_vec())
            .with_header("Content-Type", "application/pdf")
            .with_header("Accept-Ranges", "bytes")
            .with_header(
                "Content-Range",
                &format!("bytes {}-{}/{}", start, end - 1, body.len()),
            )
    } else {
        Response::new(200, body.to_vec())
            .with_header("Content-Type", "application/pdf")
            .with_header("Accept-Ranges", "bytes")
    }
}

#[tokio::test]
async fn resumes_from_partial_file() {
    let total = 8192;
    let body = pdf_fixture(total);
    let ranges = Arc::new(AtomicUsize::new(0));
    let server = {
        let body = body.clone();
        let ranges = ranges.clone();
        TestServer::start(move |request| {
            if request.header("range").is_some() {
                ranges.fetch_add(1, Ordering::SeqCst);
            }
            range_response(&request, &body)
        })
        .await
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.pdf.part"), &body[..3000]).unwrap();
    let url = server.url("/file.pdf");
    write_meta(dir.path(), &url, None, total as u64);

    let dl = downloader(fetcher(CfMode::Direct, None), dir.path());
    let (files, summary) = dl.download_all(vec![entry(url, total as u64)]).await;
    assert_eq!(summary.downloaded, 1, "summary: {summary:?}");
    assert_eq!(summary.failed, 0);
    assert_eq!(files[0].status, FileStatus::Done);
    assert_eq!(std::fs::read(dir.path().join("file.pdf")).unwrap(), body);
    assert!(!dir.path().join("file.pdf.part").exists());
    assert!(
        ranges.load(Ordering::SeqCst) >= 1,
        "resume Range was not used"
    );
}

#[tokio::test]
async fn server_ignoring_range_triggers_clean_restart() {
    let total = 4096;
    let body = pdf_fixture(total);
    let server = {
        let body = body.clone();
        TestServer::start(move |_| {
            // Deliberately ignore Range and return a normal 200.
            Response::new(200, body.clone()).with_header("Content-Type", "application/pdf")
        })
        .await
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.pdf.part"), &body[..1024]).unwrap();
    let url = server.url("/file.pdf");
    write_meta(dir.path(), &url, None, total as u64);

    let dl = downloader(fetcher(CfMode::Direct, None), dir.path());
    let (_, summary) = dl.download_all(vec![entry(url, total as u64)]).await;
    assert_eq!(summary.downloaded, 1, "summary: {summary:?}");
    assert_eq!(std::fs::read(dir.path().join("file.pdf")).unwrap(), body);
}

#[tokio::test]
async fn changed_remote_file_is_not_spliced_onto_old_part() {
    let old_body = pdf_fixture(4096);
    let new_body = pdf_fixture(5000);
    let if_range = Arc::new(AtomicBool::new(false));
    let server = {
        let new_body = new_body.clone();
        let if_range = if_range.clone();
        TestServer::start(move |request: Request| {
            if request.header("if-range").is_some() {
                if_range.store(true, Ordering::SeqCst);
            }
            if let Some(range) = request.header("range") {
                let start: usize = range
                    .strip_prefix("bytes=")
                    .and_then(|v| v.split('-').next())
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                Response::new(206, new_body[start..].to_vec())
                    .with_header("Content-Type", "application/pdf")
                    .with_header("ETag", "\"v2\"")
                    .with_header(
                        "Content-Range",
                        &format!("bytes {}-{}/{}", start, new_body.len() - 1, new_body.len()),
                    )
            } else {
                Response::new(200, new_body.clone())
                    .with_header("Content-Type", "application/pdf")
                    .with_header("ETag", "\"v2\"")
            }
        })
        .await
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.pdf.part"), &old_body[..2048]).unwrap();
    let url = server.url("/file.pdf");
    write_meta(dir.path(), &url, Some("\"v1\""), old_body.len() as u64);

    let dl = downloader(fetcher(CfMode::Direct, None), dir.path());
    let (_, summary) = dl
        .download_all(vec![entry(url, new_body.len() as u64)])
        .await;
    assert_eq!(summary.downloaded, 1, "summary: {summary:?}");
    assert_eq!(
        std::fs::read(dir.path().join("file.pdf")).unwrap(),
        new_body
    );
    assert!(if_range.load(Ordering::SeqCst), "If-Range was not sent");
}

#[tokio::test]
async fn html_error_is_not_saved_as_pdf() {
    let server = TestServer::start(|_| {
        Response::html(
            200,
            "<html><title>Oops</title><body>not a pdf</body></html>",
        )
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fetcher(CfMode::Direct, None), dir.path());
    let (files, summary) = dl
        .download_all(vec![entry(server.url("/file.pdf"), 100)])
        .await;
    assert_eq!(summary.failed, 1);
    assert_eq!(files[0].status, FileStatus::Failed);
    assert!(!dir.path().join("file.pdf").exists());
    assert!(!dir.path().join("file.pdf.part").exists());
}

#[tokio::test]
async fn json_error_is_not_saved_as_document() {
    let server = TestServer::start(|_| Response::json(200, r#"{"error":"not a document"}"#)).await;
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fetcher(CfMode::Direct, None), dir.path());
    let mut file = entry(server.url("/file.doc"), 24);
    file.path = "file.doc".into();
    file.name = "file.doc".into();
    let (files, summary) = dl.download_all(vec![file]).await;
    assert_eq!(summary.failed, 1);
    assert_eq!(files[0].status, FileStatus::Failed);
    assert!(!dir.path().join("file.doc").exists());
}

#[tokio::test]
async fn source_code_served_as_text_plain_downloads() {
    let body = b"print('hello research')\n".to_vec();
    let server = {
        let body = body.clone();
        TestServer::start(move |_| {
            Response::new(200, body.clone())
                .with_header("Content-Type", "text/plain; charset=utf-8")
        })
        .await
    };
    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(fetcher(CfMode::Direct, None), dir.path());
    let mut file = entry(server.url("/script.py"), body.len() as u64);
    file.path = "script.py".into();
    file.name = "script.py".into();
    let (files, summary) = dl.download_all(vec![file]).await;
    assert_eq!(summary.downloaded, 1, "summary: {summary:?}");
    assert_eq!(files[0].status, FileStatus::Done);
    assert_eq!(std::fs::read(dir.path().join("script.py")).unwrap(), body);
}

#[tokio::test]
async fn download_refreshes_cloudflare_cookie_and_retries() {
    let total = 4096;
    let body = pdf_fixture(total);
    let server = {
        let body = body.clone();
        TestServer::start(move |request: Request| {
            if request.path == "/v1" {
                let value = serde_json::json!({
                    "status": "ok",
                    "message": "",
                    "solution": {
                        "url": format!("http://{}/", request.headers["host"]),
                        "status": 200,
                        "cookies": [{
                            "name": "cf_clearance",
                            "value": "dlok",
                            "domain": "127.0.0.1",
                            "path": "/",
                            "secure": false,
                            "httpOnly": true,
                            "expiry": 1893456000
                        }],
                        "userAgent": "FlareUA/2.0",
                        "response": "<html><title>Root</title></html>"
                    }
                });
                Response::json(200, serde_json::to_vec(&value).unwrap())
            } else if request.path == "/file.pdf" {
                let cookie = request.header("cookie").unwrap_or("");
                if !cookie.contains("cf_clearance=dlok") {
                    Response::html(403, challenge_page()).with_header("cf-mitigated", "challenge")
                } else {
                    range_response(&request, &body)
                }
            } else {
                Response::html(200, "<html><title>Root</title></html>")
            }
        })
        .await
    };

    let dir = tempfile::tempdir().unwrap();
    let dl = downloader(
        fetcher(CfMode::Flaresolverr, Some(server.url("/v1"))),
        dir.path(),
    );
    let (files, summary) = dl
        .download_all(vec![entry(server.url("/file.pdf"), total as u64)])
        .await;
    assert_eq!(summary.downloaded, 1, "summary: {summary:?}");
    assert_eq!(files[0].status, FileStatus::Done);
    assert_eq!(std::fs::read(dir.path().join("file.pdf")).unwrap(), body);
}
