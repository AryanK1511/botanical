//! Local Botanical project history. The model and snapshot codec also build on wasm.
//! Filesystem repositories require native file locking and atomic local filesystem operations.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod diff;
pub mod merge;
pub mod preview;

mod error;
mod id;
mod model;
mod snapshot;
mod validate;

#[cfg(not(target_arch = "wasm32"))]
mod artifacts;
#[cfg(not(target_arch = "wasm32"))]
mod maintenance;
#[cfg(not(target_arch = "wasm32"))]
mod paths;
#[cfg(not(target_arch = "wasm32"))]
mod repo;
#[cfg(not(target_arch = "wasm32"))]
mod store;
#[cfg(not(target_arch = "wasm32"))]
mod worktree;

pub use diff::{DiffOptions, ProjectDiff, diff_projects};
pub use merge::{
    ConflictKind, ConflictStatus, MergeConflict, MergeOptions, MergeOutcome, MergeSource, MergeStats, MergeWarning, ProjectMergeOptions, ProjectMergeResult,
    ResolutionArtifacts, ResolutionReport, ResolutionStrategy, ResolveOptions, TrackedConflict, merge_projects, resolve_project_conflict,
};

pub use preview::{DiffPreview, PreviewOptions, extract_visual_sample_points, render_diff_previews};

pub use error::{Result, VcsError};
pub use id::{ArtifactId, CommitId, ObjectId, RevisionId, SnapshotId};
pub use model::{
    ArtifactKind, ArtifactPolicy, ArtifactRecord, Author, AuthorKind, BranchInfo, Commit, CommitOptions, CommitPayload, ExportOptions, FinishMergeOptions,
    GcReport, InitOptions, MergeState, MergeStatusSummary, RepoMeta, SaveOptions, VerifyReport, WorktreeHead, WorktreeMeta, WorktreeStatus,
};
pub use snapshot::{decode_snapshot, encode_snapshot};
pub use validate::{DEFAULT_BRANCH, DEFAULT_WORKTREE, sanitize_extension, validate_branch_name, validate_worktree_id};

#[cfg(not(target_arch = "wasm32"))]
pub use repo::Repository;
