mod common;

use common::{Response, TestServer, pdf_fixture};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_vxug-scraper")
}

#[tokio::test]
async fn tui_lists_selects_and_downloads_only_the_chosen_file() {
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

    let pdf = pdf_fixture(4096);
    let server = {
        let pdf = pdf.clone();
        TestServer::start(move |request| match request.path.as_str() {
            "/papers/" => Response::html(
                200,
                r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="a.pdf">a.pdf</a></td><td class="size">4.00 KB</td><td class="date">2024-01-01</td></tr>
<tr><td class="link"><a href="b.pdf">b.pdf</a></td><td class="size">4.00 KB</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
            ),
            "/papers/a.pdf" | "/papers/b.pdf" => {
                Response::new(200, pdf.clone()).with_header("Content-Type", "application/pdf")
            }
            _ => Response::new(404, "not found"),
        })
        .await
    };
    let output = tempfile::tempdir().unwrap();
    let command = format!(
        "stty rows 40 cols 120; {} --tui --quiet --no-wayback --rate-limit 0 \
         --cf-mode cookies --cookie cf_clearance=tui -o '{}' '{}'",
        bin(),
        output.path().display(),
        server.url("/papers/")
    );
    let mut child = tokio::process::Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn TUI under script");
    let mut stdin = child.stdin.take().unwrap();
    // Let the initial page load, then select the first file, download it, quit.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    stdin.write_all(b" ").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    stdin.write_all(b"d").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    stdin.write_all(b"q").await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .expect("TUI timed out")
        .expect("wait for TUI");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("VXUG Collection Browser"),
        "stdout:\n{stdout}"
    );
    assert!(
        output.path().join("a.pdf").is_file(),
        "selected file was not downloaded; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !output.path().join("b.pdf").exists(),
        "unselected file was downloaded"
    );
}

#[tokio::test]
async fn tui_browses_and_downloads_files_outside_the_document_filter() {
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

    let server = TestServer::start(|request| match request.path.as_str() {
        "/papers/" => Response::html(
            200,
            r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="README.md">README.md</a></td><td class="size">12 B</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
        ),
        "/papers/README.md" => Response::new(200, b"hello from readme".to_vec())
            .with_header("Content-Type", "text/markdown"),
        _ => Response::new(404, "not found"),
    })
    .await;
    let output = tempfile::tempdir().unwrap();
    let command = format!(
        "stty rows 40 cols 120; {} --tui --quiet --no-wayback --rate-limit 0 \
         --cf-mode cookies --cookie cf_clearance=tui -o '{}' '{}'",
        bin(),
        output.path().display(),
        server.url("/papers/")
    );
    let mut child = tokio::process::Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn TUI under script");
    let mut stdin = child.stdin.take().unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    stdin.write_all(b" ").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    stdin.write_all(b"d").await.unwrap();
    tokio::time::sleep(Duration::from_millis(1800)).await;
    stdin.write_all(b"q").await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .expect("TUI timed out")
        .expect("wait for TUI");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("README.md"),
        "non-document file was not visible; stdout:\n{stdout}"
    );
    let downloaded = output.path().join("README.md");
    assert!(
        downloaded.is_file(),
        "non-document file was not downloaded; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(downloaded).unwrap(),
        "hello from readme"
    );
}

