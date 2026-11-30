<div align="center">

  <h3>VX-UNDERGROUND SCRAPER <small>v0.2</small></h3>
  <img width="350px" src="./images/banner.png" alt="VX-Underground Scraper Logo" />
  <br><br>
  <p>A resilient <b>whole-site</b> downloader and TUI for
  <a href="https://vx-underground.org">vx-underground.org</a><br/>
  Papers · Builders · Samples · Malware Analysis · Art · Archive · Updates</p>

  <img src="https://img.shields.io/badge/Language-Rust-orange" alt="Language: Rust" />
  <img src="https://img.shields.io/badge/OS-Windows-blue" alt="OS: Windows" />
  <img src="https://img.shields.io/badge/OS-Linux-white" alt="OS: Linux" />
  <img src="https://img.shields.io/badge/Cloudflare-browser%20%7C%20cookie%20%7C%20solver%20%7C%20archive-red" alt="Cloudflare strategies" />

</div>

-----

## Why This Was Rebuilt

The original scraper stopped working because the site changed in three ways:

1. **Cloudflare** now serves a managed challenge and occasionally a **Waiting
   Room** (`cf-mitigated: challenge`, `__cfwaitingroom_*`). Plain `reqwest`
   requests cannot pass it.
2. The main site is a **Phoenix LiveView** application. Folder navigation uses
   `phx-click` events rather than plain anchor links, so the old Tailwind
   selector no longer finds all entries.
3. The old file host **`samples.vx-underground.org` no longer resolves**. The
   live main site now serves files through **Backblaze B2 presigned URLs**
   (`s3.us-east-005.backblazeb2.com/vx-underground-main/...`, valid for roughly
   one hour), while older pages still link to the dead `samples` host and some
   paths are mirrored on **`https://papers.vx-underground.org/papers/`**.

v0.2 addresses all three changes and provides six independent strategies for
handling Cloudflare, plus an Internet Archive fallback when live access is
unavailable.

What's new:

- **Whole-site coverage** beyond Papers: `all`, `builders`, `samples`, and any
  collection, subfolder, or full URL. Root LiveView collections (including
  Updates) are discovered directly from `phx-click` events.
- Current source discovery: `papers.vx-underground.org/papers/` directory
  trees, Phoenix LiveView parsing, and automatic rewriting of the defunct
  `samples` host.
- Cloudflare modes: `direct`, `cookies`, `browser`, `flaresolverr`/`byparr`,
  `manual`, and `wayback`, along with an `auto` chain and Waiting Room
  detection.
- Built-in Chromium CDP solver with headful (Xvfb on Linux) and headless
  support—no Python or Node.js runtime required.
- Interactive terminal browser (`--tui`): browse folders, filter and search
  file metadata, multi-select files, download only selected items, or press
  **`D`** to download the current folder **and all subfolders** recursively.
- `--extensions all` keeps every real file type without misclassifying folder
  or navigation links as downloadable files.
- Cross-platform default download root: `%USERPROFILE%\Downloads` on Windows,
  `~/Downloads` on Linux/macOS, or `./Downloads` when no home directory is set
  (`-o` overrides it).
- Resumable HTTP downloads, `aria2c` integration, JSON manifests, `--list`,
  `--download-manifest`, include/exclude regex filters, and Internet Archive
  fallback.
- Automated mock-server, TUI-PTY, recursive-folder, Chromium, `aria2c`,
  manual-PTY, and live Internet Archive test suites.

> **Scope and safety**: This tool can access malware, malware source code, and
> samples in addition to research papers. Use an isolated VM when downloading
> from Builders or Samples, never execute downloaded binaries, and avoid
> continuous broad recursive crawls against the live site. Keep concurrency
> and request rates modest and respect the site's terms. Non-interactive crawls
> default to documents and archives; the TUI recursive folder action (`D`)
> defaults to **all file types**, so review the confirmation panel before
> pressing Enter.

---

## Features

| Area | What it does |
|---|---|
| Cloudflare | TLS/HTTP2 browser impersonation, imported cookies, built-in Chromium solver, FlareSolverr/Byparr, manual cookie entry, Waiting Room detection, access-denied detection, and automatic cookie refresh |
| TUI | Full-screen browsing, folder navigation, live filtering, recursive metadata search, multi-select, selective downloads, **recursive folder download (`D`)**, catalog load/save, and background logging |
| Download | HTTP resume with `Range` + `If-Range`, `.part.meta` binding (URL/ETag/size; changed remotes restart cleanly), atomic `.part` → final rename, `aria2c` engine, `.aria2` resume via sidecar, retries with jitter, clamped `Retry-After`, 429/403/503 handling, content-type validation, and PDF/ZIP/7z/RAR/OLE/MOBI/CHM/TAR magic-byte checks |
| Crawling | FancyIndex directory pages, Phoenix LiveView pages, generic indexes, BFS with scope and depth limits, include/exclude regex filters, redirect-aware URL handling, URL decoding, and path sanitization |
| Sources | Whole-site root and all collections (`Papers`, `Builders`, `Samples`, `Malware Analysis`, `Art`, `Archive`, `Updates`), arbitrary paths and full URLs, `papers.vx-underground.org` tree, direct files, and Internet Archive snapshots |
| Paths | Site-relative output, Windows- and Linux-safe path segments, per-user `Downloads` default, `-o` override, and `--layout auto\|mirror\|relative` |
| Resume | JSON manifests, `--list`, `--download-manifest`, skipping existing files, and optional size verification |
| Safety | Path-traversal protection, rejection of HTML/JSON error pages disguised as binary files, redirect limits, automatic host rewrites for the defunct `samples` host, and malware safety warnings |

---

## Installation

```bash
git clone <this repo>
cd vxug-scraper
cargo build --release --locked
# Linux/macOS binary: target/release/vxug-scraper
# Windows binary:     target\release\vxug-scraper.exe
```

Or install it into your Cargo `bin` directory:

```bash
cargo install --locked --path .
```

Requirements:

- Rust **1.98+** (the pinned `wreq` release uses Rust edition 2024 and BoringSSL)
- Linux, macOS, or Windows
- Optional: Chrome/Chromium/Edge + `xvfb` (Linux) for `--cf-mode browser`
- Optional: `aria2c` for the `aria` download engine
- Optional: FlareSolverr or Byparr for `--cf-mode flaresolverr`

