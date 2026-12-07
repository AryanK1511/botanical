use std::{fs, sync::Arc};

use filmcraft_media::{
    Generator, MediaKind, MediaSource,
    generators::GeneratorSource,
    wav::{WavSource, write_wav16},
};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, ParamValue, Project, SequenceSettings, TrackKind, find_effect};
use filmcraft_time::FrameRate;
use filmcraft_vcs::{
    Commit, CommitOptions, ExportOptions, InitOptions, MergeOptions, MergeOutcome, MergeSource, Repository, SaveOptions, VcsError, WorktreeHead,
};

use crate::{
    add_file, checkpoint,
    diff_engine::{add_caption, add_clip, razor, t},
    media_path, new_repo, rename_project,
};

fn branch(repo: &Repository, initial: &Commit) {
    repo.create_branch("other", initial.id).unwrap();
    repo.create_worktree("other", WorktreeHead::Attached { branch: "other".into() }).unwrap();
}

#[test]
fn fast_forward_handles_attached_and_detached_heads_and_rejects_dirty_edits() {
    let (_tmp, repo, initial) = new_repo();
    branch(&repo, &initial);
    let next = checkpoint(&repo, "other", "Next checkpoint");
    let opts = MergeOptions::default();
    assert!(
        matches!(repo.merge_into_worktree("main",MergeSource::Commit(initial.id),opts.clone()).unwrap(),MergeOutcome::AlreadyUpToDate{head} if head==initial.id)
    );
    rename_project(&repo, "main", "Dirty");
    assert!(matches!(repo.merge_into_worktree("main", MergeSource::Commit(next.id), opts.clone()), Err(VcsError::DirtyWorktree { .. })));
    repo.discard_changes("main").unwrap();
    assert!(
        matches!(repo.merge_into_worktree("main",MergeSource::Branch("other".into()),opts.clone()).unwrap(),MergeOutcome::FastForward{from,to} if from==initial.id && to==next.id)
    );
    assert_eq!(repo.resolve_branch("main").unwrap(), next.id);
    repo.create_worktree("detached", WorktreeHead::Detached { commit: initial.id }).unwrap();
    repo.merge_into_worktree("detached", MergeSource::Commit(next.id), opts).unwrap();
    assert_eq!(repo.worktree_status("detached").unwrap().head, WorktreeHead::Detached { commit: next.id });
    assert!(!repo.worktree_status("main").unwrap().dirty);
    assert!(!repo.worktree_status("detached").unwrap().dirty);
}

#[test]
fn can_stage_a_clean_merge_and_create_an_explicit_merge_checkpoint() {
    let (_tmp, repo, initial) = new_repo();
    branch(&repo, &initial);
    let next = checkpoint(&repo, "other", "Next checkpoint");
    let opts = MergeOptions { allow_fast_forward: false, auto_commit: false, ..Default::default() };
    let old = repo.worktree_status("main").unwrap();
    assert!(matches!(repo.merge_into_worktree("main", MergeSource::Commit(next.id), opts.clone()).unwrap(), MergeOutcome::Merged { commit: None, .. }));
    let staged = repo.worktree_status("main").unwrap();
    assert!(staged.dirty);
    assert_ne!(staged.working_revision, old.working_revision);
    assert_eq!(staged.head_commit, initial.id);
    assert!(matches!(
        repo.merge_into_worktree("main", MergeSource::Commit(next.id), MergeOptions { expected_revision: Some(old.working_revision), ..opts.clone() }),
        Err(VcsError::MergeInProgress { .. })
    ));
    repo.abort_merge("main").unwrap();
    let MergeOutcome::Merged { commit: Some(id), .. } =
        repo.merge_into_worktree("main", MergeSource::Commit(next.id), MergeOptions { auto_commit: true, ..opts }).unwrap()
    else {
        panic!("expected checkpoint")
    };
    assert_eq!(repo.load_commit(id).unwrap().payload.parents, [initial.id, next.id]);
}

