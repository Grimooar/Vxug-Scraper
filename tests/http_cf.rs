mod common;

use common::{Request, Response, TestServer, challenge_page};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use vxug_scraper::browser::BrowserOptions;
use vxug_scraper::cf::{CfMode, SolverConfig};
use vxug_scraper::cookies::CookieData;
use vxug_scraper::http::{Fetcher, FetcherOptions};

fn cookie(name: &str, value: &str, domain: &str) -> CookieData {
    CookieData {
        name: name.into(),
        value: value.into(),
        domain: domain.into(),
        path: "/".into(),
        secure: false,
        http_only: true,
        expires: None,
        same_site: None,
    }
}

fn fetcher(
    mode: CfMode,
    flaresolverr_url: Option<String>,
    initial_cookies: Vec<CookieData>,
) -> Fetcher {
    fetcher_with_ua(mode, flaresolverr_url, initial_cookies, "TestUA/1.0")
}

fn fetcher_with_ua(
    mode: CfMode,
    flaresolverr_url: Option<String>,
    initial_cookies: Vec<CookieData>,
    user_agent: &str,
) -> Fetcher {
    fetcher_full(mode, flaresolverr_url, initial_cookies, user_agent, "none")
}

fn fetcher_full(
    mode: CfMode,
    flaresolverr_url: Option<String>,
    initial_cookies: Vec<CookieData>,
    user_agent: &str,
    emulation: &str,
) -> Fetcher {
    Fetcher::new(FetcherOptions {
        user_agent: user_agent.into(),
        emulation: emulation.into(),
        timeout: Duration::from_secs(10),
        proxy: None,
        retries: 1,
        rate_limit: Duration::ZERO,
        save_cookies: None,
        solver: SolverConfig {
            mode,
            browser: BrowserOptions {
                timeout: Duration::from_secs(10),
                user_agent: user_agent.into(),
                ..BrowserOptions::default()
            },
            flaresolverr_url,
            solve_timeout: Duration::from_secs(10),
            browser_enabled: false,
            allow_manual: true,
        },
        initial_cookies,
        verbose: false,
    })
    .unwrap()
}

#[tokio::test]
async fn imported_cookie_bypasses_challenge() {
    let server = TestServer::start(|request: Request| {
        let cookie = request.header("cookie").unwrap_or("");
        if cookie.contains("cf_clearance=ok") {
            Response::html(
                200,
                "<html><title>Real Page</title><body>content</body></html>",
            )
        } else {
            Response::html(403, challenge_page()).with_header("cf-mitigated", "challenge")
        }
    })
    .await;

    let fetcher = fetcher(
        CfMode::Cookies,
        None,
        vec![cookie("cf_clearance", "ok", "127.0.0.1")],
    );
    let page = fetcher.fetch(&server.url("/page")).await.unwrap();
    assert_eq!(page.status, 200);
    assert!(page.html.contains("Real Page"));
}

#[tokio::test]
async fn flaresolverr_solves_and_cookie_is_reused() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server = {
        let hits = hits.clone();
        TestServer::start(move |request: Request| {
            if request.path == "/v1" {
                let body = String::from_utf8_lossy(&request.body);
                assert!(body.contains("request.get"), "unexpected FS payload: {body}");
                assert!(body.contains("disableMedia"), "unexpected FS payload: {body}");
                assert!(body.contains("blockMedia"), "Byparr compatibility: {body}");
                let solution = serde_json::json!({
                    "status": "ok",
                    "message": "",
                    "solution": {
                        "url": "http://placeholder/",
                        "status": 200,
                        "cookies": [{
                            "name": "cf_clearance",
                            "value": "fromflare",
                            "domain": "127.0.0.1",
                            "path": "/",
                            "secure": false,
                            "httpOnly": true,
                            "expiry": 1893456000
                        }],
                        "userAgent": "FlareUA/1.0",
                        "response": "<html><head><title>Solved Root</title></head><body>root</body></html>"
                    }
                });
                let mut value: serde_json::Value = solution;
                value["solution"]["url"] =
                    serde_json::Value::String(format!("http://{}/", request.headers["host"]));
                Response::json(200, serde_json::to_vec(&value).unwrap())
            } else if request.path == "/" {
                Response::html(200, "<html><title>Solved Root</title></html>")
            } else if request.path == "/page" {
                hits.fetch_add(1, Ordering::SeqCst);
                let cookie = request.header("cookie").unwrap_or("");
                if cookie.contains("cf_clearance=fromflare") {
                    Response::html(200, "<html><title>Real Page</title><body>content</body></html>")
                } else {
                    Response::html(403, challenge_page()).with_header("cf-mitigated", "challenge")
                }
            } else {
                Response::new(404, "not found")
            }
        })
        .await
    };

    let fetcher = fetcher(CfMode::Flaresolverr, Some(server.url("/v1")), Vec::new());
    let page = fetcher.fetch(&server.url("/page")).await.unwrap();
    assert_eq!(page.status, 200);
    assert!(page.html.contains("Real Page"));
    assert_eq!(hits.load(Ordering::SeqCst), 2, "expected challenge + retry");
    assert!(fetcher.describe_session().contains("cf_clearance"));
    assert_eq!(fetcher.user_agent(), "FlareUA/1.0");
}

