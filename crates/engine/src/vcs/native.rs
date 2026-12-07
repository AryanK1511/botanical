use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use base64::Engine as _;
use filmcraft_vcs::{
    Author, AuthorKind, Commit, CommitOptions, ConflictStatus, DEFAULT_WORKTREE, ExportOptions, FinishMergeOptions, InitOptions, MergeOptions, MergeOutcome,
    MergeSource, PreviewOptions, Repository, ResolutionStrategy, ResolveOptions, RevisionId, SaveOptions, VcsError, WorktreeHead,
};
use serde_json::{Value, json};

use crate::{EngineError, Event, MediaPool, Result, Session, doc_path};

mod roots;
pub use roots::AutomationRoots;
pub(crate) use roots::ScopedServices;

#[derive(Clone, Debug)]
pub struct WorktreeBinding {
    pub repo_root: PathBuf,
    pub worktree_id: String,
    pub revision: RevisionId,
    pub default_author: Author,
}

pub fn detect_document(path: &Path) -> Result<Option<(PathBuf, String)>> {
    let canonical = std::fs::canonicalize(path).ok();
    let path = canonical.as_deref().unwrap_or(path);
    if path.is_dir() && path.join("repo.json").is_file() {
        let (root, _) = Repository::discover(path)?;
        return Ok(Some((root, DEFAULT_WORKTREE.into())));
    }
    if path.file_name().is_none_or(|file| file != "project.botproj")
        || path.parent().and_then(Path::parent).and_then(Path::file_name).is_none_or(|part| part != "worktrees")
        || !path.ancestors().nth(3).is_some_and(|root| root.join("repo.json").is_file())
    {
        return Ok(None);
    }
    let (root, id) = Repository::discover(path)?;
    Ok(id.map(|id| (root, id)))
}

pub fn open_worktree(session: &mut Session, root: impl AsRef<Path>, id: &str) -> Result<Value> {
    let root = root.as_ref();
    if let Some(roots) = &session.automation_roots {
        roots.read(root)?;
        roots.write(root)?;
    }
    let repo = Repository::open(root)?;
    install(session, &repo, id)
}

fn install(session: &mut Session, repo: &Repository, id: &str) -> Result<Value> {
    let path = repo.worktree_document(id)?.to_string_lossy().into_owned();
    let (project, revision, _) = repo.load_working(id)?;
    let view = repo.load_view(id)?;
    if let Some(roots) = &session.automation_roots {
        roots.check_project(&project, Path::new(&path))?;
    }
    let default_author = author(session, &Value::Null)?;
    crate::masks::discard_jobs(session);
    crate::commands::install_project(session, project, Some(path.clone()), true);
    session.vcs = Some(WorktreeBinding { repo_root: repo.root().to_owned(), worktree_id: id.into(), revision, default_author });
    if let Some(view) = view {
        session.restore_project_view(view);
    }
    if let Some(seq) = session.state.active_sequence {
        session.events.push(Event::OpenSequence(seq));
    }
    Ok(json!({"path":path, "repo":repo.root(), "worktree":id, "workingRevision":revision}))
}

pub(crate) fn save_target(session: &mut Session, path: &str, adopt: bool) -> Result<Option<Value>> {
    if let Some(binding) = session.vcs.clone() {
        let document = binding.repo_root.join("worktrees").join(&binding.worktree_id).join("project.botproj");
        let same = Path::new(path) == document || std::fs::canonicalize(path).is_ok_and(|path| path == document);
        if adopt && same {
            let repo = Repository::open(&binding.repo_root)?;
            let revision = flush(session, &repo, &binding.worktree_id)?;
            return Ok(Some(json!({"path": document, "workingRevision": revision})));
        }
    }
    if detect_document(Path::new(path))?.is_some() {
        return Err(problem("Open the worktree before saving to its working project."));
    }
    Ok(None)
}

fn bound(session: &Session, repo: &Repository, id: &str) -> bool {
    session.vcs.as_ref().is_some_and(|binding| binding.repo_root == repo.root() && binding.worktree_id == id)
}

