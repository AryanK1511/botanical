use std::{fs, process::Command, sync::Arc};

use filmcraft_media::{
    MediaSource,
    wav::{WavSource, write_wav16},
};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef};

use super::{CommitStage, Publication, Repository};
use crate::{CommitOptions, InitOptions, SaveOptions, VcsError, WorktreeHead};

#[test]
fn checkpoint_survives_process_exit_at_every_publication_boundary() {
    let stages = [
        CommitStage::ArtifactsWritten,
        CommitStage::SnapshotWritten,
        CommitStage::CommitWritten,
        CommitStage::ProjectStaged,
        CommitStage::UpdatePrepared,
        CommitStage::RefPublished,
        CommitStage::ProjectPublished,
        CommitStage::MetadataPublished,
    ];
    for detached in [false, true] {
        for stage in stages {
            if detached && stage == CommitStage::RefPublished {
                continue;
            }
            let tmp = tempfile::tempdir().unwrap();
            let (repo, root) = Repository::init(tmp.path().join("history"), &filmcraft_project::Project::new("Initial"), InitOptions::default()).unwrap();
            if detached {
                repo.checkout_commit("main", root.id, false).unwrap();
            }
            let bytes = write_wav16(&[0.0, 0.1, -0.1], 1, 48_000);
            let source = WavSource::parse("Voiceover", Arc::from(bytes.clone())).unwrap();
            fs::write(repo.root.join("worktrees/main/generated/voice.wav"), bytes).unwrap();
            let (mut project, expected_revision, _) = repo.load_working("main").unwrap();
            let clip = project.add_item(
                "Voiceover",
                Label::Blue,
                ItemKind::Media(Box::new(MediaClip {
                    media: MediaRef::File { path: "generated/voice.wav".into() },
                    info: source.info().clone(),
                    interpret: Default::default(),
                    mark_in: None,
                    mark_out: None,
                    markers: Vec::new(),
                    offline: false,
                    proxy: None,
                    identity: None,
                })),
                None,
            );
            let revision = repo.save_working("main", &project, SaveOptions { expected_revision }).unwrap();
            let exit = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "worktree::crash_tests::checkpoint_crash_child"])
                .env("BOTANICAL_VCS_CRASH_REPO", &repo.root)
                .env("BOTANICAL_VCS_CRASH_STAGE", format!("{stage:?}"))
                .output()
                .unwrap();
            assert_eq!(exit.status.code(), Some(73), "{stage:?}: {}", String::from_utf8_lossy(&exit.stdout));

            let reopened = Repository::open(&repo.root).unwrap();
            reopened.verify().unwrap();
            let status = reopened.worktree_status("main").unwrap();
            let (project, actual_revision, meta) = reopened.load_working("main").unwrap();
            let MediaRef::File { path } = &project.items[&clip].as_media().unwrap().media else { panic!("missing voiceover") };
            let published = matches!(stage, CommitStage::RefPublished | CommitStage::ProjectPublished | CommitStage::MetadataPublished)
                || (detached && stage == CommitStage::UpdatePrepared);
            assert_eq!(status.head_commit != root.id, published, "{stage:?}");
            assert_eq!(actual_revision != revision, published, "{stage:?}");
            assert_eq!(meta.base_commit, status.head_commit, "{stage:?}");
            if published {
                assert!(path.starts_with("../../artifacts/"), "{path}");
                assert!(matches!(reopened.commit("main", CommitOptions::default()), Err(VcsError::EmptyCommit)));
            } else {
                assert_eq!(path, "generated/voice.wav");
                reopened.gc().unwrap();
                reopened.commit("main", CommitOptions::default()).unwrap();
            }
            reopened.verify().unwrap_or_else(|error| panic!("{stage:?}, detached={detached}: {error}"));
        }
    }
}

#[test]
fn checkpoint_crash_child() {
    let Some(root) = std::env::var_os("BOTANICAL_VCS_CRASH_REPO") else { return };
    let requested = std::env::var("BOTANICAL_VCS_CRASH_STAGE").unwrap();
    Repository::open(root)
        .unwrap()
        .commit_observed("main", CommitOptions::default(), &mut |stage| {
            if format!("{stage:?}") == requested {
                std::process::exit(73);
            }
        })
        .unwrap();
    panic!("commit did not reach requested stage {requested}");
}

#[test]
fn reusing_branch_names_finishes_interrupted_renames_first() {
    for published in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, root) = Repository::init(tmp.path().join("history"), &filmcraft_project::Project::new("Initial"), InitOptions::default()).unwrap();
        repo.create_branch("old", root.id).unwrap();
        repo.switch_branch("main", "old", false).unwrap();
        {
            let _repo_lock = repo.lock().unwrap();
            let worktree = repo.lock_worktree("main").unwrap();
            worktree.prepare_rename("new", root.id).unwrap();
            if published {
                let mut heads = repo.heads().unwrap();
                heads.remove("old");
                heads.insert("new".into(), root.id);
                repo.write_heads(&heads).unwrap();
            }
        }
        let (free, attached) = if published { ("old", "new") } else { ("new", "old") };
        repo.create_branch(free, root.id).unwrap();
        assert_eq!(repo.worktree_status("main").unwrap().head, WorktreeHead::Attached { branch: attached.into() });
        assert!(repo.verify().is_ok());
    }
}

#[test]
fn branch_creation_does_not_publish_an_interrupted_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, root) = Repository::init(tmp.path().join("history"), &filmcraft_project::Project::new("Initial"), InitOptions::default()).unwrap();
    {
        let _repo_lock = repo.lock().unwrap();
        let worktree = repo.lock_worktree("main").unwrap();
        let head = WorktreeHead::Attached { branch: "review".into() };
        let publication = Publication::Branch { branch: "review".into(), target: root.id, renamed_from: None };
        repo.prepare_reset(&worktree, worktree.meta().unwrap(), head, root.id, publication).unwrap();
    }

    repo.create_branch("review", root.id).unwrap();
    assert_eq!(repo.worktree_status("main").unwrap().head, WorktreeHead::Attached { branch: "main".into() });
    assert!(repo.verify().is_ok());
}

