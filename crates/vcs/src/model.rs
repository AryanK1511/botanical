use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use filmcraft_project::EntityUid;
use serde::{Deserialize, Serialize};

use crate::{ArtifactId, CommitId, DEFAULT_BRANCH, RevisionId, SnapshotId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoMeta {
    pub format: String,
    pub layout_version: u32,
    pub repo_id: EntityUid,
    pub default_branch: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    pub kind: AuthorKind,
}

impl Default for Author {
    fn default() -> Self {
        Self { name: "Botanical".into(), kind: AuthorKind::System }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthorKind {
    User,
    Agent,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactKind {
    Narration,
    Voiceover,
    PastedImage,
    Generated,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRecord {
    pub id: ArtifactId,
    pub size: u64,
    pub ext: String,
    pub original_name: String,
    pub kind: ArtifactKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitPayload {
    pub format: String,
    pub version: u32,
    pub parents: Vec<CommitId>,
    pub snapshot: SnapshotId,
    pub schema_version: u32,
    pub artifacts: BTreeMap<EntityUid, ArtifactRecord>,
    pub created_at: DateTime<Utc>,
    pub author: Author,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: CommitId,
    pub payload: CommitPayload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum WorktreeHead {
    Attached { branch: String },
    Detached { commit: CommitId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeMeta {
    pub format: String,
    pub version: u32,
    pub id: String,
    pub head: WorktreeHead,
    pub base_commit: CommitId,
    pub working_revision: RevisionId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug)]
pub struct ArtifactPolicy {
    pub max_artifact_bytes: u64,
    pub cache_narrations: bool,
    pub cache_generated: bool,
}

impl Default for ArtifactPolicy {
    fn default() -> Self {
        Self { max_artifact_bytes: 64 << 20, cache_narrations: true, cache_generated: true }
    }
}

#[derive(Clone, Debug)]
pub struct InitOptions {
    pub default_branch: String,
    pub message: String,
    pub author: Author,
}

impl Default for InitOptions {
    fn default() -> Self {
        Self { default_branch: DEFAULT_BRANCH.into(), message: "Initial checkpoint".into(), author: Author::default() }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CommitOptions {
    pub message: String,
    pub author: Author,
    pub allow_empty: bool,
    pub expected_revision: Option<RevisionId>,
    pub expected_head: Option<CommitId>,
    pub cache_items: BTreeSet<EntityUid>,
    pub artifact_policy: ArtifactPolicy,
    /// Additional parents, after the current HEAD. Supply these when recording a merge.
    pub extra_parents: Vec<CommitId>,
}

#[derive(Clone, Copy, Debug)]
pub struct SaveOptions {
    pub expected_revision: RevisionId,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ExportOptions {
    pub copy_artifacts: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeStatus {
    pub id: String,
    pub head: WorktreeHead,
    pub head_commit: CommitId,
    pub base_commit: CommitId,
    pub head_moved_since_base: bool,
    pub working_revision: RevisionId,
    pub dirty: bool,
    pub merge: Option<MergeStatusSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub commit: CommitId,
    pub checked_out_in: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyReport {
    pub commits_checked: usize,
    pub snapshots_checked: usize,
    pub artifacts_checked: usize,
    pub worktrees_checked: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub removed_commits: usize,
    pub removed_snapshots: usize,
    pub removed_artifacts: usize,
    pub reclaimed_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeState {
    pub format: String,
    pub version: u32,
    pub base: CommitId,
    pub ours: CommitId,
    pub theirs: CommitId,
    pub source_label: String,
    pub message: String,
    pub author: Author,
    pub initial_snapshot: SnapshotId,
    pub conflicts: Vec<crate::TrackedConflict>,
    pub stats: crate::MergeStats,
    pub warnings: Vec<crate::MergeWarning>,
    pub started_at: DateTime<Utc>,
}

impl MergeState {
    pub fn summary(&self) -> MergeStatusSummary {
        let open_conflicts = self.conflicts.iter().filter(|entry| entry.status == crate::ConflictStatus::Open).count();
        MergeStatusSummary {
            theirs: self.theirs,
            source_label: self.source_label.clone(),
            total_conflicts: self.conflicts.len(),
            open_conflicts,
            resolved_conflicts: self.conflicts.len() - open_conflicts,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeStatusSummary {
    pub theirs: CommitId,
    pub source_label: String,
    pub total_conflicts: usize,
    pub open_conflicts: usize,
    pub resolved_conflicts: usize,
}

#[derive(Clone, Debug, Default)]
pub struct FinishMergeOptions {
    pub message: Option<String>,
    pub author: Option<Author>,
    pub expected_revision: Option<RevisionId>,
}
