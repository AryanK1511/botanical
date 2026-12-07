//! The same checkpoint commands serve the desktop control channel, CLI and MCP.

use crate::commands::{CommandSpec, NamedKeys, always};
#[cfg(target_arch = "wasm32")]
use crate::{EngineError, Result, Session};
#[cfg(target_arch = "wasm32")]
use serde_json::Value;

macro_rules! specs {
    ($(($id:literal, $label:literal, $journal:literal, $params:literal)),+ $(,)?) => {
        [$(CommandSpec {
            id: concat!("vcs.", $id),
            label: $label,
            menu: &[],
            shortcut: None,
            params: $params,
            enabled: always,
            run: |session, params| run(session, $id, params),
            journal: $journal,
            named: NamedKeys::NONE,
        }),+]
    };
}

pub(crate) fn commands() -> impl IntoIterator<Item = CommandSpec> {
    specs!(
        ("init", "Initialize Repository", true, r#"{"path":str,"from":str?,"branch":str?,"message":str?,"author":str?,"authorKind":str?,"open":bool?}"#),
        ("open", "Open Worktree", true, r#"{"repo":str,"worktree":str?,"force":bool?}"#),
        ("status", "Worktree Status", false, r#"{"repo":str?,"worktree":str?}"#),
        (
            "commit",
            "Create Checkpoint",
            true,
            r#"{"repo":str?,"worktree":str?,"message":str,"author":str?,"authorKind":str?,"allowEmpty":bool?,"expectedRevision":str?,"expectedHead":str?,"cacheItems":[str]?"#
        ),
        ("log", "Checkpoint History", false, r#"{"repo":str?,"worktree":str?,"rev":str?,"limit":int?}"#),
        ("branch.list", "List Branches", false, r#"{"repo":str?,"worktree":str?}"#),
        ("branch.create", "Create Branch", true, r#"{"repo":str?,"worktree":str?,"name":str,"at":str?,"switch":bool?}"#),
        ("branch.delete", "Delete Branch", true, r#"{"repo":str?,"name":str,"force":bool?}"#),
        ("branch.rename", "Rename Branch", true, r#"{"repo":str?,"old":str,"new":str}"#),
        ("switch", "Switch Worktree", true, r#"{"repo":str?,"worktree":str?,"branch":str?,"rev":str?,"detach":bool?,"force":bool?}"#),
        ("worktree.list", "List Worktrees", false, r#"{"repo":str?,"worktree":str?}"#),
        ("worktree.add", "Add Worktree", true, r#"{"repo":str?,"worktree":str?,"id":str,"branch":str?,"rev":str?,"createBranch":str?}"#),
        ("worktree.remove", "Remove Worktree", true, r#"{"repo":str?,"worktree":str?,"id":str,"force":bool?}"#),
        (
            "diff",
            "Compare Checkpoints",
            false,
            r#"{"repo":str?,"worktree":str?,"from":str?,"to":str?,"previewsDir":str?,"previews":bool?,"maxWidth":int?,"maxPreviews":int?,"sideBySide":bool?,"includeCaptions":bool?,"skipIdentical":bool?}"#
        ),
        (
            "merge",
            "Merge Checkpoints",
            true,
            r#"{"repo":str?,"worktree":str?,"source":str,"message":str?,"author":str?,"authorKind":str?,"noFastForward":bool?,"noCommit":bool?,"dryRun":bool?}"#
        ),
        ("merge.continue", "Continue Merge", true, r#"{"repo":str?,"worktree":str?,"message":str?,"author":str?,"authorKind":str?}"#),
        ("merge.abort", "Abort Merge", true, r#"{"repo":str?,"worktree":str?}"#),
        ("conflicts", "List Merge Conflicts", false, r#"{"repo":str?,"worktree":str?,"onlyOpen":bool?}"#),
        (
            "resolve",
            "Resolve Merge Conflict",
            true,
            r#"{"repo":str?,"worktree":str?,"id":str?,"all":bool?,"strategy":"current|incoming|both|working","note":str?,"expectedRevision":str?}"#
        ),
        ("discard", "Discard Worktree Edits", true, r#"{"repo":str?,"worktree":str?}"#),
        ("export", "Export Checkpoint", true, r#"{"repo":str?,"worktree":str?,"rev":str?,"path":str,"copyArtifacts":bool?}"#),
        ("verify", "Verify Repository", false, r#"{"repo":str?}"#),
        ("gc", "Collect Unreachable Objects", true, r#"{"repo":str?}"#),
    )
}

#[cfg(target_arch = "wasm32")]
fn run(_: &mut Session, _: &str, _: &Value) -> Result<Value> {
    Err(EngineError::Other("Local project version control is unavailable on this host.".into()))
}

#[cfg(not(target_arch = "wasm32"))]
mod native;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::ScopedServices;
#[cfg(not(target_arch = "wasm32"))]
use native::run;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::save_target;
#[cfg(not(target_arch = "wasm32"))]
pub use native::{AutomationRoots, WorktreeBinding, detect_document, open_worktree};