fn revision(session: &Session, repo: &Repository, id: &str) -> Option<RevisionId> {
    session.vcs.as_ref().filter(|b| b.repo_root == repo.root() && b.worktree_id == id).map(|b| b.revision)
}

fn reload(session: &mut Session, repo: &Repository, id: &str) -> Result<()> {
    if bound(session, repo, id) {
        install(session, repo, id)?;
    }
    Ok(())
}

fn flush(session: &mut Session, repo: &Repository, id: &str) -> Result<RevisionId> {
    let expected_revision = revision(session, repo, id).ok_or_else(|| problem("No worktree is open."))?;
    let project = doc_path::project_for_document(&session.project, session.path.as_deref(), |p| session.media.follow(p));
    if let Some(roots) = &session.automation_roots {
        roots.read(repo.root())?;
        roots.write(repo.root())?;
        roots.check_project(&project, &repo.worktree_document(id)?)?;
    }
    let revision = repo.save_working(id, &project, SaveOptions { expected_revision })?;
    if let Some(binding) = &mut session.vcs {
        binding.revision = revision;
    }
    repo.save_view(id, &session.project_view())?;
    session.saved_revision = session.revision;
    Ok(revision)
}

fn problem(message: impl Into<String>) -> EngineError {
    EngineError::Other(message.into())
}

fn string<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params[key].as_str()
}

fn required<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    string(params, key).filter(|p| !p.is_empty()).ok_or_else(|| problem(format!("VCS requires {key:?}.")))
}

fn optional_parse<T: std::str::FromStr<Err = VcsError>>(params: &Value, key: &str) -> Result<Option<T>> {
    string(params, key).map(str::parse).transpose().map_err(Into::into)
}

fn flag(params: &Value, name: &str) -> bool {
    params[name].as_bool().unwrap_or(false)
}

fn author(session: &Session, params: &Value) -> Result<Author> {
    let default = if session.automation_roots.is_some() {
        Author { name: "Botanical".into(), kind: AuthorKind::Agent }
    } else {
        session.vcs.as_ref().map(|b| b.default_author.clone()).unwrap_or_else(|| Author { name: "Botanical".into(), kind: AuthorKind::User })
    };
    let kind = match string(params, "authorKind") {
        None => default.kind,
        Some("agent") => AuthorKind::Agent,
        Some("user") => AuthorKind::User,
        Some("system") => AuthorKind::System,
        Some(kind) => return Err(problem(format!("Unknown author kind {kind:?}."))),
    };
    Ok(Author { name: string(params, "author").map(str::to_owned).unwrap_or(default.name), kind })
}

fn output(commit: &Commit) -> Value {
    let payload = &commit.payload;
    json!({"id": commit.id, "shortId": &commit.id.to_string()[..8], "parents":payload.parents, "message":payload.message,
        "author":payload.author, "createdAt":payload.created_at, "artifactCount":payload.artifacts.len(), "snapshot":payload.snapshot})
}

fn repository(session: &Session, params: &Value) -> Result<(Repository, String)> {
    let (root, inferred) = if let Some(root) = string(params, "repo") {
        (PathBuf::from(root), None)
    } else if let Some(binding) = &session.vcs {
        (binding.repo_root.clone(), Some(binding.worktree_id.clone()))
    } else {
        let cwd = std::env::current_dir().map_err(|e| problem(e.to_string()))?;
        if let Some(roots) = &session.automation_roots {
            roots.discover_repository(&cwd)?.ok_or_else(|| problem("Open a worktree or specify a repository within the automation roots."))?
        } else {
            Repository::discover(&cwd)?
        }
    };
    if let Some(roots) = &session.automation_roots {
        roots.read(&root)?;
        roots.write(&root)?;
    }
    let repo = Repository::open(root)?;
    let id = string(params, "worktree")
        .map(str::to_owned)
        .or_else(|| session.vcs.as_ref().filter(|b| b.repo_root == repo.root()).map(|b| b.worktree_id.clone()))
        .or(inferred)
        .unwrap_or_else(|| DEFAULT_WORKTREE.into());
    Ok((repo, id))
}

