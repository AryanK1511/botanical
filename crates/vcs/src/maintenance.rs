use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use filmcraft_project::MediaRef;

use crate::{
    Commit, CommitId, ExportOptions, GcReport, ObjectId, Repository, Result, SnapshotId, VerifyReport,
    artifacts::{ArtifactKey, publish_artifact},
    error::corrupt,
    paths::{parse_artifact_path, parse_artifact_ref, rebase_media_paths},
    sanitize_extension,
    snapshot::check_size,
    store::{ensure_dir, exists, regular_metadata, require_dir, sync_dir, write_new},
    worktree::{WORKTREE_STAGING_PREFIX, resolve_head},
};

impl Repository {
    /// Export a checkpoint to a fresh .botproj file. With copied artifacts, the project can
    /// move together with its sibling artifact directory without the history repository.
    pub fn export_commit(&self, id: CommitId, dest: impl AsRef<Path>, opts: ExportOptions) -> Result<()> {
        let _repo = self.lock()?;
        let dest = std::path::absolute(dest.as_ref())?;
        if !dest.extension().is_some_and(|ext| ext.eq_ignore_ascii_case(filmcraft_format::PROJECT_EXTENSION)) {
            return Err(crate::paths::invalid_path("expected a .botproj destination"));
        }
        match fs::symlink_metadata(&dest) {
            Ok(_) => return Err(exists("project", dest.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let commit = self.read_commit(id)?;
        let mut project = self.read_commit_project(&commit)?;
        let doc = self.document();
        rebase_media_paths(&mut project, &doc, &dest)?;
        if opts.copy_artifacts {
            let dirname = format!(
                "{}.artifacts",
                dest.file_name().and_then(|name| name.to_str()).ok_or_else(|| { crate::paths::invalid_path("project destination needs a UTF-8 file name") })?
            );
            let artifact_dir = dest.with_file_name(&dirname);
            let mut copied = BTreeSet::new();
            for clip in project.items.values_mut().filter_map(|item| item.as_media_mut()) {
                for media in std::iter::once(&mut clip.media).chain(clip.proxy.iter_mut()) {
                    if let MediaRef::File { path } = media
                        && let Some((id, ext)) = parse_artifact_ref(path, &dest, &self.root)
                    {
                        if copied.insert((id, ext.clone())) {
                            ensure_dir(&artifact_dir)?;
                            let artifact = crate::store::object_path(&artifact_dir, id.0, &ext);
                            publish_artifact(&artifact, id, &self.artifact(id, &ext, u64::MAX)?)?;
                        }
                        *path = format!("{dirname}/{}/{id}.{ext}", id.0.prefix_hex());
                    }
                }
            }
        }
        let mut bytes = filmcraft_format::encode(&project, true);
        if bytes.len() as u64 > filmcraft_format::MAX_PROJECT_BYTES {
            bytes = filmcraft_format::encode(&project, false);
        }
        check_size(bytes.len())?;
        write_new(&dest, &bytes)
    }

    /// Check all reachable files, including working revisions and cached working media.
    pub fn verify(&self) -> Result<VerifyReport> {
        let _repo = self.lock()?;
        let reachable = self.reachable()?;
        Ok(VerifyReport {
            commits_checked: reachable.commits.len(),
            snapshots_checked: reachable.snapshots.len(),
            artifacts_checked: reachable.artifacts.len(),
            worktrees_checked: reachable.worktrees_checked,
        })
    }

    /// Sweep unreachable objects. The repo lock and every active worktree lock remain held
    /// from the beginning of the mark through the end of the sweep.
    pub fn gc(&self) -> Result<GcReport> {
        let _repo = self.lock()?;
        let reachable = self.reachable()?;
        let mut report = GcReport::default();
        for (path, id, suffix) in stored_files(&self.root.join("objects"))? {
            let count = match suffix.as_str() {
                "commit.json" if !reachable.commits.contains(&CommitId(id)) => &mut report.removed_commits,
                "snap.z" if !reachable.snapshots.contains(&SnapshotId(id)) => &mut report.removed_snapshots,
                _ => continue,
            };
            report.reclaimed_bytes += remove_blob(&path)?;
            *count += 1;
        }
        let artifacts = self.root.join("artifacts");
        for (path, _, _) in stored_files(&artifacts)? {
            if let Ok(relative) = path.strip_prefix(&artifacts)
                && let Some(artifact) = parse_artifact_path(relative)
                && !reachable.artifacts.contains_key(&artifact)
            {
                report.reclaimed_bytes += remove_blob(&path)?;
                report.removed_artifacts += 1;
            }
        }
        for entry in fs::read_dir(self.worktrees_dir())? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.file_name().to_string_lossy().starts_with(WORKTREE_STAGING_PREFIX) {
                fs::remove_dir_all(entry.path())?;
                sync_dir(&self.worktrees_dir())?;
            }
        }
        Ok(report)
    }

    fn reachable(&self) -> Result<Reachable<'_>> {
        let heads = self.heads()?;
        let default = self.metadata_unlocked()?.default_branch;
        if !heads.contains_key(&default) {
            return Err(corrupt("default branch is missing"));
        }
        let ids = self.worktree_ids()?;
        let locks = ids.iter().map(|id| self.lock_worktree(id)).collect::<Result<Vec<_>>>()?;
        let mut roots: BTreeSet<_> = heads.values().copied().collect();
        let mut artifacts = BTreeMap::new();
        let mut snapshots = BTreeMap::new();
        let mut branches = BTreeSet::new();
        for worktree in &locks {
            let meta = worktree.meta()?;
            if let crate::WorktreeHead::Attached { branch } = &meta.head
                && !branches.insert(branch.clone())
            {
                return Err(corrupt(format!("multiple worktrees own branch {branch:?}")));
            }
            roots.insert(resolve_head(&heads, &meta.head)?);
            roots.insert(meta.base_commit);
            if let Some(state) = worktree.merge_state()? {
                roots.extend([state.base, state.ours, state.theirs]);
                let payload = serde_json::to_value(&state.conflicts).map_err(|error| corrupt(error.to_string()))?;
                for key in conflict_artifacts(&payload, &self.document(), &self.root) {
                    self.mark_artifact(&mut artifacts, key)?;
                }
                let links = self.snapshot_links(state.initial_snapshot)?;
                for key in &links.all {
                    self.mark_artifact(&mut artifacts, key.clone())?;
                }
                snapshots.insert(state.initial_snapshot, links);
            }
            let project = worktree.working(&meta)?;
            for key in self.project_artifacts(&project, &worktree.document()) {
                self.mark_artifact(&mut artifacts, key)?;
            }
        }
        let commits = self.ancestors(roots)?;
        for commit in commits.values() {
            self.verify_commit(commit, &mut snapshots, &mut artifacts)?;
        }
        Ok(Reachable {
            commits: commits.into_keys().collect(),
            snapshots: snapshots.into_keys().collect(),
            artifacts,
            worktrees_checked: locks.len(),
            _locks: locks,
        })
    }

    fn verify_commit(&self, commit: &Commit, snapshots: &mut BTreeMap<SnapshotId, SnapshotLinks>, artifacts: &mut BTreeMap<ArtifactKey, u64>) -> Result<()> {
        let snapshot = commit.payload.snapshot;
        let links = match snapshots.entry(snapshot) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(self.snapshot_links(snapshot)?),
        };
        if links.schema != commit.payload.schema_version || links.originals.len() != commit.payload.artifacts.len() {
            return Err(corrupt(format!("commit {} has inconsistent snapshot metadata", commit.id)));
        }
        for (uid, record) in &commit.payload.artifacts {
            let key = (record.id, record.ext.clone());
            if sanitize_extension(Some(&record.ext)) != record.ext || links.originals.get(uid) != Some(&key) {
                return Err(corrupt(format!("commit {} has an inconsistent artifact for item {uid}", commit.id)));
            }
            if self.mark_artifact(artifacts, key)? != record.size {
                return Err(corrupt(format!("commit {} records the wrong size for artifact {}", commit.id, record.id)));
            }
        }
        for key in &links.all {
            self.mark_artifact(artifacts, key.clone())?;
        }
        Ok(())
    }