On Windows, run commands in PowerShell or `cmd`. Chrome, Edge, and Brave are
auto-detected under `Program Files`, `%LOCALAPPDATA%`, and `PATH`, and
`aria2c.exe` is detected on `PATH`. On Linux, install `xvfb` if you want
automatic headful Chromium on a machine without `DISPLAY`.

`cf_clearance` cookies are bound to both your **IP address and User-Agent**. If
you change VPN/proxy or use a mismatched User-Agent, the cookie will stop
working. The tool automatically keeps the User-Agent in sync whenever it
obtains a cookie via a solver.

---

## Quick Start

```bash
# Browse all 7 site collections in the TUI (best starting point; --tui defaults to "all")
vxug-scraper --tui
vxug-scraper all --tui

# Default non-interactive run: main-site Papers/PDF collection ("site")
vxug-scraper site -o ~/vxug-papers -c 4 --rate-limit 1

# Download a named collection
vxug-scraper builders -o ~/vxug-builders --rate-limit 1
vxug-scraper samples -o ~/vxug-samples --rate-limit 1

# Static papers host (directory index; the root can be sparse)
vxug-scraper papers -o ~/vxug-papers -c 4 --rate-limit 1

# Crawl only, print the manifest, and download later
vxug-scraper site --list -o ~/vxug-papers

# Download from an existing manifest
vxug-scraper --download-manifest ~/vxug-papers/.vxug-manifest.json \
    -o ~/vxug-papers

# Download a sub-collection (legacy Papers/... paths map to the LiveView tree)
vxug-scraper 'Papers/Windows/AMSI' -o ~/vxug-papers -c 2

# Any other site path or full URL works as well
vxug-scraper 'Malware Analysis' --tui
vxug-scraper 'https://vx-underground.org/Updates' --tui

# Whole site with every file type (very large; prefer the TUI or explicit limits)
vxug-scraper all --extensions all --max-pages 50 -o ~/vxug-everything

# Download a direct PDF
vxug-scraper 'https://papers.vx-underground.org/papers/VXUG/Exclusive/HellsGate.pdf'
```

Target presets:

| Target | Resolves to |
|---|---|
| `all` / `home` / `root` / `everything` | `https://vx-underground.org/` (all collections; TUI default) |
| `site` | `https://vx-underground.org/Papers` (LiveView UI; non-TUI default) |
| `papers` | `https://papers.vx-underground.org/papers/` (static directory index) |
| `builders` | `https://vx-underground.org/Builders` |
| `samples` | `https://vx-underground.org/Samples` |
| `malware-analysis` / `malware` | `https://vx-underground.org/Malware%20Analysis` |
| `art`, `archive`, `updates` | The matching site collection |
| `Papers/Windows/AMSI` | `https://vx-underground.org/Papers/Windows/AMSI` (main site) |
| `https://...` | Used as-is |

### Default Download Location

When `-o`/`--output-dir` is omitted, downloads are saved to the standard
per-user Downloads folder:

| Platform | Default |
|---|---|
| Windows | `%USERPROFILE%\Downloads` |
| Linux / macOS | `~/Downloads` |
| No home directory | `./Downloads` |

`VXUG_DOWNLOAD_DIR` overrides the default, and `-o` overrides both. The output
directory is created automatically, and the site-relative folder structure is
preserved underneath it. Pass `-o .` to save downloads in the current working
directory:

```powershell
# Windows PowerShell
.\vxug-scraper.exe site
.\vxug-scraper.exe all --tui
.\vxug-scraper.exe builders -o "$env:USERPROFILE\vxug-builders"
```

```bash
# Linux
vxug-scraper site                 # -> ~/Downloads/Papers/...
vxug-scraper all --tui            # -> browse every collection
vxug-scraper builders -o .        # -> ./Builders/... in the current directory
```

### Live Access Is the Default

In `auto` mode, the scraper always attempts live access first:

1. Chrome-impersonated HTTP request (`wreq` TLS/HTTP2 fingerprint).
2. **FlareSolverr/Byparr**, if explicitly configured via `--solver-url`,
   `--flaresolverr-url`, `SOLVER_URL`, or `FLARESOLVERR_URL`.
3. **Headful Chromium** (launches Xvfb automatically on headless Linux).
4. Manual cookie entry when running in an interactive TTY (non-TUI).
5. Internet Archive fallback as a last resort (unless `--no-wayback` is set).

The first live request may take **20–60 seconds** while Chromium clears the
Cloudflare challenge or Waiting Room. Afterward, the session cookies
(`cf_clearance`, `_vx_underground_key`, etc.) and matching User-Agent are
**cached automatically** and reused across subsequent commands until they expire
(at which point the solver runs again automatically and updates the cache):

| Platform | Default session cache |
|---|---|
| Windows | `%LOCALAPPDATA%\vxug-scraper\session.json` |
| Linux | `~/.cache/vxug-scraper/session.json` (or `$XDG_CACHE_HOME/vxug-scraper/session.json`) |
| macOS | `~/Library/Caches/vxug-scraper/session.json` |

Use `--session-cache <PATH>` (or `VXUG_SESSION_FILE`) to store the cache in a
custom location, or `--no-session-cache` to disable automatic caching. On Unix,
the cache file is written with `0600` permissions.

Headful mode is the default; pass `--headless` only if you explicitly want
headless Chromium (which is less reliable against Cloudflare).

```bash
# Check live access with the default auto chain (populates the session cache)
vxug-scraper --check --no-wayback

# Subsequent runs reuse the cached session immediately until it expires
vxug-scraper --tui --no-wayback
vxug-scraper 'Papers/Windows/AMSI' -o ~/vxug-amsi

# Disable automatic session caching for a one-off run
vxug-scraper --check --no-session-cache

# Or export/import a separate cookie file manually
vxug-scraper --check --no-wayback \
  --save-cookies ~/vxug-cookies.json
vxug-scraper --tui --no-wayback \
  --cf-mode cookies --cookies ~/vxug-cookies.json
```

The Internet Archive fallback remains available via `--cf-mode wayback`, but is
not required when live access succeeds.

---

## Downloading Without the TUI (Direct CLI Mode)

You do not need `--tui` to download papers, subfolders, or collections. Omit
`--tui` and pass a preset, site path, or full URL directly:

