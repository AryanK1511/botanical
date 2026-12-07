use std::fs;

use filmcraft_media::MediaKind;
use filmcraft_project::{ItemId, ParamValue, Project, TrackKind, find_effect};
use filmcraft_vcs::{
    CommitOptions, ConflictKind, ConflictStatus, FinishMergeOptions, MergeOptions, MergeOutcome, MergeSource, Repository, ResolutionStrategy, ResolveOptions,
    TrackedConflict, VcsError, WorktreeHead, merge_projects, resolve_project_conflict,
};

use crate::{
    add_file, checkpoint,
    diff_engine::{add_caption, add_clip, t},
    new_repo, rename_project,
};

fn add_branch(repo: &Repository, name: &str) {
    let start = repo.resolve_ref("HEAD", None).unwrap();
    repo.create_branch(name, start).unwrap();
    repo.create_worktree(name, WorktreeHead::Attached { branch: name.into() }).unwrap();
}

#[test]
fn conflict_state_survives_reopen_and_preserves_unreferenced_history_until_finish() {
    let (_temp, repo, root) = new_repo();
    add_branch(&repo, "other");
    let ours = checkpoint(&repo, "main", "Ours");
    let theirs = checkpoint(&repo, "other", "Theirs");
    let source = MergeSource::Branch("other".into());
    let state = |repo: &Repository| repo.merge_state("main").unwrap();
    let MergeOutcome::Conflicts { conflicts, working_revision: Some(revision), .. } =
        repo.merge_into_worktree("main", source, MergeOptions::default()).unwrap()
    else {
        panic!("expected persisted conflict")
    };
    let conflict = &conflicts[0];
    assert_eq!(conflict.id.len(), 10);
    assert!(conflict.id.starts_with("c-"));
    assert!(conflict.id[2..].bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(repo.resolve_ref("HEAD", None).unwrap(), ours.id);
    assert_eq!(repo.resolve_ref("HEAD^", None).unwrap(), root.id);
    assert_eq!(repo.resolve_ref("HEAD~1", None).unwrap(), root.id);
    assert_eq!(repo.resolve_ref(&theirs.id.to_string()[..7], None).unwrap(), theirs.id);
    let path = repo.worktree_document("main").unwrap();
    assert_eq!(Repository::discover(&path).unwrap(), (repo.root().to_owned(), Some("main".into())));
    let reopened = Repository::open(repo.root()).unwrap();
    assert_eq!(state(&reopened).unwrap().summary().open_conflicts, conflicts.len());
    assert!(matches!(reopened.commit("main", CommitOptions::default()), Err(VcsError::UnresolvedConflicts { .. })));
    assert!(matches!(reopened.switch_branch("main", "other", true), Err(VcsError::MergeInProgress { .. })));
    assert!(matches!(reopened.discard_changes("main"), Err(VcsError::MergeInProgress { .. })));
    assert!(matches!(reopened.remove_worktree("main", false), Err(VcsError::MergeInProgress { .. })));
    reopened.remove_worktree("other", false).unwrap();
    reopened.delete_branch("other", true).unwrap();
    reopened.gc().unwrap();
    assert_eq!(reopened.load_commit(theirs.id).unwrap(), theirs);
    assert!(reopened.verify().is_ok());

    rename_project(&reopened, "main", "Hand-edited decision");
    assert!(matches!(
        reopened.resolve_conflict("main", &conflict.id, ResolutionStrategy::Theirs, ResolveOptions { expected_revision: Some(revision), note: None }),
        Err(VcsError::StaleRevision { .. })
    ));
    reopened.resolve_conflict("main", &conflict.id[..8], ResolutionStrategy::Manual, ResolveOptions::default()).unwrap();
    let merged = reopened.commit("main", CommitOptions { message: "Combine".into(), ..CommitOptions::default() }).unwrap();
    assert_eq!(merged.payload.parents, [ours.id, theirs.id]);
    assert!(state(&reopened).is_none());
    assert_eq!(reopened.load_commit_project(merged.id).unwrap().name, "Hand-edited decision");
    assert!(reopened.verify().is_ok());
}

#[test]
fn abort_restores_the_original_working_file_and_resolved_merge_can_continue() {
    let (_temp, repo, _) = new_repo();
    add_branch(&repo, "other");
    let ours = checkpoint(&repo, "main", "Ours");
    let theirs = checkpoint(&repo, "other", "Theirs");
    let path = repo.worktree_document("main").unwrap();
    let bytes = fs::read(&path).unwrap();
    for abort in [true, false] {
        repo.merge_into_worktree("main", MergeSource::Commit(theirs.id), MergeOptions::default()).unwrap();
        repo.resolve_all_conflicts("main", ResolutionStrategy::Theirs, ResolveOptions::default()).unwrap();
        assert_ne!(fs::read(&path).unwrap(), bytes);
        if abort {
            repo.abort_merge("main").unwrap();
            assert_eq!(fs::read(&path).unwrap(), bytes);
        } else {
            let merged = repo.finish_merge("main", FinishMergeOptions::default()).unwrap();
            assert_eq!(merged.payload.parents, [ours.id, theirs.id]);
            assert_eq!(repo.load_commit_project(merged.id).unwrap().name, "Theirs");
        }
        assert!(repo.merge_state("main").unwrap().is_none());
    }
}

fn timeline() -> (Project, ItemId, ItemId) {
    let mut project = Project::new("Resolution");
    let seq = project.new_sequence("Cut", Default::default(), 1, 1, None);
    let media = add_file(&mut project, "test.mov", MediaKind::Movie);
    (project, seq, media)
}

fn tracked(conflict: filmcraft_vcs::MergeConflict) -> TrackedConflict {
    TrackedConflict { conflict, status: ConflictStatus::Open }
}

#[test]
fn linked_overlap_can_use_both_tracks_then_be_resolved_again() {
    let (base, seq, media) = timeline();
    let mut ours = base.clone();
    let mut theirs = base.clone();
    for (project, start) in [(&mut ours, 0), (&mut theirs, 1)] {
        let link = project.alloc_id();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            add_clip(project, seq, media, kind, 0, start, 3);
        }
        let seq = project.sequence_mut(seq).unwrap();
        seq.video_tracks[0].items[0].link = Some(link);
        seq.audio_tracks[0].items[0].link = Some(link);
    }
    let merged = merge_projects(&base, &ours, &theirs, &Default::default()).unwrap();
    let mut conflict = tracked(merged.conflicts.into_iter().find(|conflict| matches!(conflict.kind, ConflictKind::TrackOverlap { .. })).unwrap());
    let mut project = merged.project;
    for strategy in [ResolutionStrategy::Theirs, ResolutionStrategy::Both, ResolutionStrategy::Ours] {
        let artifacts = resolve_project_conflict(&mut project, &conflict, strategy).unwrap();
        let timeline = project.sequence(seq).unwrap();
        timeline.check().unwrap();
        let both = strategy == ResolutionStrategy::Both;
        assert_eq!(timeline.video_tracks.len(), ours.sequence(seq).unwrap().video_tracks.len() + usize::from(both));
        assert_eq!(timeline.audio_tracks.len(), ours.sequence(seq).unwrap().audio_tracks.len() + usize::from(both));
        let video = &timeline.video_tracks.last().unwrap().items[0];
        let audio = &timeline.audio_tracks.last().unwrap().items[0];
        assert!(video.link.is_some());
        assert_eq!(video.link, audio.link);
        assert_eq!(video.start, audio.start);
        conflict.status = ConflictStatus::Resolved { strategy, resolved_at: chrono::DateTime::UNIX_EPOCH, note: None, artifacts };
    }
    assert_eq!(project.sequence(seq).unwrap().video_tracks[0].items[0].uid, ours.sequence(seq).unwrap().video_tracks[0].items[0].uid);
}

