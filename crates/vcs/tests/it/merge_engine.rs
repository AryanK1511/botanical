use filmcraft_project::{
    EntityUid, ItemId, Label, Marker, MarkerId, MarkerKind, Mask, MaskPath, ParamValue, Project, SequenceSettings, TrackKind, find_effect,
};
use filmcraft_time::Tick;
use filmcraft_vcs::{
    ConflictKind, ConflictStatus, MergeWarning, ProjectMergeResult, ResolutionStrategy, TrackedConflict, merge_projects, resolve_project_conflict,
};

use crate::diff_engine::{add_caption, add_clip, project, razor, t};

fn combine(base: &Project, ours: &Project, theirs: &Project) -> ProjectMergeResult {
    let result = merge_projects(base, ours, theirs, &Default::default()).unwrap();
    assert!(result.project.nest_cycle().is_none());
    assert!(result.project.next_id > result.project.max_id());
    for item in result.project.sequences() {
        result.project.sequence(item.id).unwrap().check().unwrap();
    }
    result
}

fn marker(project: &mut Project, at: i64) -> Marker {
    Marker {
        id: MarkerId(project.alloc_id()),
        uid: Some(EntityUid::fresh()),
        start: t(at),
        duration: Tick::ZERO,
        name: "Review".into(),
        comment: String::new(),
        kind: MarkerKind::Comment,
        color: Label::Green,
        url: String::new(),
        author: String::new(),
        custom_color: None,
    }
}

#[test]
fn carries_media_time_edits_to_every_surviving_split_piece() {
    let (mut base, seq, media) = project();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 10);
    let mut grade = find_effect("lumetri").unwrap().instance();
    let exposure = grade.params.get_mut("exposure").unwrap();
    exposure.value = ParamValue::Float(0.0);
    grade.masks.push(Mask::new("Grade mask", MaskPath::default()));
    base.sequence_mut(seq).unwrap().video_tracks[0].items[0].effects.push(grade);
    base.ensure_entity_uids();
    let mut ours = base.clone();
    razor(&mut ours, seq, 3);
    razor(&mut ours, seq, 7);
    ours.sequence_mut(seq).unwrap().video_tracks[0].items.remove(0);
    ours.sequence_mut(seq).unwrap().video_tracks[0].items[1].gain_db = -3.0;
    let mut theirs = base.clone();
    let review = marker(&mut theirs, 6);
    let clip = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    clip.markers.push(review.clone());
    let grade = clip.effects.last_mut().unwrap();
    grade.params.get_mut("exposure").unwrap().put_keyframe(t(6), ParamValue::Float(1.0));
    grade.masks[0].inverted = true;
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let clips = &result.project.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].start, t(3));
    assert_eq!(clips[1].gain_db, -3.0);
    for clip in clips {
        let grade = clip.effects.last().unwrap();
        assert!(grade.masks[0].inverted);
        assert_eq!(grade.params["exposure"].keyframes[0].time, t(6));
        assert_eq!(clip.markers[0].uid, review.uid);
    }

    let mut deleted = base.clone();
    deleted.sequence_mut(seq).unwrap().video_tracks[0].items.clear();
    let result = combine(&base, &deleted, &theirs);
    assert!(matches!(result.conflicts[0].kind, ConflictKind::EditVsDelete { .. }));
    let mut working = result.project;
    let conflict = TrackedConflict { conflict: result.conflicts[0].clone(), status: ConflictStatus::Open };
    resolve_project_conflict(&mut working, &conflict, ResolutionStrategy::Theirs).unwrap();
    assert_eq!(working.sequence(seq).unwrap().video_tracks[0].items[0].markers[0].uid, review.uid);
}