fn commit_named(repo: &Repository, worktree: &str, name: &str) -> crate::Commit {
    let (mut project, expected_revision, _) = repo.load_working(worktree).unwrap();
    project.name = name.into();
    repo.save_working(worktree, &project, SaveOptions { expected_revision }).unwrap();
    repo.commit(worktree, CommitOptions { message: name.into(), ..Default::default() }).unwrap()
}

#[test]
fn merge_operations_recover_project_conflicts_and_refs_together() {
    use crate::{MergeOptions, MergeSource, ResolutionStrategy, ResolveOptions};
    use CommitStage::*;

    for (operation, stages) in [
        ("enter", &[SnapshotWritten, MergeStaged, ProjectStaged, UpdatePrepared, ProjectPublished, MergePublished, MetadataPublished][..]),
        ("resolve", &[MergeStaged, ProjectStaged, UpdatePrepared, ProjectPublished, MergePublished, MetadataPublished]),
        ("finish", &[ArtifactsWritten, SnapshotWritten, CommitWritten, UpdatePrepared, RefPublished, MergePublished, MetadataPublished]),
        ("abort", &[ProjectStaged, UpdatePrepared, ProjectPublished, MergePublished, MetadataPublished]),
    ] {
        for &stage in stages {
            let temp = tempfile::tempdir().unwrap();
            let (repo, root) = Repository::init(temp.path().join("history"), &filmcraft_project::Project::new("Initial"), InitOptions::default()).unwrap();
            repo.create_branch("other", root.id).unwrap();
            repo.create_worktree("other", WorktreeHead::Attached { branch: "other".into() }).unwrap();
            let ours = commit_named(&repo, "main", "Ours");
            let theirs = commit_named(&repo, "other", "Theirs");
            if operation != "enter" {
                repo.merge_into_worktree("main", MergeSource::Branch("other".into()), MergeOptions::default()).unwrap();
            }
            if matches!(operation, "finish" | "abort") {
                repo.resolve_all_conflicts("main", ResolutionStrategy::Theirs, ResolveOptions::default()).unwrap();
            }
            let exit = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "worktree::crash_tests::merge_crash_child"])
                .env("BOTANICAL_VCS_CRASH_REPO", &repo.root)
                .env("BOTANICAL_VCS_CRASH_OPERATION", operation)
                .env("BOTANICAL_VCS_CRASH_STAGE", format!("{stage:?}"))
                .output()
                .unwrap();
            assert_eq!(exit.status.code(), Some(73), "{operation} {stage:?}: {}", String::from_utf8_lossy(&exit.stdout));
            let reopened = Repository::open(&repo.root).unwrap();
            assert!(reopened.verify().is_ok(), "{operation} {stage:?}: {:?}", reopened.verify());
            let (project, _, _) = reopened.load_working("main").unwrap();
            let state = reopened.merge_state("main").unwrap();
            let after_journal = matches!(stage, UpdatePrepared | ProjectPublished | MergePublished | MetadataPublished);
            let after_ref = matches!(stage, RefPublished | MergePublished | MetadataPublished);
            let head = reopened.resolve_ref("HEAD", None).unwrap();
            match operation {
                "enter" => {
                    assert_eq!(head, ours.id);
                    assert_eq!(state.is_some(), after_journal);
                    assert_eq!(project.name, "Ours");
                }
                "resolve" => {
                    assert_eq!(head, ours.id);
                    assert_eq!(state.unwrap().summary().open_conflicts == 0, after_journal);
                    assert_eq!(project.name, if after_journal { "Theirs" } else { "Ours" });
                }
                "finish" => {
                    assert_eq!(state.is_none(), after_ref);
                    assert_eq!(project.name, "Theirs");
                    if after_ref {
                        assert_eq!(reopened.load_commit(head).unwrap().payload.parents, [ours.id, theirs.id]);
                    } else {
                        assert_eq!(head, ours.id);
                    }
                }
                "abort" => {
                    assert_eq!(head, ours.id);
                    assert_eq!(state.is_none(), after_journal);
                    assert_eq!(project.name, if after_journal { "Ours" } else { "Theirs" });
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn merge_crash_child() {
    use crate::{MergeOptions, MergeSource, ResolutionStrategy, ResolveOptions};
    let Some(root) = std::env::var_os("BOTANICAL_VCS_CRASH_REPO") else { return };
    let operation = std::env::var("BOTANICAL_VCS_CRASH_OPERATION").unwrap();
    let requested = std::env::var("BOTANICAL_VCS_CRASH_STAGE").unwrap();
    let repo = Repository::open(root).unwrap();
    let mut observe = |stage: CommitStage| {
        if format!("{stage:?}") == requested {
            std::process::exit(73);
        }
    };
    match operation.as_str() {
        "enter" => {
            repo.merge_observed("main", MergeSource::Branch("other".into()), MergeOptions::default(), &mut observe).unwrap();
        }
        "resolve" => {
            repo.resolve_observed("main", None, ResolutionStrategy::Theirs, ResolveOptions::default(), &mut observe).unwrap();
        }
        "finish" => {
            repo.commit_observed("main", CommitOptions::default(), &mut observe).unwrap();
        }
        "abort" => {
            repo.abort_observed("main", &mut observe).unwrap();
        }
        _ => unreachable!(),
    }
    panic!("{operation} did not reach {requested}");
}