```bash
# Download a preset collection
vxug-scraper site -o ~/vxug-papers -c 4 -r 1           # Main site Papers (default)
vxug-scraper papers -o ~/vxug-papers -c 4 -r 1         # Static papers host
vxug-scraper builders -o ~/vxug-builders -r 1          # Builders (documents/archives)
vxug-scraper 'Malware Analysis' -o ~/vxug-ma -r 1      # Malware Analysis

# Download a specific subfolder (use --extensions all for code/markdown/binaries too)
vxug-scraper 'Papers/Windows/AMSI' -o ~/vxug-amsi
vxug-scraper 'Builders/AnonymousRat' --extensions all -o ~/vxug-rat

# Download a single direct file URL
vxug-scraper 'https://papers.vx-underground.org/papers/VXUG/Exclusive/HellsGate.pdf' -o ~/vxug-papers

# Filter by filename/URL regex or cap crawl size
vxug-scraper site --include 'duqu|stuxnet|amsi' -o ~/vxug-filtered
vxug-scraper site --exclude '(?i)draft|old' --extensions pdf,zip --max-pages 50 -o ~/vxug-papers

# Two-step workflow: crawl metadata first, inspect the list, then download
vxug-scraper 'Papers/Windows/AMSI' --list -o ~/vxug-amsi
vxug-scraper --download-manifest ~/vxug-amsi/.vxug-manifest.json -o ~/vxug-amsi
```

On Windows PowerShell, run the same commands with `.\vxug-scraper.exe` and
double quotes for paths containing spaces:

```powershell
.\vxug-scraper.exe "Papers/Windows/AMSI" -o "$env:USERPROFILE\vxug-amsi"
.\vxug-scraper.exe "Builders/AnonymousRat" --extensions all -o "$env:USERPROFILE\vxug-rat"
.\vxug-scraper.exe site --include "duqu|stuxnet" -o "$env:USERPROFILE\vxug-papers"
```

---

## Interactive TUI — Search and Download Only What You Want

```bash
# Browse the whole site root: Papers, Builders, Samples, Malware Analysis,
# Art, Archive, and Updates (--tui defaults to "all").
vxug-scraper --tui
vxug-scraper all --tui

# Browse only Papers (non-TUI mode defaults to "site")
vxug-scraper site --tui

# Start inside a specific subtree or collection
vxug-scraper 'Papers/Windows/AMSI' --tui
vxug-scraper builders --tui

# Use the same Cloudflare options as the CLI scraper
vxug-scraper builders --tui --cf-mode cookies --cookies cookies.txt
vxug-scraper builders --tui --cf-mode browser --headful
```

TUI browsing displays **every real file type**, including `.md`, source code,
images, archives, and binaries—not just the document and archive extensions
used by non-interactive crawls. Standard TUI downloads are selective: pressing
`d` downloads only the selected files (or the single highlighted file when
nothing is selected). The explicit **`D`** action performs a recursive folder
download (described below); it defaults to all file types unless you pass
`--extensions` at startup.

The TUI requires an interactive TTY. `--cf-mode manual` is disabled in TUI mode
because interactive cookie prompts would conflict with the TUI for stdin; use
`cookies`, `browser`, or `flaresolverr` instead.

### Keybindings

| Key | Action |
|---|---|
| `↑`/`↓` or `j`/`k` | Move selection |
| `Enter` / `→` / `l` | Open a folder; on a file, `Enter` toggles selection |
| `←` / `h` / `Backspace` | Go to parent folder |
| `Space` | Select or deselect the highlighted file |
| `a` | Select all visible files |
| `n` | Clear selection |
| `d` | Download selected files (or the highlighted file) |
| `D` | Download the **current folder and every subfolder** recursively |
| `/` | Live-filter the current folder or search results |
| `f` | Search metadata (filters the existing index, or builds one first) |
| `L` / `S` | Load / save the search-index manifest |
| `r` | Refresh the current folder or re-index search results |
| `?` | Toggle the help overlay |
| `q` / `Ctrl-C` | Quit |

### Recursive Folder Download (`D`)

Press `D` inside the folder you want to download. A confirmation panel displays
the source URL, metadata page limit, maximum depth, active file extensions, and
output directory. Press `Enter` or `y` to start, or `Esc` or `n` to cancel.

- It indexes the current folder **and all descendants**, then downloads every
  matching file. It does not depend on your current selection or filter.
- In the TUI, `D` defaults to **all real file types**. Pass an explicit list
  such as `--extensions pdf,zip` at startup to restrict bulk downloads.
  Non-interactive crawls still default to documents and archives.
- `--extensions all` is the explicit equivalent of the TUI default.
- `--tui-max-pages` caps metadata pages (default `1000`; `0` means unlimited).
- `--max-depth` caps directory depth.
- Progress is shown in the status bar: metadata pages and files first, followed
  by completed/total downloads.
- The resulting file list and statuses are written to
  `<output>/.vxug-folder-manifest.json`. Re-running resumes `.part` files and
  skips completed downloads.
- Quitting mid-task stops the run cleanly while leaving completed files and
  resumable `.part` files on disk.
- For large collections, start at `all`, navigate into a specific collection,
  or raise the limits. Running `D` from the site root with `--extensions all`
  will download a very large volume of data, including Builders and Samples.

```bash
# Recursively download only PDFs and archives in a Builders folder
vxug-scraper 'Builders/AnonymousRat' --tui --extensions pdf,zip,7z,rar \
  -o ~/vxug-builders

# Recursively download every file type in a small subtree (TUI default)
vxug-scraper 'Builders/AnonymousRat' --tui --extensions all \
  -o ~/vxug-builders-all

# Whole-site browsing with a higher metadata page limit for large folder tasks
vxug-scraper all --tui --tui-max-pages 5000 --no-wayback
```

### Search Behavior

- `/` filters the currently visible folder or search-result list by name, URL,
  or path.
- `f` searches the metadata index. If no index is loaded, it performs a
  **metadata-only** crawl starting at the current folder (no files are
  downloaded). Search indexes every real file type, so `.md`, source code,
  images, and binaries are searchable too.
- The recursive metadata crawl is capped at **1000 pages** by default to
  prevent accidentally scanning the entire site. Use `--tui-max-pages N` to
  adjust it (`--tui-max-pages 0` for unlimited).
- For faster targeted searches, navigate into a subtree first (for example,
  `Papers/Windows`) before pressing `f`.
- `S` saves the index to the catalog manifest and `L` reloads it. An existing
  `.vxug-manifest.json` in the output directory is loaded automatically when
  the TUI starts.
- Selective downloads are recorded in `<output>/.vxug-selection.json`.
- While the TUI owns the terminal, solver and crawler diagnostics are written
  to `<output>/.vxug-tui.log` on both Linux and Windows; key status updates and
  errors are shown directly in the TUI.