#[test]
fn refines_dual_splits_and_reports_a_deleted_cut_site() {
    let (mut base, seq, media) = project();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 10);
    let root = base.sequence(seq).unwrap().video_tracks[0].items[0].uid.unwrap();
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    razor(&mut ours, seq, 3);
    razor(&mut theirs, seq, 7);
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let pieces = &result.project.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!(pieces.iter().map(|c| c.start).collect::<Vec<_>>(), [t(0), t(3), t(7)]);
    assert!(pieces.iter().all(|c| c.split_parents.contains(&root)));
    ours.sequence_mut(seq).unwrap().video_tracks[0].items.pop();
    let result = combine(&base, &ours, &theirs);
    let conflict = result.conflicts.into_iter().find(|c| matches!(c.kind, ConflictKind::CompetingSplit { .. })).unwrap();
    let mut working = result.project;
    resolve_project_conflict(&mut working, &TrackedConflict { conflict, status: ConflictStatus::Open }, ResolutionStrategy::Theirs).unwrap();
    let resolved = &working.sequence(seq).unwrap().video_tracks[0].items;
    let their_pieces = &theirs.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!(resolved.iter().map(|clip| clip.uid).collect::<Vec<_>>(), their_pieces.iter().map(|clip| clip.uid).collect::<Vec<_>>());
}

#[test]
fn merges_disjoint_keyframes_and_opposite_end_trims() {
    let (mut base, seq, media) = project();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 10);
    let clip = &mut base.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    clip.effects.push(find_effect("lumetri").unwrap().instance());
    base.ensure_entity_uids();
    let [mut ours, mut theirs] = [base.clone(), base.clone()];
    let ours_clip = &mut ours.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    ours_clip.start = t(1);
    ours_clip.duration = t(9);
    ours_clip.source_in = t(1);
    let theirs_clip = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    theirs_clip.duration = t(8);
    for (clip, time) in [(ours_clip, t(1)), (theirs_clip, t(7))] {
        clip.effects.last_mut().unwrap().params.get_mut("exposure").unwrap().put_keyframe(time, ParamValue::Float(1.0));
    }
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let clip = &result.project.sequence(seq).unwrap().video_tracks[0].items[0];
    assert_eq!((clip.start, clip.end(), clip.source_in), (t(1), t(8), t(1)));
    assert_eq!(clip.effects.last().unwrap().params["exposure"].keyframes.len(), 2);
    assert_eq!(result.stats.opposite_trims_combined, 1);
}

#[test]
fn ripple_moves_additions_and_anchors_straddling_spans() {
    let (mut base, seq, media) = project();
    for (at, len) in [(3, 2), (5, 1), (8, 1)] {
        add_clip(&mut base, seq, media, TrackKind::Video, 0, at, len);
    }
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let track = &mut ours.sequence_mut(seq).unwrap().video_tracks[0];
    track.items.remove(0);
    for clip in &mut track.items {
        clip.start -= t(2);
    }
    add_clip(&mut theirs, seq, media, TrackKind::Video, 1, 4, 2);
    add_clip(&mut theirs, seq, media, TrackKind::Video, 1, 12, 1);
    add_caption(&mut theirs, seq, 15, 2, "Later");
    let later = marker(&mut theirs, 14);
    theirs.sequence_mut(seq).unwrap().markers.push(later);
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let merged = result.project.sequence(seq).unwrap();
    assert_eq!(merged.video_tracks[1].items.iter().map(|c| c.start).collect::<Vec<_>>(), [t(4), t(10)]);
    assert_eq!(merged.caption_tracks[0].captions[0].start, t(13));
    assert_eq!(merged.markers[0].start, t(12));
    assert!(result.warnings.iter().any(|warning| matches!(warning,MergeWarning::StraddlesRipple{ ripple_cut, .. } if *ripple_cut==t(5))));
    theirs.sequence_mut(seq).unwrap().video_tracks[1].sync_lock = false;
    theirs.sequence_mut(seq).unwrap().caption_tracks[0].locked = true;
    let result = combine(&base, &ours, &theirs);
    let merged = result.project.sequence(seq).unwrap();
    assert_eq!(merged.video_tracks[1].items[1].start, t(12));
    assert_eq!(merged.caption_tracks[0].captions[0].start, t(15));
}

