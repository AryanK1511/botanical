use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use filmcraft_format::MAX_PROJECT_BYTES;
use filmcraft_project::{EntityUid, Project, ProjectView};
use serde::{Deserialize, Serialize};

use crate::{
    ArtifactPolicy, Commit, CommitId, CommitOptions, ConflictStatus, FinishMergeOptions, MergeOptions, MergeOutcome, MergeSource, MergeState, ObjectId,
    ResolutionReport, ResolutionStrategy, ResolveOptions, Result, RevisionId, SaveOptions, SnapshotId, TrackedConflict, VcsError, WorktreeHead, WorktreeMeta,
    WorktreeStatus, encode_snapshot,
    error::corrupt,
    paths::rebase_media_paths,
    repo::{Heads, Repository, branch_tip, checkpoint},
    snapshot::check_size,
    store::{FileLock, ensure_dir, exists, missing, not_found, now, optional, read_bounded, read_json, replace, require_dir, sync_dir, write_json, write_new},
    validate_branch_name, validate_worktree_id,
};

const WORKTREE_FORMAT: &str = "botanical.vcs.worktree";
const MERGE_FORMAT: &str = "botanical.vcs.merge";
pub(crate) const WORKTREE_STAGING_PREFIX: &str = ".staging-";

impl Repository {
    pub fn create_worktree(&self, id: &str, head: WorktreeHead) -> Result<WorktreeMeta> {
        validate_worktree_id(id)?;
        let _repo = self.lock()?;
        let target = self.resolve_head(&head)?;
        if let WorktreeHead::Attached { branch } = &head {
            self.require_unoccupied(branch, None)?;
        }
        self.install_worktree(id, head, &self.read_commit(target)?, None)
    }

    pub fn create_worktree_on_new_branch(&self, id: &str, branch: &str, target: CommitId) -> Result<WorktreeMeta> {
        validate_worktree_id(id)?;
        let _repo = self.lock()?;
        let mut heads = self.heads_with_new_branch(branch, target)?;
        let head = WorktreeHead::Attached { branch: branch.into() };
        let (staged, meta) = self.stage_worktree(id, head, &self.read_commit(target)?, None)?;
        self.write_heads(&heads)?;
        if let Err(error) = fs::rename(staged.path(), self.worktrees_dir().join(id)) {
            heads.remove(branch);
            self.write_heads(&heads)?;
            return Err(error.into());
        }
        sync_dir(&self.worktrees_dir())?;
        Ok(meta)
    }

    pub fn list_worktrees(&self) -> Result<Vec<WorktreeMeta>> {
        let _repo = self.lock()?;
        self.registered_worktrees()
    }