Examples:

```bash
# Build a metadata index once, then search and download interactively
vxug-scraper papers --list -o ~/vxug-papers     # creates .vxug-manifest.json
vxug-scraper papers --tui -o ~/vxug-papers      # auto-loads the index

# Search only the AMSI subtree, select results, and download only those
vxug-scraper 'Papers/Windows/AMSI' --tui -o ~/vxug-papers --tui-max-pages 100

# Browse a previously indexed manifest without crawling again
vxug-scraper --download-manifest ~/vxug-papers/.vxug-manifest.json --tui

# Non-interactive alternative: crawl metadata, but download only matches
vxug-scraper papers --include 'duqu|stuxnet|kernel' -o ~/vxug-papers
```

### Whole Site and Other Collections

The TUI is not limited to Papers. The live site root exposes seven collections:
**Archive, Art, Builders, Malware Analysis, Papers, Samples, and Updates**. Any
site path or full URL is supported:

```bash
# Browse the root and all seven collections
vxug-scraper all --tui

# Jump directly to a collection
vxug-scraper 'https://vx-underground.org/Builders' --tui
vxug-scraper Builders --tui
vxug-scraper 'Malware Analysis' --tui
vxug-scraper Art --tui
vxug-scraper Archive --tui
vxug-scraper Updates --tui

# Live default: headful Chromium clears Cloudflare and lists the folders
vxug-scraper Builders --tui

# Faster subsequent runs with a saved session or external solver
vxug-scraper Builders --tui --cf-mode cookies --cookies cookies.txt
vxug-scraper Builders --tui --cf-mode flaresolverr \
  --solver-url http://127.0.0.1:8191/v1

# Archived Builders index (about 544 folders; the live site currently has ~654)
vxug-scraper Builders --tui --cf-mode wayback
```

Notes for non-Papers collections:

- The `Builders` root page consists mostly of folders (`0 files` at the top
  level). Open a folder to view its files.
- The TUI browses and searches **all file types**, and its recursive `D` action
  also defaults to all file types. To restrict bulk downloads, pass an explicit
  filter at startup:
  ```bash
  vxug-scraper Builders --tui --extensions zip,7z,rar,pdf
  ```
  **Builders contain malware-adjacent research material; download them only
  inside an isolated VM and never execute them.**
- Legacy `samples.vx-underground.org` links for non-Papers collections are
  rewritten to the main host (`vx-underground.org/<path>`) rather than the
  Papers-only host. If the main host no longer serves a file, try archive mode.
- Live Builders files use Backblaze B2 presigned URLs and are supported
  directly; expired signatures are refreshed automatically from the source
  folder page.
- The Internet Archive often captures the Builders folder index but not every
  leaf file. The default live `auto`/`browser` path is the most reliable route
  for Builders downloads.

---

## Cloudflare Strategies

### 0. `auto` (default)

1. Send a Chrome-impersonated HTTP request (`wreq` with real TLS/HTTP2
   fingerprints).
2. If challenged, use **FlareSolverr/Byparr** when `--solver-url` or
   `--flaresolverr-url` was explicitly provided (or when `SOLVER_URL` /
   `FLARESOLVERR_URL` is set).
3. Otherwise, run the built-in **Chromium solver**.
4. If running in an interactive terminal (non-TUI), offer **manual cookie
   entry** as the final live option.
5. If live access fails and `--no-wayback` was not passed, fall back to the
   **Internet Archive** for archived pages and files.

```bash
vxug-scraper papers --cf-mode auto --headful --solve-timeout 300
```

### 1. `direct` — TLS Impersonation Only

Runs without JavaScript or a solver. Useful when the site is not challenging
your IP or when cookies are already loaded:

```bash
vxug-scraper papers --cf-mode direct
```

`wreq` emulates Chrome's TLS (JA3/JA4) and HTTP/2 fingerprints. The default
profile is `chrome149`; other options are `chrome148`, `chrome147`, `firefox`,
`safari`, `edge`, and `none` (`--emulation`). Unless overridden with
`--user-agent`, the scraper selects a matching User-Agent for the chosen
profile so the TLS fingerprint and User-Agent remain consistent.

### 2. `cookies` — Reuse a Real Browser Session (Most Reliable)

Export cookies from a browser where the site already loads. Both **Netscape
`cookies.txt`** and **JSON** (browser extension or Playwright storage-state)
formats are supported.

```bash
vxug-scraper papers --cf-mode cookies \
    --cookies ~/cookies.txt \
    --user-agent 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36'
```

The cookie file must include `cf_clearance` (and occasionally `__cf_bm` or
`__cfwaitingroom_*`). Always use the same IP address and User-Agent.

- Chrome/Chromium extension: **Get cookies.txt LOCALLY** → export cookies for
  `vx-underground.org` (and `papers.vx-underground.org` if present).
- DevTools → Application → Cookies → copy `cf_clearance`.
- Retrieve the exact User-Agent from the same browser by running
  `navigator.userAgent` in the DevTools console.
- Save refreshed cookies for future runs with
  `--save-cookies ~/vxug-cookies.json`. Because this file contains live session
  tokens, keep it private (the tool sets permissions to `0600` on Unix; never
  commit or share it).

### 3. `browser` — Built-In Chromium Solver

Launches a real Chromium instance with a minimal CDP footprint, waits for the
challenge or Waiting Room to clear, and reuses the resulting `cf_clearance`
cookies for fast HTTP downloads. **Headful mode is the default**; on headless
Linux, Xvfb starts automatically. `--headless` is opt-in and less reliable.

```bash
# Headful (with automatic Xvfb on headless Linux; default)
vxug-scraper site --cf-mode browser --solve-timeout 180

# Explicit headful (compatibility flag; same as default)
vxug-scraper site --cf-mode browser --headful --solve-timeout 300

# Headless (more likely to be challenged)
vxug-scraper site --cf-mode browser --headless

# Interactive mode on a desktop (click Turnstile manually if prompted)
vxug-scraper site --cf-mode browser --interactive
```

Options: `--browser-path`, `--browser-profile` (persistent profile),
`--browser-arg` (repeatable), `--solve-timeout`, `--xvfb auto|on|off` (headful
Linux only), and `--headless`.

If the Waiting Room queue is long, use a real display or export cookies from
your normal browser, and raise `--solve-timeout`.

### 4. `flaresolverr` — FlareSolverr **or Byparr**