#[test]
fn keeps_ours_at_overlaps_and_carries_the_held_linked_pair() {
    let (mut base, seq, media) = project();
    add_caption(&mut base, seq, 0, 1, "Shared");
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let ours_clip = add_clip(&mut ours, seq, media, TrackKind::Video, 0, 5, 3);
    add_caption(&mut ours, seq, 5, 3, "Ours");
    let theirs_clip = add_clip(&mut theirs, seq, media, TrackKind::Video, 0, 4, 3);
    let audio = add_clip(&mut theirs, seq, media, TrackKind::Audio, 0, 4, 3);
    add_caption(&mut theirs, seq, 4, 3, "Theirs");
    assert_eq!(ours_clip, theirs_clip);
    let link = theirs.alloc_id();
    let q = theirs.sequence_mut(seq).unwrap();
    for clip in q.all_tracks_mut().flat_map(|t| &mut t.items).filter(|c| c.id == theirs_clip || c.id == audio) {
        clip.link = Some(link);
    }
    let result = combine(&base, &ours, &theirs);
    let q = result.project.sequence(seq).unwrap();
    assert_eq!(q.video_tracks[0].items[0].id, ours_clip);
    assert!(q.audio_tracks[0].items.is_empty());
    assert_eq!(q.caption_tracks[0].captions[1].text, "Ours");
    assert!(result.conflicts.iter().any(|c| matches!(&c.kind,ConflictKind::TrackOverlap{held_theirs_clips,..} if held_theirs_clips.len()==2)));
    assert!(result.conflicts.iter().any(|c| matches!(c.kind, ConflictKind::CaptionOverlap { .. })));
    let encoded = serde_json::to_vec(&result).unwrap();
    let decoded: ProjectMergeResult = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded.conflicts.len(), result.conflicts.len());
}

#[test]
fn holds_the_nested_clip_that_would_close_a_cycle() {
    let (mut base, a, _) = project();
    let b = base.new_sequence("Nested", SequenceSettings::default(), 1, 0, None);
    let c = base.new_sequence("Other", SequenceSettings::default(), 1, 0, None);
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    add_nest(&mut ours, a, b, 0);
    add_nest(&mut theirs, b, a, 0);
    add_nest(&mut theirs, b, c, 5);
    let result = combine(&base, &ours, &theirs);
    assert!(result.conflicts.iter().any(|c| matches!(c.kind, ConflictKind::NestCycle { .. })));
    assert_eq!(result.project.sequence(a).unwrap().video_tracks[0].items[0].item, b);
    assert_eq!(result.project.sequence(b).unwrap().video_tracks[0].items[0].item, c);
    let mut working = result.project;
    let conflict = result.conflicts.into_iter().find(|c| matches!(c.kind, ConflictKind::NestCycle { .. })).unwrap();
    let tracked = TrackedConflict { conflict, status: ConflictStatus::Open };
    assert!(resolve_project_conflict(&mut working, &tracked, ResolutionStrategy::Theirs).unwrap_err().to_string().contains("cycle"));
    working.sequence_mut(a).unwrap().video_tracks[0].items.clear();
    resolve_project_conflict(&mut working, &tracked, ResolutionStrategy::Theirs).unwrap();
    assert_eq!(working.sequence(b).unwrap().video_tracks[0].items[0].item, a);
}

fn add_nest(project: &mut Project, seq: ItemId, nested: ItemId, start: i64) {
    add_clip(project, seq, nested, TrackKind::Video, 0, start, 1);
}