    fn snapshot_links(&self, snapshot: SnapshotId) -> Result<SnapshotLinks> {
        let loaded = self.read_snapshot(snapshot)?;
        if loaded.view.is_some() {
            return Err(corrupt(format!("snapshot {snapshot} contains a view")));
        }
        let doc = self.document();
        let originals = loaded
            .project
            .items
            .values()
            .filter_map(|item| {
                let uid = item.uid?;
                let MediaRef::File { path } = &item.as_media()?.media else { return None };
                Some((uid, parse_artifact_ref(path, &doc, &self.root)?))
            })
            .collect();
        Ok(SnapshotLinks { schema: loaded.schema_version, originals, all: self.project_artifacts(&loaded.project, &doc) })
    }

    fn mark_artifact(&self, artifacts: &mut BTreeMap<ArtifactKey, u64>, key: ArtifactKey) -> Result<u64> {
        Ok(match artifacts.entry(key) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let (id, ext) = entry.key();
                let size = self.verify_artifact(*id, ext)?;
                *entry.insert(size)
            }
        })
    }
}

struct SnapshotLinks {
    schema: u32,
    originals: BTreeMap<filmcraft_project::EntityUid, ArtifactKey>,
    all: BTreeSet<ArtifactKey>,
}

struct Reachable<'a> {
    commits: BTreeSet<CommitId>,
    snapshots: BTreeSet<SnapshotId>,
    artifacts: BTreeMap<ArtifactKey, u64>,
    worktrees_checked: usize,
    _locks: Vec<crate::worktree::LockedWorktree<'a>>,
}

fn stored_files(dir: &Path) -> Result<Vec<(PathBuf, ObjectId, String)>> {
    require_dir(dir)?;
    let mut found = Vec::new();
    for shard in fs::read_dir(dir)? {
        let shard = shard?;
        let name = shard.file_name();
        let Some(prefix) = name.to_str() else { continue };
        if prefix.len() != 2 || !prefix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            continue;
        }
        require_dir(&shard.path())?;
        for entry in fs::read_dir(shard.path())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((hash, suffix)) = name.to_str().and_then(|name| name.split_once('.')) else { continue };
            if let Ok(id) = hash.parse::<ObjectId>()
                && id.prefix_hex() == prefix
            {
                found.push((entry.path(), id, suffix.into()));
            }
        }
    }
    Ok(found)
}

fn remove_blob(path: &Path) -> Result<u64> {
    let bytes = regular_metadata(path)?.len();
    fs::remove_file(path)?;
    crate::store::sync_parent(path)?;
    Ok(bytes)
}

fn conflict_artifacts(payload: &serde_json::Value, document: &Path, root: &Path) -> BTreeSet<ArtifactKey> {
    use serde_json::Value;
    let mut pending = vec![payload];
    let mut artifacts = BTreeSet::new();
    while let Some(value) = pending.pop() {
        match value {
            Value::Array(entries) => pending.extend(entries),
            Value::Object(entries) => {
                if let Some(path) = entries.get("File").and_then(|file| file["path"].as_str())
                    && let Some(key) = parse_artifact_ref(path, document, root)
                {
                    artifacts.insert(key);
                }
                pending.extend(entries.values());
            }
            _ => {}
        }
    }
    artifacts
}