fn take(repo: &Repository, worktree: &str, project: &mut Project, sample: f32) -> ItemId {
    let name = format!("{worktree} voiceover.wav");
    let path = repo.root().join("worktrees").join(worktree).join("generated").join(&name);
    let samples: Vec<_> = (0..48_000).map(|i| sample * (i as f32 * 0.055).sin()).collect();
    let bytes = write_wav16(&samples, 1, 48_000);
    fs::write(path, &bytes).unwrap();
    let id = add_file(project, &format!("generated/{name}"), MediaKind::AudioOnly);
    let item = project.item_mut(id).unwrap();
    item.name = name;
    item.as_media_mut().unwrap().info = WavSource::parse(&item.name, Arc::from(bytes)).unwrap().info().clone();
    id
}

fn generated_video(project: &mut Project, generator: Generator) -> ItemId {
    let source = GeneratorSource::new(generator, 640, 360, FrameRate::FPS_24, t(20));
    project.add_item(
        &source.generator.label(),
        Label::Blue,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(source.generator.clone()),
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
    )
}

#[test]
fn publishes_a_playable_timeline_with_both_generated_takes() {
    let temp = tempfile::tempdir().unwrap();
    let mut base = Project::new("Merge preview");
    let seq = base.new_sequence("Combined edit", SequenceSettings { width: 640, height: 360, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 2, None);
    let media = generated_video(&mut base, Generator::BarsAndTone);
    for kind in [TrackKind::Video, TrackKind::Audio] {
        for (start, duration) in [(0, 2), (2, 3), (5, 2), (7, 4)] {
            add_clip(&mut base, seq, media, kind, 0, start, duration);
        }
    }
    let link = base.alloc_id();
    let sequence = base.sequence_mut(seq).unwrap();
    sequence.video_tracks[0].items[1].link = Some(link);
    sequence.audio_tracks[0].items[1].link = Some(link);
    let (repo, initial) = Repository::init(temp.path().join("repo"), &base, InitOptions::default()).unwrap();
    branch(&repo, &initial);

    let (mut ours, revision, _) = repo.load_working("main").unwrap();
    let sequence = ours.sequence_mut(seq).unwrap();
    for track in [&mut sequence.video_tracks[0], &mut sequence.audio_tracks[0]] {
        track.items.remove(0);
        for clip in &mut track.items {
            clip.start -= t(2);
        }
    }
    razor(&mut ours, seq, 6);
    let voice = take(&repo, "main", &mut ours, 0.2);
    add_clip(&mut ours, seq, voice, TrackKind::Audio, 1, 1, 1);
    repo.save_working("main", &ours, SaveOptions { expected_revision: revision }).unwrap();
    let ours = repo.commit("main", CommitOptions::default()).unwrap();

    let (mut theirs, revision, _) = repo.load_working("other").unwrap();
    let graded = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0].items[3];
    let mut effect = find_effect("lumetri").unwrap().instance();
    effect.param_mut("exposure").unwrap().put_keyframe(t(1), ParamValue::Float(1.0));
    graded.effects.push(effect);
    let overlay = generated_video(&mut theirs, Generator::ColorMatte { color: [0.3, 0.1, 0.5, 1.0] });
    add_clip(&mut theirs, seq, overlay, TrackKind::Video, 1, 8, 2);
    let overlay = &mut theirs.sequence_mut(seq).unwrap().video_tracks[1].items[0];
    overlay.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = ParamValue::Float(45.0);
    add_caption(&mut theirs, seq, 8, 2, "The combined cut");
    let voice = take(&repo, "other", &mut theirs, 0.5);
    add_clip(&mut theirs, seq, voice, TrackKind::Audio, 1, 8, 1);
    repo.save_working("other", &theirs, SaveOptions { expected_revision: revision }).unwrap();
    let theirs = repo.commit("other", CommitOptions::default()).unwrap();

    let (base, preview) = repo.merge_commits(ours.id, theirs.id, &Default::default()).unwrap();
    assert_eq!(base, initial.id);
    assert!(preview.is_clean(), "{:?}", preview.conflicts);
    let MergeOutcome::Merged { commit: Some(id), .. } = repo.merge_into_worktree("main", MergeSource::Branch("other".into()), MergeOptions::default()).unwrap()
    else {
        panic!("expected merge")
    };
    let merged = repo.load_commit(id).unwrap();
    assert_eq!(merged.payload.parents, [ours.id, theirs.id]);
    assert_eq!(merged.payload.artifacts, ours.payload.artifacts.into_iter().chain(theirs.payload.artifacts).collect());
    assert_eq!(repo.verify().unwrap().artifacts_checked, 2);
    assert_eq!(repo.gc().unwrap().removed_artifacts, 0);
    assert_eq!(repo.log(id, None).unwrap().len(), 4);
    assert!(!repo.worktree_status("main").unwrap().dirty);

    let export = temp.path().join("Merged.botproj");
    repo.export_commit(id, &export, ExportOptions { copy_artifacts: true }).unwrap();
    let project = filmcraft_format::decode(&fs::read(&export).unwrap()).unwrap().project;
    let q = project.sequence(seq).unwrap();
    q.check().unwrap();
    assert_eq!(q.video_tracks[0].items[0].start, q.audio_tracks[0].items[0].start);
    assert_eq!(q.video_tracks[1].items[0].start, t(6));
    assert_eq!(q.caption_tracks[0].captions[0].start, t(6));
    for clip in &q.video_tracks[0].items[2..] {
        assert_eq!(clip.effect("lumetri").unwrap().param("exposure").unwrap().keyframes[0].time, t(1));
    }
    let voices = &q.audio_tracks[1].items;
    assert_eq!(voices.iter().map(|c| c.start).collect::<Vec<_>>(), [t(1), t(6)]);
    let peaks: Vec<_> = voices
        .iter()
        .map(|clip| {
            let path = craft_docpath::resolve_absolute(media_path(&project, clip.item), Some(&export)).unwrap();
            let wav = WavSource::parse("Merged voiceover", Arc::from(fs::read(path).unwrap())).unwrap();
            let buffer = wav.audio(0, 48_000, 48_000).unwrap();
            buffer.channels[0].iter().fold(0.0_f32, |peak, &sample| peak.max(sample.abs()))
        })
        .collect();
    assert!(peaks[0] > 0.0 && peaks[1] > peaks[0]);
}

