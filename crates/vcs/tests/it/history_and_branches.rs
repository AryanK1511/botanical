use std::{fs, path::Path};

use filmcraft_media::MediaKind;
use filmcraft_project::{MediaRef, Project, ProjectView, SequenceSettings};
use filmcraft_vcs::{CommitOptions, ExportOptions, InitOptions, Repository, VcsError, WorktreeHead};

use crate::{add_file, checkpoint, media_path, new_repo};

#[test]
fn branch_names_rename_and_deletion_follow_the_dag() {
    let (_temp, repo, initial) = new_repo();
    for name in ["foo//bar", ".hidden", "-option", "cache.LoCk", "with space", "bad/.."] {
        assert!(matches!(repo.create_branch(name, initial.id), Err(VcsError::InvalidName { .. })));
    }
    for name in ["feature", "feature/color-pass", "Feature"] {
        repo.create_branch(name, initial.id).unwrap();
    }
    assert_eq!(repo.list_branches().unwrap().len(), 4);
    repo.delete_branch("Feature", false).unwrap();
    repo.delete_branch("feature", false).unwrap();
    let feature = WorktreeHead::Attached { branch: "feature/color-pass".into() };
    repo.create_worktree("agent", feature.clone()).unwrap();
    assert!(matches!(repo.delete_branch("feature/color-pass", true), Err(VcsError::BranchCheckedOut { .. })));

    let a = checkpoint(&repo, "main", "Main edits");
    let b = checkpoint(&repo, "agent", "Color pass");
    assert_eq!(repo.merge_base(a.id, b.id).unwrap(), Some(initial.id));
    repo.remove_worktree("agent", false).unwrap();
    assert!(matches!(repo.delete_branch("feature/color-pass", false), Err(VcsError::UnmergedBranch { .. })));
    let merge = repo.commit("main", CommitOptions { extra_parents: vec![b.id], ..Default::default() }).unwrap();
    assert_eq!(merge.payload.parents, [a.id, b.id]);
    assert_eq!(repo.merge_base(merge.id, b.id).unwrap(), Some(b.id));
    let log = repo.log(merge.id, None).unwrap();
    assert_eq!(log.len(), 4);
    assert!(log.contains(&merge));
    assert!(log.windows(2).all(|pair| pair[0].payload.created_at >= pair[1].payload.created_at));
    assert_eq!(repo.log(merge.id, Some(1)).unwrap(), log[..1]);
    repo.delete_branch("feature/color-pass", false).unwrap();

    repo.rename_branch("main", "trunk").unwrap();
    assert_eq!(repo.metadata().unwrap().default_branch, "trunk");
    assert_eq!(repo.worktree_status("main").unwrap().head, WorktreeHead::Attached { branch: "trunk".into() });
    assert_eq!(repo.list_branches().unwrap()[0].checked_out_in.as_deref(), Some("main"));
    assert!(repo.verify().is_ok());
}

#[test]
fn legacy_import_migrates_uids_and_keeps_views_outside_checkpoints() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("legacy.FCPROJ");
    let mut project = Project::new("Legacy");
    let seq = project.new_sequence("Sequence", SequenceSettings::default(), 1, 1, None);
    let view = ProjectView { open_sequences: vec![seq], active_sequence: Some(seq), ..Default::default() };
    let mut legacy: serde_json::Value = serde_json::from_slice(&filmcraft_format::encode_with_view(&project, Some(&view), false)).unwrap();
    legacy["schema_version"] = (filmcraft_format::SCHEMA_VERSION - 1).into();
    legacy["project"]["items"][seq.0.to_string()].as_object_mut().unwrap().remove("uid");
    let bytes = serde_json::to_vec(&legacy).unwrap();
    fs::write(&source, &bytes).unwrap();
    assert!(filmcraft_format::decode(&bytes).unwrap().migrated());

    let (repo, initial) = Repository::init_from_file(temp.path().join("history"), &source, InitOptions::default()).unwrap();
    assert!(repo.load_commit_project(initial.id).unwrap().items[&seq].uid.is_some());
    assert_eq!(fs::read(source).unwrap(), bytes);
    assert_eq!(repo.load_view("main").unwrap(), Some(view));
    let old_revision = repo.load_working("main").unwrap().1;
    repo.save_view("main", &ProjectView::default()).unwrap();
    assert_eq!(repo.load_working("main").unwrap().1, old_revision);
    assert!(!repo.worktree_status("main").unwrap().dirty);
    assert!(matches!(repo.commit("main", CommitOptions::default()), Err(VcsError::EmptyCommit)));
    let empty = repo.commit("main", CommitOptions { allow_empty: true, ..Default::default() }).unwrap();
    assert_eq!(initial.payload.snapshot, empty.payload.snapshot);
    assert!(repo.verify().is_ok());
}

#[test]
fn exports_rebase_offline_paths_and_keep_foreign_links_verbatim() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("edit.botproj");
    let external = temp.path().join("footage/movie.mov");
    let proxy = temp.path().join("proxy/offline.mov");
    let mut project = Project::new("Import");
    let local = add_file(&mut project, "./footage/movie.mov", MediaKind::Movie);
    project.items.get_mut(&local).unwrap().as_media_mut().unwrap().proxy = Some(MediaRef::File { path: "proxy/offline.mov".into() });
    let windows = r"C:\Footage\offline.mov";
    let unc = r"\\server\share\offline.mov";
    let foreign = add_file(&mut project, windows, MediaKind::Movie);
    let network = add_file(&mut project, unc, MediaKind::Movie);
    fs::write(&source, filmcraft_format::encode(&project, false)).unwrap();
    let (repo, initial) = Repository::init_from_file(temp.path().join("history"), &source, InitOptions::default()).unwrap();
    for copy_artifacts in [false, true] {
        let destdir = temp.path().join(if copy_artifacts { "copied" } else { "linked" });
        fs::create_dir(&destdir).unwrap();
        let dest = destdir.join("export.botproj");
        let opts = ExportOptions { copy_artifacts };
        repo.export_commit(initial.id, &dest, opts).unwrap();
        let exported = filmcraft_format::decode(&fs::read(&dest).unwrap()).unwrap().project;
        assert_eq!(craft_docpath::resolve_absolute(media_path(&exported, local), Some(&dest)).unwrap(), external);
        let Some(MediaRef::File { path }) = &exported.items[&local].as_media().unwrap().proxy else { panic!("proxy missing") };
        assert_eq!(craft_docpath::resolve_absolute(path, Some(&dest)).unwrap(), proxy);
        assert_eq!(media_path(&exported, foreign), windows);
        assert_eq!(media_path(&exported, network), unc);
        assert!(matches!(repo.export_commit(initial.id, &dest, opts), Err(VcsError::AlreadyExists { .. })));
    }
    assert!(!Path::new(&external).exists());
    assert!(!repo.worktree_status("main").unwrap().dirty);
}