    pub fn remove_worktree(&self, id: &str, force: bool) -> Result<()> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        if !force {
            worktree.require_no_merge()?;
            require_clean(&self.status_locked(&worktree)?)?;
        }
        let retired = self.staging_directory()?;
        fs::rename(&worktree.dir, retired.path().join("retired"))?;
        sync_dir(retired.path())?;
        sync_dir(&self.worktrees_dir())?;
        // Drop the OS handle before removing the retired directory.
        drop(worktree);
        retired.close()?;
        Ok(())
    }

    pub fn worktree_status(&self, id: &str) -> Result<WorktreeStatus> {
        let _repo = self.lock()?;
        self.status_locked(&self.lock_worktree(id)?)
    }

    /// Load the project and compare-and-swap token for a later save.
    pub fn load_working(&self, id: &str) -> Result<(Project, RevisionId, WorktreeMeta)> {
        let worktree = self.lock_worktree(id)?;
        let meta = worktree.meta()?;
        let project = worktree.working(&meta)?;
        Ok((project, meta.working_revision, meta))
    }

    pub fn save_working(&self, id: &str, project: &Project, opts: SaveOptions) -> Result<RevisionId> {
        let worktree = self.lock_worktree(id)?;
        let mut meta = worktree.meta()?;
        if worktree.merge_state()?.is_some() {
            crate::merge::validate_resolution(project)?;
        }
        check_revision(opts.expected_revision, meta.working_revision)?;
        worktree.working_bytes(&meta)?;
        let bytes = working_bytes(project)?;
        let revision = revision(&bytes);
        if revision != meta.working_revision {
            // A concurrent GC must take this worktree lock before it can sweep. Validate these
            // references while holding it so a caller cannot save a cache entry already swept.
            for (id, ext) in self.project_artifacts(project, &worktree.document()) {
                self.verify_artifact(id, &ext)?;
            }
            meta.working_revision = revision;
            meta.updated_at = now();
            worktree.prepare(&meta, Some(&bytes), Publication::Worktree)?;
            worktree.recover()?;
        }
        Ok(revision)
    }

    pub fn load_view(&self, id: &str) -> Result<Option<ProjectView>> {
        let worktree = self.lock_worktree(id)?;
        optional(read_json(&worktree.dir.join("view.json")))
    }

    pub fn save_view(&self, id: &str, view: &ProjectView) -> Result<()> {
        let worktree = self.lock_worktree(id)?;
        write_json(&worktree.dir.join("view.json"), view)
    }

    /// Publish the saved working project as a checkpoint.
    pub fn commit(&self, id: &str, opts: CommitOptions) -> Result<Commit> {
        self.commit_observed(id, opts, &mut |_| {})
    }

    fn commit_observed(&self, id: &str, opts: CommitOptions, observe: &mut impl FnMut(CommitStage)) -> Result<Commit> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        self.commit_locked(&worktree, opts, observe)
    }

    fn commit_locked(&self, worktree: &LockedWorktree<'_>, mut opts: CommitOptions, observe: &mut impl FnMut(CommitStage)) -> Result<Commit> {
        let meta = worktree.meta()?;
        let merge = worktree.merge_state()?;
        if let Some(state) = &merge {
            let count = state.summary().open_conflicts;
            if count != 0 {
                return Err(VcsError::UnresolvedConflicts { worktree: meta.id, count });
            }
            opts.extra_parents = vec![state.theirs];
        }
        let heads = self.heads()?;
        let head = resolve_head(&heads, &meta.head)?;
        if let Some(expected) = opts.expected_revision {
            check_revision(expected, meta.working_revision)?;
        }
        if let Some(expected) = opts.expected_head {
            check_head(expected, head)?;
        }
        check_head(meta.base_commit, head)?;
        let parent = self.read_commit(head)?;
        let parents = self.commit_parents(head, &opts.extra_parents)?;
        let mut project = worktree.working(&meta)?;
        if merge.is_some() {
            crate::merge::validate_resolution(&project)?;
        }
        rebase_media_paths(&mut project, &worktree.document(), &self.document())?;
        let previous = if let Some(state) = &merge { self.merge_artifacts(&project, state.ours, state.theirs)? } else { parent.payload.artifacts.clone() };
        let artifacts = self.collect_artifacts(&mut project, Some(&worktree.dir.join("generated")), &previous, &opts.cache_items, opts.artifact_policy)?;
        observe(CommitStage::ArtifactsWritten);
        let (snapshot, bytes) = encode_snapshot(&project)?;
        if !opts.allow_empty && parents.len() == 1 && artifacts == parent.payload.artifacts && self.matches_commit(&project, snapshot, &parent)? {
            return Err(VcsError::EmptyCommit);
        }
        self.write_snapshot(snapshot, &bytes)?;
        observe(CommitStage::SnapshotWritten);
        let commit = self.write_commit(checkpoint(snapshot, parents, artifacts, opts.author, opts.message))?;
        observe(CommitStage::CommitWritten);
        rebase_media_paths(&mut project, &self.document(), &worktree.document())?;
        let bytes = working_bytes(&project)?;
        worktree.publish_checkpoint_observed(
            meta,
            heads,
            commit.id,
            &bytes,
            if merge.is_some() { MergeStateUpdate::Remove } else { MergeStateUpdate::Unchanged },
            observe,
        )?;
        Ok(commit)
    }

    /// Merge into a clean worktree. Dry runs leave refs, metadata and working bytes alone.
    pub fn merge_into_worktree(&self, id: &str, source: MergeSource, opts: MergeOptions) -> Result<MergeOutcome> {
        self.merge_observed(id, source, opts, &mut |_| {})
    }

    fn merge_observed(&self, id: &str, source: MergeSource, opts: MergeOptions, observe: &mut impl FnMut(CommitStage)) -> Result<MergeOutcome> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        worktree.require_no_merge()?;
        let mut meta = worktree.meta()?;
        let heads = self.heads()?;
        let ours = resolve_head(&heads, &meta.head)?;
        if let Some(expected) = opts.expected_head {
            check_head(expected, ours)?;
        }
        if let Some(expected) = opts.expected_revision {
            check_revision(expected, meta.working_revision)?;
        }
        require_clean(&self.status_locked(&worktree)?)?;
        check_head(meta.base_commit, ours)?;
        let (theirs, source_label) = match source {
            MergeSource::Branch(branch) => {
                validate_branch_name(&branch)?;
                (branch_tip(&heads, &branch)?, branch)
            }
            MergeSource::Commit(commit) => (commit, commit.to_string()),
        };
        let base = self.require_merge_base(ours, theirs)?;
        if base == theirs {
            return Ok(MergeOutcome::AlreadyUpToDate { head: ours });
        }
        if base == ours && opts.allow_fast_forward && opts.auto_commit {
            if !opts.dry_run {
                let bytes = self.materialize(&self.read_commit(theirs)?, &worktree.document())?;
                worktree.publish_checkpoint_observed(meta, heads, theirs, &bytes, MergeStateUpdate::Unchanged, observe)?;
            }
            return Ok(MergeOutcome::FastForward { from: ours, to: theirs });
        }
        let crate::ProjectMergeResult { mut project, conflicts, stats, warnings } = self.combine_commits(base, ours, theirs, &opts.project)?;
        let mut working_revision = None;
        let mut commit = None;
        if !opts.dry_run {
            if conflicts.is_empty() && opts.auto_commit {
                let previous = self.merge_artifacts(&project, ours, theirs)?;
                let policy = ArtifactPolicy { cache_narrations: false, cache_generated: false, ..Default::default() };
                let artifacts = self.collect_artifacts(&mut project, None, &previous, &BTreeSet::new(), policy)?;
                let (snapshot, bytes) = encode_snapshot(&project)?;
                self.write_snapshot(snapshot, &bytes)?;
                observe(CommitStage::SnapshotWritten);
                let merged = self.write_commit(checkpoint(snapshot, vec![ours, theirs], artifacts, opts.author, opts.message))?;
                observe(CommitStage::CommitWritten);
                rebase_media_paths(&mut project, &self.document(), &worktree.document())?;
                worktree.publish_checkpoint_observed(meta, heads, merged.id, &working_bytes(&project)?, MergeStateUpdate::Unchanged, observe)?;
                commit = Some(merged.id);
            } else {
                for (id, ext) in self.project_artifacts(&project, &self.document()) {
                    self.verify_artifact(id, &ext)?;
                }
                let (initial_snapshot, bytes) = encode_snapshot(&project)?;
                self.write_snapshot(initial_snapshot, &bytes)?;
                observe(CommitStage::SnapshotWritten);
                let state = MergeState {
                    format: MERGE_FORMAT.into(),
                    version: 1,
                    base,
                    ours,
                    theirs,
                    source_label,
                    message: opts.message,
                    author: opts.author,
                    initial_snapshot,
                    conflicts: conflicts.iter().cloned().map(|conflict| TrackedConflict { conflict, status: ConflictStatus::Open }).collect(),
                    stats: stats.clone(),
                    warnings: warnings.clone(),
                    started_at: now(),
                };
                working_revision = Some(self.stage_merge(&worktree, &mut meta, &project, &state, observe)?);
            }
        }
        if conflicts.is_empty() {
            Ok(MergeOutcome::Merged { base, ours, theirs, commit, working_revision, stats, warnings })
        } else {
            Ok(MergeOutcome::Conflicts { base, ours, theirs, working_revision, project: Box::new(project), conflicts, stats, warnings })
        }
    }

    fn merge_artifacts(&self, project: &Project, ours: CommitId, theirs: CommitId) -> Result<BTreeMap<EntityUid, crate::ArtifactRecord>> {
        let mut previous = self.read_commit(theirs)?.payload.artifacts;
        for (uid, record) in self.read_commit(ours)?.payload.artifacts {
            let selected = project.items.values().find(|item| item.uid == Some(uid)).and_then(|item| item.as_media());
            if selected.is_some_and(
                |media| matches!(&media.media, filmcraft_project::MediaRef::File { path } if path == &crate::paths::artifact_rel_path(record.id, &record.ext)),
            ) {
                previous.insert(uid, record);
            }
        }
        Ok(previous)
    }

    fn stage_merge(
        &self,
        worktree: &LockedWorktree<'_>,
        meta: &mut WorktreeMeta,
        project: &Project,
        state: &MergeState,
        observe: &mut impl FnMut(CommitStage),
    ) -> Result<RevisionId> {
        let mut project = project.clone();
        rebase_media_paths(&mut project, &self.document(), &worktree.document())?;
        let bytes = working_bytes(&project)?;
        meta.working_revision = revision(&bytes);
        meta.updated_at = now();
        write_json(&worktree.dir.join(".merge.next"), state)?;
        observe(CommitStage::MergeStaged);
        worktree.prepare_with_merge(meta, Some(&bytes), Publication::Worktree, MergeStateUpdate::Stage, observe)?;
        worktree.recover_observed(observe)?;
        Ok(meta.working_revision)
    }

    pub fn merge_state(&self, id: &str) -> Result<Option<MergeState>> {
        self.lock_worktree(id)?.merge_state()
    }

    pub fn resolve_conflict(&self, id: &str, conflict_id: &str, strategy: ResolutionStrategy, opts: ResolveOptions) -> Result<(ResolutionReport, RevisionId)> {
        let (mut reports, revision) = self.resolve_observed(id, Some(conflict_id), strategy, opts, &mut |_| {})?;
        let report = reports.pop().ok_or_else(|| not_found("conflict", conflict_id))?;
        Ok((report, revision))
    }

    pub fn resolve_all_conflicts(&self, id: &str, strategy: ResolutionStrategy, opts: ResolveOptions) -> Result<(Vec<ResolutionReport>, RevisionId)> {
        self.resolve_observed(id, None, strategy, opts, &mut |_| {})
    }

    fn resolve_observed(
        &self,
        id: &str,
        conflict_id: Option<&str>,
        strategy: ResolutionStrategy,
        opts: ResolveOptions,
        observe: &mut impl FnMut(CommitStage),
    ) -> Result<(Vec<ResolutionReport>, RevisionId)> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        let mut meta = worktree.meta()?;
        if let Some(expected) = opts.expected_revision {
            check_revision(expected, meta.working_revision)?;
        }
        let mut state = worktree.require_merge()?;
        let indices = if let Some(id) = conflict_id {
            let matched = state.conflicts.iter().position(|entry| entry.conflict.id == id);
            let index = if let Some(index) = matched {
                index
            } else {
                let mut matches = state.conflicts.iter().enumerate().filter(|(_, entry)| !id.is_empty() && entry.conflict.id.starts_with(id));
                let (index, _) = matches.next().ok_or_else(|| not_found("conflict", id))?;
                if matches.next().is_some() {
                    return Err(VcsError::Merge { detail: format!("conflict prefix {id:?} is ambiguous") });
                }
                index
            };
            vec![index]
        } else {
            state.conflicts.iter().enumerate().filter_map(|(index, entry)| (entry.status == ConflictStatus::Open).then_some(index)).collect()
        };
        if indices.is_empty() {
            return Ok((vec![], meta.working_revision));
        }
        let mut project = worktree.working(&meta)?;
        rebase_media_paths(&mut project, &worktree.document(), &self.document())?;
        let mut reports = Vec::new();
        for index in indices {
            let entry = &mut state.conflicts[index];
            let artifacts = crate::resolve_project_conflict(&mut project, entry, strategy)?;
            let created_tracks = artifacts.created_tracks.clone();
            let conflict_id = entry.conflict.id.clone();
            entry.status = ConflictStatus::Resolved { strategy, resolved_at: now(), note: opts.note.clone(), artifacts };
            reports.push(ResolutionReport { conflict_id, strategy, created_tracks, remaining_open: state.summary().open_conflicts });
        }
        for (id, ext) in self.project_artifacts(&project, &self.document()) {
            self.verify_artifact(id, &ext)?;
        }
        let revision = self.stage_merge(&worktree, &mut meta, &project, &state, observe)?;
        Ok((reports, revision))
    }

    pub fn finish_merge(&self, id: &str, opts: FinishMergeOptions) -> Result<Commit> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        let state = worktree.require_merge()?;
        self.commit_locked(
            &worktree,
            CommitOptions {
                author: opts.author.unwrap_or(state.author),
                message: opts.message.unwrap_or(state.message),
                expected_revision: opts.expected_revision,
                ..CommitOptions::default()
            },
            &mut |_| {},
        )
    }

    pub fn abort_merge(&self, id: &str) -> Result<WorktreeMeta> {
        self.abort_observed(id, &mut |_| {})
    }

    fn abort_observed(&self, id: &str, observe: &mut impl FnMut(CommitStage)) -> Result<WorktreeMeta> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        let state = worktree.require_merge()?;
        let mut meta = worktree.meta()?;
        check_head(state.ours, self.resolve_head(&meta.head)?)?;
        let bytes = self.materialize(&self.read_commit(state.ours)?, &worktree.document())?;
        meta.working_revision = revision(&bytes);
        meta.updated_at = now();
        worktree.prepare_with_merge(&meta, Some(&bytes), Publication::Worktree, MergeStateUpdate::Remove, observe)?;
        worktree.recover_observed(observe)?;
        Ok(meta)
    }

    pub fn switch_branch(&self, id: &str, branch: &str, force: bool) -> Result<WorktreeMeta> {
        validate_branch_name(branch)?;
        self.checkout(id, WorktreeHead::Attached { branch: branch.into() }, force)
    }

    pub fn create_branch_and_switch(&self, id: &str, branch: &str, target: CommitId) -> Result<WorktreeMeta> {
        let _repo = self.lock()?;
        let heads = self.heads_with_new_branch(branch, target)?;
        let worktree = self.lock_worktree(id)?;
        worktree.require_no_merge()?;
        require_clean(&self.status_locked(&worktree)?)?;
        let head = WorktreeHead::Attached { branch: branch.into() };
        let publication = Publication::Branch { branch: branch.into(), target, renamed_from: None };
        let meta = self.prepare_reset(&worktree, worktree.meta()?, head, target, publication)?;
        self.write_heads(&heads)?;
        worktree.recover()?;
        Ok(meta)
    }

    pub fn checkout_commit(&self, id: &str, commit: CommitId, force: bool) -> Result<WorktreeMeta> {
        self.checkout(id, WorktreeHead::Detached { commit }, force)
    }

    pub fn discard_changes(&self, id: &str) -> Result<WorktreeMeta> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        worktree.require_no_merge()?;
        let meta = worktree.meta()?;
        let commit = self.resolve_head(&meta.head)?;
        self.reset_worktree(&worktree, meta.clone(), meta.head, commit)
    }

    fn checkout(&self, id: &str, head: WorktreeHead, force: bool) -> Result<WorktreeMeta> {
        let _repo = self.lock()?;
        let worktree = self.lock_worktree(id)?;
        worktree.require_no_merge()?;
        let target = self.resolve_head(&head)?;
        if let WorktreeHead::Attached { branch } = &head {
            self.require_unoccupied(branch, Some(id))?;
        }
        if !force {
            require_clean(&self.status_locked(&worktree)?)?;
        }
        self.reset_worktree(&worktree, worktree.meta()?, head, target)
    }

    fn reset_worktree(&self, worktree: &LockedWorktree<'_>, meta: WorktreeMeta, head: WorktreeHead, target: CommitId) -> Result<WorktreeMeta> {
        let meta = self.prepare_reset(worktree, meta, head, target, Publication::Worktree)?;
        worktree.recover()?;
        Ok(meta)
    }

    fn prepare_reset(
        &self,
        worktree: &LockedWorktree<'_>,
        mut meta: WorktreeMeta,
        head: WorktreeHead,
        target: CommitId,
        publication: Publication,
    ) -> Result<WorktreeMeta> {
        let bytes = self.materialize(&self.read_commit(target)?, &worktree.document())?;
        meta.head = head;
        meta.base_commit = target;
        meta.working_revision = revision(&bytes);
        meta.updated_at = now();
        worktree.prepare(&meta, Some(&bytes), publication)?;
        Ok(meta)
    }

    fn status_locked(&self, worktree: &LockedWorktree<'_>) -> Result<WorktreeStatus> {
        let meta = worktree.meta()?;
        let head_commit = self.resolve_head(&meta.head)?;
        let mut project = worktree.working(&meta)?;
        rebase_media_paths(&mut project, &worktree.document(), &self.document())?;
        let snapshot = SnapshotId(ObjectId::sha256(&filmcraft_format::encode(&project, false)));
        let dirty = !self.matches_commit(&project, snapshot, &self.read_commit(head_commit)?)?;
        Ok(WorktreeStatus {
            id: meta.id,
            head: meta.head,
            head_commit,
            base_commit: meta.base_commit,
            head_moved_since_base: head_commit != meta.base_commit,
            working_revision: meta.working_revision,
            dirty,
            merge: worktree.merge_state()?.map(|state| state.summary()),
        })
    }

    fn matches_commit(&self, project: &Project, snapshot: SnapshotId, parent: &Commit) -> Result<bool> {
        if snapshot == parent.payload.snapshot {
            return Ok(true);
        }
        // Snapshot bytes include the schema version and generator. Compare decoded projects
        // too so reopening history in a newer editor does not itself count as an edit.
        Ok(*project == self.read_commit_project(parent)?)
    }

    fn commit_parents(&self, head: CommitId, extra_parents: &[CommitId]) -> Result<Vec<CommitId>> {
        let mut parents = vec![head];
        let mut unique = BTreeSet::from([head]);
        for &parent in extra_parents {
            if !unique.insert(parent) {
                return Err(corrupt(format!("duplicate parent {parent}")));
            }
            self.read_commit(parent)?;
            parents.push(parent);
        }
        Ok(parents)
    }

    pub(crate) fn resolve_head(&self, head: &WorktreeHead) -> Result<CommitId> {
        resolve_head(&self.heads()?, head)
    }

    pub(crate) fn require_unoccupied(&self, branch: &str, except: Option<&str>) -> Result<()> {
        if let Some(worktree) = self.branch_owners()?.remove(branch)
            && Some(worktree.as_str()) != except
        {
            return Err(VcsError::BranchCheckedOut { branch: branch.into(), worktree });
        }
        Ok(())
    }

    pub(crate) fn branch_owners(&self) -> Result<BTreeMap<String, String>> {
        let mut owners = BTreeMap::new();
        for meta in self.registered_worktrees()? {
            if let WorktreeHead::Attached { branch } = meta.head
                && owners.insert(branch.clone(), meta.id).is_some()
            {
                return Err(corrupt(format!("multiple worktrees own branch {branch:?}")));
            }
        }
        Ok(owners)
    }

    pub(crate) fn install_worktree(&self, id: &str, head: WorktreeHead, commit: &Commit, view: Option<&ProjectView>) -> Result<WorktreeMeta> {
        let (staged, meta) = self.stage_worktree(id, head, commit, view)?;
        fs::rename(staged.path(), self.worktrees_dir().join(id))?;
        sync_dir(&self.worktrees_dir())?;
        Ok(meta)
    }

    fn stage_worktree(&self, id: &str, head: WorktreeHead, commit: &Commit, view: Option<&ProjectView>) -> Result<(tempfile::TempDir, WorktreeMeta)> {
        let dir = self.worktrees_dir().join(id);
        match fs::symlink_metadata(&dir) {
            Ok(_) => return Err(exists("worktree", id)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let staged = self.staging_directory()?;
        let bytes = self.materialize(commit, &dir.join("project.botproj"))?;
        let time = now();
        let meta = WorktreeMeta {
            format: WORKTREE_FORMAT.into(),
            version: 1,
            id: id.into(),
            head,
            base_commit: commit.id,
            working_revision: revision(&bytes),
            created_at: time,
            updated_at: time,
        };
        let identity = EntityUid::fresh().to_string();
        write_new(&staged.path().join(".lock"), identity.as_bytes())?;
        write_new(&staged.path().join(".lock-id"), identity.as_bytes())?;
        write_new(&staged.path().join("project.botproj"), &bytes)?;
        write_json(&staged.path().join("worktree.json"), &meta)?;
        if let Some(view) = view {
            write_json(&staged.path().join("view.json"), view)?;
        }
        ensure_dir(&staged.path().join("generated"))?;
        Ok((staged, meta))
    }

    fn materialize(&self, commit: &Commit, doc: &Path) -> Result<Vec<u8>> {
        let mut project = self.read_commit_project(commit)?;
        rebase_media_paths(&mut project, &self.document(), doc)?;
        working_bytes(&project)
    }

    pub(crate) fn worktrees_dir(&self) -> PathBuf {
        self.root.join("worktrees")
    }

    fn staging_directory(&self) -> Result<tempfile::TempDir> {
        Ok(tempfile::Builder::new().prefix(WORKTREE_STAGING_PREFIX).tempdir_in(self.worktrees_dir())?)
    }

    pub(crate) fn worktree_ids(&self) -> Result<Vec<String>> {
        require_dir(&self.worktrees_dir())?;
        let mut ids = Vec::new();
        for entry in fs::read_dir(self.worktrees_dir())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str() else { return Err(corrupt("non-UTF-8 worktree ID")) };
            if !id.starts_with(WORKTREE_STAGING_PREFIX) {
                validate_worktree_id(id)?;
                require_dir(&entry.path())?;
                ids.push(id.to_owned());
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    // Settle a pending checkout or rename before its branch name can identify a different update.
    pub(crate) fn finish_branch_updates_using(&self, name: &str) -> Result<()> {
        for id in self.worktree_ids()? {
            let path = self.worktrees_dir().join(&id).join(".pending.json");
            if let Some(pending) = optional(read_json::<Pending>(&path))?
                && let Publication::Branch { branch, renamed_from, .. } = pending.publication
                && (branch == name || renamed_from.as_deref() == Some(name))
            {
                self.lock_worktree(&id)?;
            }
        }
        Ok(())
    }

    fn registered_worktrees(&self) -> Result<Vec<WorktreeMeta>> {
        self.worktree_ids()?
            .iter()
            .map(|id| {
                let dir = self.worktrees_dir().join(id);
                // Saves on other worktrees may proceed concurrently. While holding the repo lock,
                // the registry is stable and the pending metadata identifies the effective HEAD.
                if let Some(pending) = optional(read_json::<Pending>(&dir.join(".pending.json")))?
                    && pending.publication.published(self)?
                {
                    validate_meta(&pending.meta, id)?;
                    return Ok(pending.meta);
                }
                read_meta(&dir, id)
            })
            .collect()
    }

    pub(crate) fn lock_worktree(&self, id: &str) -> Result<LockedWorktree<'_>> {
        validate_worktree_id(id)?;
        require_dir(&self.worktrees_dir())?;
        let dir = self.worktrees_dir().join(id);
        let guard = require_dir(&dir).and_then(|()| FileLock::acquire(&dir.join(".lock"), id, Some(&dir.join(".lock-id"))));
        let _guard = match guard {
            Err(error) if missing(&error) => return Err(not_found("worktree", id)),
            result => result?,
        };
        let worktree = LockedWorktree { repo: self, id: id.into(), dir, _guard };
        worktree.recover()?;
        Ok(worktree)
    }
}

pub(crate) struct LockedWorktree<'a> {
    repo: &'a Repository,
    id: String,
    pub(crate) dir: PathBuf,
    _guard: FileLock,
}

impl LockedWorktree<'_> {
    pub(crate) fn document(&self) -> PathBuf {
        self.dir.join("project.botproj")
    }

    pub(crate) fn meta(&self) -> Result<WorktreeMeta> {
        read_meta(&self.dir, &self.id)
    }

    pub(crate) fn working(&self, meta: &WorktreeMeta) -> Result<Project> {
        Ok(filmcraft_format::decode(&self.working_bytes(meta)?)?.project)
    }

    pub(crate) fn merge_state(&self) -> Result<Option<MergeState>> {
        optional(self.read_merge(&self.dir.join("merge.json"), &self.meta()?))
    }

    fn read_merge(&self, path: &Path, meta: &WorktreeMeta) -> Result<MergeState> {
        let state: MergeState = read_json(path)?;
        if state.format != MERGE_FORMAT || state.version != 1 || state.ours != meta.base_commit {
            return Err(corrupt(format!("invalid merge state for {:?}", self.id)));
        }
        let ids = state.conflicts.iter().map(|entry| &entry.conflict.id).collect::<BTreeSet<_>>();
        if ids.len() != state.conflicts.len() || state.stats.conflicts != ids.len() {
            return Err(corrupt(format!("inconsistent conflict list for {:?}", self.id)));
        }
        Ok(state)
    }

    fn require_merge(&self) -> Result<MergeState> {
        self.merge_state()?.ok_or_else(|| VcsError::NoMergeInProgress { worktree: self.id.clone() })
    }

    fn require_no_merge(&self) -> Result<()> {
        if self.merge_state()?.is_some() {
            return Err(VcsError::MergeInProgress { worktree: self.id.clone() });
        }
        Ok(())
    }

    fn working_bytes(&self, meta: &WorktreeMeta) -> Result<Vec<u8>> {
        let bytes = read_bounded(&self.document(), MAX_PROJECT_BYTES)?;
        if revision(&bytes) != meta.working_revision {
            return Err(corrupt(format!("worktree {:?} project revision does not match its metadata", self.id)));
        }
        Ok(bytes)
    }

    fn publish_checkpoint_observed(
        &self,
        mut meta: WorktreeMeta,
        mut heads: Heads,
        target: CommitId,
        bytes: &[u8],
        merge_state: MergeStateUpdate,
        observe: &mut impl FnMut(CommitStage),
    ) -> Result<()> {
        let updated_revision = revision(bytes);
        let updated_project = (updated_revision != meta.working_revision).then_some(bytes);
        let publication = match &mut meta.head {
            WorktreeHead::Attached { branch } => {
                heads.insert(branch.clone(), target);
                Publication::Branch { branch: branch.clone(), target, renamed_from: None }
            }
            WorktreeHead::Detached { commit } => {
                *commit = target;
                Publication::Worktree
            }
        };
        meta.base_commit = target;
        meta.working_revision = updated_revision;
        meta.updated_at = now();
        let update_refs = matches!(publication, Publication::Branch { .. });
        self.prepare_with_merge(&meta, updated_project, publication, merge_state, observe)?;
        if update_refs {
            self.repo.write_heads(&heads)?;
            observe(CommitStage::RefPublished);
        }
        self.recover_observed(observe)
    }

    pub(crate) fn prepare_rename(&self, branch: &str, target: CommitId) -> Result<()> {
        let mut meta = self.meta()?;
        let WorktreeHead::Attached { branch: old } = &mut meta.head else {
            return Err(corrupt("renaming a detached worktree"));
        };
        let previous = std::mem::replace(old, branch.into());
        meta.updated_at = now();
        self.prepare(&meta, None, Publication::Branch { branch: branch.into(), target, renamed_from: Some(previous) })
    }

    fn prepare(&self, meta: &WorktreeMeta, project: Option<&[u8]>, publication: Publication) -> Result<()> {
        self.prepare_with_merge(meta, project, publication, MergeStateUpdate::Unchanged, &mut |_| {})
    }

    fn prepare_with_merge(
        &self,
        meta: &WorktreeMeta,
        project: Option<&[u8]>,
        publication: Publication,
        merge_state: MergeStateUpdate,
        observe: &mut impl FnMut(CommitStage),
    ) -> Result<()> {
        if let Some(bytes) = project {
            replace(&self.dir.join(".project.next"), bytes)?;
            observe(CommitStage::ProjectStaged);
        }
        write_json(&self.dir.join(".pending.json"), &Pending { meta: meta.clone(), project_staged: project.is_some(), publication, merge_state })?;
        observe(CommitStage::UpdatePrepared);
        Ok(())
    }

    pub(crate) fn recover(&self) -> Result<()> {
        self.recover_observed(&mut |_| {})
    }

    fn recover_observed(&self, observe: &mut impl FnMut(CommitStage)) -> Result<()> {
        let journal = self.dir.join(".pending.json");
        let staged = self.dir.join(".project.next");
        let staged_merge = self.dir.join(".merge.next");
        let merge_path = self.dir.join("merge.json");
        let Some(pending) = optional(read_json::<Pending>(&journal))? else {
            self.remove_staged_project(&staged)?;
            self.remove_staged_project(&staged_merge)?;
            return Ok(());
        };
        validate_meta(&pending.meta, &self.id)?;
        if pending.publication.published(self.repo)? {
            if pending.project_staged
                && let Some(bytes) = optional(read_bounded(&staged, MAX_PROJECT_BYTES))?
            {
                if revision(&bytes) != pending.meta.working_revision {
                    return Err(corrupt("staged project does not match pending revision"));
                }
                fs::rename(&staged, self.document())?;
                sync_dir(&self.dir)?;
                observe(CommitStage::ProjectPublished);
            }
            self.working_bytes(&pending.meta)?;
            match pending.merge_state {
                MergeStateUpdate::Unchanged => {}
                MergeStateUpdate::Stage => {
                    if optional(self.read_merge(&staged_merge, &pending.meta))?.is_some() {
                        fs::rename(&staged_merge, &merge_path)?;
                        sync_dir(&self.dir)?;
                    } else {
                        self.read_merge(&merge_path, &pending.meta)?;
                    }
                    observe(CommitStage::MergePublished);
                }
                MergeStateUpdate::Remove => {
                    self.remove_staged_project(&merge_path)?;
                    observe(CommitStage::MergePublished);
                }
            }
            write_json(&self.dir.join("worktree.json"), &pending.meta)?;
            observe(CommitStage::MetadataPublished);
        } else {
            if pending.project_staged {
                self.remove_staged_project(&staged)?;
            }
            self.remove_staged_project(&staged_merge)?;
        }
        fs::remove_file(journal)?;
        sync_dir(&self.dir)?;
        Ok(())
    }

    fn remove_staged_project(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Ok(()) => sync_dir(&self.dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn read_meta(dir: &Path, id: &str) -> Result<WorktreeMeta> {
    let meta = read_json(&dir.join("worktree.json"))?;
    validate_meta(&meta, id)?;
    Ok(meta)
}

fn validate_meta(meta: &WorktreeMeta, id: &str) -> Result<()> {
    if meta.format != WORKTREE_FORMAT || meta.version != 1 || meta.id != id {
        return Err(corrupt(format!("invalid worktree metadata for {id:?}")));
    }
    match &meta.head {
        WorktreeHead::Attached { branch } => validate_branch_name(branch),
        WorktreeHead::Detached { commit } if *commit != meta.base_commit => Err(corrupt("detached HEAD does not match its base")),
        WorktreeHead::Detached { .. } => Ok(()),
    }
}

pub(crate) fn resolve_head(heads: &Heads, head: &WorktreeHead) -> Result<CommitId> {
    match head {
        WorktreeHead::Attached { branch } => branch_tip(heads, branch),
        WorktreeHead::Detached { commit } => Ok(*commit),
    }
}

fn revision(bytes: &[u8]) -> RevisionId {
    RevisionId(ObjectId::sha256(bytes))
}

fn working_bytes(project: &Project) -> Result<Vec<u8>> {
    let mut project = project.clone();
    project.ensure_graphic_layer_uids();
    project.ensure_entity_uids();
    let mut bytes = filmcraft_format::encode(&project, true);
    if bytes.len() as u64 > MAX_PROJECT_BYTES {
        bytes = filmcraft_format::encode(&project, false);
    }
    check_size(bytes.len())?;
    filmcraft_format::decode(&bytes)?;
    Ok(bytes)
}

fn check_revision(expected: RevisionId, actual: RevisionId) -> Result<()> {
    if expected != actual {
        return Err(VcsError::StaleRevision { expected: expected.to_string(), actual: actual.to_string() });
    }
    Ok(())
}

fn check_head(expected: CommitId, actual: CommitId) -> Result<()> {
    if expected != actual {
        return Err(VcsError::StaleHead { expected: expected.to_string(), actual: actual.to_string() });
    }
    Ok(())
}

fn require_clean(status: &WorktreeStatus) -> Result<()> {
    if status.dirty {
        return Err(VcsError::DirtyWorktree { worktree: status.id.clone() });
    }
    Ok(())
}

// The journal is published only after the replacement project is durable. A worktree-only
// change commits at journal publication. An attached checkpoint, new branch checkout, or rename
// commits at refs publication. Recovery can then finish under either the worktree lock or both locks.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    meta: WorktreeMeta,
    project_staged: bool,
    publication: Publication,
    #[serde(default)]
    merge_state: MergeStateUpdate,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
enum MergeStateUpdate {
    #[default]
    Unchanged,
    Stage,
    Remove,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Publication {
    Worktree,
    Branch { branch: String, target: CommitId, renamed_from: Option<String> },
}

impl Publication {
    fn published(&self, repo: &Repository) -> Result<bool> {
        match self {
            Self::Worktree => Ok(true),
            Self::Branch { branch, target, renamed_from } => {
                let heads = repo.heads()?;
                Ok(heads.get(branch) == Some(target) && renamed_from.as_ref().is_none_or(|old| !heads.contains_key(old)))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitStage {
    ArtifactsWritten,
    SnapshotWritten,
    CommitWritten,
    MergeStaged,
    ProjectStaged,
    UpdatePrepared,
    RefPublished,
    ProjectPublished,
    MergePublished,
    MetadataPublished,
}

#[cfg(test)]
mod crash_tests;