#[test]
fn a_blocking_unrelated_caption_is_not_removed_by_resolution() {
    let (mut base, seq, _) = timeline();
    add_caption(&mut base, seq, 8, 1, "Shared");
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    add_caption(&mut ours, seq, 0, 2, "Ours");
    add_caption(&mut theirs, seq, 1, 3, "Theirs");

    let merged = merge_projects(&base, &ours, &theirs, &Default::default()).unwrap();
    let mut project = merged.project;
    let conflict = tracked(merged.conflicts.into_iter().find(|conflict| matches!(conflict.kind, ConflictKind::CaptionOverlap { .. })).unwrap());
    add_caption(&mut project, seq, 3, 2, "Unrelated");
    let before = project.clone();
    assert!(resolve_project_conflict(&mut project, &conflict, ResolutionStrategy::Theirs).unwrap_err().to_string().contains("Unrelated"));
    assert_eq!(project, before);
    resolve_project_conflict(&mut project, &conflict, ResolutionStrategy::Both).unwrap();
    assert_eq!(project.sequence(seq).unwrap().caption_tracks.len(), before.sequence(seq).unwrap().caption_tracks.len() + 1);
}

#[test]
fn resolving_effect_keyframes_and_caption_text_preserves_other_branch_edits() {
    let (mut base, seq, media) = timeline();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 6);
    add_caption(&mut base, seq, 0, 2, "Original");
    let mut effect = find_effect("lumetri").unwrap().instance();
    effect.param_mut("exposure").unwrap().put_keyframe(t(1), ParamValue::Float(0.0));
    base.sequence_mut(seq).unwrap().video_tracks[0].items[0].effects.push(effect);
    base.ensure_entity_uids();
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    for (project, name, exposure) in [(&mut ours, "Ours", 1.0), (&mut theirs, "Theirs", 2.0)] {
        let s = project.sequence_mut(seq).unwrap();
        s.caption_tracks[0].captions[0].text = name.into();
        s.video_tracks[0].items[0].effect_mut("lumetri").unwrap().param_mut("exposure").unwrap().put_keyframe(t(1), ParamValue::Float(exposure));
    }
    ours.sequence_mut(seq).unwrap().caption_tracks[0].captions[0].speaker = Some("Narrator".into());
    let merged = merge_projects(&base, &ours, &theirs, &Default::default()).unwrap();
    let mut project = merged.project;
    for conflict in merged.conflicts {
        let conflict = tracked(conflict);
        if matches!(conflict.conflict.kind, ConflictKind::CompetingEffect { .. }) {
            assert!(matches!(resolve_project_conflict(&mut project, &conflict, ResolutionStrategy::Both), Err(VcsError::UnsupportedResolution { .. })));
        }
        resolve_project_conflict(&mut project, &conflict, ResolutionStrategy::Theirs).unwrap();
    }
    let s = project.sequence(seq).unwrap();
    assert_eq!(s.caption_tracks[0].captions[0].text, "Theirs");
    assert_eq!(s.caption_tracks[0].captions[0].speaker.as_deref(), Some("Narrator"));
    assert_eq!(s.video_tracks[0].items[0].effect("lumetri").unwrap().param("exposure").unwrap().keyframes[0].value, ParamValue::Float(2.0));
}

