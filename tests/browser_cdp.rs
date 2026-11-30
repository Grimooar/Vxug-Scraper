mod common;

use common::{Request, Response, TestServer};
use std::time::Duration;
use vxug_scraper::browser::BrowserSolver;
use vxug_scraper::util::DEFAULT_UA;

fn browser_options() -> vxug_scraper::browser::BrowserOptions {
    vxug_scraper::browser::BrowserOptions {
        binary: None,
        headless: true,
        xvfb: vxug_scraper::browser::XvfbMode::Auto,
        timeout: Duration::from_secs(30),
        proxy: None,
        user_agent: DEFAULT_UA.into(),
        override_user_agent: false,
        profile_dir: None,
        interactive: false,
        extra_args: Vec::new(),
        verbose: true,
    }
}

fn solved_challenge() -> &'static str {
    r#"<!DOCTYPE html><html><head><title>Just a moment...</title></head>
<body><p>Enable JavaScript and cookies to continue</p>
<script>
setTimeout(function () {
  document.cookie = "cf_clearance=browserok; path=/";
  document.title = "Solved Test";
  document.body.innerHTML = '<a href="/file.pdf">file.pdf</a>';
}, 800);
</script></body></html>"#
}

#[tokio::test]
async fn chromium_solves_a_js_challenge_and_returns_cookies() {
    let server = TestServer::start(|request: Request| {
        if request.path == "/challenge" {
            Response::html(403, solved_challenge()).with_header("cf-mitigated", "challenge")
        } else {
            Response::html(200, "<html><title>Root</title></html>")
        }
    })
    .await;

    let solver = BrowserSolver::new(browser_options());
    let solution = match solver.solve(&server.url("/challenge")).await {
        Ok(solution) => solution,
        Err(error) => {
            let message = format!("{error:#}");
            if message.contains("no Chrome/Chromium found") {
                eprintln!("skipping: Chromium is not installed");
                return;
            }
            panic!("browser solver failed: {message}");
        }
    };
    let cookie = solution
        .cookies
        .iter()
        .find(|c| c.name == "cf_clearance")
        .expect("cf_clearance cookie");
    assert_eq!(cookie.value, "browserok");
    assert!(solution.html.contains("Solved Test"), "{}", solution.html);
    assert!(solution.html.contains("file.pdf"));
    assert!(!solution.solved_for_file_origin);
    assert!(solution.user_agent.contains("Chrome/"));
}

#[tokio::test]
async fn chromium_headful_under_xvfb() {
    if !std::path::Path::new("/usr/bin/Xvfb").exists() && std::env::var_os("DISPLAY").is_none() {
        eprintln!("skipping: Xvfb is not installed and DISPLAY is unset");
        return;
    }
    let server = TestServer::start(|_| {
        Response::html(
            200,
            "<html><head><title>Headful Works</title></head><body>hello</body></html>",
        )
    })
    .await;
    let mut options = browser_options();
    options.headless = false;
    options.timeout = Duration::from_secs(20);
    let solver = BrowserSolver::new(options);
    let solution = match solver.solve(&server.url("/page")).await {
        Ok(solution) => solution,
        Err(error) => {
            let message = format!("{error:#}");
            if message.contains("no Chrome/Chromium found") {
                eprintln!("skipping: Chromium is not installed");
                return;
            }
            panic!("headful browser solver failed: {message}");
        }
    };
    assert!(solution.html.contains("Headful Works"), "{}", solution.html);
}

#[tokio::test]
async fn chromium_solves_origin_for_a_file_url() {
    let server = TestServer::start(|request: Request| {
        if request.path == "/" {
            Response::html(
                200,
                r#"<html><head><title>Just a moment...</title></head><body>checking
<script>setTimeout(function(){ document.cookie="cf_clearance=fileok; path=/"; document.title="Origin Solved"; }, 600);</script>
</body></html>"#,
            )
            .with_header("cf-mitigated", "challenge")
        } else {
            Response::html(200, "<html><title>File</title></html>")
        }
    })
    .await;

    let solver = BrowserSolver::new(browser_options());
    let solution = match solver.solve(&server.url("/papers/a.pdf")).await {
        Ok(solution) => solution,
        Err(error) => {
            let message = format!("{error:#}");
            if message.contains("no Chrome/Chromium found") {
                eprintln!("skipping: Chromium is not installed");
                return;
            }
            panic!("browser solver failed: {message}");
        }
    };
    assert!(solution.solved_for_file_origin);
    assert!(solution.html.is_empty());
    let cookie = solution
        .cookies
        .iter()
        .find(|c| c.name == "cf_clearance")
        .expect("cf_clearance cookie");
    assert_eq!(cookie.value, "fileok");
}