Both services expose the same `/v1` API on port 8191. Byparr is a more actively
maintained drop-in replacement; either works. Never expose either service to
the public internet.

```bash
# FlareSolverr
docker run -d --name flaresolverr -p 127.0.0.1:8191:8191 \
  ghcr.io/flaresolverr/flaresolverr:latest

# Or Byparr
docker run -d --name byparr -p 127.0.0.1:8191:8191 \
  ghcr.io/thephaseless/byparr:latest
```

```bash
vxug-scraper papers --cf-mode flaresolverr \
    --solver-url http://127.0.0.1:8191/v1 --solve-timeout 60
```

Aliases: `--cf-mode solver`, `--cf-mode byparr`, and `--flaresolverr-url` (same
as `--solver-url`). The endpoint can also be supplied via `FLARESOLVERR_URL` or
`SOLVER_URL`. Both services cap a single request at 60 seconds; for a long
Waiting Room queue, prefer `--cf-mode browser --solve-timeout 300` or an
imported cookie.

### 5. `manual` — Paste a Cookie

Opens the target URL in your system browser and prompts for the `Cookie` header
and User-Agent:

```bash
vxug-scraper papers --cf-mode manual
```

### 6. `wayback` — Internet Archive

Because the site is publicly archived, this mode bypasses Cloudflare entirely.
It is slower and coverage is incomplete, but it provides a reliable fallback.

```bash
# Use archived copies only
vxug-scraper papers --cf-mode wayback -o ~/vxug-papers-wayback

# Live first, with archive fallback for missing pages and files (default)
vxug-scraper papers --cf-mode auto
```

The tool rewrites the defunct `samples.vx-underground.org` host automatically
and checks both host forms during archive lookups.

---

## Download Engines

### HTTP (default)

- Sends `Range: bytes=N-` when a `.part` file exists, paired with `If-Range`
  and a sibling `.part.meta` sidecar (URL, ETag/Last-Modified, total size). If
  the remote file changes, the sidecar does not match, or the server returns an
  inconsistent range, the partial file is discarded and restarted cleanly
  rather than spliced.
- Handles `206` (resume), `200` (restart), `416` (already complete), `429` with
  a clamped `Retry-After` (seconds or HTTP-date), and `403`/`503` challenges.
- Refreshes the Cloudflare session and retries when a download encounters a
  challenge.
- Rejects unexpected `text/html`, `application/json`, and `text/*` error bodies
  for binary/document files while still allowing text and source-code files,
  validates magic bytes, and renames `.part` files atomically on completion.
- `--timeout` controls the idle-read timeout (default `60s`), not the total
  duration of a large download.
- A failed live download keeps its resumable `.part` file; an archive fallback
  writes to a separate temporary path so it cannot corrupt live partial bytes.
- Backblaze/S3 presigned URLs are downloaded directly. When a signature
  expires, the downloader re-fetches the source directory page and refreshes
  the URL automatically.
- HTML page fetches are capped at 16 MiB so a misclassified binary cannot
  exhaust memory.

### `aria2c`

```bash
vxug-scraper papers --aria -c 4
# or
vxug-scraper papers --engine aria --aria-opts "-x 8 -s 4"
```

Cookies, User-Agent, Client Hints, proxy, and Referer are passed to `aria2c`. A
sibling `.part.meta` sidecar enables `.aria2` resume (since `.aria2` control
files do not store URLs). Use `--aria-threshold BYTES` to invoke `aria2c` only
for files larger than a given size. Note that `--rate-limit` governs when new
downloads start, not `aria2c`'s internal `-x`/`-s` connections.

If a server rejects ranged requests (`Invalid range header`), lower `-s`/`-x`
or switch to `--engine http`.

---

## Manifest, Resume, and Output Layout

The manifest is written to `<output>/.vxug-manifest.json` (override with
`--manifest`). It records each file's URL, local path, size, source page,
status, and error message. Direct-file targets use `.vxug-file-manifest.json`
so they do not overwrite a crawl manifest. Duplicate output paths (including
case-only duplicates on Windows) are skipped before parallel downloads begin.

`--check` exits non-zero when neither live nor archive access succeeds, and the
download flow exits non-zero when at least one file fails. Failed entries
remain in the manifest for later retries, while completed files are skipped.

```bash
vxug-scraper papers --list
vxug-scraper --download-manifest ~/vxug-papers/.vxug-manifest.json -o ~/vxug-papers
vxug-scraper papers --verify-size   # compare existing files against indexed sizes
vxug-scraper papers --overwrite     # re-download existing files
```

Output paths are always written beneath the selected output root (`Downloads`
by default, or `-o DIR`), preserving the site-relative directory tree. For
example, a crawl starting at `all` writes `Papers/...`, `Builders/...`, and
`Malware Analysis/...` under the root; a crawl starting at `Builders` writes
`AnonymousRat/...`.

| Flag | Result for `papers/ICS SCADA/Duqu/file.pdf` |
|---|---|
| Default (`auto`) | `ICS SCADA/Duqu/file.pdf` |
| `--layout mirror` / `--mirror` | Full site path below the start URL |
| `--layout relative` / `--flat` | Path relative to the start directory |

Additional crawl controls: `--extensions pdf,zip,...` (or `--extensions all`),
`--max-depth`, `--max-pages`, `--include REGEX`, `--exclude REGEX`,
`-c`/`--concurrency`, `-r`/`--rate-limit`, and `--tui-max-pages` (for TUI
metadata searches and recursive folder downloads).

Path segments are sanitized on all platforms for Windows reserved device names
(`CON`, `NUL`, `COM1`, etc.), illegal characters, trailing dots and spaces, and
255-byte component limits. Manifest paths are stored with `/` separators and
joined safely against the local output root.

---

## Examples

