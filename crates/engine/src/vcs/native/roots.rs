use std::path::{Path, PathBuf};

use crate::{EngineError, Result};

/// Canonical directory boundaries configured by the MCP operator.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AutomationRoots {
    read: PathBuf,
    write: PathBuf,
}

impl AutomationRoots {
    pub fn new(read: impl AsRef<Path>, write: impl AsRef<Path>) -> Result<Self> {
        let canonical = |p: &Path| {
            let root = std::fs::canonicalize(p).map_err(|e| EngineError::Other(format!("{}: {e}", p.display())))?;
            if !root.is_dir() {
                return Err(EngineError::Other(format!("{} must be a directory.", root.display())));
            }
            Ok(root)
        };
        Ok(Self { read: canonical(read.as_ref())?, write: canonical(write.as_ref())? })
    }

    pub(crate) fn revalidate(&self) -> Result<Self> {
        Self::new(&self.read, &self.write)
    }

    pub fn shared_root(&self) -> Option<&Path> {
        if self.write.starts_with(&self.read) {
            Some(&self.write)
        } else if self.read.starts_with(&self.write) {
            Some(&self.read)
        } else {
            None
        }
    }

    pub fn discover_repository(&self, start: &Path) -> Result<Option<(PathBuf, Option<String>)>> {
        let start = match (self.read(start), self.write(start)) {
            (Ok(path), Ok(_)) => path,
            _ => return Ok(None),
        };
        for ancestor in start.ancestors().take_while(|path| path.starts_with(&self.read) && path.starts_with(&self.write)) {
            let metadata = ancestor.join("repo.json");
            if metadata.is_file() {
                self.read(&metadata)?;
                return Ok(Some(filmcraft_vcs::Repository::discover(&start)?));
            }
        }
        Ok(None)
    }

    pub(crate) fn check_command(&self, session: &crate::Session, command: &str, params: &serde_json::Value) -> Result<()> {
        if command.starts_with("vcs.") {
            return Ok(());
        }
        let writes = command.starts_with("export.")
            || command.contains(".export")
            || command.contains(".save")
            || command.contains(".write")
            || command.contains(".render")
            || command.contains(".capture")
            || command.contains(".collect")
            || command == "file.newProject";
        for (key, value) in params.as_object().into_iter().flatten() {
            if matches!(key.as_str(), "paths" | "files") {
                if let Some(values) = value.as_array() {
                    for path in values.iter().filter_map(serde_json::Value::as_str) {
                        self.read(path)?;
                    }
                }
                continue;
            }
            let Some(path) = value.as_str().filter(|p| !p.is_empty()) else { continue };
            match key.as_str() {
                "out" | "destination" | "output" | "outputPath" | "outputDir" | "scratchDir" => {
                    self.write(path)?;
                }
                "path" | "file" | "dir" | "folder" | "directory" => {
                    if writes {
                        self.write(path)?;
                    } else {
                        self.read(path)?;
                    }
                }
                "sourcePath" | "mediaPath" | "modelPath" => {
                    self.read(path)?;
                }
                _ => {}
            }
        }
        if matches!(command, "file.save" | "file.revert")
            && params["path"].is_null()
            && let Some(path) = &session.path
        {
            if writes {
                self.write(path)?;
            } else {
                self.read(path)?;
            }
        }
        Ok(())
    }

    pub fn read(&self, path: impl AsRef<Path>) -> Result<PathBuf> {
        self.check(path.as_ref(), &self.read)
    }

    pub fn write(&self, path: impl AsRef<Path>) -> Result<PathBuf> {
        self.check(path.as_ref(), &self.write)
    }

    pub(crate) fn check_project(&self, project: &filmcraft_project::Project, doc: &Path) -> Result<()> {
        for item in project.items.values().filter_map(|item| item.as_media()) {
            for media in std::iter::once(&item.media).chain(item.proxy.iter()) {
                if let filmcraft_project::MediaRef::File { path } = media
                    && let Ok(path) = crate::doc_path::resolve(path, Some(doc))
                {
                    self.read(path)?;
                }
            }
        }
        Ok(())
    }