fn init(session: &mut Session, params: &Value) -> Result<Value> {
    let path = Path::new(required(params, "path")?);
    if let Some(roots) = &session.automation_roots {
        roots.read(path)?;
        roots.write(path)?;
        if let Some(source) = string(params, "from") {
            roots.read(source)?;
            let bytes = session.services.read_file_bounded(source, filmcraft_format::MAX_PROJECT_BYTES).map_err(|e| problem(e.to_string()))?;
            let loaded = filmcraft_format::decode(&bytes).map_err(|e| problem(e.to_string()))?;
            roots.check_project(&loaded.project, Path::new(source))?;
        } else {
            let path = path.join("repo.json");
            let project = doc_path::project_for_document(&session.project, path.to_str(), |p| session.media.follow(p));
            roots.check_project(&project, &path)?;
        }
    }
    let mut opts = InitOptions { author: author(session, params)?, ..InitOptions::default() };
    if let Some(branch) = string(params, "branch") {
        opts.default_branch = branch.into();
    }
    if let Some(message) = string(params, "message") {
        opts.message = message.into();
    }
    let (repo, commit) = if let Some(source) = string(params, "from") {
        Repository::init_from_file(path, source, opts)?
    } else {
        let path = std::path::absolute(path).map_err(|e| problem(e.to_string()))?.join("repo.json");
        let project = doc_path::project_for_document(&session.project, path.to_str(), |p| session.media.follow(p));
        Repository::init(path.parent().ok_or_else(|| problem("Invalid repository path."))?, &project, opts)?
    };
    if flag(params, "open") {
        install(session, &repo, DEFAULT_WORKTREE)?;
    }
    Ok(json!({"repo":repo.root(), "worktree":DEFAULT_WORKTREE, "commit":output(&commit)}))
}

