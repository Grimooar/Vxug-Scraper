//! Interactive terminal browser.
//!
//! The TUI deliberately reuses the same Fetcher/Crawler/Downloader stack as the
//! non-interactive mode, so Cloudflare handling, proxies, cookies, resume and
//! archive fallback behave identically.

use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph, Wrap},
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use url::Url;

use crate::cf::CfMode;
use crate::crawler::{
    CrawlOptions, CrawlProgress, Crawler, Layout as OutputLayout, ParseOptions, RawFile,
    parse_page, relative_output_path,
};
use crate::download::{DownloadOptions, DownloadProgress, DownloadSummary, Downloader};
use crate::http::Fetcher;
use crate::manifest::{FileEntry, FileStatus, Manifest};
use crate::util::{extension_allowed, human_bytes, percent_decode_segment};
use crate::wayback::WaybackClient;

#[derive(Clone)]
pub struct TuiConfig {
    pub fetcher: Fetcher,
    pub wayback: WaybackClient,
    pub root_url: Url,
    pub output_dir: PathBuf,
    pub extensions: Vec<String>,
    pub host_rewrites: Vec<(String, String)>,
    pub rewrite_samples: bool,
    pub max_depth: usize,
    pub catalog_max_pages: usize,
    pub fallback_wayback: bool,
    pub download_options: DownloadOptions,
    pub catalog_path: PathBuf,
    pub selection_manifest: PathBuf,
    pub log_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Browse,
    Results,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Filter,
    Find,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Busy {
    Idle,
    Listing,
    Catalog,
    Downloading,
    Folder,
}

#[derive(Clone)]
enum Entry {
    Dir { url: Url, name: String },
    File(FileEntry),
}

impl Entry {
    fn name(&self) -> &str {
        match self {
            Self::Dir { name, .. } => name,
            Self::File(file) => &file.name,
        }
    }

    fn url(&self) -> &str {
        match self {
            Self::Dir { url, .. } => url.as_str(),
            Self::File(file) => &file.url,
        }
    }

    fn is_file(&self) -> bool {
        matches!(self, Self::File(_))
    }
}

enum Msg {
    Listing {
        requested: Url,
        dirs: Vec<Url>,
        files: Vec<FileEntry>,
        error: Option<String>,
    },
    Catalog {
        source: Url,
        files: Vec<FileEntry>,
        query: String,
        error: Option<String>,
    },
    Download {
        files: Vec<FileEntry>,
        summary: DownloadSummary,
        error: Option<String>,
    },
    FolderProgress {
        pages: usize,
        files: usize,
        current: String,
    },
    FolderPhase(String),
    FolderDownloadProgress {
        completed: usize,
        total: usize,
        failed: usize,
    },
    FolderDone {
        files: Vec<FileEntry>,
        summary: DownloadSummary,
        pages: usize,
        crawl_errors: Vec<String>,
        manifest: PathBuf,
        manifest_error: Option<String>,
    },
    FolderError(String),
}

struct App {
    cfg: TuiConfig,
    tx: mpsc::UnboundedSender<Msg>,
    root: Url,
    current: Url,
    history: Vec<Url>,
    listing: Vec<Entry>,
    listing_error: Option<String>,
    catalog: Option<Vec<FileEntry>>,
    known: HashMap<String, FileEntry>,
    selected: HashSet<String>,
    view: View,
    query: String,
    query_before: String,
    input: Option<InputMode>,
    input_buf: String,
    visible: Vec<Entry>,
    cursor: usize,
    list_state: ListState,
    busy: Busy,
    spinner: usize,
    status: String,
    should_quit: bool,
    show_help: bool,
    pending_folder: Option<Url>,
}

impl App {
    fn new(cfg: TuiConfig, tx: mpsc::UnboundedSender<Msg>) -> Self {
        let root = cfg.root_url.clone();
        let mut app = Self {
            cfg,
            tx,
            root: root.clone(),
            current: root,
            history: Vec::new(),
            listing: Vec::new(),
            listing_error: None,
            catalog: None,
            known: HashMap::new(),
            selected: HashSet::new(),
            view: View::Browse,
            query: String::new(),
            query_before: String::new(),
            input: None,
            input_buf: String::new(),
            visible: Vec::new(),
            cursor: 0,
            list_state: ListState::default(),
            busy: Busy::Idle,
            spinner: 0,
            status: String::new(),
            should_quit: false,
            show_help: false,
            pending_folder: None,
        };
        if let Some(files) = app.load_catalog_file() {
            app.catalog = Some(files.clone());
            for file in &files {
                app.known.insert(file.url.clone(), file.clone());
            }
            app.status = format!(
                "Loaded indexed catalog: {} files. Press f to search, d to download selected.",
                files.len()
            );
        } else {
            app.status = "Loading collection...".into();
        }
        app.load_dir(app.current.clone());
        app
    }

    fn load_catalog_file(&self) -> Option<Vec<FileEntry>> {
        let manifest = Manifest::load(&self.cfg.catalog_path).ok()?;
        if manifest.files.is_empty() {
            None
        } else {
            Some(manifest.files)
        }
    }