    fn check(&self, path: &Path, root: &Path) -> Result<PathBuf> {
        let denied = || EngineError::Other(format!("{} is outside the configured automation root {}.", path.display(), root.display()));
        let absolute = std::path::absolute(path).map_err(|_| denied())?;
        if absolute.components().any(|component| component == std::path::Component::ParentDir) {
            if let Ok(path) = std::fs::canonicalize(&absolute)
                && path.starts_with(root)
            {
                return Ok(path);
            }
            return Err(denied());
        }
        for ancestor in absolute.ancestors() {
            match std::fs::symlink_metadata(ancestor) {
                Ok(_) => {
                    let base = std::fs::canonicalize(ancestor).map_err(|_| denied())?;
                    let tail = absolute.strip_prefix(ancestor).map_err(|_| denied())?;
                    let resolved = if tail.as_os_str().is_empty() { base } else { base.join(tail) };
                    return if resolved.starts_with(root) { Ok(resolved) } else { Err(denied()) };
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(denied()),
            }
        }
        Err(denied())
    }
}

/// Apply the same path checks to file access that occurs inside media and export services.
pub(crate) struct ScopedServices {
    pub roots: AutomationRoots,
    pub inner: std::sync::Arc<dyn crate::Services>,
}

impl ScopedServices {
    fn read_path(&self, path: &str) -> std::io::Result<PathBuf> {
        self.roots.read(path).map_err(denied)
    }

    fn write_path(&self, path: &str) -> std::io::Result<PathBuf> {
        self.roots.write(path).map_err(denied)
    }
}

fn denied(error: EngineError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, error)
}

impl crate::Services for ScopedServices {
    fn read_file(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.inner.read_file(&self.read_path(path)?.to_string_lossy())
    }
    fn read_file_bounded(&self, path: &str, max: u64) -> std::io::Result<Vec<u8>> {
        self.inner.read_file_bounded(&self.read_path(path)?.to_string_lossy(), max)
    }
    fn write_file(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.write_file(&self.write_path(path)?.to_string_lossy(), data)
    }
    fn write_file_new(&self, path: &str, data: &[u8]) -> std::io::Result<()> {
        self.inner.write_file_new(&self.write_path(path)?.to_string_lossy(), data)
    }
    fn file_size(&self, path: &str) -> std::io::Result<u64> {
        self.inner.file_size(&self.read_path(path)?.to_string_lossy())
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        self.inner.read_range(&self.read_path(path)?.to_string_lossy(), offset, len)
    }
    fn reader(&self, path: &str) -> Option<std::io::Result<filmcraft_media::SharedReader>> {
        match self.read_path(path) {
            Ok(path) => self.inner.reader(&path.to_string_lossy()),
            Err(error) => Some(Err(error)),
        }
    }
    fn list_dir(&self, path: &str) -> Option<std::io::Result<Vec<String>>> {
        match self.read_path(path) {
            Ok(path) => self.inner.list_dir(&path.to_string_lossy()),
            Err(error) => Some(Err(error)),
        }
    }
    fn list_entries(&self, path: &str) -> Option<std::io::Result<Vec<crate::media_browser::DirEntry>>> {
        match self.read_path(path) {
            Ok(path) => self.inner.list_entries(&path.to_string_lossy()),
            Err(error) => Some(Err(error)),
        }
    }
    fn file_loader(&self) -> Option<filmcraft_media::sequence::FrameLoader> {
        let loader = self.inner.file_loader()?;
        let roots = self.roots.clone();
        Some(std::sync::Arc::new(move |path| loader(&roots.read(path).map_err(denied)?.to_string_lossy())))
    }
    fn export_in_memory(&self) -> bool {
        self.inner.export_in_memory()
    }
    fn home_dir(&self) -> Option<String> {
        Some(self.roots.read.to_string_lossy().into_owned())
    }
}