pub(super) fn run(session: &mut Session, command: &str, params: &Value) -> Result<Value> {
    if command == "init" {
        return init(session, params);
    }
    let (repo, id) = repository(session, params)?;
    let reference = |spec: &str| repo.resolve_ref(spec, Some(&id));
    match command {
        "open" => {
            if session.vcs.is_some() && session.is_dirty() && !flag(params, "force") {
                return Err(problem("Save or discard the open worktree edits first."));
            }
            install(session, &repo, &id)
        }
        "status" => status(session, &repo, &id),
        "log" => {
            let commits = repo.log(reference(string(params, "rev").unwrap_or("HEAD"))?, params["limit"].as_u64().and_then(|n| usize::try_from(n).ok()))?;
            Ok(json!(commits.iter().map(output).collect::<Vec<_>>()))
        }
        "commit" => {
            let mut expected = checked_revision(session, &repo, &id, params)?;
            let message = required(params, "message")?.to_owned();
            let author = author(session, params)?;
            let cache_items = if params.get("cacheItems").is_some_and(|p| !p.is_null()) {
                serde_json::from_value(params["cacheItems"].clone()).map_err(|e| problem(format!("Invalid cacheItems: {e}")))?
            } else {
                Default::default()
            };
            let expected_head = optional_parse(params, "expectedHead")?;
            if let Some(head) = expected_head
                && reference("HEAD")? != head
            {
                return Err(problem("HEAD changed before commit."));
            }
            if bound(session, &repo, &id) && session.is_dirty() {
                if let Some(state) = repo.merge_state(&id)? {
                    let count = state.summary().open_conflicts;
                    if count > 0 {
                        return Err(VcsError::UnresolvedConflicts { worktree: id, count }.into());
                    }
                }
                expected = Some(flush(session, &repo, &id)?);
            }
            validate_working_paths(session, &repo, &id)?;
            let commit = repo.commit(
                &id,
                CommitOptions {
                    message,
                    author,
                    allow_empty: flag(params, "allowEmpty"),
                    expected_revision: expected,
                    expected_head,
                    cache_items,
                    ..CommitOptions::default()
                },
            )?;
            reload(session, &repo, &id)?;
            Ok(output(&commit))
        }
        "branch.list" => {
            let default = repo.metadata()?.default_branch;
            Ok(json!(repo.list_branches()?.into_iter().map(|branch| json!({
                "name":branch.name, "commit":branch.commit, "shortId":&branch.commit.to_string()[..8], "checkedOutIn":branch.checked_out_in, "isDefault":branch.name == default
            })).collect::<Vec<_>>()))
        }
        "branch.create" => {
            let name = required(params, "name")?;
            let at = reference(string(params, "at").unwrap_or("HEAD"))?;
            if flag(params, "switch") {
                require_saved(session, &repo, &id, false)?;
            }
            repo.create_branch(name, at)?;
            if flag(params, "switch") {
                repo.switch_branch(&id, name, false)?;
                reload(session, &repo, &id)?;
            }
            Ok(json!({"name":name,"commit":at}))
        }
        "branch.delete" => {
            let name = required(params, "name")?;
            repo.delete_branch(name, flag(params, "force"))?;
            Ok(json!({"deleted":name}))
        }
        "branch.rename" => {
            let (old, new) = (required(params, "old")?, required(params, "new")?);
            repo.rename_branch(old, new)?;
            Ok(json!({"old":old,"name":new}))
        }
        "switch" => {
            let force = flag(params, "force");
            require_saved(session, &repo, &id, force)?;
            let meta = if flag(params, "detach") || string(params, "rev").is_some() {
                let rev = string(params, "rev").or_else(|| string(params, "branch")).unwrap_or("HEAD");
                repo.checkout_commit(&id, reference(rev)?, force)?
            } else {
                repo.switch_branch(&id, required(params, "branch")?, force)?
            };
            reload(session, &repo, &id)?;
            Ok(json!(meta))
        }
        "worktree.list" => {
            let entries = repo.list_worktrees()?.into_iter().map(|m| status(session, &repo, &m.id)).collect::<Result<Vec<_>>>()?;
            Ok(json!(entries))
        }
        "worktree.add" => {
            let name = required(params, "id")?;
            filmcraft_vcs::validate_worktree_id(name)?;
            let head = if let Some(branch) = string(params, "createBranch") {
                repo.create_branch(branch, reference(string(params, "rev").unwrap_or("HEAD"))?)?;
                WorktreeHead::Attached { branch: branch.into() }
            } else if let Some(branch) = string(params, "branch") {
                WorktreeHead::Attached { branch: branch.into() }
            } else {
                WorktreeHead::Detached { commit: reference(string(params, "rev").unwrap_or("HEAD"))? }
            };
            Ok(json!(repo.create_worktree(name, head)?))
        }
        "worktree.remove" => {
            let name = required(params, "id")?;
            let force = flag(params, "force");
            require_saved(session, &repo, name, force)?;
            repo.remove_worktree(name, force)?;
            if bound(session, &repo, name) {
                session.vcs = None;
                session.path = None;
                session.saved_revision = 0;
            }
            Ok(json!({"removed":name}))
        }
        "diff" => diff(session, &repo, &id, params),
        "merge" => merge(session, &repo, &id, params),
        "merge.continue" => {
            let mut expected_revision = checked_revision(session, &repo, &id, params)?;
            let state = repo.merge_state(&id)?.ok_or_else(|| VcsError::NoMergeInProgress { worktree: id.clone() })?;
            let count = state.summary().open_conflicts;
            if count > 0 {
                return Err(VcsError::UnresolvedConflicts { worktree: id, count }.into());
            }
            if bound(session, &repo, &id) && session.is_dirty() {
                expected_revision = Some(flush(session, &repo, &id)?);
            }
            let author = (string(params, "author").is_some() || string(params, "authorKind").is_some()).then(|| author(session, params)).transpose()?;
            validate_working_paths(session, &repo, &id)?;
            let commit = repo.finish_merge(&id, FinishMergeOptions { message: string(params, "message").map(str::to_owned), author, expected_revision })?;
            reload(session, &repo, &id)?;
            Ok(output(&commit))
        }
        "merge.abort" => {
            let meta = repo.abort_merge(&id)?;
            reload(session, &repo, &id)?;
            Ok(json!(meta))
        }
        "conflicts" => {
            let Some(state) = repo.merge_state(&id)? else {
                return Ok(json!([]));
            };
            let current = current_label(&repo, &id)?;
            let conflicts = state
                .conflicts
                .iter()
                .filter(|entry| !flag(params, "onlyOpen") || entry.status == ConflictStatus::Open)
                .map(|entry| conflict_json(&entry.conflict, &entry.status, &current, &state.source_label))
                .collect::<Vec<_>>();
            Ok(json!(conflicts))
        }
        "resolve" => {
            let name = required(params, "strategy")?;
            let strategy = serde_json::from_value(json!(name))
                .map_err(|_| problem(format!("Unknown resolution strategy {name:?}. Use current, incoming, both, or working.")))?;
            let mut opts =
                ResolveOptions { expected_revision: checked_revision(session, &repo, &id, params)?, note: string(params, "note").map(str::to_owned) };
            let conflict_id = string(params, "id");
            if conflict_id.is_some() == flag(params, "all") {
                return Err(problem("Specify either a conflict ID or all open conflicts."));
            }
            if bound(session, &repo, &id) && session.is_dirty() {
                opts.expected_revision = Some(flush(session, &repo, &id)?);
            }
            let (reports, revision) = if let Some(conflict) = conflict_id {
                let (report, revision) = repo.resolve_conflict(&id, conflict, strategy, opts)?;
                (vec![report], revision)
            } else {
                repo.resolve_all_conflicts(&id, strategy, opts)?
            };
            reload(session, &repo, &id)?;
            Ok(json!({"resolutions":reports, "workingRevision":revision}))
        }
        "discard" => {
            let meta = repo.discard_changes(&id)?;
            reload(session, &repo, &id)?;
            Ok(json!(meta))
        }
        "export" => {
            let path = required(params, "path")?;
            if let Some(roots) = &session.automation_roots {
                roots.write(path)?;
                if flag(params, "copyArtifacts") {
                    roots.write(format!("{path}.artifacts"))?;
                }
            }
            let commit = reference(string(params, "rev").unwrap_or("HEAD"))?;
            repo.export_commit(commit, path, ExportOptions { copy_artifacts: flag(params, "copyArtifacts") })?;
            Ok(json!({"path":path,"commit":commit}))
        }
        "verify" => Ok(json!(repo.verify()?)),
        "gc" => Ok(json!(repo.gc()?)),
        _ => Err(EngineError::UnknownCommand(format!("vcs.{command}"))),
    }
}