#[tokio::test]
async fn solver_html_is_only_a_fallback() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server = {
        let hits = hits.clone();
        TestServer::start(move |request: Request| {
            if request.path == "/v1" {
                let mut solution = serde_json::json!({
                    "status": "ok",
                    "message": "",
                    "solution": {
                        "url": "",
                        "status": 200,
                        "cookies": [{
                            "name": "cf_clearance",
                            "value": "shellcookie",
                            "domain": "127.0.0.1",
                            "path": "/",
                            "secure": false,
                            "httpOnly": true,
                            "expiry": 1893456000
                        }],
                        "userAgent": "FlareUA/1.0",
                        "response": "<html><title>LiveView shell</title><body><div id=\"file-display\"></div></body></html>"
                    }
                });
                solution["solution"]["url"] =
                    serde_json::Value::String(format!("http://{}/", request.headers["host"]));
                Response::json(200, serde_json::to_vec(&solution).unwrap())
            } else if request.path == "/" {
                hits.fetch_add(1, Ordering::SeqCst);
                let cookie = request.header("cookie").unwrap_or("");
                if cookie.contains("cf_clearance=shellcookie") {
                    Response::html(
                        200,
                        "<html><title>Full Root</title><body>rendered collections</body></html>",
                    )
                } else {
                    Response::html(403, challenge_page()).with_header("cf-mitigated", "challenge")
                }
            } else {
                Response::new(404, "not found")
            }
        })
        .await
    };

    let fetcher = fetcher(CfMode::Flaresolverr, Some(server.url("/v1")), Vec::new());
    let page = fetcher.fetch(&server.url("/")).await.unwrap();
    assert!(
        page.html.contains("Full Root"),
        "returned solver shell instead of the HTTP-rendered page: {}",
        page.html
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2, "expected challenge + retry");
}

#[tokio::test]
async fn waiting_room_is_reported_clearly() {
    let server = TestServer::start(|_| {
        Response::html(
            200,
            "<html><title>Waiting Room powered by Cloudflare</title><body>You are now in line.</body></html>",
        )
    })
    .await;
    let fetcher = fetcher(CfMode::Direct, None, Vec::new());
    let error = fetcher.fetch(&server.url("/page")).await.unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("Waiting Room"), "{message}");
}

#[tokio::test]
async fn rate_limit_is_retried() {
    let hits = Arc::new(AtomicUsize::new(0));
    let server = {
        let hits = hits.clone();
        TestServer::start(move |_| {
            let count = hits.fetch_add(1, Ordering::SeqCst);
            if count == 0 {
                Response::new(429, "slow down").with_header("Retry-After", "0")
            } else {
                Response::html(200, "<html><title>After 429</title></html>")
            }
        })
        .await
    };
    let fetcher = fetcher(CfMode::Direct, None, Vec::new());
    let page = fetcher.fetch(&server.url("/page")).await.unwrap();
    assert!(page.html.contains("After 429"));
}