    fn load_dir(&mut self, url: Url) {
        if self.busy != Busy::Idle {
            self.status =
                "A task is already running; wait for it to finish or press q to quit".into();
            return;
        }
        self.current = url.clone();
        self.busy = Busy::Listing;
        self.status = format!("Loading {url}");
        self.listing.clear();
        self.listing_error = None;
        self.refresh_visible();
        let fetcher = self.cfg.fetcher.clone();
        let wayback = self.cfg.wayback.clone();
        let fallback_wayback = self.cfg.fallback_wayback;
        let tx = self.tx.clone();
        let root = self.root.clone();
        // Browsing shows every real file type. `--extensions` still controls
        // recursive folder downloads (`D`) and remains the safety filter for
        // bulk operations; selected single files (`d`) are always allowed.
        let parse_options = ParseOptions {
            extensions: Vec::new(),
            host_rewrites: self.cfg.host_rewrites.clone(),
            rewrite_samples: self.cfg.rewrite_samples,
        };
        tokio::spawn(async move {
            let result = async {
                let (html, mut base_url) = if fetcher.mode() == CfMode::Wayback {
                    let page = wayback.fetch_page(url.as_str()).await?;
                    // Archived links are rewritten to original site URLs.
                    (page.html, url.clone())
                } else {
                    match fetcher.fetch(url.as_str()).await {
                        Ok(page) => {
                            let base = Url::parse(&page.final_url).unwrap_or_else(|_| url.clone());
                            (page.html, base)
                        }
                        Err(error) if fallback_wayback => {
                            let page = wayback.fetch_page(url.as_str()).await.map_err(|archive| {
                                anyhow!("live fetch failed ({error:#}); archive failed ({archive:#})")
                            })?;
                            (page.html, url.clone())
                        }
                        Err(error) => return Err(error),
                    }
                };
                let mut parsed = parse_page(&html, &base_url, &parse_options);
                // A browser solver can hand back the Phoenix LiveView shell
                // before its collection/file tree is rendered, and a newly
                // solved cookie can take a moment to become effective. Retry
                // once over HTTP before showing an empty folder.
                if parsed.directories.is_empty()
                    && parsed.files.is_empty()
                    && fetcher.mode() != CfMode::Wayback
                {
                    tokio::time::sleep(Duration::from_millis(750)).await;
                    if let Ok(page) = fetcher.fetch(url.as_str()).await {
                        let retry_base =
                            Url::parse(&page.final_url).unwrap_or_else(|_| url.clone());
                        let retry_parsed = parse_page(&page.html, &retry_base, &parse_options);
                        if !retry_parsed.directories.is_empty() || !retry_parsed.files.is_empty() {
                            base_url = retry_base;
                            parsed = retry_parsed;
                        }
                    }
                }
                let mut dirs: Vec<Url> = parsed
                    .directories
                    .into_iter()
                    .filter(|dir| is_direct_child(&base_url, dir))
                    .collect();
                dirs.sort_by_key(|dir| directory_name(dir).to_ascii_lowercase());
                dirs.dedup_by(|a, b| a.as_str() == b.as_str());
                let files = parsed
                    .files
                    .into_iter()
                    .filter_map(|file| file_entry(&root, &base_url, file, &parse_options.extensions))
                    .collect();
                Ok::<_, anyhow::Error>((base_url, dirs, files))
            }
            .await;
            let message = match result {
                Ok((_base_url, dirs, files)) => Msg::Listing {
                    requested: url,
                    dirs,
                    files,
                    error: None,
                },
                Err(error) => Msg::Listing {
                    requested: url,
                    dirs: Vec::new(),
                    files: Vec::new(),
                    error: Some(format!("{error:#}")),
                },
            };
            let _ = tx.send(message);
        });
    }

    fn refresh_visible(&mut self) {
        let query = self.query.to_ascii_lowercase();
        let mut visible = Vec::new();
        match self.view {
            View::Browse => {
                for entry in &self.listing {
                    let matches = query.is_empty()
                        || entry.name().to_ascii_lowercase().contains(&query)
                        || entry.url().to_ascii_lowercase().contains(&query);
                    if matches {
                        visible.push(entry.clone());
                    }
                }
            }
            View::Results => {
                if let Some(catalog) = &self.catalog {
                    for file in catalog {
                        let matches = query.is_empty()
                            || file.name.to_ascii_lowercase().contains(&query)
                            || file.path.to_ascii_lowercase().contains(&query)
                            || file.url.to_ascii_lowercase().contains(&query);
                        if matches {
                            visible.push(Entry::File(file.clone()));
                        }
                    }
                }
            }
        }
        self.visible = visible;
        if self.visible.is_empty() {
            self.cursor = 0;
            self.list_state.select(None);
        } else {
            self.cursor = self.cursor.min(self.visible.len() - 1);
            self.list_state.select(Some(self.cursor));
        }
    }

    fn move_cursor(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let next = self.cursor as isize + delta;
        self.cursor = next.clamp(0, self.visible.len() as isize - 1) as usize;
        self.list_state.select(Some(self.cursor));
    }

    fn open_selected(&mut self) {
        let Some(entry) = self.visible.get(self.cursor).cloned() else {
            return;
        };
        match entry {
            Entry::Dir { url, .. } => {
                if self.busy != Busy::Idle {
                    self.status =
                        "A task is already running; wait for it to finish or press q to quit"
                            .into();
                    return;
                }
                if self.current != url {
                    self.history.push(self.current.clone());
                }
                self.load_dir(url);
                self.view = View::Browse;
            }
            Entry::File(file) => self.toggle(file.url),
        }
    }

    fn go_parent(&mut self) {
        if self.view == View::Results {
            self.view = View::Browse;
            self.query.clear();
            self.refresh_visible();
            return;
        }
        if self.busy != Busy::Idle {
            self.status =
                "A task is already running; wait for it to finish or press q to quit".into();
            return;
        }
        if let Some(parent) = self.history.pop() {
            self.load_dir(parent);
            return;
        }
        let current_path = self.current.path().trim_end_matches('/');
        if current_path == self.root.path().trim_end_matches('/') {
            return;
        }
        let Some(parent_path) = current_path.rsplit_once('/').map(|(parent, _)| parent) else {
            return;
        };
        let mut parent = self.root.clone();
        parent.set_path(if parent_path.is_empty() {
            "/"
        } else {
            parent_path
        });
        parent.set_query(None);
        self.load_dir(parent);
    }