#[test]
fn dry_run_leaves_worktree_and_ref_bytes_untouched() {
    let (_tmp, repo, initial) = new_repo();
    branch(&repo, &initial);
    let ours = checkpoint(&repo, "main", "Ours");
    let theirs = checkpoint(&repo, "other", "Theirs");
    let paths = ["refs/heads.json", "worktrees/main/worktree.json", "worktrees/main/project.botproj"].map(|file| repo.root().join(file));
    let before = paths.each_ref().map(|file| fs::read(file).unwrap());
    let MergeOutcome::Conflicts { project, conflicts, .. } =
        repo.merge_into_worktree("main", MergeSource::Commit(theirs.id), MergeOptions { dry_run: true, ..Default::default() }).unwrap()
    else {
        panic!("expected conflict")
    };
    assert_eq!(project.name, "Ours");
    assert_eq!(conflicts.len(), 1);
    assert_eq!(repo.resolve_branch("main").unwrap(), ours.id);
    assert_eq!(paths.map(|file| fs::read(file).unwrap()), before);
    assert!(repo.merge_state("main").unwrap().is_none());
}

#[test]
fn refuses_disconnected_history() {
    let (temp, repo, initial) = new_repo();
    let (other, tip) = Repository::init(temp.path().join("unrelated"), &filmcraft_project::Project::new("Separate root"), InitOptions::default()).unwrap();
    for (id, suffix) in [(tip.id.to_string(), "commit.json"), (tip.payload.snapshot.to_string(), "snap.z")] {
        let dir = format!("objects/{}", &id[..2]);
        let file = format!("{id}.{suffix}");
        fs::create_dir_all(repo.root().join(&dir)).unwrap();
        fs::copy(other.root().join(&dir).join(&file), repo.root().join(dir).join(file)).unwrap();
    }
    assert!(matches!(repo.merge_commits(initial.id, tip.id, &Default::default()), Err(VcsError::NoCommonAncestor { .. })));
}