#[test]
fn keeps_a_j_cut_through_ripple_and_flags_a_locked_partner() {
    let (mut base, seq, media) = project();
    for (at, len) in [(3, 2), (5, 1), (8, 2)] {
        add_clip(&mut base, seq, media, TrackKind::Video, 0, at, len);
    }
    add_clip(&mut base, seq, media, TrackKind::Audio, 0, 8, 2);
    let link = base.alloc_id();
    let sequence = base.sequence_mut(seq).unwrap();
    sequence.video_tracks[0].items[2].link = Some(link);
    sequence.audio_tracks[0].items[0].link = Some(link);
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let sequence = ours.sequence_mut(seq).unwrap();
    sequence.video_tracks[0].items.remove(0);
    for clip in &mut sequence.video_tracks[0].items {
        clip.start -= t(2);
    }
    sequence.audio_tracks[0].items[0].start -= t(2);
    let audio = &mut theirs.sequence_mut(seq).unwrap().audio_tracks[0].items[0];
    audio.start -= t(1) / 2;
    audio.duration += t(1) / 2;
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let merged = result.project.sequence(seq).unwrap();
    assert_eq!(merged.video_tracks[0].items[1].start, t(6));
    assert_eq!(merged.audio_tracks[0].items[0].start, t(6) - t(1) / 2);

    let sequence = ours.sequence_mut(seq).unwrap();
    sequence.audio_tracks[0].locked = true;
    sequence.audio_tracks[0].items[0].start += t(2);
    let result = combine(&base, &ours, &theirs);
    let conflict = result.conflicts.into_iter().find(|c| matches!(c.kind, ConflictKind::LinkedSyncBroken { .. })).unwrap();
    let ConflictKind::LinkedSyncBroken { theirs_starts: Some((video, audio)), .. } = conflict.kind else { panic!("missing branch times") };
    let tracked = TrackedConflict { conflict, status: ConflictStatus::Open };
    let mut working = result.project;
    working.sequence_mut(seq).unwrap().audio_tracks[0].items[0].start = audio + t(1);
    assert!(resolve_project_conflict(&mut working, &tracked, ResolutionStrategy::Theirs).unwrap_err().to_string().contains("unlock"));
    working.sequence_mut(seq).unwrap().audio_tracks[0].locked = false;
    resolve_project_conflict(&mut working, &tracked, ResolutionStrategy::Theirs).unwrap();
    let resolved = working.sequence(seq).unwrap();
    assert_eq!(resolved.video_tracks[0].items[1].start, video);
    assert_eq!(resolved.audio_tracks[0].items[0].start, audio);
}

#[test]
fn retains_media_when_a_surviving_clip_still_references_it() {
    let (base, seq, media) = project();
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    ours.items.remove(&media);
    ours.root.children.retain(|entry| !matches!(entry, filmcraft_project::BinEntry::Item(id) if *id == media));
    add_clip(&mut theirs, seq, media, TrackKind::Video, 0, 0, 2);
    let result = combine(&base, &ours, &theirs);
    let clip = &result.project.sequence(seq).unwrap().video_tracks[0].items[0];
    assert!(result.project.item(clip.item).is_some());
    assert!(result.conflicts.iter().any(|c| matches!(c.kind, ConflictKind::EditVsDelete { .. })));
}

#[test]
fn composes_ripple_cuts_across_branches_and_uses_the_cut_before_a_gap() {
    let (mut base, seq, media) = project();
    for (at, len) in [(3, 2), (8, 1), (12, 1), (20, 2), (26, 2)] {
        add_clip(&mut base, seq, media, TrackKind::Video, 0, at, len);
    }
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let ours_track = &mut ours.sequence_mut(seq).unwrap().video_tracks[0];
    ours_track.items.remove(0);
    for clip in &mut ours_track.items {
        clip.start -= t(2);
    }
    let theirs_track = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0];
    for clip in &mut theirs_track.items[3..] {
        clip.start += t(3);
    }
    add_clip(&mut theirs, seq, media, TrackKind::Video, 0, 20, 3);
    theirs.sequence_mut(seq).unwrap().video_tracks[0].items.sort_by_key(|c| c.start);
    add_clip(&mut theirs, seq, media, TrackKind::Video, 1, 6, 1);
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let q = result.project.sequence(seq).unwrap();
    assert_eq!(q.video_tracks[1].items[0].start, t(4));
    assert_eq!(q.video_tracks[0].items.last().unwrap().start, t(27));
}

