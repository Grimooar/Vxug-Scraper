//! VX Underground whole-site scraper and TUI.
//!
//! The crate is split into a binary (`src/main.rs`) and these reusable modules
//! so the Cloudflare solvers, crawler, and downloader can be tested end to end.
//! Collections include Papers, Builders, Samples, Malware Analysis, Art, Archive,
//! Updates, and any other path on vx-underground.org.

pub mod browser;
pub mod cf;
pub mod cli;
pub mod cookies;
pub mod crawler;
pub mod download;
pub mod http;
pub mod manifest;
pub mod tui;
pub mod util;
pub mod wayback;
