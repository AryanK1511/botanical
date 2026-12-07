use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use filmcraft_format::MAX_PROJECT_BYTES;
use filmcraft_project::{EntityUid, Project, ProjectView};
use serde::{Deserialize, Serialize};

use crate::{
    ArtifactPolicy, BranchInfo, Commit, CommitId, CommitPayload, DEFAULT_WORKTREE, InitOptions, RepoMeta, Result, SnapshotId, VcsError, WorktreeHead,
    artifacts::Manifest,
    encode_snapshot,
    error::corrupt,
    paths::{invalid_path, rebase_media_paths},
    store::{COMMIT_FORMAT, FileLock, ensure_dir, exists, not_found, now, optional, read_bounded, read_json, require_dir, sync_parent, write_json, write_new},
    validate_branch_name,
};

pub(crate) type Heads = BTreeMap<String, CommitId>;
const REPO_FORMAT: &str = "botanical.vcs";

#[derive(Debug, Clone)]
pub struct Repository {
    pub(crate) root: PathBuf,
}

impl Repository {
    /// Initialize a fresh repository. Relative paths in the supplied project are relative to the
    /// repository root. Use `init_from_file` to import paths relative to an existing document.
    pub fn init(repo_dir: impl AsRef<Path>, project: &Project, opts: InitOptions) -> Result<(Self, Commit)> {
        Self::initialize(repo_dir.as_ref(), project.clone(), None, None, opts)
    }

    pub fn init_from_file(repo_dir: impl AsRef<Path>, source: impl AsRef<Path>, opts: InitOptions) -> Result<(Self, Commit)> {
        let source = std::path::absolute(source)?;
        if !filmcraft_format::is_project_path(&source) {
            return Err(invalid_path("expected a .botproj or .fcproj source"));
        }
        let loaded = filmcraft_format::decode(&read_bounded(&source, MAX_PROJECT_BYTES)?)?;
        Self::initialize(repo_dir.as_ref(), loaded.project, loaded.view.as_ref(), Some(&source), opts)
    }

