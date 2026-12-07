#![cfg(not(target_arch = "wasm32"))]

mod artifacts_and_gc;
mod conflict_resolution;
mod diff_engine;
mod diff_previews;
mod history_and_branches;
mod merge_engine;
mod merge_repository;
mod worktrees_and_safe_saves;

use filmcraft_media::{MediaInfo, MediaKind};
use filmcraft_project::{ItemId, ItemKind, MediaClip, MediaRef, Project};
use filmcraft_time::Tick;
use filmcraft_vcs::{Commit, CommitOptions, InitOptions, Repository, SaveOptions};

fn new_repo() -> (tempfile::TempDir, Repository, Commit) {
    let temp = tempfile::tempdir().unwrap();
    let (repo, initial) = Repository::init(temp.path().join("repo"), &Project::new("Initial"), InitOptions::default()).unwrap();
    (temp, repo, initial)
}

fn rename_project(repo: &Repository, worktree: &str, name: &str) {
    let (mut project, expected_revision, _) = repo.load_working(worktree).unwrap();
    project.name = name.into();
    repo.save_working(worktree, &project, SaveOptions { expected_revision }).unwrap();
}

fn checkpoint(repo: &Repository, worktree: &str, name: &str) -> Commit {
    rename_project(repo, worktree, name);
    repo.commit(worktree, CommitOptions { message: name.into(), ..Default::default() }).unwrap()
}

fn add_file(project: &mut Project, path: &str, kind: MediaKind) -> ItemId {
    let info = MediaInfo {
        name: "test media".into(),
        kind,
        duration: Tick::ZERO,
        video: None,
        audio_streams: Vec::new(),
        container: String::new(),
        start_timecode: None,
        file_size: None,
    };
    project.add_item(
        "test media",
        filmcraft_project::Label::Blue,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::File { path: path.into() },
            info,
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: Vec::new(),
            offline: false,
            proxy: None,
            identity: None,
        })),
        None,
    )
}

fn media_path(project: &Project, item: ItemId) -> &str {
    let MediaRef::File { path } = &project.items[&item].as_media().unwrap().media else { panic!("expected file-backed media") };
    path
}
