//! Where files are on a Mac, and who may see them.

use std::fs;
use std::path::PathBuf;

/// On a Mac karstd already runs as the person who is signed in.
pub struct AsUser;

impl AsUser {
    pub fn new() -> Result<AsUser, &'static str> {
        Ok(AsUser)
    }

    fn home(&self) -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    /// The places somebody looks first.
    pub fn places(&self) -> Vec<PathBuf> {
        let Some(home) = self.home() else { return Vec::new() };
        ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Movies"].iter().map(|n| home.join(n)).filter(|p| p.is_dir()).collect()
    }

    pub fn downloads(&self) -> Option<PathBuf> {
        self.home().map(|h| h.join("Downloads"))
    }
}

/// The disks: a name to show and where each begins.
pub fn drives() -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        out.push(("Home".to_string(), home.to_string_lossy().into_owned()));
    }
    for entry in fs::read_dir("/Volumes").into_iter().flatten().flatten() {
        out.push((entry.file_name().to_string_lossy().into_owned(), entry.path().to_string_lossy().into_owned()));
    }
    out
}

pub fn hidden(_meta: &fs::Metadata, name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

pub fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}
