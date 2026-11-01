//! LocalFolder cloud provider (Phase 4, D8): point the sync engine at any
//! directory instead of OneDrive — e.g. a folder managed by Syncthing or a
//! desktop cloud-sync client. This is exactly the setup discussed under
//! "Local data location" in DESIGN.md; the caveats documented there
//! (double-sync hazard, no completion signal, partial reads, conflict-copy
//! litter) are the user's to manage — this provider just needs to behave
//! well as one participant in that folder.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::provider::Provider;

pub struct LocalFolderProvider {
    root: PathBuf,
}

impl LocalFolderProvider {
    pub fn new(root: PathBuf) -> LocalFolderProvider {
        LocalFolderProvider { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Provider for LocalFolderProvider {
    fn exists(&self, rel: &str) -> Result<bool> {
        Ok(self.path(rel).exists())
    }

    fn download(&self, rel: &str) -> Result<Vec<u8>> {
        fs::read(self.path(rel)).with_context(|| format!("reading {rel}"))
    }

    /// Write to a sibling temp file and rename into place, so anything else
    /// watching this folder (a desktop sync client, another `yasgm`
    /// instance) never observes a partially written file.
    fn upload(&self, rel: &str, bytes: &[u8]) -> Result<()> {
        let dest = self.path(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        crate::fsutil::write_atomic(&dest, bytes)
    }

    /// A file, or an empty folder (never a folder's contents).
    fn delete(&self, rel: &str) -> Result<()> {
        let path = self.path(rel);
        let result = if path.is_dir() { fs::remove_dir(&path) } else { fs::remove_file(&path) };
        match result {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("deleting {rel}")),
        }
    }

    fn list(&self, rel: &str) -> Result<Vec<String>> {
        match fs::read_dir(self.path(rel)) {
            Ok(entries) => Ok(entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err).with_context(|| format!("listing {rel}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yasgm-local-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn upload_download_roundtrip_through_nested_path() {
        let root = scratch("roundtrip");
        let p = LocalFolderProvider::new(root.clone());
        assert!(!p.exists("accounts/1/games/2/index.json").unwrap());
        p.upload("accounts/1/games/2/index.json", b"hello").unwrap();
        assert!(p.exists("accounts/1/games/2/index.json").unwrap());
        assert_eq!(p.download("accounts/1/games/2/index.json").unwrap(), b"hello");
        // No leftover temp file from the write-then-rename.
        let leftovers: Vec<_> = fs::read_dir(root.join("accounts/1/games/2"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp file left behind: {leftovers:?}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn upload_overwrites_existing_content() {
        let root = scratch("overwrite");
        let p = LocalFolderProvider::new(root.clone());
        p.upload("v.zip", b"v1").unwrap();
        p.upload("v.zip", b"v2 longer content").unwrap();
        assert_eq!(p.download("v.zip").unwrap(), b"v2 longer content");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn delete_is_idempotent() {
        let root = scratch("delete");
        let p = LocalFolderProvider::new(root.clone());
        p.upload("v.zip", b"x").unwrap();
        p.delete("v.zip").unwrap();
        assert!(!p.exists("v.zip").unwrap());
        p.delete("v.zip").unwrap(); // deleting again must not error
        fs::remove_dir_all(&root).unwrap();
    }
}
