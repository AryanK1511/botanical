use std::{fs, process::Command, sync::Arc};

use filmcraft_media::{
    MediaSource,
    wav::{WavSource, write_wav16},
};
use filmcraft_project::{ItemKind, Label, MediaClip, MediaRef};

use super::{CommitStage, Repository};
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
            assert!(reopened.verify().is_ok());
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