    fn initialize(repo_dir: &Path, mut project: Project, view: Option<&ProjectView>, source: Option<&Path>, opts: InitOptions) -> Result<(Self, Commit)> {
        validate_branch_name(&opts.default_branch)?;
        if let Err(error) = fs::create_dir(repo_dir) {
            return Err(if error.kind() == std::io::ErrorKind::AlreadyExists { exists("repository", repo_dir.display()) } else { error.into() });
        }
        let result = (|| {
            let repo = Self { root: fs::canonicalize(repo_dir)? };
            sync_parent(&repo.root)?;
            let meta =
                RepoMeta { format: REPO_FORMAT.into(), layout_version: 1, repo_id: EntityUid::fresh(), default_branch: opts.default_branch, created_at: now() };
            for dir in ["refs", "objects", "artifacts", "worktrees"] {
                ensure_dir(&repo.root.join(dir))?;
            }
            write_new(&repo.root.join(".repo.lock"), meta.repo_id.to_string().as_bytes())?;
            let doc = repo.document();
            rebase_media_paths(&mut project, source.unwrap_or(&doc), &doc)?;
            project.ensure_entity_uids();
            let artifacts = repo.collect_artifacts(&mut project, None, &Manifest::new(), &BTreeSet::new(), ArtifactPolicy::default())?;
            let (snapshot, bytes) = encode_snapshot(&project)?;
            repo.write_snapshot(snapshot, &bytes)?;
            let commit = repo.write_commit(checkpoint(snapshot, Vec::new(), artifacts, opts.author, opts.message))?;
            let heads = Heads::from([(meta.default_branch.clone(), commit.id)]);
            repo.write_heads(&heads)?;
            repo.install_worktree(DEFAULT_WORKTREE, WorktreeHead::Attached { branch: meta.default_branch.clone() }, &commit, view)?;
            // Publish metadata last. An interrupted initialization cannot open as a repository.
            write_json(&doc, &meta)?;
            Ok((repo, commit))
        })();
        if result.is_err() && fs::symlink_metadata(repo_dir.join("repo.json")).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) {
            // Clean up only a directory we reserved which has not reached publication.
            let _ = fs::remove_dir_all(repo_dir);
        }
        result
    }

    pub fn open(repo_dir: impl AsRef<Path>) -> Result<Self> {
        let repo = Self { root: fs::canonicalize(repo_dir)? };
        repo.metadata_unlocked()?;
        for dir in ["refs", "objects", "artifacts", "worktrees"] {
            require_dir(&repo.root.join(dir))?;
        }
        Ok(repo)
    }

    /// Find the closest repository and infer the worktree when starting inside one.
    pub fn discover(start: &Path) -> Result<(PathBuf, Option<String>)> {
        let start = fs::canonicalize(start)?;
        for ancestor in start.ancestors() {
            if ancestor.join("repo.json").is_file() {
                let repo = Self::open(ancestor)?;
                let worktree = start.strip_prefix(ancestor).ok().and_then(|path| {
                    let mut parts = path.iter();
                    if parts.next()? != "worktrees" {
                        return None;
                    }
                    let id = parts.next()?.to_str()?;
                    crate::validate_worktree_id(id).ok()?;
                    Some(id.to_owned())
                });
                return Ok((repo.root, worktree));
            }
        }
        Err(not_found("repository", start.display()))
    }

    pub fn resolve_ref(&self, spec: &str, worktree: Option<&str>) -> Result<CommitId> {
        let _repo = self.lock()?;
        let heads = self.heads()?;
        let (name, generations) = if let Some((name, depth)) = spec.split_once('~') {
            let depth = depth.parse::<usize>().map_err(|_| not_found("revision", spec))?;
            (name, depth)
        } else if let Some(name) = spec.strip_suffix('^') {
            (name, 1)
        } else {
            (spec, 0)
        };
        let mut id = if name == "HEAD" {
            let worktree = self.lock_worktree(worktree.unwrap_or(DEFAULT_WORKTREE))?;
            crate::worktree::resolve_head(&heads, &worktree.meta()?.head)?
        } else if let Some(&target) = heads.get(name) {
            target
        } else if let Ok(id) = name.parse::<CommitId>() {
            self.read_commit(id)?.id
        } else if (7..64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            self.resolve_prefix(name)?
        } else {
            return Err(not_found("revision", spec));
        };
        for _ in 0..generations {
            id = self.read_commit(id)?.payload.parents.first().copied().ok_or_else(|| not_found("revision", spec))?;
        }
        Ok(id)
    }

    fn resolve_prefix(&self, prefix: &str) -> Result<CommitId> {
        let dir = self.root.join("objects").join(&prefix[..2]);
        let Some(entries) = optional(require_dir(&dir).and_then(|()| Ok(fs::read_dir(&dir)?)))? else {
            return Err(not_found("revision", prefix));
        };
        let mut matched = None;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".commit.json"))
                && name.starts_with(prefix)
                && let Ok(id) = name.parse::<CommitId>()
                && matched.replace(id).is_some()
            {
                return Err(VcsError::InvalidPath { detail: format!("commit prefix {prefix:?} is ambiguous") });
            }
        }
        let id = matched.ok_or_else(|| not_found("revision", prefix))?;
        Ok(self.read_commit(id)?.id)
    }

    pub fn worktree_document(&self, id: &str) -> Result<PathBuf> {
        crate::validate_worktree_id(id)?;
        Ok(self.worktrees_dir().join(id).join("project.botproj"))
    }

    pub fn working_for_diff(&self, id: &str) -> Result<Project> {
        let worktree = self.lock_worktree(id)?;
        let mut project = worktree.working(&worktree.meta()?)?;
        rebase_media_paths(&mut project, &worktree.document(), &self.document())?;
        Ok(project)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn metadata(&self) -> Result<RepoMeta> {
        let _guard = self.lock()?;
        self.metadata_unlocked()
    }

    pub(crate) fn metadata_unlocked(&self) -> Result<RepoMeta> {
        let meta: RepoMeta = read_json(&self.document())?;
        if meta.format != REPO_FORMAT || meta.layout_version != 1 {
            return Err(VcsError::UnsupportedLayout { format: meta.format, version: meta.layout_version });
        }
        validate_branch_name(&meta.default_branch)?;
        Ok(meta)
    }

    pub(crate) fn document(&self) -> PathBuf {
        self.root.join("repo.json")
    }

    pub(crate) fn lock(&self) -> Result<FileLock> {
        let guard = FileLock::acquire(&self.root.join(".repo.lock"), "repository", None)?;
        self.finish_default_rename()?;
        Ok(guard)
    }

    pub(crate) fn heads(&self) -> Result<Heads> {
        let path = self.root.join("refs/heads.json");
        require_dir(&self.root.join("refs"))?;
        // Decode entries through a sequence visitor to reject duplicate keys. A BTreeMap's
        // default deserializer accepts duplicates and would silently discard a branch tip.
        let heads = read_json::<StrictHeads>(&path)?.0;
        if heads.is_empty() {
            return Err(corrupt("repository has no branches"));
        }
        for name in heads.keys() {
            validate_branch_name(name)?;
        }
        Ok(heads)
    }

    pub(crate) fn write_heads(&self, heads: &Heads) -> Result<()> {
        write_json(&self.root.join("refs/heads.json"), heads)
    }

    pub fn list_branches(&self) -> Result<Vec<BranchInfo>> {
        let _guard = self.lock()?;
        let checked_out = self.branch_owners()?;
        Ok(self.heads()?.into_iter().map(|(name, commit)| BranchInfo { checked_out_in: checked_out.get(&name).cloned(), name, commit }).collect())
    }

    pub fn resolve_branch(&self, name: &str) -> Result<CommitId> {
        validate_branch_name(name)?;
        let _guard = self.lock()?;
        branch_tip(&self.heads()?, name)
    }

    pub fn create_branch(&self, name: &str, target: CommitId) -> Result<()> {
        let _guard = self.lock()?;
        let heads = self.heads_with_new_branch(name, target)?;
        self.read_commit(target)?;
        self.write_heads(&heads)
    }

    /// Prepare a new ref while the caller holds the repository lock.
    pub(crate) fn heads_with_new_branch(&self, name: &str, target: CommitId) -> Result<Heads> {
        validate_branch_name(name)?;
        let mut heads = self.heads()?;
        if heads.contains_key(name) {
            return Err(exists("branch", name));
        }
        self.finish_branch_updates_using(name)?;
        heads.insert(name.into(), target);
        Ok(heads)
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        validate_branch_name(name)?;
        let _guard = self.lock()?;
        let mut heads = self.heads()?;
        let target = branch_tip(&heads, name)?;
        self.require_unoccupied(name, None)?;
        let default = self.metadata_unlocked()?.default_branch;
        if name == default {
            return Err(VcsError::InvalidName { kind: "branch", name: name.into(), reason: "cannot delete the default branch" });
        }
        if !force && !self.ancestors([branch_tip(&heads, &default)?])?.contains_key(&target) {
            return Err(VcsError::UnmergedBranch { branch: name.into() });
        }
        heads.remove(name);
        self.write_heads(&heads)
    }

    pub fn rename_branch(&self, old: &str, new: &str) -> Result<()> {
        validate_branch_name(old)?;
        validate_branch_name(new)?;
        let _guard = self.lock()?;
        let mut heads = self.heads()?;
        let target = branch_tip(&heads, old)?;
        if heads.contains_key(new) {
            return Err(exists("branch", new));
        }
        self.finish_branch_updates_using(new)?;
        let worktrees = self.branch_owners()?;
        let locked_worktree = if let Some(id) = worktrees.get(old) {
            let worktree = self.lock_worktree(id)?;
            worktree.prepare_rename(new, target)?;
            Some(worktree)
        } else {
            None
        };
        if self.metadata_unlocked()?.default_branch == old {
            write_json(&self.rename_path(), &DefaultRename { new: new.into(), target })?;
        }
        heads.remove(old);
        heads.insert(new.into(), target);
        self.write_heads(&heads)?;
        self.finish_default_rename()?;
        if let Some(worktree) = locked_worktree {
            worktree.recover()?;
        }
        Ok(())
    }

    fn rename_path(&self) -> PathBuf {
        self.root.join("refs/.default-rename.json")
    }

    fn finish_default_rename(&self) -> Result<()> {
        let path = self.rename_path();
        if let Some(pending) = optional(read_json::<DefaultRename>(&path))? {
            validate_branch_name(&pending.new)?;
            if self.heads()?.get(&pending.new) == Some(&pending.target) {
                let mut meta = self.metadata_unlocked()?;
                meta.default_branch = pending.new;
                write_json(&self.document(), &meta)?;
            }
            fs::remove_file(&path)?;
            sync_parent(&path)?;
        }
        Ok(())
    }

    pub fn load_commit(&self, id: CommitId) -> Result<Commit> {
        let _guard = self.lock()?;
        self.read_commit(id)
    }

    /// Load the canonical project, with relative media paths anchored at the repository root.
    pub fn load_commit_project(&self, id: CommitId) -> Result<Project> {
        let _guard = self.lock()?;
        self.read_commit_project(&self.read_commit(id)?)
    }

    /// Compare two checkpoints using repository-relative media paths.
    pub fn diff_commits(&self, old: CommitId, new: CommitId, opts: &crate::DiffOptions) -> Result<crate::ProjectDiff> {
        let (old, new) = {
            let _repo = self.lock()?;
            (self.read_commit_project(&self.read_commit(old)?)?, self.read_commit_project(&self.read_commit(new)?)?)
        };
        Ok(crate::diff_projects(&old, &new, opts))
    }

    /// Render a comparison with providers that resolve media relative to the repository.
    pub fn render_diff_previews_commits(
        &self,
        old: CommitId,
        new: CommitId,
        before_sources: &dyn filmcraft_render::SourceProvider,
        after_sources: &dyn filmcraft_render::SourceProvider,
        options: &crate::PreviewOptions,
    ) -> Result<Vec<crate::DiffPreview>> {
        let (old, new) = {
            let _repo = self.lock()?;
            (self.read_commit_project(&self.read_commit(old)?)?, self.read_commit_project(&self.read_commit(new)?)?)
        };
        let diff = crate::diff_projects(&old, &new, &crate::DiffOptions::default());
        crate::render_diff_previews(&old, &new, &diff, before_sources, after_sources, options)
    }

    /// Compare a worktree with its current HEAD.
    pub fn diff_worktree(&self, id: &str, opts: &crate::DiffOptions) -> Result<crate::ProjectDiff> {
        let (head, working) = {
            let _repo = self.lock()?;
            let worktree = self.lock_worktree(id)?;
            let meta = worktree.meta()?;
            let head = self.read_commit_project(&self.read_commit(self.resolve_head(&meta.head)?)?)?;
            let mut working = worktree.working(&meta)?;
            rebase_media_paths(&mut working, &worktree.document(), &self.document())?;
            (head, working)
        };
        Ok(crate::diff_projects(&head, &working, opts))
    }

    /// Preview a merge with all media paths anchored at the repository root.
    pub fn merge_commits(&self, ours: CommitId, theirs: CommitId, opts: &crate::ProjectMergeOptions) -> Result<(CommitId, crate::ProjectMergeResult)> {
        let _repo = self.lock()?;
        let base = self.require_merge_base(ours, theirs)?;
        let result = self.combine_commits(base, ours, theirs, opts)?;
        Ok((base, result))
    }

    pub(crate) fn require_merge_base(&self, ours: CommitId, theirs: CommitId) -> Result<CommitId> {
        self.merge_base_locked(ours, theirs)?.ok_or_else(|| VcsError::NoCommonAncestor { ours: ours.to_string(), theirs: theirs.to_string() })
    }

    pub(crate) fn combine_commits(
        &self,
        base: CommitId,
        ours: CommitId,
        theirs: CommitId,
        opts: &crate::ProjectMergeOptions,
    ) -> Result<crate::ProjectMergeResult> {
        let [base, ours, theirs] = [base, ours, theirs].map(|id| self.read_commit_project(&self.read_commit(id)?));
        crate::merge_projects(&base?, &ours?, &theirs?, opts)
    }

    /// Walk all parents, newest first. Ties are ordered by commit ID.
    pub fn log(&self, start: CommitId, limit: Option<usize>) -> Result<Vec<Commit>> {
        let _guard = self.lock()?;
        let mut commits: Vec<_> = self.ancestors([start])?.into_values().collect();
        commits.sort_unstable_by_key(|commit| std::cmp::Reverse((commit.payload.created_at, commit.id)));
        commits.truncate(limit.unwrap_or(commits.len()));
        Ok(commits)
    }

    /// Choose a lowest common ancestor. For criss-cross merge histories with several lowest
    /// ancestors, prefer the newest timestamp, then the commit ID for a repeatable result.
    pub fn merge_base(&self, a: CommitId, b: CommitId) -> Result<Option<CommitId>> {
        let _guard = self.lock()?;
        self.merge_base_locked(a, b)
    }

    pub(crate) fn merge_base_locked(&self, a: CommitId, b: CommitId) -> Result<Option<CommitId>> {
        let a_commits = self.ancestors([a])?;
        let b_commits = self.ancestors([b])?;
        let common: BTreeSet<_> = a_commits.keys().filter(|id| b_commits.contains_key(id)).copied().collect();
        // Every ancestor of a common commit is itself common. Its immediate parents therefore
        // suffice to remove all common commits which have another common descendant.
        let superseded: BTreeSet<_> = common.iter().flat_map(|id| a_commits[id].payload.parents.iter().copied()).collect();
        Ok(common.difference(&superseded).max_by_key(|id| (a_commits[id].payload.created_at, *id)).copied())
    }

    pub(crate) fn ancestors(&self, roots: impl IntoIterator<Item = CommitId>) -> Result<BTreeMap<CommitId, Commit>> {
        let mut commits = BTreeMap::new();
        let mut pending: Vec<_> = roots.into_iter().collect();
        while let Some(id) = pending.pop() {
            if let std::collections::btree_map::Entry::Vacant(entry) = commits.entry(id) {
                let commit = self.read_commit(id)?;
                pending.extend(commit.payload.parents.iter().copied());
                entry.insert(commit);
            }
        }
        Ok(commits)
    }
}

pub(crate) fn branch_tip(heads: &Heads, branch: &str) -> Result<CommitId> {
    heads.get(branch).copied().ok_or_else(|| not_found("branch", branch))
}

pub(crate) fn checkpoint(snapshot: SnapshotId, parents: Vec<CommitId>, artifacts: Manifest, author: crate::Author, message: String) -> CommitPayload {
    CommitPayload {
        format: COMMIT_FORMAT.into(),
        version: 1,
        parents,
        snapshot,
        schema_version: filmcraft_format::SCHEMA_VERSION,
        artifacts,
        created_at: now(),
        author,
        message,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultRename {
    new: String,
    target: CommitId,
}

struct StrictHeads(Heads);

impl<'de> Deserialize<'de> for StrictHeads {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = StrictHeads;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a map of unique branches to commit IDs")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
                let mut heads = Heads::new();
                while let Some((name, id)) = map.next_entry()? {
                    if heads.insert(name, id).is_some() {
                        return Err(serde::de::Error::custom("duplicate branch"));
                    }
                }
                Ok(StrictHeads(heads))
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}
