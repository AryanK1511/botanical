use std::{fs, path::PathBuf, sync::Arc};

use filmcraft_media::{
    MediaKind, MediaSource,
    wav::{WavSource, write_wav16},
};
use filmcraft_project::Narration;
use filmcraft_time::Tick;
use filmcraft_vcs::{ArtifactKind, ArtifactPolicy, CommitOptions, ExportOptions, Repository, SaveOptions, VcsError, WorktreeHead};

use crate::{add_file, checkpoint, media_path, new_repo, rename_project};

fn wave() -> Vec<u8> {
    write_wav16(&[0.0, 0.4, -0.2, 0.0], 1, 48_000)
}

#[test]
fn generated_artifacts_deduplicate_and_move_with_the_repo_or_copied_export() {
    let (temp, repo, _) = new_repo();
    let wav = wave();
    let generated = repo.root().join("worktrees/main/generated");
    fs::write(generated.join("take.WAV"), &wav).unwrap();
    fs::write(temp.path().join("tts.wav"), &wav).unwrap();
    fs::write(temp.path().join("explicit.wav"), &wav).unwrap();
    let movie = temp.path().join("camera.mov");
    fs::write(&movie, b"original video").unwrap();
    let mut permissions = fs::metadata(&movie).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&movie, permissions).unwrap();

    let (mut project, expected_revision, _) = repo.load_working("main").unwrap();
    let voice = add_file(&mut project, "generated/take.WAV", MediaKind::AudioOnly);
    let narration = add_file(&mut project, "../../../tts.wav", MediaKind::AudioOnly);
    let explicit = add_file(&mut project, "../../../explicit.wav", MediaKind::AudioOnly);
    let original = add_file(&mut project, "../../../camera.mov", MediaKind::Movie);
    project.narrations.insert(
        narration,
        Narration {
            text: "Test narration".into(),
            language: "en-US".into(),
            voice: "test".into(),
            pitch: Default::default(),
            pace: 1.0,
            speech_duration: Tick::ZERO,
        },
    );
    let requested = project.items[&explicit].uid.unwrap();
    repo.save_working("main", &project, SaveOptions { expected_revision }).unwrap();
    let tip = repo.commit("main", CommitOptions { cache_items: [requested].into(), ..Default::default() }).unwrap();
    assert_eq!(tip.payload.artifacts.len(), 3);
    let voice_record = &tip.payload.artifacts[&project.items[&voice].uid.unwrap()];
    let tts_record = &tip.payload.artifacts[&project.items[&narration].uid.unwrap()];
    assert_eq!(voice_record.kind, ArtifactKind::Voiceover);
    assert_eq!(tts_record.kind, ArtifactKind::Narration);
    assert_eq!(voice_record.id, tts_record.id);
    assert_eq!(repo.verify().unwrap().artifacts_checked, 1);

    repo.create_branch("branch", tip.id).unwrap();
    repo.switch_branch("main", "branch", false).unwrap();
    let second = checkpoint(&repo, "main", "Changed elsewhere");
    assert_eq!(second.payload.artifacts, tip.payload.artifacts);
    assert!(matches!(repo.commit("main", CommitOptions::default()), Err(VcsError::EmptyCommit)));
    let moved = temp.path().join("moved");
    fs::rename(repo.root(), &moved).unwrap();
    let repo = Repository::open(&moved).unwrap();
    let (working, _, _) = repo.load_working("main").unwrap();
    let work_doc = repo.root().join("worktrees/main/project.botproj");
    assert!(media_path(&working, voice).starts_with("../../artifacts/"));
    assert!(repo.diff_worktree("main", &Default::default()).unwrap().is_empty());
    let resolved = craft_docpath::resolve_absolute(media_path(&working, voice), Some(&work_doc)).unwrap();
    let decoded = WavSource::parse("Cached voiceover", Arc::from(fs::read(resolved).unwrap())).unwrap();
    assert!(decoded.info().has_audio());
    assert_eq!(
        fs::canonicalize(craft_docpath::resolve_absolute(media_path(&working, original), Some(&work_doc)).unwrap()).unwrap(),
        fs::canonicalize(&movie).unwrap()
    );
    assert_eq!(fs::read(&movie).unwrap(), b"original video");
    assert!(fs::metadata(&movie).unwrap().permissions().readonly());

    let linked = temp.path().join("linked.botproj");
    repo.export_commit(second.id, &linked, ExportOptions::default()).unwrap();
    let project = filmcraft_format::decode(&fs::read(&linked).unwrap()).unwrap().project;
    let link = craft_docpath::resolve_absolute(media_path(&project, voice), Some(&linked)).unwrap();
    assert_eq!(fs::canonicalize(link).unwrap(), repo.artifact_path(voice_record.id, &voice_record.ext));

    let exported = temp.path().join("deliverable.botproj");
    repo.export_commit(second.id, &exported, ExportOptions { copy_artifacts: true }).unwrap();
    fs::remove_dir_all(&moved).unwrap();
    let project = filmcraft_format::decode(&fs::read(&exported).unwrap()).unwrap().project;
    let copy = craft_docpath::resolve_absolute(media_path(&project, voice), Some(&exported)).unwrap();
    assert_eq!(fs::read(copy).unwrap(), wav);
    assert_eq!(
        fs::canonicalize(craft_docpath::resolve_absolute(media_path(&project, original), Some(&exported)).unwrap()).unwrap(),
        fs::canonicalize(&movie).unwrap()
    );
}