fn require_saved(session: &Session, repo: &Repository, id: &str, force: bool) -> Result<()> {
    if !force && bound(session, repo, id) && session.is_dirty() {
        return Err(problem("This worktree has unsaved edits. Save or discard them first."));
    }
    Ok(())
}

fn checked_revision(session: &Session, repo: &Repository, id: &str, params: &Value) -> Result<Option<RevisionId>> {
    let actual = revision(session, repo, id);
    let expected = optional_parse::<RevisionId>(params, "expectedRevision")?;
    if let (Some(expected), Some(actual)) = (expected, actual)
        && expected != actual
    {
        return Err(VcsError::StaleRevision { expected: expected.to_string(), actual: actual.to_string() }.into());
    }
    Ok(expected.or(actual))
}

fn status(session: &Session, repo: &Repository, id: &str) -> Result<Value> {
    let status = repo.worktree_status(id)?;
    let unsaved = bound(session, repo, id) && session.is_dirty();
    let dirty = if unsaved {
        let head = repo.load_commit_project(status.head_commit)?;
        let working = live_project(session, repo);
        filmcraft_format::encode(&working, false) != filmcraft_format::encode(&head, false)
    } else {
        status.dirty
    };
    let name = match &status.head {
        WorktreeHead::Attached { branch } => branch.clone(),
        WorktreeHead::Detached { commit } => format!("detached {}", &commit.to_string()[..8]),
    };
    let state = if unsaved {
        "unsaved changes"
    } else if dirty {
        "working changes"
    } else {
        "clean"
    };
    let extra = status.merge.as_ref().map(|merge| format!("; merging {} ({} conflicts open)", merge.source_label, merge.open_conflicts)).unwrap_or_default();
    let mut result = json!(status);
    result["dirty"] = json!(dirty);
    result["unsaved"] = json!(unsaved);
    result["summary"] = json!(format!("{name} ({id}): {state}{extra}"));
    Ok(result)
}