#[tokio::test]
async fn tui_downloads_a_folder_and_all_subfolders() {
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

    let pdf = pdf_fixture(4096);
    let server = {
        let pdf = pdf.clone();
        TestServer::start(move |request| match request.path.as_str() {
            "/papers/" => Response::html(
                200,
                r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="sub/">sub/</a></td><td class="size">-</td><td class="date">-</td></tr>
<tr><td class="link"><a href="root.pdf">root.pdf</a></td><td class="size">4.00 KB</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
            ),
            "/papers/sub/" => Response::html(
                200,
                r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="inner.pdf">inner.pdf</a></td><td class="size">4.00 KB</td><td class="date">2024-01-01</td></tr>
<tr><td class="link"><a href="note.md">note.md</a></td><td class="size">12 B</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
            ),
            "/papers/root.pdf" | "/papers/sub/inner.pdf" => {
                Response::new(200, pdf.clone()).with_header("Content-Type", "application/pdf")
            }
            "/papers/sub/note.md" => {
                Response::new(200, b"note from subfolder".to_vec())
                    .with_header("Content-Type", "text/markdown")
            }
            _ => Response::new(404, "not found"),
        })
        .await
    };
    let output = tempfile::tempdir().unwrap();
    let command = format!(
        "stty rows 40 cols 120; {} --tui --quiet --no-wayback --rate-limit 0 \
         --tui-max-pages 10 --cf-mode cookies --cookie cf_clearance=tui -o '{}' '{}'",
        bin(),
        output.path().display(),
        server.url("/papers/")
    );
    let mut child = tokio::process::Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn TUI under script");
    let mut stdin = child.stdin.take().unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // D opens the recursive-folder confirmation; Enter starts index + download.
    stdin.write_all(b"D").await.unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    stdin.write_all(b"\r").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(18);
    while !(output.path().join("root.pdf").is_file()
        && output.path().join("sub/inner.pdf").is_file()
        && output.path().join("sub/note.md").is_file())
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    stdin.write_all(b"q").await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(25), child.wait_with_output())
        .await
        .expect("TUI timed out")
        .expect("wait for TUI");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        output.path().join("root.pdf").is_file(),
        "root folder file missing; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        output.path().join("sub/inner.pdf").is_file(),
        "subfolder file missing; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        output.path().join("sub/note.md").is_file(),
        "non-document file missing from recursive download; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stdout.contains("Recursive folder download") || stdout.contains("Download this folder"),
        "folder confirmation overlay was not shown; stdout:\n{stdout}"
    );
    let manifest = output.path().join(".vxug-folder-manifest.json");
    assert!(manifest.is_file(), "folder manifest missing");
    let manifest_text = std::fs::read_to_string(&manifest).unwrap();
    assert!(manifest_text.contains("sub/inner.pdf"), "{manifest_text}");
}

#[tokio::test]
async fn tui_shows_cloudflare_failure_instead_of_an_empty_panel() {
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
    let server = TestServer::start(|_| {
        Response::html(403, "<html><title>Just a moment...</title></html>")
            .with_header("cf-mitigated", "challenge")
    })
    .await;
    let output = tempfile::tempdir().unwrap();
    let command = format!(
        "stty rows 40 cols 120; {} --tui --quiet --no-wayback --rate-limit 0 \
         --cf-mode direct -o '{}' '{}'",
        bin(),
        output.path().display(),
        server.url("/papers/")
    );
    let mut child = tokio::process::Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn TUI under script");
    let mut stdin = child.stdin.take().unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    stdin.write_all(b"q").await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .expect("TUI timed out")
        .expect("wait for TUI");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(result.status.success(), "stdout:\n{stdout}");
    assert!(
        stdout.contains("Could not load this folder"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("Cloudflare"), "stdout:\n{stdout}");
}

#[tokio::test]
async fn tui_searches_metadata_and_downloads_a_matching_file() {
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
    let pdf = pdf_fixture(2048);
    let server = {
        let pdf = pdf.clone();
        TestServer::start(move |request| match request.path.as_str() {
            "/papers/" => Response::html(
                200,
                r#"<html><head><title>Directory</title></head><body><table id="list"><tbody>
<tr><td class="link"><a href="alpha.pdf">alpha.pdf</a></td><td class="size">2.00 KB</td><td class="date">2024-01-01</td></tr>
<tr><td class="link"><a href="beta.pdf">beta.pdf</a></td><td class="size">2.00 KB</td><td class="date">2024-01-01</td></tr>
</tbody></table></body></html>"#,
            ),
            "/papers/alpha.pdf" | "/papers/beta.pdf" => {
                Response::new(200, pdf.clone()).with_header("Content-Type", "application/pdf")
            }
            _ => Response::new(404, "not found"),
        })
        .await
    };
    let output = tempfile::tempdir().unwrap();
    let command = format!(
        "stty rows 40 cols 120; {} --tui --quiet --no-wayback --rate-limit 0 \
         --tui-max-pages 10 --cf-mode cookies --cookie cf_clearance=tui -o '{}' '{}'",
        bin(),
        output.path().display(),
        server.url("/papers/")
    );
    let mut child = tokio::process::Command::new("script")
        .args(["-qec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn TUI under script");
    let mut stdin = child.stdin.take().unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    stdin.write_all(b"f").await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    stdin.write_all(b"beta").await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    stdin.write_all(b"\r").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2200)).await;
    stdin.write_all(b" ").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    stdin.write_all(b"d").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    stdin.write_all(b"q").await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(25), child.wait_with_output())
        .await
        .expect("TUI timed out")
        .expect("wait for TUI");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success(),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        output.path().join("beta.pdf").is_file(),
        "search result was not downloaded; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !output.path().join("alpha.pdf").exists(),
        "non-matching file was downloaded"
    );
}