#[test]
fn artifact_limits_apply_to_generated_files_while_large_movies_stay_external() {
    let (temp, repo, initial) = new_repo();
    let movie = temp.path().join("large.mov");
    let file = fs::File::create(&movie).unwrap();
    file.set_len(ArtifactPolicy::default().max_artifact_bytes + 1).unwrap();
    drop(file);
    let (mut project, expected_revision, _) = repo.load_working("main").unwrap();
    add_file(&mut project, "../../../large.mov", MediaKind::Movie);
    let generated = repo.root().join("worktrees/main/generated/voice.wav");
    fs::write(&generated, wave()).unwrap();
    add_file(&mut project, "generated/voice.wav", MediaKind::AudioOnly);
    repo.save_working("main", &project, SaveOptions { expected_revision }).unwrap();

    let options = CommitOptions { artifact_policy: ArtifactPolicy { max_artifact_bytes: 8, ..Default::default() }, ..Default::default() };
    assert!(matches!(repo.commit("main", options), Err(VcsError::ArtifactTooLarge { .. })));
    assert_eq!(repo.resolve_branch("main").unwrap(), initial.id);
    assert!(repo.worktree_status("main").unwrap().dirty);
    let tip = repo.commit("main", CommitOptions::default()).unwrap();
    assert_eq!(tip.payload.artifacts.len(), 1);
    assert!(generated.exists());
    assert!(fs::metadata(&movie).unwrap().len() > ArtifactPolicy::default().max_artifact_bytes);
}

#[test]
fn garbage_collection_marks_detached_heads_and_uncommitted_links() {
    let (_temp, repo, initial) = new_repo();
    repo.create_branch("throwaway", initial.id).unwrap();
    repo.switch_branch("main", "throwaway", false).unwrap();
    let unreachable = checkpoint(&repo, "main", "Unreachable");
    repo.switch_branch("main", "main", false).unwrap();
    repo.delete_branch("throwaway", true).unwrap();

    repo.create_worktree("detached", WorktreeHead::Detached { commit: initial.id }).unwrap();
    let detached = checkpoint(&repo, "detached", "Only on detached HEAD");
    let (mut working, expected_revision, _) = repo.load_working("main").unwrap();
    let live = repo.cache_artifact_bytes(&wave(), Some("WAV"), 1000).unwrap();
    let dead = repo.cache_artifact_bytes(b"Unreferenced", Some("png"), 1000).unwrap();
    add_file(&mut working, &format!("../../artifacts/{}/{live}.wav", live.0.prefix_hex()), MediaKind::AudioOnly);
    repo.save_working("main", &working, SaveOptions { expected_revision }).unwrap();
    let report = repo.gc().unwrap();
    assert_eq!((report.removed_commits, report.removed_snapshots, report.removed_artifacts), (1, 1, 1));
    assert!(report.reclaimed_bytes > 0);
    assert!(repo.load_commit(unreachable.id).is_err());
    assert_eq!(repo.load_commit(detached.id).unwrap(), detached);
    assert!(repo.load_commit(initial.id).is_ok());
    assert_eq!(repo.read_artifact(live, "wav", 1000).unwrap(), wave());
    assert!(repo.read_artifact(dead, "png", 1000).is_err());
    assert!(repo.verify().is_ok());
    let saved = repo.commit("main", CommitOptions::default()).unwrap();
    assert_eq!(saved.payload.artifacts.len(), 1);
}

#[test]
fn verify_detects_tampering_before_gc_sweeps() {
    let (_temp, repo, _) = new_repo();
    let (mut project, expected_revision, _) = repo.load_working("main").unwrap();
    let wav = wave();
    fs::write(repo.root().join("worktrees/main/generated/voice.wav"), &wav).unwrap();
    add_file(&mut project, "generated/voice.wav", MediaKind::AudioOnly);
    repo.save_working("main", &project, SaveOptions { expected_revision }).unwrap();
    let tip = repo.commit("main", CommitOptions::default()).unwrap();
    let record = tip.payload.artifacts.values().next().unwrap();

    let path = |prefix: String, name: String| -> PathBuf { repo.root().join("objects").join(prefix).join(name) };
    for target in [
        path(tip.id.0.prefix_hex(), format!("{}.commit.json", tip.id)),
        path(tip.payload.snapshot.0.prefix_hex(), format!("{}.snap.z", tip.payload.snapshot)),
        repo.artifact_path(record.id, &record.ext),
        repo.root().join("worktrees/main/project.botproj"),
    ] {
        let bytes = fs::read(&target).unwrap();
        fs::write(&target, b"wrong bytes").unwrap();
        assert!(repo.verify().is_err(), "{target:?}");
        assert!(repo.gc().is_err(), "{target:?}");
        fs::write(&target, bytes).unwrap();
        assert!(repo.verify().is_ok(), "{target:?}");
    }
}

#[cfg(unix)]
#[test]
fn generated_cache_refuses_aliases_inside_the_worktree() {
    let (temp, repo, _) = new_repo();
    let external = temp.path().join("external.wav");
    let bytes = wave();
    fs::write(&external, &bytes).unwrap();
    let generated = repo.root().join("worktrees/main/generated/alias.wav");
    std::os::unix::fs::symlink(&external, &generated).unwrap();
    assert!(matches!(repo.cache_artifact_file(&generated, 1000), Err(VcsError::InvalidPath { .. })));
    let (mut project, expected_revision, _) = repo.load_working("main").unwrap();
    add_file(&mut project, "generated/alias.wav", MediaKind::AudioOnly);
    repo.save_working("main", &project, SaveOptions { expected_revision }).unwrap();
    assert!(matches!(repo.commit("main", CommitOptions::default()), Err(VcsError::InvalidPath { .. })));
    rename_project(&repo, "main", "Still editable");
    assert_eq!(fs::read(external).unwrap(), bytes);
    assert_eq!(repo.verify().unwrap().artifacts_checked, 0);
}