#[test]
fn restoring_deleted_effect_and_clip_marker_uses_their_exact_owner() {
    use filmcraft_project::{Marker, MarkerId};
    let (mut base, seq, media) = timeline();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 6);
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 8, 3);
    let id = MarkerId(base.alloc_id());
    let clip = &mut base.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    clip.effects.push(find_effect("lumetri").unwrap().instance());
    clip.markers.push(Marker {
        id,
        uid: None,
        name: "Before".into(),
        start: t(1),
        duration: t(0),
        kind: filmcraft_project::MarkerKind::Comment,
        color: filmcraft_project::Label::Blue,
        comment: String::new(),
        author: String::new(),
        url: String::new(),
        custom_color: None,
    });
    base.ensure_entity_uids();
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let first = &mut ours.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    first.effects.retain(|effect| effect.effect != "lumetri");
    first.markers.clear();
    let first = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    first.effect_mut("lumetri").unwrap().param_mut("exposure").unwrap().value = ParamValue::Float(2.0);
    first.markers[0].name = "Edited".into();
    let merged = merge_projects(&base, &ours, &theirs, &Default::default()).unwrap();
    let mut project = merged.project;
    assert_eq!(merged.conflicts.len(), 2);
    for conflict in merged.conflicts {
        resolve_project_conflict(&mut project, &tracked(conflict), ResolutionStrategy::Theirs).unwrap();
    }
    let items = &project.sequence(seq).unwrap().video_tracks[0].items;
    assert!(items[0].effect("lumetri").is_some());
    assert!(items[1].effect("lumetri").is_none());
    assert_eq!(items[0].markers[0].name, "Edited");
    assert!(items[1].markers.is_empty());
}

