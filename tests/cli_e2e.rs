mod common;

use common::{Response, TestServer, pdf_fixture};
use std::process::Stdio;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_vxug-scraper")
}

async fn run(args: &[&str]) -> (bool, String, String) {
    let output = tokio::process::Command::new(bin())
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

#[tokio::test]
async fn help_lists_cloudflare_methods() {
    let (ok, stdout, _) = run(&["--help"]).await;
    assert!(ok);
    assert!(stdout.contains("Cloudflare"));
    assert!(stdout.contains("--flaresolverr-url"));
    assert!(stdout.contains("--headful"));
}

#[tokio::test]
async fn default_output_is_the_platform_downloads_folder() {
    let server = TestServer::start(|request| match request.path.as_str() {
        "/papers/" => Response::html(
            200,
            r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="a.pdf">a.pdf</a></td><td class="size">4.00 KB</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
        ),
        _ => Response::new(404, "not found"),
    })
    .await;
    let home = tempfile::tempdir().unwrap();
    let output = tokio::process::Command::new(bin())
        .args([
            "--list",
            "--quiet",
            "--no-wayback",
            "--rate-limit",
            "0",
            "--cf-mode",
            "direct",
            "--max-pages",
            "1",
            &server.url("/papers/"),
        ])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env_remove("VXUG_DOWNLOAD_DIR")
        .stdin(Stdio::null())
        .output()
        .await
        .expect("run binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let manifest = home.path().join("Downloads").join(".vxug-manifest.json");
    assert!(
        manifest.is_file(),
        "default Downloads manifest missing at {}; stdout:\n{stdout}\nstderr:\n{stderr}",
        manifest.display()
    );
    let text = std::fs::read_to_string(&manifest).unwrap();
    assert!(text.contains("a.pdf"), "{text}");
}

#[tokio::test]
async fn check_with_imported_cookie() {
    let server = TestServer::start(|request| {
        let cookie = request.header("cookie").unwrap_or("");
        if cookie.contains("cf_clearance=cliok") {
            Response::html(200, "<html><title>CLI Real Page</title></html>")
        } else {
            Response::html(403, "<html><title>Just a moment...</title></html>")
                .with_header("cf-mitigated", "challenge")
        }
    })
    .await;

    let (ok, stdout, stderr) = run(&[
        "--check",
        "--quiet",
        "--no-wayback",
        "--cf-mode",
        "cookies",
        "--cookie",
        "cf_clearance=cliok",
        &server.url("/page"),
    ])
    .await;
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("HTTP 200"), "stdout: {stdout}");
    assert!(stdout.contains("CLI Real Page"), "stdout: {stdout}");
}

#[tokio::test]
async fn check_with_netscape_cookie_file() {
    let server = TestServer::start(|request| {
        let cookie = request.header("cookie").unwrap_or("");
        if cookie.contains("cf_clearance=fileok") {
            Response::html(200, "<html><title>Cookie File Page</title></html>")
        } else {
            Response::html(403, "<html><title>Just a moment...</title></html>")
                .with_header("cf-mitigated", "challenge")
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cookies = dir.path().join("cookies.txt");
    std::fs::write(
        &cookies,
        "# Netscape HTTP Cookie File\n\
#HttpOnly_127.0.0.1\tFALSE\t/\tFALSE\t0\tcf_clearance\tfileok\n",
    )
    .unwrap();

    let (ok, stdout, stderr) = run(&[
        "--check",
        "--quiet",
        "--no-wayback",
        "--cf-mode",
        "cookies",
        "--cookies",
        cookies.to_str().unwrap(),
        "--user-agent",
        "TestUA/1.0",
        &server.url("/page"),
    ])
    .await;
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("HTTP 200"), "stdout: {stdout}");
    assert!(stdout.contains("Cookie File Page"), "stdout: {stdout}");
}

#[tokio::test]
async fn solver_url_equals_form_is_detected_in_auto_mode() {
    let server = TestServer::start(|request| {
        if request.path == "/v1" {
            let value = serde_json::json!({
                "status": "ok",
                "message": "",
                "solution": {
                    "url": format!("http://{}/", request.headers["host"]),
                    "status": 200,
                    "cookies": [{
                        "name": "cf_clearance",
                        "value": "eqok",
                        "domain": "127.0.0.1",
                        "path": "/",
                        "secure": false,
                        "httpOnly": true,
                        "expiry": 1893456000
                    }],
                    "userAgent": "FlareUA/3.0",
                    "response": "<html><title>Root</title></html>"
                }
            });
            Response::json(200, serde_json::to_vec(&value).unwrap())
        } else if request.path == "/page" {
            let cookie = request.header("cookie").unwrap_or("");
            if cookie.contains("cf_clearance=eqok") {
                Response::html(200, "<html><title>Equals Page</title></html>")
            } else {
                Response::html(403, "<html><title>Just a moment...</title></html>")
                    .with_header("cf-mitigated", "challenge")
            }
        } else {
            Response::html(200, "<html><title>Root</title></html>")
        }
    })
    .await;

    let solver = format!("--solver-url={}", server.url("/v1"));
    let (ok, stdout, stderr) = run(&[
        "--check",
        "--quiet",
        "--no-wayback",
        "--no-browser",
        "--cf-mode",
        "auto",
        "--solve-timeout",
        "5",
        &solver,
        &server.url("/page"),
    ])
    .await;
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("HTTP 200"), "stdout: {stdout}");
    assert!(stdout.contains("Equals Page"), "stdout: {stdout}");
}

#[tokio::test]
async fn failed_check_exits_nonzero() {
    let server = TestServer::start(|_| Response::new(404, "not found")).await;
    let (ok, stdout, stderr) = run(&[
        "--check",
        "--quiet",
        "--no-wayback",
        "--cf-mode",
        "direct",
        &server.url("/missing"),
    ])
    .await;
    assert!(!ok, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stderr.contains("no live or archived access path"),
        "stderr: {stderr}"
    );
}

#[tokio::test]
async fn list_fancy_index_and_download_direct_file() {
    let pdf = pdf_fixture(4096);
    let server = {
        let pdf = pdf.clone();
        TestServer::start(move |request| match request.path.as_str() {
            "/papers/" => Response::html(
                200,
                r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="a.pdf">a.pdf</a></td><td class="size">4.00 KB</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
            ),
            "/papers/a.pdf" => {
                Response::new(200, pdf.clone()).with_header("Content-Type", "application/pdf")
            }
            _ => Response::new(404, "not found"),
        })
        .await
    };

    let manifest_dir = tempfile::tempdir().unwrap();
    let manifest = manifest_dir.path().join("manifest.json");
    let (ok, stdout, stderr) = run(&[
        "--list",
        "--quiet",
        "--no-wayback",
        "--cf-mode",
        "cookies",
        "--cookie",
        "cf_clearance=cliok",
        "--manifest",
        manifest.to_str().unwrap(),
        &server.url("/papers/"),
    ])
    .await;
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("a.pdf"), "stdout: {stdout}");
    assert!(manifest.exists());

    let output = tempfile::tempdir().unwrap();
    let (ok, stdout, stderr) = run(&[
        "--quiet",
        "--no-wayback",
        "--cf-mode",
        "cookies",
        "--cookie",
        "cf_clearance=cliok",
        "--output-dir",
        output.path().to_str().unwrap(),
        &server.url("/papers/a.pdf"),
    ])
    .await;
    assert!(ok, "stderr: {stderr}\nstdout: {stdout}");
    assert_eq!(std::fs::read(output.path().join("a.pdf")).unwrap(), pdf);
}

#[tokio::test]
async fn session_cache_reuses_solved_session_and_refreshes_on_expiry() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let solver_hits = Arc::new(AtomicUsize::new(0));
    let required_token = Arc::new(std::sync::Mutex::new("token_v1".to_string()));
    let server = {
        let solver_hits = solver_hits.clone();
        let required_token = required_token.clone();
        TestServer::start(move |request| {
            let current_token = required_token.lock().unwrap().clone();
            if request.path == "/v1" {
                solver_hits.fetch_add(1, Ordering::SeqCst);
                let value = serde_json::json!({
                    "status": "ok",
                    "message": "",
                    "solution": {
                        "url": format!("http://{}/", request.headers["host"]),
                        "status": 200,
                        "cookies": [{
                            "name": "cf_clearance",
                            "value": current_token,
                            "domain": "127.0.0.1",
                            "path": "/",
                            "secure": false,
                            "httpOnly": true,
                            "expiry": 1893456000
                        }],
                        "userAgent": "CachedUA/1.0",
                        "response": "<html><title>Root</title></html>"
                    }
                });
                Response::json(200, serde_json::to_vec(&value).unwrap())
            } else if request.path == "/page" {
                let cookie = request.header("cookie").unwrap_or("");
                let ua = request.header("user-agent").unwrap_or("");
                let expected = format!("cf_clearance={current_token}");
                if cookie.contains(&expected) && ua == "CachedUA/1.0" {
                    Response::html(
                        200,
                        format!("<html><title>OK {current_token}</title></html>"),
                    )
                } else {
                    Response::html(403, "<html><title>Just a moment...</title></html>")
                        .with_header("cf-mitigated", "challenge")
                }
            } else {
                Response::html(200, "<html><title>Root</title></html>")
            }
        })
        .await
    };

    let cache_dir = tempfile::tempdir().unwrap();
    let cache_file = cache_dir.path().join("session.json");
    let cache_arg = cache_file.to_str().unwrap();
    let solver_arg = format!("--solver-url={}", server.url("/v1"));
    let page_url = server.url("/page");

    // 1. First run: solves once and persists the session to the cache.
    let (ok, stdout, stderr) = run(&[
        "--check",
        "--no-wayback",
        "--no-browser",
        "--cf-mode",
        "auto",
        "--solve-timeout",
        "5",
        "--session-cache",
        cache_arg,
        &solver_arg,
        &page_url,
    ])
    .await;
    assert!(ok, "run 1 failed\nstdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("OK token_v1"), "stdout:\n{stdout}");
    assert_eq!(solver_hits.load(Ordering::SeqCst), 1);
    assert!(cache_file.is_file(), "session cache file was not written");

    // 2. Second run: reuses the cached session directly without invoking the solver.
    let (ok, stdout, stderr) = run(&[
        "--check",
        "--no-wayback",
        "--no-browser",
        "--cf-mode",
        "auto",
        "--solve-timeout",
        "5",
        "--session-cache",
        cache_arg,
        &solver_arg,
        &page_url,
    ])
    .await;
    assert!(ok, "run 2 failed\nstdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(
        stdout.contains("Reusing cached session"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("OK token_v1"), "stdout:\n{stdout}");
    assert_eq!(
        solver_hits.load(Ordering::SeqCst),
        1,
        "solver should not have been called while cached session is valid"
    );

    // 3. Server invalidates token_v1; next run automatically re-solves and updates the cache.
    *required_token.lock().unwrap() = "token_v2".to_string();
    let (ok, stdout, stderr) = run(&[
        "--check",
        "--no-wayback",
        "--no-browser",
        "--cf-mode",
        "auto",
        "--solve-timeout",
        "5",
        "--session-cache",
        cache_arg,
        &solver_arg,
        &page_url,
    ])
    .await;
    assert!(ok, "run 3 failed\nstdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("OK token_v2"), "stdout:\n{stdout}");
    assert_eq!(solver_hits.load(Ordering::SeqCst), 2);

    // 4. Fourth run: reuses the refreshed token_v2 without invoking the solver again.
    let (ok, stdout, stderr) = run(&[
        "--check",
        "--no-wayback",
        "--no-browser",
        "--cf-mode",
        "auto",
        "--solve-timeout",
        "5",
        "--session-cache",
        cache_arg,
        &solver_arg,
        &page_url,
    ])
    .await;
    assert!(ok, "run 4 failed\nstdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("OK token_v2"), "stdout:\n{stdout}");
    assert_eq!(
        solver_hits.load(Ordering::SeqCst),
        2,
        "solver should not have been called after cache refresh"
    );
}