```bash
# Browse everything first; no files are downloaded until you choose them
vxug-scraper all --tui --no-wayback

# Download all papers with conservative pacing and resume support
vxug-scraper papers -o /data/vxug-papers -c 4 -r 1

# Crawl the whole site for every file type with a page cap
vxug-scraper all --extensions all --max-pages 100 -c 2 -r 1 \
    -o /data/vxug-everything

# Recursively download one collection folder via the TUI (press D)
vxug-scraper 'Builders/AnonymousRat' --tui -o /data/vxug-builders

# Handle a long Waiting Room with headful Chromium under Xvfb
vxug-scraper papers --cf-mode browser --headful --solve-timeout 600

# Import a fresh cf_clearance cookie and save refreshed cookies
vxug-scraper papers --cf-mode cookies --cookies cookies.txt \
    --user-agent "$(cat ua.txt)" --save-cookies refreshed.json

# Download only PDFs from one subtree via FlareSolverr
vxug-scraper 'Papers/Malware%20Defense' --cf-mode flaresolverr \
    --solver-url http://127.0.0.1:8191/v1 --extensions pdf -c 2

# Route browser mode through an unauthenticated local proxy
vxug-scraper papers --proxy http://127.0.0.1:8080 --cf-mode browser

# Route HTTP/cookie mode through an authenticated proxy
vxug-scraper papers --proxy http://user:pass@127.0.0.1:8080 \
    --cf-mode cookies --cookies cookies.txt

# Download archived copies only, using aria2c
vxug-scraper papers --cf-mode wayback --aria -c 2
```

Proxy notes:

- `--proxy` accepts `http://`, `https://`, `socks4://`, and `socks5://` URLs.
  It is used by the HTTP client and passed to Chromium via `--proxy-server`.
  Embedded `user:pass@` credentials work in HTTP and `aria2c` modes, but
  `browser` mode rejects them because Chromium's `--proxy-server` flag does not
  accept embedded credentials; use an unauthenticated local proxy/PAC, or
  configure the authenticated proxy inside the FlareSolverr/Byparr container.
- For FlareSolverr/Byparr, configure the proxy inside the container
  (`PROXY_SERVER`, `PROXY_USERNAME`, `PROXY_PASSWORD`) so the solver and the
  resulting `cf_clearance` cookie share the same exit IP.
- Cookies are bound to the IP that solved the challenge. Do not solve directly
  and then download through a different proxy.

---

## CLI Reference

Run `vxug-scraper -h` for a grouped summary or `vxug-scraper --help` for full
details and examples.

### Modes & Actions

| Option | Description |
|---|---|
| `[TARGET]` | Preset (`all`, `site`, `papers`, `builders`, `samples`, `malware-analysis`, `art`, `archive`, `updates`), site path (`Papers/Windows/AMSI`), or full URL. Defaults to `site` (CLI) or `all` (`--tui`). |
| `--tui` | Launch the interactive terminal browser. |
| `-l`, `--list` | Crawl metadata, write the manifest, and print `path<TAB>size<TAB>url` without downloading files. |
| `--check` | Verify live/archive access, print the HTTP status and page title (or file size), and exit. |
| `--download-manifest <FILE>` | Download files from an existing JSON manifest instead of crawling. Can also be paired with `--tui` to browse an indexed catalog offline. |
| `--manifest <FILE>` | Override the default manifest location (`<output>/.vxug-manifest.json`). |

### Output & Filtering

| Option | Default | Description |
|---|---|---|
| `-o`, `--output-dir <DIR>` | Per-user `Downloads` | Destination root directory (`VXUG_DOWNLOAD_DIR` overrides default; `-o` overrides both). |
| `--extensions <EXTS>` | Docs/archives (CLI); `all` (TUI) | Comma-separated extensions to keep, or `all`. Default CLI list: `pdf, zip, 7z, rar, epub, mobi, djvu, chm, tar, gz, tgz, bz2, xz, cbr, cbz, doc, docx, ppt, pptx, xls, xlsx`. |
| `--include <REGEX>` | *(none)* | Keep only files whose URL or name matches this Rust regex. |
| `--exclude <REGEX>` | *(none)* | Skip files whose URL or name matches this Rust regex. |
| `--max-depth <N>` | `32` | Maximum subdirectory depth to traverse. |
| `--max-pages <N>` | `0` (unlimited) | Maximum directory pages to crawl in non-TUI mode. |
| `--tui-max-pages <N>` | `1000` | Maximum pages for TUI metadata search (`f`) and recursive folder download (`D`); `0` = unlimited. |
| `--layout <MODE>` | `auto` | Output tree style: `auto`, `mirror` (full site path), or `relative` (strip start directory). |
| `--mirror` | `false` | Shortcut for `--layout mirror`. |
| `--overwrite` | `false` | Re-download files that already exist locally. |
| `--verify-size` | `false` | Re-download existing files whose on-disk size differs significantly from the indexed size. |

### Cloudflare & Session

| Option | Default | Description |
|---|---|---|
| `--cf-mode <MODE>` | `auto` | `auto`, `direct`, `cookies`, `browser`, `flaresolverr` (aliases: `solver`, `byparr`, `flare`), `manual`, or `wayback`. |
| `--cookies <FILE>` | *(none)* | Import Netscape `cookies.txt` or JSON cookie file. |
| `--cookie <HEADER>` | *(none)* | Pass a raw `Cookie` header string (e.g. `"cf_clearance=..."`). |
| `--user-agent <UA>` | Matches `--emulation` | Explicit User-Agent matching the browser that obtained `cf_clearance`. |
| `--save-cookies <FILE>` | *(none)* | Save acquired/refreshed cookies and User-Agent to a JSON file (`0600` on Unix). |
| `--session-cache <FILE>` | Per-user cache dir | Override the automatic cross-run session cache path (`VXUG_SESSION_FILE`). |
| `--no-session-cache` | `false` | Disable automatic loading and saving of the cached Cloudflare session. |
| `--flaresolverr-url <URL>` / `--solver-url <URL>` | `http://127.0.0.1:8191/v1` | FlareSolverr or Byparr v1 endpoint (`SOLVER_URL` / `FLARESOLVERR_URL`). |
| `--solve-timeout <SECS>` | `120` | Maximum seconds a solver may spend clearing a challenge or Waiting Room. |
| `--no-wayback` | `false` | Disable automatic Internet Archive fallback on live failures. |
| `--emulation <PROFILE>` | `chrome149` | TLS/HTTP2 profile: `chrome149`–`chrome140`, `firefox`, `safari`, `edge`, or `none`. |
| `--proxy <URL>` | *(none)* | `http://`, `https://`, `socks4://`, or `socks5://` proxy URL. |

### Browser Solver

