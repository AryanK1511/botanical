use thiserror::Error;

pub type Result<T> = std::result::Result<T, VcsError>;

#[derive(Debug, Error)]
pub enum VcsError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Format(#[from] filmcraft_format::FormatError),
    #[error("invalid {kind} name {name:?}: {reason}")]
    InvalidName { kind: &'static str, name: String, reason: &'static str },
    #[error("unsupported repository layout {format:?} version {version}")]
    UnsupportedLayout { format: String, version: u32 },
    #[error("{kind} {id:?} was not found")]
    NotFound { kind: &'static str, id: String },
    #[error("{kind} {id:?} already exists")]
    AlreadyExists { kind: &'static str, id: String },
    #[error("branch {branch:?} is checked out in worktree {worktree:?}")]
    BranchCheckedOut { branch: String, worktree: String },
    #[error("worktree {worktree:?} has uncommitted changes")]
    DirtyWorktree { worktree: String },
    #[error("worktree {worktree:?} has a merge in progress; continue or abort it first")]
    MergeInProgress { worktree: String },
    #[error("worktree {worktree:?} has no merge in progress")]
    NoMergeInProgress { worktree: String },
    #[error("worktree {worktree:?} still has {count} unresolved conflicts")]
    UnresolvedConflicts { worktree: String, count: usize },
    #[error("conflict {conflict_id} does not support {strategy}; allowed strategies: {allowed}")]
    UnsupportedResolution { conflict_id: String, strategy: String, allowed: String },
    #[error("the current project matches its parent checkpoint")]
    EmptyCommit,
    #[error("{target:?} is locked by another operation")]
    Busy { target: String },
    #[error("working revision changed from {expected} to {actual}")]
    StaleRevision { expected: String, actual: String },
    #[error("HEAD changed from {expected} to {actual}")]
    StaleHead { expected: String, actual: String },
    #[error("branch {branch:?} has history outside the default branch")]
    UnmergedBranch { branch: String },
    #[error("artifact {path:?} is {size} bytes, over the {limit} byte limit")]
    ArtifactTooLarge { path: String, size: u64, limit: u64 },
    #[error("commits {ours} and {theirs} share no common starting checkpoint")]
    NoCommonAncestor { ours: String, theirs: String },
    #[error("merge: {detail}")]
    Merge { detail: String },
    #[error("diff preview: {detail}")]
    Preview { detail: String },
    #[error("corrupt history: {detail}")]
    Corrupt { detail: String },
    #[error("invalid path: {detail}")]
    InvalidPath { detail: String },
}

pub(crate) fn corrupt(detail: impl Into<String>) -> VcsError {
    VcsError::Corrupt { detail: detail.into() }
}