    fn toggle(&mut self, url: String) {
        if self.selected.contains(&url) {
            self.selected.remove(&url);
        } else {
            self.selected.insert(url);
        }
    }

    fn select_all_visible(&mut self) {
        for entry in &self.visible {
            if entry.is_file() {
                self.selected.insert(entry.url().to_string());
            }
        }
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
    }

    fn selected_files(&self) -> Vec<FileEntry> {
        let mut files: Vec<FileEntry> = self
            .selected
            .iter()
            .filter_map(|url| self.known.get(url).cloned())
            .collect();
        if files.is_empty()
            && let Some(entry) = self.visible.get(self.cursor)
            && let Entry::File(file) = entry
        {
            files.push(file.clone());
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files
    }

    fn download_selected(&mut self) {
        if self.busy != Busy::Idle {
            self.status = "A task is already running".into();
            return;
        }
        let mut files = self.selected_files();
        if files.is_empty() {
            self.status = "Select one or more files first (Space)".into();
            return;
        }
        for file in &mut files {
            file.status = FileStatus::Pending;
            file.error = None;
        }
        let count = files.len();
        self.busy = Busy::Downloading;
        self.status = format!("Downloading {count} selected file(s)...");
        let fetcher = self.cfg.fetcher.clone();
        let wayback = self.cfg.wayback.clone();
        let options = self.cfg.download_options.clone();
        let tx = self.tx.clone();
        let root = self.root.clone();
        let manifest_path = self.cfg.selection_manifest.clone();
        tokio::spawn(async move {
            let downloader = Downloader::new(fetcher, wayback, options);
            let (files, summary) = downloader.download_all(files).await;
            let error = Manifest::new(root.as_str(), files.clone())
                .save(&manifest_path)
                .err()
                .map(|error| format!("{error:#}"));
            let _ = tx.send(Msg::Download {
                files,
                summary,
                error,
            });
        });
    }

    fn start_find(&mut self) {
        self.query_before = self.query.clone();
        self.input_buf = self.query.clone();
        self.input = Some(InputMode::Find);
    }

    fn apply_find(&mut self) {
        self.query = self.input_buf.clone();
        self.input = None;
        if self.catalog.is_some() {
            self.view = View::Results;
            self.cursor = 0;
            self.refresh_visible();
            self.status = format!("{} matching file(s) in indexed catalog", self.visible.len());
        } else {
            self.start_catalog();
        }
    }

    fn start_catalog(&mut self) {
        if self.busy != Busy::Idle {
            self.status = "A task is already running".into();
            return;
        }
        let source = self.current.clone();
        let max_pages = self.cfg.catalog_max_pages;
        self.busy = Busy::Catalog;
        self.status = if max_pages == 0 {
            format!("Indexing metadata from {source} (unlimited pages)...")
        } else {
            format!("Indexing metadata from {source} (up to {max_pages} pages)...")
        };
        let fetcher = self.cfg.fetcher.clone();
        let wayback = self.cfg.wayback.clone();
        let tx = self.tx.clone();
        let query = self.query.clone();
        let options = CrawlOptions {
            start_url: source.clone(),
            output_dir: self.cfg.output_dir.clone(),
            // Search indexes every file; the user chooses what to download.
            extensions: Vec::new(),
            host_rewrites: self.cfg.host_rewrites.clone(),
            rewrite_samples: self.cfg.rewrite_samples,
            max_depth: self.cfg.max_depth,
            max_pages,
            include: None,
            exclude: None,
            layout: OutputLayout::Auto,
            fallback_wayback: self.cfg.fallback_wayback,
            verbose: false,
            quiet: true,
        };
        tokio::spawn(async move {
            let result = async {
                let mut crawler = Crawler::new(Some(fetcher), wayback, options)?;
                crawler.run().await
            }
            .await;
            let message = match result {
                Ok(result) => Msg::Catalog {
                    source,
                    files: result.files,
                    query,
                    error: None,
                },
                Err(error) => Msg::Catalog {
                    source,
                    files: Vec::new(),
                    query,
                    error: Some(format!("{error:#}")),
                },
            };
            let _ = tx.send(message);
        });
    }

    fn save_catalog_to_disk(&mut self) {
        let Some(files) = &self.catalog else {
            self.status = "No catalog to save (press f to index first)".into();
            return;
        };
        let manifest = Manifest::new(self.root.as_str(), files.clone());
        match manifest.save(&self.cfg.catalog_path) {
            Ok(()) => {
                self.status = format!(
                    "Saved {} indexed files to {}",
                    files.len(),
                    self.cfg.catalog_path.display()
                );
            }
            Err(error) => self.status = format!("Could not save catalog: {error:#}"),
        }
    }

    fn request_folder_download(&mut self) {
        if self.busy != Busy::Idle {
            self.status = "A task is already running".into();
            return;
        }
        self.pending_folder = Some(self.current.clone());
    }

    fn start_folder_download(&mut self, source: Url) {
        if self.busy != Busy::Idle {
            self.status = "A task is already running".into();
            return;
        }
        self.busy = Busy::Folder;
        self.status = format!("Indexing folder recursively: {source}");
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let manifest_path = cfg.output_dir.join(".vxug-folder-manifest.json");
        tokio::spawn(async move {
            let options = CrawlOptions {
                start_url: source.clone(),
                output_dir: cfg.output_dir.clone(),
                extensions: cfg.extensions.clone(),
                host_rewrites: cfg.host_rewrites.clone(),
                rewrite_samples: cfg.rewrite_samples,
                max_depth: cfg.max_depth,
                max_pages: cfg.catalog_max_pages,
                include: None,
                exclude: None,
                layout: OutputLayout::Auto,
                fallback_wayback: cfg.fallback_wayback,
                verbose: false,
                quiet: true,
            };
            let progress_tx = tx.clone();
            let mut crawler =
                match Crawler::new(Some(cfg.fetcher.clone()), cfg.wayback.clone(), options) {
                    Ok(crawler) => crawler.with_progress(move |progress: CrawlProgress| {
                        let _ = progress_tx.send(Msg::FolderProgress {
                            pages: progress.pages,
                            files: progress.files,
                            current: progress.current.to_string(),
                        });
                    }),
                    Err(error) => {
                        let _ = tx.send(Msg::FolderError(format!("{error:#}")));
                        return;
                    }
                };
            let result = match crawler.run().await {
                Ok(result) => result,
                Err(error) => {
                    let _ = tx.send(Msg::FolderError(format!("{error:#}")));
                    return;
                }
            };
            if result.files.is_empty() {
                let _ = tx.send(Msg::FolderError(format!(
                    "No matching files were found under {source}. Check --extensions."
                )));
                return;
            }
            let total = result.files.len();
            let _ = tx.send(Msg::FolderPhase(format!(
                "Indexed {total} file(s) and {} page(s); downloading...",
                result.pages
            )));
            let download_progress = tx.clone();
            let downloader = Downloader::new(
                cfg.fetcher.clone(),
                cfg.wayback.clone(),
                cfg.download_options.clone(),
            )
            .with_progress(move |progress: DownloadProgress| {
                let _ = download_progress.send(Msg::FolderDownloadProgress {
                    completed: progress.completed,
                    total: progress.total,
                    failed: progress.failed,
                });
            });
            let (files, summary) = downloader.download_all(result.files).await;
            let mut manifest = Manifest::new(source.as_str(), files.clone());
            manifest.pages_crawled = result.pages;
            manifest.errors = result.errors.clone();
            let manifest_error = manifest
                .save(&manifest_path)
                .err()
                .map(|error| format!("{error:#}"));
            let _ = tx.send(Msg::FolderDone {
                files,
                summary,
                pages: result.pages,
                crawl_errors: result.errors,
                manifest: manifest_path,
                manifest_error,
            });
        });
    }

    fn load_catalog_from_disk(&mut self) {
        match self.load_catalog_file() {
            Some(files) => {
                for file in &files {
                    self.known.insert(file.url.clone(), file.clone());
                }
                self.catalog = Some(files.clone());
                self.view = View::Results;
                self.query.clear();
                self.cursor = 0;
                self.refresh_visible();
                self.status = format!("Loaded {} indexed files", files.len());
            }
            None => {
                self.status = format!(
                    "No indexed catalog at {} (press f to index metadata)",
                    self.cfg.catalog_path.display()
                );
            }
        }
    }

    fn handle_msg(&mut self, message: Msg) {
        match message {
            Msg::Listing {
                requested,
                dirs,
                files,
                error,
            } => {
                if requested != self.current {
                    return;
                }
                self.busy = Busy::Idle;
                if let Some(error) = error {
                    self.status = format!("Listing failed: {error}");
                    self.listing_error = Some(error);
                    self.refresh_visible();
                    return;
                }
                self.listing_error = None;
                for file in &files {
                    self.known.insert(file.url.clone(), file.clone());
                }
                self.listing = dirs
                    .into_iter()
                    .map(|url| Entry::Dir {
                        name: directory_name(&url),
                        url,
                    })
                    .collect();
                self.listing.extend(files.into_iter().map(Entry::File));
                self.cursor = 0;
                self.refresh_visible();
                self.status = format!(
                    "{} folders, {} files",
                    self.listing.iter().filter(|entry| !entry.is_file()).count(),
                    self.listing.iter().filter(|entry| entry.is_file()).count()
                );
            }
            Msg::Catalog {
                source,
                files,
                query,
                error,
            } => {
                self.busy = Busy::Idle;
                if let Some(error) = error {
                    self.status = format!("Metadata crawl failed: {error}");
                    return;
                }
                for file in &files {
                    self.known.insert(file.url.clone(), file.clone());
                }
                self.catalog = Some(files);
                self.query = query;
                self.view = View::Results;
                self.cursor = 0;
                self.refresh_visible();
                self.status = format!(
                    "{} matching file(s) from {source}; select with Space, download with d",
                    self.visible.len()
                );
            }
            Msg::Download {
                files,
                summary,
                error,
            } => {
                self.busy = Busy::Idle;
                for file in &files {
                    self.known.insert(file.url.clone(), file.clone());
                    if let Some(catalog) = &mut self.catalog
                        && let Some(existing) =
                            catalog.iter_mut().find(|entry| entry.url == file.url)
                    {
                        *existing = file.clone();
                    }
                    for entry in &mut self.listing {
                        if let Entry::File(existing) = entry
                            && existing.url == file.url
                        {
                            *existing = file.clone();
                        }
                    }
                }
                self.refresh_visible();
                self.status = format!(
                    "Download complete: {} ok, {} archived, {} skipped, {} failed{}",
                    summary.downloaded,
                    summary.archived,
                    summary.skipped,
                    summary.failed,
                    error
                        .map(|error| format!(" (manifest: {error})"))
                        .unwrap_or_default()
                );
            }
            Msg::FolderProgress {
                pages,
                files,
                current,
            } => {
                self.busy = Busy::Folder;
                self.status =
                    format!("Indexing metadata: {pages} page(s), {files} file(s) — {current}");
            }
            Msg::FolderPhase(text) => {
                self.busy = Busy::Folder;
                self.status = text;
            }
            Msg::FolderDownloadProgress {
                completed,
                total,
                failed,
            } => {
                self.busy = Busy::Folder;
                self.status = format!("Downloading folder: {completed}/{total} ({failed} failed)");
            }
            Msg::FolderDone {
                files,
                summary,
                pages,
                crawl_errors,
                manifest,
                manifest_error,
            } => {
                self.busy = Busy::Idle;
                for file in &files {
                    self.known.insert(file.url.clone(), file.clone());
                    for entry in &mut self.listing {
                        if let Entry::File(existing) = entry
                            && existing.url == file.url
                        {
                            *existing = file.clone();
                        }
                    }
                }
                self.catalog = Some(files);
                self.refresh_visible();
                self.status = format!(
                    "Folder complete: {} pages, {} ok ({} archived), {} skipped, {} failed. Manifest: {}{}{}",
                    pages,
                    summary.downloaded,
                    summary.archived,
                    summary.skipped,
                    summary.failed,
                    manifest.display(),
                    manifest_error
                        .map(|error| format!(" (save error: {error})"))
                        .unwrap_or_default(),
                    if crawl_errors.is_empty() {
                        String::new()
                    } else {
                        format!("; {} crawl error(s)", crawl_errors.len())
                    }
                );
            }
            Msg::FolderError(error) => {
                self.busy = Busy::Idle;
                self.status = format!("Folder download failed: {error}");
            }
        }
    }

    fn handle_event(&mut self, event: Event) {
        let Event::Key(key) = event else {
            return;
        };
        if key.kind != KeyEventKind::Press {
            return;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.should_quit = true;
            return;
        }
        if self.show_help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Char('?')) {
                self.show_help = false;
            }
            return;
        }
        if self.input.is_some() {
            self.handle_input_key(key);
            return;
        }
        if let Some(source) = self.pending_folder.clone() {
            match key.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.pending_folder = None;
                    self.start_folder_download(source);
                }
                KeyCode::Esc
                | KeyCode::Char('n')
                | KeyCode::Char('N')
                | KeyCode::Char('q')
                | KeyCode::Char('Q') => {
                    self.pending_folder = None;
                    self.status = "Folder download canceled".into();
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') => self.should_quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-10),
            KeyCode::PageDown => self.move_cursor(10),
            KeyCode::Home | KeyCode::Char('g') => {
                if !self.visible.is_empty() {
                    self.cursor = 0;
                    self.list_state.select(Some(0));
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if !self.visible.is_empty() {
                    self.cursor = self.visible.len() - 1;
                    self.list_state.select(Some(self.cursor));
                }
            }
            KeyCode::Enter => self.open_selected(),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(Entry::Dir { url, .. }) = self.visible.get(self.cursor).cloned() {
                    if self.busy != Busy::Idle {
                        self.status =
                            "A task is already running; wait for it to finish or press q to quit"
                                .into();
                    } else {
                        if self.current != url {
                            self.history.push(self.current.clone());
                        }
                        self.load_dir(url);
                    }
                }
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') => self.go_parent(),
            KeyCode::Char(' ')
                if let Some(entry) = self.visible.get(self.cursor)
                    && entry.is_file() =>
            {
                let url = entry.url().to_string();
                self.toggle(url);
            }
            KeyCode::Char('a') => self.select_all_visible(),
            KeyCode::Char('n') => self.clear_selection(),
            KeyCode::Char('d') => self.download_selected(),
            KeyCode::Char('D') => self.request_folder_download(),
            KeyCode::Char('/') => {
                self.query_before = self.query.clone();
                self.input_buf = self.query.clone();
                self.input = Some(InputMode::Filter);
            }
            KeyCode::Char('f') => self.start_find(),
            KeyCode::Char('L') => self.load_catalog_from_disk(),
            KeyCode::Char('S') => self.save_catalog_to_disk(),
            KeyCode::Char('r') => {
                if self.view == View::Results {
                    self.start_catalog();
                } else {
                    self.load_dir(self.current.clone());
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Esc if self.view == View::Results => {
                self.view = View::Browse;
                self.query.clear();
                self.refresh_visible();
                self.status = "Back to browsing".into();
            }
            KeyCode::Esc => {}
            _ => {}
        }
    }

    fn handle_input_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                let mode = self.input;
                self.input = None;
                if mode == Some(InputMode::Filter) {
                    self.query = self.query_before.clone();
                    self.refresh_visible();
                }
            }
            KeyCode::Enter => match self.input {
                Some(InputMode::Filter) => {
                    self.input = None;
                    self.status = if self.query.is_empty() {
                        "Filter cleared".into()
                    } else {
                        format!("Filter: {}", self.query)
                    };
                }
                Some(InputMode::Find) => self.apply_find(),
                None => {}
            },
            KeyCode::Backspace => {
                self.input_buf.pop();
                if self.input == Some(InputMode::Filter) {
                    self.query = self.input_buf.clone();
                    self.cursor = 0;
                    self.refresh_visible();
                }
            }
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input_buf.push(c);
                if self.input == Some(InputMode::Filter) {
                    self.query = self.input_buf.clone();
                    self.cursor = 0;
                    self.refresh_visible();
                }
            }
            _ => {}
        }
    }

    fn tick(&mut self) {
        self.spinner = self.spinner.wrapping_add(1);
    }

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let chunks = Layout::vertical([
            Constraint::Length(4),
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(4),
            Constraint::Length(1),
        ])
        .split(area);
        self.draw_header(frame, chunks[0]);
        self.draw_breadcrumb(frame, chunks[1]);
        self.draw_list(frame, chunks[2]);
        self.draw_status(frame, chunks[3]);
        self.draw_help_bar(frame, chunks[4]);
        if self.show_help {
            self.draw_help_overlay(frame, area);
        }
        if self.pending_folder.is_some() {
            self.draw_folder_confirm(frame, area);
        }
    }

    fn spinner_text(&self) -> &'static str {
        const FRAMES: &[&str] = &["|", "/", "-", "\\"];
        if self.busy == Busy::Idle {
            ""
        } else {
            FRAMES[self.spinner % FRAMES.len()]
        }
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let busy = match self.busy {
            Busy::Idle => "",
            Busy::Listing => "loading",
            Busy::Catalog => "indexing metadata",
            Busy::Downloading => "downloading",
            Busy::Folder => "folder task",
        };
        let title = Line::from(vec![
            Span::styled(
                " VXUG Collection Browser ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "  selected: {}  {} {}",
                    self.selected.len(),
                    busy,
                    self.spinner_text()
                ),
                Style::default().fg(Color::Yellow),
            ),
        ]);
        let url = Line::from(vec![
            Span::styled(" root: ", Style::default().fg(Color::DarkGray)),
            Span::raw(self.root.as_str()),
        ]);
        let view = Line::from(vec![
            Span::styled(" view: ", Style::default().fg(Color::DarkGray)),
            Span::raw(match self.view {
                View::Browse => "browse",
                View::Results => "search results",
            }),
            Span::styled("   output: ", Style::default().fg(Color::DarkGray)),
            Span::raw(self.cfg.output_dir.display().to_string()),
        ]);
        let block = Block::bordered().title(title);
        let paragraph = Paragraph::new(vec![url, view]).block(block);
        frame.render_widget(paragraph, area);
    }

    fn draw_breadcrumb(&self, frame: &mut Frame, area: Rect) {
        let root_path = self.root.path().trim_end_matches('/');
        let current_path = self.current.path().trim_end_matches('/');
        let tail = current_path.strip_prefix(root_path).unwrap_or(current_path);
        let mut line = vec![
            Span::styled(" /", Style::default().fg(Color::DarkGray)),
            Span::raw(last_path_segment(&self.root)),
        ];
        for segment in tail.split('/').filter(|segment| !segment.is_empty()) {
            line.push(Span::styled(" / ", Style::default().fg(Color::DarkGray)));
            line.push(Span::raw(percent_decode_segment(segment)));
        }
        if self.view == View::Results {
            line.push(Span::styled(
                "   [search results]",
                Style::default().fg(Color::Yellow),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(line)), area);
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect) {
        let title = match self.view {
            View::Browse => format!(
                "{} folders, {} files",
                self.visible.iter().filter(|entry| !entry.is_file()).count(),
                self.visible.iter().filter(|entry| entry.is_file()).count()
            ),
            View::Results => format!("{} result(s)", self.visible.len()),
        };
        let block = Block::bordered().title(title);
        if self.visible.is_empty() {
            if let Some(error) = &self.listing_error {
                let lower = error.to_ascii_lowercase();
                let hint = if lower.contains("cloudflare")
                    || lower.contains("challenge")
                    || lower.contains("waiting room")
                    || lower.contains("403")
                {
                    "This is Cloudflare protection, not an empty folder.\n\
                     Use --cf-mode cookies, browser, or flaresolverr, or --cf-mode wayback."
                } else {
                    "Press r to retry, or f to search metadata."
                };
                let text = vec![
                    Line::from(Span::styled(
                        "Could not load this folder",
                        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(error.clone()),
                    Line::from(""),
                    Line::from(hint),
                ];
                frame.render_widget(
                    Paragraph::new(text)
                        .block(block)
                        .wrap(Wrap { trim: true })
                        .alignment(Alignment::Center),
                    area,
                );
                return;
            }
            let message = if self.busy != Busy::Idle {
                format!("{} Loading...", self.spinner_text())
            } else {
                "No entries. Press / to filter or f to search metadata.".to_string()
            };
            frame.render_widget(
                Paragraph::new(message)
                    .block(block)
                    .alignment(Alignment::Center),
                area,
            );
            return;
        }
        let items: Vec<ListItem> = self
            .visible
            .iter()
            .map(|entry| {
                let selected = self.selected.contains(entry.url());
                match entry {
                    Entry::Dir { name, .. } => ListItem::new(Line::from(vec![
                        Span::styled("  >  ", Style::default().fg(Color::Cyan)),
                        Span::styled(
                            format!("{name}/"),
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ])),
                    Entry::File(file) => {
                        let (mark, color) = if selected {
                            ("[x]", Color::Green)
                        } else {
                            ("[ ]", Color::Reset)
                        };
                        let status = match file.status {
                            FileStatus::Done => " ok",
                            FileStatus::Archived => " archive",
                            FileStatus::Failed => " failed",
                            FileStatus::Skipped => " skip",
                            FileStatus::Pending => "",
                        };
                        let size = file.size.map(human_bytes).unwrap_or_else(|| "-".into());
                        ListItem::new(Line::from(vec![
                            Span::styled(format!("  {mark} "), Style::default().fg(color)),
                            Span::styled(
                                format!("{size:>10}  "),
                                Style::default().fg(Color::DarkGray),
                            ),
                            Span::raw(file.name.clone()),
                            Span::styled(status, Style::default().fg(Color::DarkGray)),
                        ]))
                    }
                }
            })
            .collect();
        let list = List::new(items)
            .block(block)
            .highlight_style(
                Style::default()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol(">> ");
        frame.render_stateful_widget(list, area, &mut self.list_state);
    }

    fn draw_status(&self, frame: &mut Frame, area: Rect) {
        let (title, style) = if let Some(mode) = self.input {
            (
                match mode {
                    InputMode::Filter => "Filter (Enter apply, Esc cancel)",
                    InputMode::Find => "Search collection (Enter index/search, Esc cancel)",
                },
                Style::default().fg(Color::Yellow),
            )
        } else {
            ("Status", Style::default().fg(Color::DarkGray))
        };
        let block = Block::bordered().title(Span::styled(title, style));
        let text = if self.input.is_some() {
            vec![Line::from(vec![
                Span::styled("> ", Style::default().fg(Color::Yellow)),
                Span::raw(self.input_buf.clone()),
                Span::styled("█", Style::default().fg(Color::Yellow)),
            ])]
        } else {
            vec![
                Line::from(self.status.clone()),
                Line::from(vec![
                    Span::styled("catalog: ", Style::default().fg(Color::DarkGray)),
                    Span::raw(self.cfg.catalog_path.display().to_string()),
                ]),
            ]
        };
        frame.render_widget(
            Paragraph::new(text).block(block).wrap(Wrap { trim: true }),
            area,
        );
    }

    fn draw_help_bar(&self, frame: &mut Frame, area: Rect) {
        let line = Line::from(vec![
            Span::styled(" ↑↓/jk", Style::default().fg(Color::Cyan)),
            Span::raw(" move  "),
            Span::styled("Enter", Style::default().fg(Color::Cyan)),
            Span::raw(" open/toggle  "),
            Span::styled("Space", Style::default().fg(Color::Cyan)),
            Span::raw(" select  "),
            Span::styled("/", Style::default().fg(Color::Cyan)),
            Span::raw(" filter  "),
            Span::styled("f", Style::default().fg(Color::Cyan)),
            Span::raw(" search  "),
            Span::styled("d", Style::default().fg(Color::Cyan)),
            Span::raw(" download  "),
            Span::styled("D", Style::default().fg(Color::Cyan)),
            Span::raw(" folder  "),
            Span::styled("a/n", Style::default().fg(Color::Cyan)),
            Span::raw(" select/clear  "),
            Span::styled("?", Style::default().fg(Color::Cyan)),
            Span::raw(" help  "),
            Span::styled("q", Style::default().fg(Color::Cyan)),
            Span::raw(" quit"),
        ]);
        frame.render_widget(Paragraph::new(line), area);
    }

    fn draw_help_overlay(&self, frame: &mut Frame, area: Rect) {
        let width = area.width.min(82);
        let height = area.height.min(23);
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, popup);
        let text = vec![
            Line::from(Span::styled(
                "VXUG Collection Browser - keys",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from("Up/Down or j/k     move selection"),
            Line::from("Enter/Right/l      open a folder (files: toggle selection)"),
            Line::from("Left/h/Backspace   go to parent folder"),
            Line::from("Space              toggle selected file"),
            Line::from("a / n              select all visible / clear selection"),
            Line::from("d                  download selected files (or highlighted file)"),
            Line::from("D                  download current folder + all subfolders"),
            Line::from("/                  filter current listing or results"),
            Line::from("f                  search indexed metadata; builds index if needed"),
            Line::from("L / S              load / save the search-index manifest"),
            Line::from("r                  refresh listing / re-index search source"),
            Line::from("Esc                leave results, cancel input"),
            Line::from("q or Ctrl-C        quit"),
            Line::from(""),
            Line::from("Downloads only touch selected files (or the highlighted file)."),
            Line::from("D indexes this folder and every subfolder, then downloads matches."),
            Line::from("A metadata crawl saves nothing except the selection manifest."),
            Line::from("Malware collections: use an isolated VM. Never execute samples."),
        ];
        let paragraph = Paragraph::new(text)
            .block(Block::bordered().title(" Help "))
            .wrap(Wrap { trim: false });
        frame.render_widget(paragraph, popup);
    }

    fn draw_folder_confirm(&self, frame: &mut Frame, area: Rect) {
        let source = self
            .pending_folder
            .as_ref()
            .map(|url| url.as_str())
            .unwrap_or("");
        let extensions = if self.cfg.extensions.is_empty() {
            "all files".to_string()
        } else {
            self.cfg
                .extensions
                .iter()
                .map(|extension| format!(".{extension}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let max_pages = if self.cfg.catalog_max_pages == 0 {
            "unlimited".to_string()
        } else {
            self.cfg.catalog_max_pages.to_string()
        };
        let width = area.width.saturating_sub(6).min(100);
        let height = 12.min(area.height);
        let popup = Rect {
            x: area.x + (area.width.saturating_sub(width)) / 2,
            y: area.y + (area.height.saturating_sub(height)) / 2,
            width,
            height,
        };
        frame.render_widget(Clear, popup);
        let text = vec![
            Line::from(Span::styled(
                "Download this folder and every subfolder?",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Source: ", Style::default().fg(Color::DarkGray)),
                Span::raw(source),
            ]),
            Line::from(vec![
                Span::styled("Metadata pages: ", Style::default().fg(Color::DarkGray)),
                Span::raw(max_pages),
                Span::styled("   Max depth: ", Style::default().fg(Color::DarkGray)),
                Span::raw(self.cfg.max_depth.to_string()),
            ]),
            Line::from(vec![
                Span::styled("Files: ", Style::default().fg(Color::DarkGray)),
                Span::raw(extensions),
            ]),
            Line::from(vec![
                Span::styled("Output: ", Style::default().fg(Color::DarkGray)),
                Span::raw(self.cfg.output_dir.display().to_string()),
            ]),
            Line::from(""),
            Line::from("This indexes recursively, then downloads every matching file."),
            Line::from(Span::styled(
                "Malware collections: use an isolated VM. Never execute samples.",
                Style::default().fg(Color::Red),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Enter/y", Style::default().fg(Color::Green)),
                Span::raw(" start    "),
                Span::styled("Esc/n", Style::default().fg(Color::Red)),
                Span::raw(" cancel"),
            ]),
        ];
        let paragraph = Paragraph::new(text)
            .block(Block::bordered().title(" Recursive folder download "))
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }
}

fn last_path_segment(url: &Url) -> String {
    url.path_segments()
        .and_then(|segments| segments.rev().find(|segment| !segment.is_empty()))
        .map(percent_decode_segment)
        .unwrap_or_default()
}

fn directory_name(url: &Url) -> String {
    let name = last_path_segment(url);
    if name.is_empty() {
        url.path().to_string()
    } else {
        name
    }
}

fn is_direct_child(base: &Url, child: &Url) -> bool {
    let base_host = base
        .host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let child_host = child
        .host_str()
        .unwrap_or("")
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    if base_host != child_host {
        return false;
    }
    let base_path = base.path().trim_end_matches('/');
    let child_path = child.path().trim_end_matches('/');
    if child_path == base_path {
        return false;
    }
    let prefix = if base_path.is_empty() {
        "/".to_string()
    } else {
        format!("{base_path}/")
    };
    let Some(rest) = child_path.strip_prefix(&prefix) else {
        return false;
    };
    !rest.is_empty() && !rest.contains('/')
}

fn file_entry(
    root: &Url,
    base_url: &Url,
    file: RawFile,
    extensions: &[String],
) -> Option<FileEntry> {
    let name = if file.name.trim().is_empty() {
        let last = last_path_segment(&file.url);
        if last.is_empty() {
            "download.bin".to_string()
        } else {
            last
        }
    } else {
        file.name
    };
    if !extensions.is_empty()
        && !extension_allowed(&name, extensions)
        && !extension_allowed(file.url.path(), extensions)
    {
        return None;
    }
    let mut path = relative_output_path(root, &file.url, OutputLayout::Auto);
    if path.as_os_str().is_empty() {
        path = PathBuf::from(crate::util::sanitize_segment(&name));
    }
    Some(FileEntry {
        url: file.url.to_string(),
        path: path.to_string_lossy().replace('\\', "/"),
        name,
        size: file.size,
        modified: file.modified,
        source_page: base_url.to_string(),
        status: FileStatus::Pending,
        error: None,
        archived: false,
    })
}

pub async fn run(cfg: TuiConfig) -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("--tui requires an interactive terminal (stdin and stdout must be a TTY)");
    }
    std::fs::create_dir_all(&cfg.output_dir)?;
    let _stderr_guard = StderrGuard::new(&cfg.log_path);
    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, cfg).await;
    ratatui::restore();
    result
}

async fn run_loop(terminal: &mut DefaultTerminal, cfg: TuiConfig) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(cfg, tx);
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    loop {
        terminal
            .draw(|frame| app.draw(frame))
            .context("failed to draw TUI")?;
        tokio::select! {
            maybe_event = events.next() => {
                match maybe_event {
                    Some(Ok(event)) => app.handle_event(event),
                    Some(Err(error)) => {
                        app.status = format!("terminal event error: {error}");
                    }
                    None => break,
                }
            }
            Some(message) = rx.recv() => app.handle_msg(message),
            _ = tick.tick() => app.tick(),
        }
        if app.should_quit {
            break;
        }
    }
    Ok(())
}

/// Redirect stderr to a log file while the TUI owns the terminal. This keeps
/// solver/crawler diagnostics from corrupting the full-screen UI. The original
/// stderr is restored on drop (so a final error is still visible) on both Unix
/// and Windows.
struct StderrGuard {
    #[cfg(unix)]
    saved: i32,
    #[cfg(windows)]
    saved: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    _file: Option<std::fs::File>,
}

impl StderrGuard {
    fn new(path: &Path) -> Self {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let result = (|| -> Result<i32> {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .with_context(|| format!("cannot open TUI log {}", path.display()))?;
                let saved = unsafe { libc::dup(libc::STDERR_FILENO) };
                if saved < 0 {
                    bail!("cannot duplicate stderr");
                }
                if unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
                    unsafe { libc::close(saved) };
                    bail!("cannot redirect stderr");
                }
                Ok(saved)
            })();
            match result {
                Ok(saved) => Self { saved },
                Err(_) => Self { saved: -1 },
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::Console::{
                GetStdHandle, STD_ERROR_HANDLE, SetStdHandle,
            };
            let result = (|| -> Result<(windows_sys::Win32::Foundation::HANDLE, std::fs::File)> {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                let file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .with_context(|| format!("cannot open TUI log {}", path.display()))?;
                let saved = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
                if saved.is_null() || saved == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
                {
                    bail!("cannot read the original stderr handle");
                }
                let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
                if unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) } == 0 {
                    bail!("cannot redirect stderr");
                }
                Ok((saved, file))
            })();
            match result {
                Ok((saved, file)) => Self {
                    saved,
                    _file: Some(file),
                },
                Err(_) => Self {
                    saved: std::ptr::null_mut(),
                    _file: None,
                },
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Self {}
        }
    }
}

impl Drop for StderrGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            if self.saved >= 0 {
                unsafe {
                    libc::dup2(self.saved, libc::STDERR_FILENO);
                    libc::close(self.saved);
                }
            }
        }
        #[cfg(windows)]
        {
            if !self.saved.is_null()
                && self.saved != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
            {
                use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
                unsafe {
                    SetStdHandle(STD_ERROR_HANDLE, self.saved);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_names_ignore_trailing_slash() {
        let url = Url::parse("https://vx-underground.org/Builders/0nly1Rat/").unwrap();
        assert_eq!(directory_name(&url), "0nly1Rat");
        assert_eq!(
            directory_name(&Url::parse("https://vx-underground.org/Builders").unwrap()),
            "Builders"
        );
    }

    #[test]
    fn liveview_children_are_direct_only() {
        let base = Url::parse("https://vx-underground.org/Builders").unwrap();
        assert!(is_direct_child(
            &base,
            &Url::parse("https://vx-underground.org/Builders/BitRAT/").unwrap()
        ));
        assert!(!is_direct_child(
            &base,
            &Url::parse("https://vx-underground.org/Builders/BitRAT/Source/").unwrap()
        ));
        assert!(!is_direct_child(
            &base,
            &Url::parse("https://vx-underground.org/").unwrap()
        ));
    }
}
