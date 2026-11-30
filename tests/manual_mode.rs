mod common;

use common::{Response, TestServer};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_vxug-scraper")
}

#[tokio::test]
async fn manual_mode_accepts_a_piped_cookie_through_a_pty() {
    if std::process::Command::new("script")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("skipping: util-linux script is not installed");
        return;
    }

    let server = TestServer::start(|request| {
        let cookie = request.header("cookie").unwrap_or("");
        if cookie.contains("cf_clearance=manualok") {
            Response::html(200, "<html><title>Manual Real Page</title></html>")
        } else {
            Response::html(403, "<html><title>Just a moment...</title></html>")
                .with_header("cf-mitigated", "challenge")
        }
    })
    .await;

    let saved = tempfile::tempdir().unwrap();
    let saved_cookies = saved.path().join("cookies.json");
    let command = format!(
        "{} --check --quiet --no-wayback --cf-mode manual --timeout 5 --save-cookies '{}' '{}'",
        bin(),
        saved_cookies.display(),
        server.url("/page")
    );
    let mut child = tokio::process::Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn script");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"cf_clearance=manualok\nManualUA/1.0\n")
        .await
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .expect("manual mode timed out")
        .expect("wait for script");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("HTTP 200"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Manual Real Page"),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let saved = std::fs::read_to_string(&saved_cookies).expect("saved cookies");
    assert!(saved.contains("cf_clearance"), "{saved}");
    assert!(saved.contains("manualok"), "{saved}");
    assert!(saved.contains("ManualUA/1.0"), "{saved}");
}