fn live_project<'a>(session: &'a Session, repo: &Repository) -> std::borrow::Cow<'a, filmcraft_project::Project> {
    let document = repo.root().join("repo.json");
    doc_path::project_for_document(&session.project, document.to_str(), |p| session.media.follow(p))
}

fn diff(session: &Session, repo: &Repository, id: &str, params: &Value) -> Result<Value> {
    let before = Arc::new(repo.load_commit_project(repo.resolve_ref(string(params, "from").unwrap_or("HEAD"), Some(id))?)?);
    let after = Arc::new(if let Some(to) = string(params, "to") {
        repo.load_commit_project(repo.resolve_ref(to, Some(id))?)?
    } else if bound(session, repo, id) && session.is_dirty() {
        live_project(session, repo).into_owned()
    } else {
        repo.working_for_diff(id)?
    });
    let diff = filmcraft_vcs::diff_projects(&before, &after, &Default::default());
    let mut result = json!({"diff": diff, "stats": diff.stats(), "summary": diff.format_summary()});
    let dir = string(params, "previewsDir");
    if dir.is_some() || flag(params, "previews") {
        let document = repo.root().join("repo.json");
        if let Some(roots) = &session.automation_roots {
            if let Some(dir) = dir {
                roots.write(dir)?;
            }
            roots.check_project(&before, &document)?;
            roots.check_project(&after, &document)?;
        }
        let provider = |project: Arc<filmcraft_project::Project>| {
            let pool = Arc::new(MediaPool::default());
            pool.add_stored(&project, document.to_str());
            pool.full_res_provider(project, session.services.clone())
        };
        let mut opts = PreviewOptions::default();
        if let Some(width) = params["maxWidth"].as_u64() {
            opts.max_width = width.clamp(1, 1920) as u32;
        }
        if let Some(count) = params["maxPreviews"].as_u64() {
            opts.max_previews_per_sequence = count.min(32) as usize;
        }
        opts.side_by_side = params["sideBySide"].as_bool().unwrap_or(true);
        opts.include_captions = params["includeCaptions"].as_bool().unwrap_or(true);
        opts.skip_identical = flag(params, "skipIdentical");
        let previews = filmcraft_vcs::render_diff_previews(&before, &after, &diff, &provider(before.clone()), &provider(after.clone()), &opts)?;
        if let Some(dir) = dir {
            result["previews"] = json!(filmcraft_vcs::preview::write_previews(&previews, Path::new(dir))?);
        } else {
            result["previews"] = json!(previews);
        }
        if flag(params, "previews") {
            let images = previews.iter().flat_map(|preview| {
                if let Some(side) = &preview.side_by_side_png {
                    vec![side.as_slice()]
                } else {
                    vec![preview.before_png.as_slice(), preview.after_png.as_slice()]
                }
            });
            result["previewImages"] = json!(images.map(|png| base64::engine::general_purpose::STANDARD.encode(png)).collect::<Vec<_>>());
        }
    }
    Ok(result)
}

fn current_label(repo: &Repository, id: &str) -> Result<String> {
    Ok(match repo.worktree_status(id)?.head {
        WorktreeHead::Attached { branch } => branch,
        WorktreeHead::Detached { commit } => commit.to_string()[..8].into(),
    })
}