#[test]
fn joins_healed_pieces_with_an_effect_changed_on_only_one_piece() {
    let (mut base, seq, media) = project();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 10);
    for effect in &mut base.sequence_mut(seq).unwrap().video_tracks[0].items[0].effects {
        filmcraft_project::resolve_auto_points(effect, (640, 360), (640, 360));
    }
    razor(&mut base, seq, 4);
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    let ids: Vec<_> = ours.sequence(seq).unwrap().video_tracks[0].items.iter().map(|clip| clip.id).collect();
    assert_eq!(filmcraft_edit::through::join_through_edits(ours.sequence_mut(seq).unwrap(), &ids), 1);
    let other = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0].items[1];
    other.effect_mut("motion").unwrap().param_mut("scale").unwrap().value = ParamValue::Float(70.0);
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let clips = &result.project.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].effect("motion").unwrap().f64_at("scale", t(0)), 70.0);
}

#[test]
fn applies_the_same_ripple_delete_once_when_both_branches_also_edit_the_sequence() {
    let (mut base, seq, media) = project();
    for (at, len) in [(3, 2), (5, 1), (8, 1)] {
        add_clip(&mut base, seq, media, TrackKind::Video, 0, at, len);
    }
    let mut ours = base.clone();
    let track = &mut ours.sequence_mut(seq).unwrap().video_tracks[0];
    track.items.remove(0);
    for clip in &mut track.items {
        clip.start -= t(2);
    }
    let mut theirs = ours.clone();
    ours.sequence_mut(seq).unwrap().video_tracks[0].items[0].name = "First cut".into();
    add_clip(&mut theirs, seq, media, TrackKind::Video, 1, 10, 1);
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let q = result.project.sequence(seq).unwrap();
    assert_eq!(q.video_tracks[0].items[0].start, t(3));
    assert_eq!(q.video_tracks[1].items[0].start, t(10));
}

#[test]
fn applies_an_outer_trim_until_it_crosses_a_split() {
    let (mut base, seq, media) = project();
    add_clip(&mut base, seq, media, TrackKind::Video, 0, 0, 10);
    let (mut ours, mut theirs) = (base.clone(), base.clone());
    razor(&mut ours, seq, 3);
    let trim = |p: &mut Project, start| {
        let clip = &mut p.sequence_mut(seq).unwrap().video_tracks[0].items[0];
        clip.start = t(start);
        clip.source_in = t(start);
        clip.duration = t(10) - clip.start;
    };
    trim(&mut theirs, 1);
    let result = combine(&base, &ours, &theirs);
    assert!(result.is_clean(), "{:?}", result.conflicts);
    let clips = &result.project.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!((clips[0].start, clips[0].end(), clips[1].start), (t(1), t(3), t(3)));

    trim(&mut theirs, 4);
    let mark = marker(&mut theirs, 5);
    let unsplit = &mut theirs.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    unsplit.markers.push(mark.clone());
    unsplit.name = "Unsplit edit".into();
    let result = combine(&base, &ours, &theirs);
    assert!(result.conflicts.iter().any(|conflict| matches!(&conflict.kind,
        ConflictKind::CompetingTrim { split: Some(split), .. } if split.pieces.len() == 2)));
    let clips = &result.project.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!((clips[0].start, clips[0].end(), clips[1].start), (t(0), t(3), t(3)));
    let conflict = result.conflicts.into_iter().find(|c| matches!(c.kind, ConflictKind::CompetingTrim { split: Some(_), .. })).unwrap();
    let mut working = result.project;
    resolve_project_conflict(&mut working, &TrackedConflict { conflict, status: ConflictStatus::Open }, ResolutionStrategy::Theirs).unwrap();
    let resolved = &working.sequence(seq).unwrap().video_tracks[0].items;
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].markers[0].uid, mark.uid);
    assert_eq!(resolved[0].name, "Unsplit edit");
}