| Option | Default | Description |
|---|---|---|
| `--headful` | Default | Use a visible/headful Chromium window (kept for compatibility). |
| `--headless` | `false` | Run Chromium headless (faster startup, more likely to be challenged). |
| `--interactive` | `false` | Keep a visible window open so you can complete Turnstile manually if needed. |
| `--xvfb <MODE>` | `auto` | Linux virtual display behavior for headful Chromium: `auto`, `on`, or `off`. |
| `--browser-path <PATH>` | Auto-detected | Path to Chrome, Chromium, Edge, or Brave executable (`VXUG_CHROME`, `CHROME`, `CHROME_PATH`). |
| `--browser-profile <DIR>` | Temporary dir | Persistent Chromium user-data directory. |
| `--browser-arg <ARG>` | *(none)* | Extra Chromium command-line flag (repeatable). |
| `--no-browser` | `false` | Skip the built-in browser solver in `--cf-mode auto`. |

### Download Engine & Pacing

| Option | Default | Description |
|---|---|---|
| `--engine <ENGINE>` | `auto` | `auto` (uses `aria2c` when available), `http`, or `aria`. |
| `-a`, `--aria` | `false` | Shortcut for `--engine aria`. |
| `--aria-opts <OPTS>` | `"-x 4 -s 4"` | Extra flags passed to `aria2c`. |
| `--aria-threshold <BYTES>` | *(none)* | With `--engine auto`, use `aria2c` only for files larger than this size. |
| `-c`, `--concurrency <N>` | `4` | Simultaneous downloads (`1`–`128`). |
| `-r`, `--rate-limit <SECS>` | `1` | Minimum delay in seconds between request starts (decimals supported, e.g. `0.5`). |
| `--timeout <SECS>` | `60` | HTTP idle-read timeout in seconds (`1`–`3600`). |
| `--retries <N>` | `3` | Retry attempts per page or file on transient errors (`1`–`20`). |

### Host Rewriting & Diagnostics

| Option | Default | Description |
|---|---|---|
| `--no-host-rewrite` | `false` | Disable automatic rewriting of `samples.vx-underground.org`. |
| `--rewrite-host <FROM=TO>` | *(none)* | Add a custom host rewrite rule (repeatable). |
| `-q`, `--quiet` | `false` | Suppress banner, progress bars, and per-file output. |
| `--verbose` | `false` | Print detailed HTTP, redirect, and CDP diagnostics to stderr. |

---

## Environment Variables

| Variable | Effect |
|---|---|
| `VXUG_DOWNLOAD_DIR` | Overrides the default per-user `Downloads` output root (overridden by `-o`). |
| `VXUG_SESSION_FILE` | Overrides the default automatic session cache path (overridden by `--session-cache`). |
| `VXUG_CHROME`, `CHROME`, `CHROME_PATH` | Explicit browser executable path checked before standard install locations and `PATH`. |
| `SOLVER_URL`, `FLARESOLVERR_URL` | FlareSolverr/Byparr v1 URL. Setting either enables FlareSolverr in `--cf-mode auto` (`--solver-url` > `SOLVER_URL` > `FLARESOLVERR_URL`). |

---

## Generated Files & Exit Codes

### Files Created by `vxug-scraper`

| File | Location | Purpose |
|---|---|---|
| `session.json` | Per-user cache dir | Automatic cross-run Cloudflare cookie + User-Agent cache (`0600` on Unix). |
| `.vxug-manifest.json` | Output dir | Crawl index, file metadata, and per-file download status/errors. |
| `.vxug-file-manifest.json` | Output dir | Manifest used when targeting a single direct file URL. |
| `.vxug-folder-manifest.json` | Output dir | Manifest produced by TUI recursive folder downloads (`D`). |
| `.vxug-selection.json` | Output dir | Manifest recording files downloaded selectively in the TUI (`d`). |
| `.vxug-tui.log` | Output dir | Background solver/crawler diagnostics captured while the TUI owns the terminal. |
| `<file>.part` / `<file>.part.meta` | Next to target file | In-progress partial download and its URL/ETag/size binding sidecar; removed on completion. |

### Exit Codes

- **`0`** — All requested checks, listings, or downloads succeeded (or were skipped because files already existed).
- **`1`** — Invalid arguments, unreachable live + archive target in `--check`, zero downloadable files found in a crawl, or one or more file downloads failed (completed files remain saved and failed entries are recorded in the manifest for retry).

---

## Windows & Linux Platform Notes

### Windows
- **Shell**: Works in PowerShell, Windows Terminal, and `cmd.exe`. Quote paths containing spaces (`"Malware Analysis"`, `"Papers/Windows/AMSI"`).
- **Browser auto-detection**: Checks `Program Files`, `Program Files (x86)`, `%LOCALAPPDATA%`, and `PATH` for Google Chrome, Microsoft Edge, Brave, and Chromium.
- **Installing `aria2c`**: `winget install aria2.aria2` or `scoop install aria2`, then ensure `aria2c.exe` is on `PATH`.
- **Safe filenames**: Reserved device names (`CON`, `NUL`, `AUX`, `COM1`–`COM9`, `LPT1`–`LPT9`), invalid characters (`<>:"/\|?*`), trailing dots/spaces, and >200-byte segments are sanitized automatically.
- **Antivirus / Windows Defender**: Downloading from `Builders` or `Samples` will trigger real-time AV alerts or quarantine files. Always use an isolated VM for malware-adjacent collections.

### Linux
- **Headless servers**: Install `xvfb` (`sudo apt install xvfb` or `sudo dnf install xorg-x11-server-Xvfb`) so headful Chromium works automatically without `DISPLAY`.
- **Read-only `$HOME` / containers**: Chromium's `XDG_CONFIG_HOME` and `XDG_CACHE_HOME` are automatically placed inside its profile directory so Crashpad starts cleanly even in restricted environments.
- **Installing `aria2c`**: `sudo apt install aria2` / `sudo pacman -S aria2` / `sudo dnf install aria2`.

---

## Troubleshooting