fn conflict_json(conflict: &filmcraft_vcs::MergeConflict, status: &ConflictStatus, current: &str, incoming: &str) -> Value {
    let allowed = conflict.available_strategies();
    let choices = allowed
        .iter()
        .map(|strategy| {
            let label = match strategy {
                ResolutionStrategy::Ours => format!("Keep {current}"),
                ResolutionStrategy::Theirs => format!("Take {incoming}"),
                ResolutionStrategy::Both => "Keep both".into(),
                ResolutionStrategy::Manual => "Use edited timeline".into(),
            };
            json!({"strategy":strategy, "label":label})
        })
        .collect::<Vec<_>>();
    json!({"id":conflict.id, "summary":conflict.summary, "status":status, "sequenceUid":conflict.sequence_uid,
        "trackUid":conflict.track_uid, "timeRange":conflict.time_range, "kind":conflict.kind,
        "allowedStrategies":allowed, "resolutionChoices":choices})
}

fn merge(session: &mut Session, repo: &Repository, id: &str, params: &Value) -> Result<Value> {
    let label = required(params, "source")?;
    let dry_run = flag(params, "dryRun");
    require_saved(session, repo, id, false)?;
    let source = match repo.resolve_branch(label) {
        Ok(_) => MergeSource::Branch(label.into()),
        Err(VcsError::NotFound { .. } | VcsError::InvalidName { .. }) => MergeSource::Commit(repo.resolve_ref(label, Some(id))?),
        Err(other) => return Err(other.into()),
    };
    if let Some(roots) = &session.automation_roots {
        let document = repo.root().join("repo.json");
        let incoming = match &source {
            MergeSource::Branch(branch) => repo.resolve_branch(branch)?,
            MergeSource::Commit(commit) => *commit,
        };
        for commit in [repo.resolve_ref("HEAD", Some(id))?, incoming] {
            roots.check_project(&repo.load_commit_project(commit)?, &document)?;
        }
    }
    let outcome = repo.merge_into_worktree(
        id,
        source,
        MergeOptions {
            dry_run,
            auto_commit: !flag(params, "noCommit"),
            allow_fast_forward: !flag(params, "noFastForward"),
            expected_revision: checked_revision(session, repo, id, params)?,
            expected_head: optional_parse(params, "expectedHead")?,
            author: author(session, params)?,
            message: string(params, "message").map(str::to_owned).unwrap_or_else(|| format!("Merge {label}")),
            ..MergeOptions::default()
        },
    )?;
    if !dry_run && !matches!(&outcome, MergeOutcome::AlreadyUpToDate { .. }) {
        reload(session, repo, id)?;
    }
    Ok(match outcome {
        MergeOutcome::AlreadyUpToDate { head } => json!({"status":"upToDate","head":head,"summary":"Already up to date."}),
        MergeOutcome::FastForward { from, to } => json!({"status":"fastForward","from":from,"to":to,"dryRun":dry_run,"summary":"Fast-forward."}),
        MergeOutcome::Merged { base, ours, theirs, commit, working_revision, stats, warnings } => json!({
            "status":"merged","base":base,"ours":ours,"theirs":theirs,"commit":commit,"workingRevision":working_revision,"stats":stats,"warnings":warnings,"dryRun":dry_run,
            "summary":if dry_run { "Would merge without conflicts." } else if commit.is_some() { "Merged without conflicts." } else { "Staged without conflicts. Continue to create the merge checkpoint." }
        }),
        MergeOutcome::Conflicts { base, ours, theirs, conflicts, stats, warnings, working_revision, .. } => {
            let current = current_label(repo, id)?;
            json!({
                "status":"conflicts","base":base,"ours":ours,"theirs":theirs,"workingRevision":working_revision,"stats":stats,"warnings":warnings,"dryRun":dry_run,
                "summary":format!("{} merge conflicts.", conflicts.len()),
                "conflicts":conflicts.iter().map(|c| conflict_json(c, &ConflictStatus::Open, &current, label)).collect::<Vec<_>>()
            })
        }
    })
}