#[test]
fn resolving_transition_and_project_item_conflicts_keeps_merged_properties() {
    use filmcraft_project::{ItemKind, Transition, TransitionAlign, TransitionId};
    use filmcraft_time::TimeRange;
    let (mut base, seq, media) = timeline();
    let alternate = add_file(&mut base, "alternate.mov", MediaKind::Movie);
    let clip = add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 8);
    let id = TransitionId(base.alloc_id());
    base.sequence_mut(seq).unwrap().video_tracks[0].transitions.push(Transition {
        id,
        uid: None,
        effect: find_effect("cross_dissolve").unwrap().instance(),
        start: t(0),
        duration: t(1),
        from: None,
        to: Some(clip),
        align: TransitionAlign::StartAtCut,
        reverse: false,
    });
    base.ensure_entity_uids();
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    for (project, duration) in [(&mut ours, 2), (&mut theirs, 3)] {
        project.sequence_mut(seq).unwrap().video_tracks[0].transitions[0].duration = t(duration);
        project.item_mut(media).unwrap().kind = ItemKind::Subclip { parent: alternate, range: TimeRange::new(t(0), t(duration)), restrict_trims: false };
    }
    ours.item_mut(media).unwrap().name = "Keep this name".into();
    let merged = merge_projects(&base, &ours, &theirs, &Default::default()).unwrap();
    assert!(merged.conflicts.iter().any(|c| matches!(c.kind, ConflictKind::CompetingTransition { .. })));
    assert!(merged.conflicts.iter().any(|c| matches!(c.kind, ConflictKind::CompetingProjectItem { .. })));
    let mut project = merged.project;
    for conflict in merged.conflicts {
        resolve_project_conflict(&mut project, &tracked(conflict), ResolutionStrategy::Theirs).unwrap();
    }
    assert_eq!(project.sequence(seq).unwrap().video_tracks[0].transitions[0].duration, t(3));
    let item = project.item(media).unwrap();
    assert_eq!(item.name, "Keep this name");
    assert!(matches!(item.kind, ItemKind::Subclip { range, .. } if range.duration == t(3)));
}

#[test]
fn split_pieces_with_shared_effect_and_marker_stamps_resolve_on_the_named_clip() {
    use filmcraft_project::{Label, Marker, MarkerId, MarkerKind, Mask, MaskPath};
    let (mut base, seq, media) = timeline();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 8);
    let marker_id = MarkerId(base.alloc_id());
    let clip = &mut base.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    let mut effect = find_effect("lumetri").unwrap().instance();
    effect.masks.push(Mask::new("Mask", MaskPath::default()));
    clip.effects.push(effect);
    clip.markers.push(Marker {
        id: marker_id,
        uid: None,
        name: "Base".into(),
        start: t(1),
        duration: t(0),
        kind: MarkerKind::Comment,
        color: Label::Blue,
        comment: String::new(),
        url: String::new(),
        author: String::new(),
        custom_color: None,
    });
    base.ensure_entity_uids();
    crate::diff_engine::razor(&mut base, seq, 4);
    let mut ours = base.clone();
    let mut theirs = base.clone();
    for (branch, name, value) in [(&mut ours, "Ours", 1.0), (&mut theirs, "Theirs", 2.0)] {
        let clip = &mut branch.sequence_mut(seq).unwrap().video_tracks[0].items[1];
        clip.markers[0].name = name.into();
        let effect = clip.effect_mut("lumetri").unwrap();
        effect.param_mut("exposure").unwrap().value = ParamValue::Float(value);
        effect.masks[0].feather.value = ParamValue::Float(value);
    }
    let merged = merge_projects(&base, &ours, &theirs, &Default::default()).unwrap();
    let mut working = merged.project;
    for conflict in merged.conflicts {
        resolve_project_conflict(&mut working, &tracked(conflict), ResolutionStrategy::Theirs).unwrap();
    }
    let clips = &working.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!(clips[0].markers[0].name, "Base");
    assert_eq!(clips[1].markers[0].name, "Theirs");
    let (before, after) = (clips[0].effect("lumetri").unwrap(), clips[1].effect("lumetri").unwrap());
    assert_ne!(before.param("exposure").unwrap().value, after.param("exposure").unwrap().value);
    assert_eq!(after.param("exposure").unwrap().value, ParamValue::Float(2.0));
    assert_eq!(after.masks[0].feather.value, ParamValue::Float(2.0));
}