| Symptom | Fix |
|---|---|
| `Cloudflare managed/JS challenge` | Use `--cf-mode cookies`, `browser`, or `flaresolverr`. Raw `direct` requests cannot execute JavaScript. |
| `Cloudflare Waiting Room` | Increase `--solve-timeout` (for example, `300` or `600`), export a cookie from a browser that is already past the queue, or use FlareSolverr/Byparr. |
| Cookie stops working after a VPN change | `cf_clearance` is bound to IP + User-Agent. Re-export the cookie or re-run a solver. |
| `No cf_clearance cookie was returned` | The solver is still waiting in a queue or challenge. Increase `--solve-timeout`, use headful mode, or use FlareSolverr/Byparr. |
| `no Chrome/Chromium found` | Install Chrome, Chromium, Edge, or Brave, pass `--browser-path`, or use another mode. On Linux, install `xvfb` for headful mode without `DISPLAY`. |
| `samples.vx-underground.org` DNS error | Rewritten automatically by default. Live files are now served via Backblaze B2 presigned URLs. |
| Backblaze `401` / expired signature | The downloader refreshes the URL from the source directory page automatically. Re-run if the source page itself was temporarily unavailable. |
| `Error 1020 / Access denied` | Your IP is blocked. Use a residential proxy/VPN or `--cf-mode wayback`. |
| `HTTP 404` from Internet Archive | That file or page was never archived. Try a live mode instead. |
| `aria2c exited ... 403` | `aria2c` hit a Cloudflare challenge. Use `--engine http` (which can refresh cookies automatically) or supply fresh cookies. |
| `Invalid range header` from `aria2c` | Lower `-s`/`-x` (for example, `--aria-opts "-x 2 -s 1"`), or switch to `--engine http`. |
| `.part` restarts instead of resuming | The `.part.meta` URL, ETag, or size no longer matches; this prevents splicing two different files together. |
| `.aria2` resume reports "no URL sidecar" | External `.aria2` control files do not contain URLs. Start the download with this tool (which writes `.part.meta`) or use `--download-manifest`. |
| `--check` exits with status 1 | Neither live nor archived access succeeded. Review the stderr guidance, or run `--check --cf-mode wayback` to verify archive-only access. |
| `could not recognize the page layout` | The site layout may have changed. Open an issue with the URL and saved HTML; note that the `site` target uses the main LiveView UI while `papers` uses the static directory index. |

Diagnostics:

```bash
# Inspect the HTTP status, page title, and working archive snapshot
vxug-scraper papers --check --verbose

# Test whether the Internet Archive fallback can reach the target
vxug-scraper papers --check --cf-mode wayback

# Inspect the first few pages without downloading files
vxug-scraper papers --list --max-pages 5 --verbose
```

`--check` never downloads files; it only checks whether live access or the
archive fallback works and saves cookies when `--save-cookies` is set.

---

## Architecture (Modules)

| Module | Responsibility |
|---|---|
| `src/main.rs` | Binary entry point, option wiring, check/list/crawl/download/TUI dispatch |
| `src/cli.rs` | CLI definitions, target presets, alias and path resolution |
| `src/http.rs` | `wreq` client, TLS impersonation, cookie jar sync, challenge retry, rate limiting |
| `src/cf.rs` | Challenge classification, `auto` solver chain, FlareSolverr/Byparr, manual cookie entry |
| `src/browser.rs` | Minimal CDP client, Chromium/Edge launch, Xvfb management, cookie and HTML extraction |
| `src/cookies.rs` | Netscape/JSON cookie import, `Cookie` header generation, atomic jar export |
| `src/crawler.rs` | FancyIndex, LiveView, and generic HTML parsing, BFS crawling, scope, output layout |
| `src/download.rs` | HTTP and `aria2c` download engines, resume validation, magic-byte checks, archive fallback |
| `src/tui.rs` | Interactive `ratatui` terminal browser, metadata search, recursive folder download |
| `src/wayback.rs` | Internet Archive snapshot lookup and file download |
| `src/manifest.rs` | JSON manifest serialization and loading |
| `src/util.rs` | Cross-platform paths, segment sanitization, URL normalization, atomic file writes |

---

## Tests

```bash
cargo test
```

The test suite includes a local mock HTTP server and covers:

- imported cookie bypass and `cf_clearance` reuse;
- FlareSolverr JSON integration and download-time challenge refresh, including
  `--retries 1` and the `--solver-url=URL` syntax;
- HTTP resume with matching `.part.meta`, changed-remote `If-Range` restart,
  servers ignoring `Range`, source-code `text/plain` downloads, JSON error
  rejection, and HTML error rejection;
- host-only `Set-Cookie` persistence, cross-host cookie isolation, and
  `--save-cookies`;
- FancyIndex → manifest → download end-to-end flow and host-rewrite scoping;
- `aria2c` argument, cookie, and proxy forwarding plus `.aria2` resume using a
  mock `aria2c`;
- Chromium CDP challenge solving, headful Xvfb execution, and cookie extraction
  (skipped automatically if Chromium or Xvfb is not installed);
- whole-site root parsing: all LiveView collections, LiveView table-row file
  pages (Builders/Samples), `#` encoding in folder names (e.g., `C#`),
  `--extensions all` for real files only, and direct-file detection;
- treating solver HTML as a fallback when an HTTP retry can fetch the full
  Phoenix LiveView page;
- TUI browsing and downloading of non-document files such as `README.md`;
- TUI end-to-end tests under a real PTY: folder listing, metadata search,
  multi-select, download-selected-only, recursive folder `D`, nested subfolder
  downloads, and `.vxug-folder-manifest.json` generation;
- CLI `--check` (success and non-zero failure), `--list`, direct-file
  downloads, default platform Downloads directory, `--solver-url=URL`, and
  cross-run automatic session cache reuse and expiry refresh.

Platform verification:

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test

# Windows (PowerShell)
cargo check
cargo build --release
```

Live Internet Archive tests (network required):

```bash
cargo test --test wayback_live -- --ignored --test-threads=1
```

---

## Dependency Policy

Dependencies are pinned to releases current as of 2026-11-28:

- `wreq 6.0.0-rc.31` / `wreq-util 3.0.0-rc.14` (Chrome 149 TLS/HTTP2 emulation)
- `tokio 1.54.1`, `clap 4.6.10`, `scraper 0.29.0`, `serde 1.0.229`,
  `serde_json 1.0.154`, `regex 1.13.2`, `futures 0.3.34`, `indicatif 0.18.6`,
  `tokio-tungstenite 0.30.0`, `cookie 0.18.3`, `tempfile 3.27.0`, `url 2.5.9`,
  `anyhow 1.0.105`, `httpdate 1.0.3`, `percent-encoding 2.3.2`, `libc 0.2`,
  `ratatui 0.30.2`, `crossterm 0.29.0`, and `windows-sys 0.61.2` (Windows only)

`wreq` intentionally tracks the 6.0 release-candidate line because the stable
0.16 branch does not yet include the Chrome 149 TLS/HTTP2 profile. `Cargo.lock`
is committed for reproducible builds.

The original experimental prototype is preserved under `legacy/` for reference;
it is not compiled and does not handle Cloudflare.

---

Contributions are welcome. Original scraper and concept by **@5mukx**.