fn validate_working_paths(session: &Session, repo: &Repository, id: &str) -> Result<()> {
    if let Some(roots) = &session.automation_roots {
        let (project, _, _) = repo.load_working(id)?;
        roots.check_project(&project, &repo.worktree_document(id)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_sessions_compare_live_edits_and_reject_stale_saves() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("history");
        let mut session = Session::default();
        let init = session.execute("vcs.init", json!({"path":repo,"open":true})).unwrap();
        let base = init["commit"]["id"].clone();
        let path = session.path.clone().unwrap();
        let original_name = session.project.name.clone();
        let mut stale = Session::default();
        stale.execute("file.open", json!({"path":path})).unwrap();
        let first_revision = stale.vcs.as_ref().unwrap().revision;

        session.execute("project.setNotes", json!({"text":"Live work"})).unwrap();
        let status = session.execute("vcs.status", json!({})).unwrap();
        assert_eq!(status["dirty"], true);
        assert_eq!(status["unsaved"], true);
        assert!(session.execute("vcs.diff", json!({})).unwrap()["stats"]["project_changes"].as_u64().unwrap() > 0);
        assert!(session.execute("file.save", json!({})).unwrap()["workingRevision"] != json!(first_revision));
        assert_eq!(session.project.name, original_name);
        stale.execute("project.setNotes", json!({"text":"Stale"})).unwrap();
        assert!(matches!(stale.execute("file.save", json!({})), Err(EngineError::Vcs(VcsError::StaleRevision { .. }))));
        session.execute("project.setNotes", json!({"text":"Autoflush this"})).unwrap();
        let saved = session.execute("vcs.commit", json!({"message":"Checkpoint"})).unwrap();
        assert_eq!(saved["parents"], json!([base]));
        let mut opened = Session::default();
        opened.execute("file.open", json!({"path":repo})).unwrap();
        assert_eq!(opened.project.notes, "Autoflush this");

        opened.execute("file.saveAs", json!({"path":temp.path().join("copy.botproj")})).unwrap();
        assert!(opened.vcs.is_none());
    }

    #[test]
    fn merge_switch_resolve_continue_and_abort_reload_the_bound_session() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("history");
        let mut session = Session::default();
        session.execute("vcs.init", json!({"path":repo,"open":true})).unwrap();
        session.execute("vcs.branch.create", json!({"name":"other","switch":true})).unwrap();
        session.execute("project.setNotes", json!({"text":"Their cut"})).unwrap();
        let theirs = session.execute("vcs.commit", json!({"message":"Theirs"})).unwrap();
        session.execute("vcs.switch", json!({"branch":"main"})).unwrap();
        assert!(session.project.notes.is_empty());
        session.execute("project.setNotes", json!({"text":"Our cut"})).unwrap();
        let ours = session.execute("vcs.commit", json!({"message":"Ours"})).unwrap();

        for abort in [true, false] {
            let changed = session.document_epoch;
            let merged = session.execute("vcs.merge", json!({"source":"other"})).unwrap();
            assert_eq!(merged["status"], "conflicts");
            assert!(session.document_epoch > changed);
            session.execute("vcs.resolve", json!({"strategy":"theirs","all":true})).unwrap();
            assert_eq!(session.project.notes, "Their cut");
            if abort {
                session.execute("vcs.merge.abort", json!({})).unwrap();
                assert_eq!(session.project.notes, "Our cut");
            } else {
                session.execute("project.setNotes", json!({"text":"Manual final pass"})).unwrap();
                let committed = session.execute("vcs.merge.continue", json!({})).unwrap();
                assert_eq!(committed["parents"], json!([ours["id"], theirs["id"]]));
                assert_eq!(session.project.notes, "Manual final pass");
            }
        }
        assert_eq!(session.execute("vcs.status", json!({})).unwrap()["dirty"], false);
    }
}
