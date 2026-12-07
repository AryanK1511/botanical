use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use filmcraft_format::{Loaded, MAX_PROJECT_BYTES, atomic_write_new, atomic_write_no_follow};
use filmcraft_media::reader::read_regular_file_bounded;
use filmcraft_project::Project;
use serde::{Serialize, de::DeserializeOwned};

use crate::{Commit, CommitId, CommitPayload, ObjectId, Result, SnapshotId, VcsError, decode_snapshot, error::corrupt, repo::Repository};

const MAX_JSON_BYTES: u64 = 64 << 20;
const MAX_COMPRESSED_BYTES: u64 = MAX_PROJECT_BYTES + (1 << 20);
pub(crate) const COMMIT_FORMAT: &str = "botanical.vcs.commit";

/// A persistent lock file. Its unique contents identify the inode after a worktree is retired.
/// A caller paused between open and try_lock must not operate on a replacement worktree.
pub(crate) struct FileLock {
    _file: File,
}

impl FileLock {
    pub(crate) fn acquire(path: &Path, target: &str, identity: Option<&Path>) -> Result<Self> {
        regular_metadata(path)?;
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(VcsError::Busy { target: target.into() }),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        if let Some(identity) = identity {
            let mut token = [0; 32];
            file.read_exact(&mut token)?;
            // The worktree directory may have been replaced since open. Keep the comparison
            // off the locked file itself because Windows locks also govern reads by other handles.
            if read_bounded(identity, token.len() as u64)? != token {
                return Err(VcsError::Busy { target: target.into() });
            }
        }
        Ok(Self { _file: file })
    }
}

pub(crate) fn regular_metadata(path: &Path) -> Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(VcsError::InvalidPath { detail: format!("{} must be a regular file", path.display()) });
    }
    Ok(metadata)
}

pub(crate) fn require_dir(path: &Path) -> Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(VcsError::InvalidPath { detail: format!("{} must be a directory", path.display()) });
    }
    Ok(())
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    regular_metadata(path)?;
    Ok(read_regular_file_bounded(path, limit)?)
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    json_from(&read_bounded(path, MAX_JSON_BYTES)?, path)
}

fn json_from<T: DeserializeOwned>(bytes: &[u8], path: &Path) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|error| corrupt(format!("{}: {error}", path.display())))
}

fn json_bytes<T: Serialize>(data: &T) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(data).map_err(|error| corrupt(error.to_string()))?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(corrupt("repository JSON exceeds the metadata size limit"));
    }
    Ok(bytes)
}

pub(crate) fn write_json<T: Serialize>(path: &Path, data: &T) -> Result<()> {
    replace(path, &json_bytes(data)?)
}

pub(crate) fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_no_follow(path, bytes)?;
    sync_parent(path)
}

pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_new(path, bytes)?;
    sync_parent(path)
}

pub(crate) fn sync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    sync_dir(parent)
}

pub(crate) fn sync_dir(path: &Path) -> Result<()> {
    // Opening a directory as a File is supported on Unix. Other targets use the underlying
    // atomic writer's best-effort directory sync.
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn ensure_dir(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => sync_parent(path),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => require_dir(path),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn now() -> DateTime<Utc> {
    std::time::SystemTime::now().into()
}

pub(crate) fn missing(error: &VcsError) -> bool {
    matches!(error, VcsError::Io(error) if error.kind() == io::ErrorKind::NotFound)
}

pub(crate) fn occupied(error: &VcsError) -> bool {
    matches!(error, VcsError::Io(error) if error.kind() == io::ErrorKind::AlreadyExists)
}

pub(crate) fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn not_found(kind: &'static str, id: impl ToString) -> VcsError {
    VcsError::NotFound { kind, id: id.to_string() }
}

pub(crate) fn exists(kind: &'static str, id: impl ToString) -> VcsError {
    VcsError::AlreadyExists { kind, id: id.to_string() }
}

pub(crate) fn object_path(dir: &Path, id: ObjectId, suffix: &str) -> PathBuf {
    dir.join(id.prefix_hex()).join(format!("{id}.{suffix}"))
}

pub(crate) fn fanout(path: &Path) -> Result<&Path> {
    path.parent().ok_or_else(|| corrupt("missing fanout directory"))
}

impl Repository {
    fn object_path(&self, id: ObjectId, suffix: &str) -> PathBuf {
        object_path(&self.root.join("objects"), id, suffix)
    }

    pub(crate) fn write_snapshot(&self, id: SnapshotId, bytes: &[u8]) -> Result<()> {
        require_dir(&self.root.join("objects"))?;
        let path = self.object_path(id.0, "snap.z");
        ensure_dir(fanout(&path)?)?;
        match write_new(&path, bytes) {
            Err(error) if occupied(&error) => {
                self.read_snapshot(id)?;
                Ok(())
            }
            result => result,
        }
    }

    pub(crate) fn read_snapshot(&self, id: SnapshotId) -> Result<Loaded> {
        require_dir(&self.root.join("objects"))?;
        let path = self.object_path(id.0, "snap.z");
        let bytes = read_object(&path, MAX_COMPRESSED_BYTES, "snapshot", id)?;
        decode_snapshot(id, &bytes)
    }

    pub(crate) fn write_commit(&self, payload: CommitPayload) -> Result<Commit> {
        let bytes = json_bytes(&payload)?;
        let id = CommitId(ObjectId::sha256(&bytes));
        require_dir(&self.root.join("objects"))?;
        let path = self.object_path(id.0, "commit.json");
        ensure_dir(fanout(&path)?)?;
        match write_new(&path, &bytes) {
            Err(error) if occupied(&error) => self.read_commit(id),
            Err(error) => Err(error),
            Ok(()) => Ok(Commit { id, payload }),
        }
    }

    pub(crate) fn read_commit(&self, id: CommitId) -> Result<Commit> {
        require_dir(&self.root.join("objects"))?;
        let path = self.object_path(id.0, "commit.json");
        let bytes = read_object(&path, MAX_JSON_BYTES, "commit", id)?;
        if CommitId(ObjectId::sha256(&bytes)) != id {
            return Err(corrupt(format!("commit {id} has the wrong digest")));
        }
        let payload: CommitPayload = json_from(&bytes, &path)?;
        if payload.format != COMMIT_FORMAT || payload.version != 1 {
            return Err(corrupt(format!("commit {id} has an unsupported format or version")));
        }
        Ok(Commit { id, payload })
    }

    pub(crate) fn read_commit_project(&self, commit: &Commit) -> Result<Project> {
        let loaded = self.read_snapshot(commit.payload.snapshot)?;
        if loaded.view.is_some() || loaded.schema_version != commit.payload.schema_version {
            return Err(corrupt(format!("commit {} has inconsistent snapshot metadata", commit.id)));
        }
        Ok(loaded.project)
    }
}

fn read_object(path: &Path, limit: u64, kind: &'static str, id: impl ToString) -> Result<Vec<u8>> {
    optional(require_dir(fanout(path)?).and_then(|()| read_bounded(path, limit)))?.ok_or_else(|| not_found(kind, id))
}
