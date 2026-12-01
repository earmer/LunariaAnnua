//! Trait-abstracted virtual filesystem (`std.fs` / `std.vfs`) for host-injected file access.

use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::RwLock,
};

/// Errors returned by [`VfsBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VfsError {
    NotFound(String),
    Io(String),
}

impl_display_error!(VfsError, self =>
    Self::NotFound(path) => |f: &mut std::fmt::Formatter<'_>| write!(f, "vfs path not found: {path}"),
    Self::Io(msg) => |f: &mut std::fmt::Formatter<'_>| write!(f, "vfs io error: {msg}"),
);

/// Trait-abstracted virtual filesystem (`std.fs` / `std.vfs`) for host-injected file access.
pub trait VfsBackend: Send + Sync {
    fn read(&self, path: &str) -> Result<Vec<u8>, VfsError>;
    fn write(&self, path: &str, data: &[u8]) -> Result<(), VfsError>;
    fn exists(&self, path: &str) -> bool;
    fn list(&self, prefix: &str) -> Vec<String>;
}

/// In-memory [`VfsBackend`] implementation for tests and embedded assets.
#[derive(Debug, Default)]
pub struct MemoryVfs {
    files: RwLock<BTreeMap<String, Vec<u8>>>,
}

impl Clone for MemoryVfs {
    fn clone(&self) -> Self {
        let map = self.files.read().map(|g| g.clone()).unwrap_or_default();
        Self {
            files: RwLock::new(map),
        }
    }
}

impl MemoryVfs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, path: impl Into<String>, data: impl Into<Vec<u8>>) {
        if let Ok(mut g) = self.files.write() {
            g.insert(path.into(), data.into());
        }
    }

    pub fn remove(&mut self, path: &str) -> Option<Vec<u8>> {
        self.files.write().ok().and_then(|mut g| g.remove(path))
    }
}

impl VfsBackend for MemoryVfs {
    fn read(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let g = self.files.read().map_err(|e| VfsError::Io(e.to_string()))?;
        g.get(path).cloned().ok_or_else(|| VfsError::NotFound(path.to_owned()))
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), VfsError> {
        let mut g = self.files.write().map_err(|e| VfsError::Io(e.to_string()))?;
        g.insert(path.to_owned(), data.to_vec());
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        self.files.read().map(|g| g.contains_key(path)).unwrap_or(false)
    }

    fn list(&self, prefix: &str) -> Vec<String> {
        self.files
            .read()
            .map(|g| g.keys().filter(|k| k.starts_with(prefix)).cloned().collect())
            .unwrap_or_default()
    }
}

/// Local-filesystem [`VfsBackend`] rooted at `root`, normalizing paths so they cannot escape `root`.
#[derive(Clone, Debug)]
pub struct LocalFsVfs {
    root: PathBuf,
}

impl LocalFsVfs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, rel: &str) -> Result<PathBuf, VfsError> {
        let mut normalized = PathBuf::new();
        for comp in Path::new(rel).components() {
            match comp {
                Component::Normal(seg) => normalized.push(seg),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !normalized.pop() {
                        return Err(VfsError::Io(format!("path escapes VFS root: {rel}")));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(VfsError::Io(format!("absolute path not allowed in VFS: {rel}")));
                }
            }
        }
        Ok(self.root.join(normalized))
    }
}

impl VfsBackend for LocalFsVfs {
    fn read(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let full = self.resolve(path)?;
        std::fs::read(&full).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                VfsError::NotFound(path.to_owned())
            } else {
                VfsError::Io(e.to_string())
            }
        })
    }

    fn write(&self, path: &str, data: &[u8]) -> Result<(), VfsError> {
        let full = self.resolve(path)?;
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).map_err(|e| VfsError::Io(e.to_string()))?;
        }
        std::fs::write(&full, data).map_err(|e| VfsError::Io(e.to_string()))
    }

    fn exists(&self, path: &str) -> bool {
        self.resolve(path).is_ok_and(|p| p.exists())
    }

    fn list(&self, prefix: &str) -> Vec<String> {
        let Ok(dir) = self.resolve(prefix) else {
            return Vec::new();
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            if let Ok(rel) = entry.path().strip_prefix(&self.root)
                && let Some(s) = rel.to_str()
            {
                out.push(s.to_owned());
            }
        }
        out.sort();
        out
    }
}