#[tokio::test]
async fn client_hints_follow_the_user_agent() {
    let server = TestServer::start(|request: Request| {
        let ua = request.header("sec-ch-ua").unwrap_or("");
        let platform = request.header("sec-ch-ua-platform").unwrap_or("");
        let user_agent = request.header("user-agent").unwrap_or("");
        if ua.contains("v=\"150\"")
            && platform == "\"Windows\""
            && user_agent.contains("Chrome/150")
        {
            Response::html(200, "<html><title>Hints OK</title></html>")
        } else {
            Response::html(
                400,
                format!(
                    "<html><title>Bad Hints</title><body>{ua} / {platform} / {user_agent}</body></html>"
                ),
            )
        }
    })
    .await;
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
              (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36";
    let fetcher = fetcher_full(CfMode::Direct, None, Vec::new(), ua, "chrome149");
    let page = fetcher.fetch(&server.url("/page")).await.unwrap();
    assert!(page.html.contains("Hints OK"), "{}", page.html);
}

#[tokio::test]
async fn redirects_report_the_final_url() {
    let server = TestServer::start(|request| match request.path.as_str() {
        "/old" => Response::new(302, "").with_header("Location", "/dir/new/"),
        "/dir/new/" => Response::html(200, "<html><title>Redirected</title></html>"),
        _ => Response::new(404, "not found"),
    })
    .await;
    let fetcher = fetcher(CfMode::Direct, None, Vec::new());
    let page = fetcher.fetch(&server.url("/old")).await.unwrap();
    assert!(page.final_url.ends_with("/dir/new/"), "{}", page.final_url);
}

#[tokio::test]
async fn host_only_server_cookies_are_saved() {
    let server = TestServer::start(|_| {
        Response::html(200, "<html><title>Cookie Set</title></html>")
            .with_header("Set-Cookie", "__cf_bm=hostonly; Path=/; HttpOnly")
    })
    .await;
    let fetcher = fetcher(CfMode::Direct, None, Vec::new());
    let _ = fetcher.fetch(&server.url("/page")).await.unwrap();
    let cookies = fetcher.cookies();
    assert!(
        cookies
            .iter()
            .any(|c| c.name == "__cf_bm" && c.value == "hostonly"),
        "{cookies:?}"
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cookies.json");
    vxug_scraper::cookies::save_cookie_file(&path, &cookies, &fetcher.user_agent()).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("__cf_bm"), "{saved}");
    assert!(saved.contains("hostonly"), "{saved}");
}

#[tokio::test]
async fn probe_size_falls_back_to_ranged_get() {
    let server = TestServer::start(|request: Request| {
        if request.method == "HEAD" {
            Response::new(405, "")
        } else if request.path == "/file.pdf" {
            Response::new(206, vec![b'%'])
                .with_header("Content-Range", "bytes 0-0/12345")
                .with_header("Content-Type", "application/pdf")
        } else {
            Response::new(404, "not found")
        }
    })
    .await;
    let fetcher = fetcher(CfMode::Direct, None, Vec::new());
    assert_eq!(
        fetcher.probe_size(&server.url("/file.pdf")).await,
        Some(12345)
    );
}

#[tokio::test]
async fn host_only_cookies_do_not_rebind_to_other_hosts() {
    let origin = TestServer::start(|_| {
        Response::html(200, "<html><title>Origin</title></html>")
            .with_header("Set-Cookie", "sid=secret; Path=/; HttpOnly")
    })
    .await;
    let other =
        TestServer::start(|_| Response::html(200, "<html><title>Other</title></html>")).await;
    let fetcher = fetcher(CfMode::Direct, None, Vec::new());
    let _ = fetcher.fetch(&origin.url("/")).await.unwrap();
    // Simulate a response from a different hostname (localhost vs 127.0.0.1) with no Set-Cookie.
    let other_url = format!("http://localhost:{}/", other.addr.port());
    let _ = fetcher.fetch(&other_url).await.unwrap();
    let sid_domains: Vec<String> = fetcher
        .cookies()
        .into_iter()
        .filter(|c| c.name == "sid")
        .map(|c| c.domain)
        .collect();
    assert_eq!(sid_domains, vec!["127.0.0.1"]);
}
