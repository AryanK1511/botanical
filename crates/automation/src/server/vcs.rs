//! MCP schemas use snake_case and dispatch through the engine's command registry.

use base64::Engine as _;
use rmcp::ErrorData as McpError;
use rmcp::model::{CallToolResult, ContentBlock as Content};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{FilmcraftMcp, fail, wrap};
use serde::Serialize;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct TargetParams {
    repo: Option<String>,
    worktree: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct InitParams {
    path: String,
    from: Option<String>,
    branch: Option<String>,
    message: Option<String>,
    author: Option<String>,
    author_kind: Option<AuthorKind>,
    open: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct CommitParams {
    repo: Option<String>,
    worktree: Option<String>,
    message: String,
    author: Option<String>,
    author_kind: Option<AuthorKind>,
    allow_empty: Option<bool>,
    expected_revision: Option<String>,
    expected_head: Option<String>,
    cache_items: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct LogParams {
    repo: Option<String>,
    worktree: Option<String>,
    rev: Option<String>,
    limit: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct BranchParams {
    repo: Option<String>,
    worktree: Option<String>,
    action: Option<BranchAction>,
    name: Option<String>,
    at: Option<String>,
    old: Option<String>,
    new: Option<String>,
    switch: Option<bool>,
    force: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct WorktreeParams {
    repo: Option<String>,
    worktree: Option<String>,
    action: Option<WorktreeAction>,
    id: Option<String>,
    branch: Option<String>,
    rev: Option<String>,
    create_branch: Option<String>,
    detach: Option<bool>,
    force: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct DiffParams {
    repo: Option<String>,
    worktree: Option<String>,
    from: Option<String>,
    to: Option<String>,
    previews: Option<bool>,
    preview_dir: Option<String>,
    max_width: Option<u32>,
    max_previews: Option<u32>,
    side_by_side: Option<bool>,
    include_captions: Option<bool>,
    skip_identical: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct MergeParams {
    repo: Option<String>,
    worktree: Option<String>,
    action: Option<MergeAction>,
    source: Option<String>,
    message: Option<String>,
    author: Option<String>,
    author_kind: Option<AuthorKind>,
    no_fast_forward: Option<bool>,
    no_commit: Option<bool>,
    dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct ConflictsParams {
    repo: Option<String>,
    worktree: Option<String>,
    only_open: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub(super) struct ResolveParams {
    repo: Option<String>,
    worktree: Option<String>,
    id: Option<String>,
    all: Option<bool>,
    strategy: Strategy,
    note: Option<String>,
    expected_revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum AuthorKind {
    User,
    Agent,
    System,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum BranchAction {
    List,
    Create,
    Delete,
    Rename,
    Switch,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum WorktreeAction {
    List,
    Add,
    Remove,
    Switch,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum MergeAction {
    Merge,
    Continue,
    Abort,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Strategy {
    #[serde(alias = "ours")]
    Current,
    #[serde(alias = "theirs")]
    Incoming,
    Both,
    #[serde(alias = "manual")]
    Working,
}

fn engine_params(params: impl Serialize) -> Result<Value, McpError> {
    let value = serde_json::to_value(params).map_err(|e| McpError::invalid_params(e.to_string(), None))?;
    let mut result = serde_json::Map::new();
    if let Value::Object(fields) = value {
        for (field, value) in fields {
            if field == "action" || value.is_null() {
                continue;
            }
            let key = if field == "preview_dir" {
                "previewsDir".into()
            } else {
                let mut parts = field.split('_');
                let mut out = parts.next().unwrap_or_default().to_owned();
                for part in parts {
                    let mut chars = part.chars();
                    out.extend(chars.next().map(|c| c.to_ascii_uppercase()));
                    out.extend(chars);
                }
                out
            };
            result.insert(key, value);
        }
    }
    Ok(Value::Object(result))
}

impl FilmcraftMcp {
    pub(super) async fn vcs_command(&self, id: &str, params: impl Serialize) -> Result<CallToolResult, McpError> {
        wrap(self.run(id, engine_params(params)?).await)
    }

    pub(super) async fn vcs_branch_action(&self, params: BranchParams) -> Result<CallToolResult, McpError> {
        let action = params.action.unwrap_or(BranchAction::List);
        let id = match action {
            BranchAction::List => "vcs.branch.list",
            BranchAction::Create => "vcs.branch.create",
            BranchAction::Delete => "vcs.branch.delete",
            BranchAction::Rename => "vcs.branch.rename",
            BranchAction::Switch => "vcs.switch",
        };
        let mut mapped = engine_params(params)?;
        if matches!(action, BranchAction::Switch) {
            mapped["branch"] = mapped["name"].take();
        }
        wrap(self.run(id, mapped).await)
    }

    pub(super) async fn vcs_worktree_action(&self, params: WorktreeParams) -> Result<CallToolResult, McpError> {
        let id = match params.action.unwrap_or(WorktreeAction::List) {
            WorktreeAction::List => "vcs.worktree.list",
            WorktreeAction::Add => "vcs.worktree.add",
            WorktreeAction::Remove => "vcs.worktree.remove",
            WorktreeAction::Switch if params.id.is_some() && params.rev.is_none() && params.branch.is_none() => {
                let mut mapped = engine_params(params)?;
                mapped["worktree"] = mapped["id"].take();
                return wrap(self.run("vcs.open", mapped).await);
            }
            WorktreeAction::Switch => "vcs.switch",
        };
        self.vcs_command(id, params).await
    }

    pub(super) async fn vcs_merge_action(&self, params: MergeParams) -> Result<CallToolResult, McpError> {
        let id = match params.action.unwrap_or(MergeAction::Merge) {
            MergeAction::Merge => "vcs.merge",
            MergeAction::Continue => "vcs.merge.continue",
            MergeAction::Abort => "vcs.merge.abort",
        };
        self.vcs_command(id, params).await
    }

    pub(super) async fn vcs_diff_action(&self, params: DiffParams) -> Result<CallToolResult, McpError> {
        let inline = params.previews == Some(true);
        let mut mapped = engine_params(params)?;
        let temp = if inline && self.bridge_client().is_some() && mapped["previewsDir"].is_null() {
            match &self.roots {
                Some(roots) => roots.shared_root().map(tempfile::tempdir_in).transpose(),
                None => tempfile::tempdir().map(Some),
            }
            .map_err(|e| McpError::internal_error(e.to_string(), None))?
        } else {
            None
        };
        if let Some(dir) = &temp {
            mapped["previewsDir"] = json!(dir.path());
            mapped["previews"] = json!(false);
        }
        let mut result = match self.run("vcs.diff", mapped).await {
            Ok(result) => result,
            Err(error) => return Ok(fail(error)),
        };
        let mut images = Vec::new();
        if let Some(Value::Array(encoded)) = result.as_object_mut().and_then(|map| map.remove("previewImages")) {
            images.extend(encoded.into_iter().filter_map(|image| image.as_str().map(|s| Content::image(s.to_owned(), "image/png"))));
        }
        if let Some(dir) = temp {
            if let Some(previews) = result["previews"].as_array() {
                for preview in previews {
                    let names = if let Some(name) = preview["side_by_side"].as_str() {
                        vec![name]
                    } else {
                        [preview["before"].as_str(), preview["after"].as_str()].into_iter().flatten().collect()
                    };
                    for name in names {
                        let name = std::path::Path::new(name);
                        if name.components().count() != 1 || name.file_name().is_none() {
                            return Ok(fail("Invalid preview filename."));
                        }
                        let path = dir.path().join(name);
                        if let Some(roots) = &self.roots
                            && let Err(error) = roots.read(&path)
                        {
                            return Ok(fail(error));
                        }
                        let png = match tokio::fs::read(path).await {
                            Ok(png) => png,
                            Err(error) => return Ok(fail(error)),
                        };
                        images.push(Content::image(base64::engine::general_purpose::STANDARD.encode(png), "image/png"));
                    }
                }
            }
            if let Some(previews) = result["previews"].as_array_mut() {
                for preview in previews {
                    if let Some(fields) = preview.as_object_mut() {
                        for name in ["before", "after", "side_by_side"] {
                            fields.remove(name);
                        }
                    }
                }
            }
        }
        let mut content = vec![Content::text(serde_json::to_string_pretty(&result).unwrap_or_default())];
        content.extend(images);
        Ok(CallToolResult::success(content))
    }
}
