use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::util::atomic_write;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    #[default]
    Pending,
    Done,
    Skipped,
    Failed,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub url: String,
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub modified: Option<String>,
    #[serde(default)]
    pub source_page: String,
    #[serde(default)]
    pub status: FileStatus,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub generated_at: u64,
    pub start_url: String,
    #[serde(default)]
    pub pages_crawled: usize,
    #[serde(default)]
    pub errors: Vec<String>,
    pub files: Vec<FileEntry>,
}

impl Manifest {
    pub fn new(start_url: &str, files: Vec<FileEntry>) -> Self {
        Self {
            version: 1,
            generated_at: crate::util::now_unix(),
            start_url: start_url.to_string(),
            pages_crawled: 0,
            errors: Vec::new(),
            files,
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        atomic_write(path, &json)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("unable to read manifest {}", path.display()))?;
        let manifest: Manifest = serde_json::from_str(&text)
            .with_context(|| format!("unable to parse manifest {}", path.display()))?;
        Ok(manifest)
    }
}

pub fn default_manifest_path(output_dir: &Path) -> PathBuf {
    output_dir.join(".vxug-manifest.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("manifest.json");
        let manifest = Manifest::new(
            "https://papers.vx-underground.org/papers/",
            vec![FileEntry {
                url: "https://papers.vx-underground.org/papers/a.pdf".into(),
                path: "a.pdf".into(),
                name: "a.pdf".into(),
                size: Some(10),
                modified: None,
                source_page: "https://papers.vx-underground.org/papers/".into(),
                status: FileStatus::Pending,
                error: None,
                archived: false,
            }],
        );
        manifest.save(&path).unwrap();
        let loaded = Manifest::load(&path).unwrap();
        assert_eq!(loaded.files.len(), 1);
        assert_eq!(loaded.files[0].name, "a.pdf");
    }
}
