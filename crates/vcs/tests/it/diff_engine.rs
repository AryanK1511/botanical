use std::collections::HashMap;

use filmcraft_edit::{EditCtx, captions, split_track_at, through::join_through_edits};
use filmcraft_media::MediaKind;
use filmcraft_project::{
    BinEntry, CaptionFormat, CaptionTrack, ClipId, ItemId, Label, Marker, MarkerId, MarkerKind, Mask, MaskPath, ParamValue, Project, SequenceSettings, TrackId,
    TrackKind, Transition, TransitionAlign, TransitionId, find_effect,
};
use filmcraft_time::{FrameRate, Tick, TimeRange};
use filmcraft_vcs::diff::{ChangeKind, ProjectChange, TimingKind};
use filmcraft_vcs::{CommitOptions, DiffOptions, InitOptions, ProjectDiff, Repository, SaveOptions, diff_projects};

use super::{add_file, checkpoint, new_repo};

pub(super) fn t(seconds: i64) -> Tick {
    Tick::from_seconds_f64(seconds as f64)
}

pub(super) fn project() -> (Project, ItemId, ItemId) {
    let mut p = Project::new("Diff");
    let item = add_file(&mut p, "media.mov", MediaKind::Still);
    let seq = p.new_sequence("Cut", SequenceSettings { width: 160, height: 90, frame_rate: FrameRate::FPS_24, ..Default::default() }, 2, 1, None);
    (p, seq, item)
}

pub(super) fn add_clip(p: &mut Project, seq: ItemId, item: ItemId, kind: TrackKind, track: usize, at: i64, len: i64) -> ClipId {
    let c = p.make_track_item(item, kind, t(at), TimeRange::new(Tick::ZERO, t(len)), FrameRate::FPS_24).unwrap();
    let id = c.id;
    p.sequence_mut(seq).unwrap().tracks_mut(kind)[track].items.push(c);
    id
}

pub(super) fn edit_ctx(next_id: &mut u64) -> EditCtx<'_> {
    EditCtx { next_id, min_duration: FrameRate::FPS_24.tick_of(1), media_duration: &|_| None, media_start: &|_| Tick::ZERO }
}

pub(super) fn razor(p: &mut Project, seq: ItemId, at: i64) {
    let mut next = p.next_id;
    split_track_at(&mut p.sequence_mut(seq).unwrap().video_tracks[0], t(at), &mut edit_ctx(&mut next), &mut HashMap::new()).unwrap();
    p.next_id = next;
}

pub(super) fn add_caption(p: &mut Project, seq: ItemId, at: i64, len: i64, text: &str) -> ClipId {
    if p.sequence(seq).unwrap().caption_tracks.is_empty() {
        let id = TrackId(p.alloc_id());
        p.sequence_mut(seq).unwrap().caption_tracks.push(CaptionTrack::new(id, "English".into(), CaptionFormat::Subtitle));
    }
    let mut next = p.next_id;
    let seq = p.sequence_mut(seq).unwrap();
    let track = seq.caption_tracks[0].id;
    let id = captions::add_caption(seq, track, t(at), t(len), text, &mut edit_ctx(&mut next)).unwrap();
    p.next_id = next;
    id
}

fn marker(p: &mut Project, seq: ItemId, at: i64) {
    let id = MarkerId(p.alloc_id());
    p.sequence_mut(seq).unwrap().markers.push(Marker {
        id,
        uid: None,
        start: t(at),
        duration: Tick::ZERO,
        name: "Note".into(),
        comment: String::new(),
        kind: MarkerKind::Comment,
        color: Label::Green,
        url: String::new(),
        author: String::new(),
        custom_color: None,
    });
}

#[test]
fn legacy_auto_points_and_renumbered_cross_references_compare_equal() {
    let (mut before, seq, media) = project();
    let from = add_clip(&mut before, seq, media, TrackKind::Video, 0, 0, 4);
    let to = add_clip(&mut before, seq, media, TrackKind::Video, 0, 4, 4);
    let audio = add_clip(&mut before, seq, media, TrackKind::Audio, 0, 0, 4);
    let id = TransitionId(before.alloc_id());
    let s = before.sequence_mut(seq).unwrap();
    s.audio_tracks[0].items[0].link = Some(90);
    s.video_tracks[0].items[0].link = Some(90);
    s.video_tracks[0].items[0].group = Some(91);
    s.video_tracks[0].items[1].group = Some(91);
    s.video_tracks[0].transitions.push(Transition {
        id,
        uid: None,
        effect: find_effect("cross_dissolve").unwrap().instance(),
        start: t(3),
        duration: t(2),
        from: Some(from),
        to: Some(to),
        align: TransitionAlign::CenterAtCut,
        reverse: false,
    });
    s.audio_tracks[0].mixer.output = Some(s.audio_tracks[0].id);
    let mut legacy = before.clone();
    legacy.root.uid = None;
    legacy.items.get_mut(&seq).unwrap().uid = None;
    let legacy = legacy;
    assert!(diff_projects(&legacy, &legacy.clone(), &DiffOptions::default()).is_empty());
    before.ensure_entity_uids();

    let mut after = before.clone();
    let move_id = |id: ItemId| ItemId(id.0 + 1000);
    for (id, mut item) in std::mem::take(&mut after.items) {
        item.id = move_id(id);
        after.items.insert(item.id, item);
    }
    for entry in &mut after.root.children {
        if let BinEntry::Item(id) = entry {
            *id = move_id(*id);
        }
    }
    let s = after.sequence_mut(move_id(seq)).unwrap();
    let old_track = s.audio_tracks[0].id;
    for track in s.all_tracks_mut() {
        track.id.0 += 2000;
        for clip in &mut track.items {
            clip.id.0 += 3000;
            clip.item = move_id(clip.item);
            clip.link = clip.link.map(|l| l + 4000);
            clip.group = clip.group.map(|l| l + 5000);
        }
        for tr in &mut track.transitions {
            tr.id.0 += 7000;
            tr.from = tr.from.map(|id| ClipId(id.0 + 3000));
            tr.to = tr.to.map(|id| ClipId(id.0 + 3000));
        }
    }
    assert_eq!(s.audio_tracks[0].items[0].id, ClipId(audio.0 + 3000));
    s.audio_tracks[0].mixer.output = Some(TrackId(old_track.0 + 2000));
    after.next_id += 8000;
    assert!(diff_projects(&before, &after, &DiffOptions::default()).is_empty());
}

#[test]
fn cumulative_ripple_collapses_tracks_transitions_captions_and_markers_with_extra_edits() {
    let (mut before, seq, media) = project();
    for (at, len) in [(10, 2), (12, 3), (20, 3), (30, 3), (40, 3)] {
        add_clip(&mut before, seq, media, TrackKind::Video, 0, at, len);
        add_clip(&mut before, seq, media, TrackKind::Audio, 0, at, len);
    }
    add_clip(&mut before, seq, media, TrackKind::Video, 1, 15, 2);
    add_caption(&mut before, seq, 16, 1, "First");
    add_caption(&mut before, seq, 32, 1, "Second");
    marker(&mut before, seq, 18);
    marker(&mut before, seq, 33);
    let id = TransitionId(before.alloc_id());
    let track = &mut before.sequence_mut(seq).unwrap().video_tracks[0];
    track.transitions.push(Transition {
        id,
        uid: None,
        effect: find_effect("cross_dissolve").unwrap().instance(),
        start: t(20),
        duration: t(1),
        from: None,
        to: Some(track.items[2].id),
        align: TransitionAlign::StartAtCut,
        reverse: false,
    });
    before.ensure_entity_uids();
    let mut after = before.clone();
    let sequence = after.sequence_mut(seq).unwrap();
    let offset = |at| if at < t(30) { t(-2) } else { t(3) };
    for tr in sequence.all_tracks_mut() {
        tr.items.retain(|c| c.start != t(10));
        for c in &mut tr.items {
            c.start += offset(c.start);
        }
        for tr in &mut tr.transitions {
            tr.start += offset(tr.start);
        }
    }
    for c in &mut sequence.caption_tracks[0].captions {
        c.start += offset(c.start);
    }
    for m in &mut sequence.markers {
        m.start += offset(m.start);
    }
    sequence.video_tracks[0].items[1].effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(55.0);

    let diff = diff_projects(&before, &after, &DiffOptions::default());
    let changes = &diff.sequence_diffs[0];
    let shifts = &changes.ripple_shifts;
    assert_eq!(shifts.iter().map(|s| s.delta).collect::<Vec<_>>(), [t(-2), t(3)]);
    assert_eq!(shifts[0].to_time.as_ref().unwrap().tick, t(30));
    assert_eq!(shifts[0].shifted_clips.len(), 5);
    assert_eq!(shifts[0].shifted_transitions.len(), 1);
    assert_eq!(shifts[0].shifted_captions.len(), 1);
    assert_eq!(shifts[0].shifted_markers.len(), 1);
    assert!(changes.caption_changes.is_empty() && changes.marker_changes.is_empty() && changes.transition_changes.is_empty());
    let edited = changes.clip_changes.iter().find(|c| c.status == ChangeKind::Modified).unwrap();
    assert!(edited.timing.is_none());
    assert_eq!(edited.effect_changes[0].params[0].param, "opacity");
    assert_eq!(edited.shifted_by_ripple, Some(t(-2)));
    assert!(diff.format_summary().contains(">> 00:00:12:00"));
    assert!(diff.format_summary().contains("opacity.opacity"));
    let json = serde_json::to_string(&diff).unwrap();
    assert_eq!(serde_json::from_str::<ProjectDiff>(&json).unwrap(), diff);
    assert_eq!(serde_json::to_string(&diff_projects(&before, &after, &DiffOptions::default())).unwrap(), json);
    let flat = diff_projects(&before, &after, &DiffOptions { collapse_shifts: false, ..Default::default() });
    assert!(flat.sequence_diffs[0].ripple_shifts.is_empty());
}

#[test]
fn repeating_offset_does_not_merge_across_a_distinct_ripple() {
    let (mut old, seq, media) = project();
    for start in [10, 16, 22, 28, 34, 40] {
        add_clip(&mut old, seq, media, TrackKind::Video, 0, start, 2);
    }
    // On this sparse overlay track both moves have the same offset.
    add_clip(&mut old, seq, media, TrackKind::Video, 1, 12, 2);
    add_clip(&mut old, seq, media, TrackKind::Video, 1, 38, 2);
    old.ensure_entity_uids();
    let mut new = old.clone();
    let q = new.sequence_mut(seq).unwrap();
    for clip in q.all_tracks_mut().flat_map(|track| &mut track.items) {
        clip.start += if (t(22)..t(34)).contains(&clip.start) { t(2) } else { t(-1) };
    }
    let diff = diff_projects(&old, &new, &DiffOptions::default());
    let shifts = &diff.sequence_diffs[0].ripple_shifts;
    assert_eq!(shifts.iter().map(|s| s.delta).collect::<Vec<_>>(), [t(-1), t(2), t(-1)]);
    assert!(diff.sequence_diffs[0].clip_changes.is_empty());
}

#[test]
fn ripple_head_trim_keeps_its_residual_timing_change() {
    let (mut old, seq, media) = project();
    for at in [10, 20, 30] {
        add_clip(&mut old, seq, media, TrackKind::Video, 0, at, 5);
    }
    old.ensure_entity_uids();
    let mut new = old.clone();
    let clips = &mut new.sequence_mut(seq).unwrap().video_tracks[0].items;
    for clip in &mut *clips {
        clip.start -= t(2);
    }
    clips[1].start += t(1);
    clips[1].duration -= t(1);
    clips[1].source_in += t(1);
    let diff = diff_projects(&old, &new, &DiffOptions::default());
    assert_eq!(diff.stats().ripple_shifts, 1);
    let changes = &diff.sequence_diffs[0].clip_changes;
    let [trim] = changes.as_slice() else {
        panic!("expected one residual trim");
    };
    assert_eq!(trim.timing.as_ref().unwrap().kind, TimingKind::HeadTrim);
    assert_eq!(trim.shifted_by_ripple, Some(t(-2)));
}

#[test]
fn linked_drag_and_fixed_end_head_trim_stay_individual() {
    let (mut before, seq, media) = project();
    add_clip(&mut before, seq, media, TrackKind::Video, 0, 2, 4);
    add_clip(&mut before, seq, media, TrackKind::Audio, 0, 2, 4);
    let s = before.sequence_mut(seq).unwrap();
    s.video_tracks[0].items[0].link = Some(1);
    s.audio_tracks[0].items[0].link = Some(1);
    before.ensure_entity_uids();
    let mut after = before.clone();
    let s = after.sequence_mut(seq).unwrap();
    s.video_tracks[0].items[0].start += t(1);
    let diff = diff_projects(&before, &after, &DiffOptions::default());
    assert!(diff.sequence_diffs[0].ripple_shifts.is_empty());
    assert_eq!(diff.stats().clips, 1);
    after.sequence_mut(seq).unwrap().audio_tracks[0].items[0].start += t(1);
    let diff = diff_projects(&before, &after, &DiffOptions::default());
    assert!(diff.sequence_diffs[0].ripple_shifts.is_empty());
    assert_eq!(diff.stats().clips, 2);
    assert!(diff.sequence_diffs[0].clip_changes.iter().all(|c| c.timing.as_ref().is_some_and(|t| t.kind == TimingKind::Move)));
    let s = after.sequence_mut(seq).unwrap();
    for clip in s.all_tracks_mut().flat_map(|tr| &mut tr.items) {
        clip.duration -= t(1);
        clip.source_in += t(1);
    }
    let diff = diff_projects(&before, &after, &DiffOptions::default());
    assert!(diff.sequence_diffs[0].ripple_shifts.is_empty());
    assert!(diff.sequence_diffs[0].clip_changes.iter().all(|c| c.timing.as_ref().is_some_and(|t| t.kind == TimingKind::HeadTrim)));
}

#[test]
fn splits_keep_lineage_across_snapshots_and_find_edited_pieces_and_holes() {
    let (mut before, seq, media) = project();
    add_clip(&mut before, seq, media, TrackKind::Video, 0, 0, 10);
    before.ensure_entity_uids();
    let mut after = before.clone();
    razor(&mut after, seq, 4);
    let diff = diff_projects(&before, &after, &DiffOptions::default());
    assert_eq!(diff.sequence_diffs[0].clip_splits[0].cut_times[0].tick, t(4));
    assert!(diff.sequence_diffs[0].clip_changes.is_empty());
    razor(&mut after, seq, 7);
    after.sequence_mut(seq).unwrap().video_tracks[0].items[2].effect_mut("opacity").unwrap().enabled = false;
    let (id, bytes) = filmcraft_vcs::encode_snapshot(&after).unwrap();
    let after = filmcraft_vcs::decode_snapshot(id, &bytes).unwrap().project;
    let diff = diff_projects(&before, &after, &DiffOptions::default());
    let split = &diff.sequence_diffs[0].clip_splits[0];
    assert_eq!(split.pieces.len(), 3);
    assert_eq!(split.cut_times.iter().map(|t| t.tick).collect::<Vec<_>>(), [t(4), t(7)]);
    let changed_effect = &split.pieces[2].effect_changes[0];
    assert_eq!(changed_effect.status, ChangeKind::Modified);
    assert_eq!(changed_effect.fields[0].field, "enabled");
    let mut removed = after.clone();
    removed.sequence_mut(seq).unwrap().video_tracks[0].items.drain(..2);
    let diff = diff_projects(&before, &removed, &DiffOptions::default());
    let split = &diff.sequence_diffs[0].clip_splits[0];
    assert_eq!(split.pieces.len(), 1);
    assert_eq!(split.dropped_ranges[0].0.tick, Tick::ZERO);
    assert_eq!(split.dropped_ranges[0].1.tick, t(7));
}

#[test]
fn a_slipped_split_piece_does_not_invent_a_missing_range() {
    let (mut old, seq, media) = project();
    add_clip(&mut old, seq, media, TrackKind::Video, 0, 0, 10);
    old.ensure_entity_uids();
    let mut new = old.clone();
    razor(&mut new, seq, 5);
    new.sequence_mut(seq).unwrap().video_tracks[0].items[0].source_in += t(1);
    let diff = diff_projects(&old, &new, &DiffOptions::default());
    let split = &diff.sequence_diffs[0].clip_splits[0];
    assert!(split.dropped_ranges.is_empty());
    assert_eq!(split.pieces[0].extra_timing_change.as_ref().unwrap().kind, TimingKind::Slip);
    assert_eq!(split.cut_times[0].tick, t(5));
}

#[test]
fn exact_clip_heal_and_caption_merges_are_joins() {
    let (mut origin, seq, media) = project();
    add_clip(&mut origin, seq, media, TrackKind::Video, 0, 0, 10);
    let caption = add_caption(&mut origin, seq, 0, 10, "Original");
    origin.ensure_entity_uids();
    let mut split = origin.clone();
    razor(&mut split, seq, 4);
    let mut next = split.next_id;
    let right = captions::split_caption(split.sequence_mut(seq).unwrap(), caption, t(5), &mut edit_ctx(&mut next)).unwrap();
    split.next_id = next;
    let diff = diff_projects(&origin, &split, &DiffOptions::default());
    assert_eq!(diff.stats().caption_splits, 1);
    // The exact heal restores the original identity. The edit command requires resolved points.
    let mut healed = split.clone();
    for c in &mut healed.sequence_mut(seq).unwrap().video_tracks[0].items {
        c.effects.clear();
    }
    assert_eq!(join_through_edits(healed.sequence_mut(seq).unwrap(), &[]), 1);
    captions::merge_captions(healed.sequence_mut(seq).unwrap(), &[caption, right]).unwrap();
    let diff = diff_projects(&split, &healed, &DiffOptions::default());
    assert_eq!(diff.stats().clip_joins, 1);
    assert_eq!(diff.stats().caption_joins, 1);
    assert!(diff.sequence_diffs[0].clip_changes.is_empty());
    assert_ne!(
        diff.sequence_diffs[0].caption_joins[0].comparison.pieces[0].caption.fields[0].before,
        diff.sequence_diffs[0].caption_joins[0].comparison.pieces[0].caption.fields[0].after
    );

    let mut before = origin;
    let second = add_caption(&mut before, seq, 10, 2, "Independent");
    before.ensure_entity_uids();
    let mut after = before.clone();
    captions::merge_captions(after.sequence_mut(seq).unwrap(), &[caption, second]).unwrap();
    let diff = diff_projects(&before, &after, &DiffOptions::default());
    assert_eq!(diff.stats().caption_joins, 1);
    assert_eq!(diff.stats().captions, 0);
}

#[test]
fn deep_effect_and_project_edits_are_attributed_to_their_owners() {
    let (mut before, seq, media) = project();
    add_clip(&mut before, seq, media, TrackKind::Video, 0, 0, 10);
    before.add_bin("Footage", None);
    let clip = &mut before.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    let effect = clip.effect_mut("opacity").unwrap();
    effect.masks.push(Mask::new("Subject", MaskPath::rect(0., 0., 16., 9.)));
    let p = effect.params.get_mut("opacity").unwrap();
    p.put_keyframe(t(1), ParamValue::Float(80.));
    p.put_keyframe(t(2), ParamValue::Float(90.));
    before.ensure_entity_uids();
    let mut after = before.clone();
    after.notes = "Use the alternate take".into();
    after.narrations.insert(
        media,
        filmcraft_project::Narration {
            text: "Voiceover".into(),
            language: "en".into(),
            voice: String::new(),
            pitch: filmcraft_project::VocalPitch::default(),
            pace: 1.,
            speech_duration: t(3),
        },
    );
    after.item_mut(media).unwrap().as_media_mut().unwrap().offline = true;
    after.item_mut(media).unwrap().as_media_mut().unwrap().media = filmcraft_project::MediaRef::File { path: "other.mov".into() };
    let container = after.add_bin("New parent", None);
    let index = after.root.children.iter().position(|c| matches!(c,BinEntry::Bin(b) if b.name == "Footage")).unwrap();
    let BinEntry::Bin(mut moved) = after.root.children.remove(index) else { unreachable!() };
    moved.name = "Selects".into();
    let parent = after
        .root
        .children
        .iter_mut()
        .find_map(|c| match c {
            BinEntry::Bin(b) if b.id == container => Some(b),
            _ => None,
        })
        .unwrap();
    parent.children.push(BinEntry::Bin(moved));
    let c = &mut after.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    c.effects.retain(|e| e.effect != "motion");
    c.effects.push(find_effect("cross_dissolve").unwrap().instance());
    let effect = c.effect_mut("opacity").unwrap();
    let p = effect.params.get_mut("opacity").unwrap();
    p.value = ParamValue::Float(60.);
    p.put_keyframe(t(1), ParamValue::Float(60.));
    p.remove_keyframe_at(t(2));
    p.put_keyframe(t(3), ParamValue::Float(100.));
    effect.masks[0].opacity.value = ParamValue::Float(70.);

    let diff = diff_projects(&before, &after, &DiffOptions::default());
    let changes = &diff.sequence_diffs[0].clip_changes[0].effect_changes;
    assert!(changes.iter().any(|e| e.status == ChangeKind::Added));
    assert!(changes.iter().any(|e| e.status == ChangeKind::Removed));
    let opacity = changes.iter().find(|e| e.effect == "opacity").unwrap();
    assert_eq!(opacity.params[0].keyframes.iter().map(|k| k.status).collect::<Vec<_>>(), [ChangeKind::Modified, ChangeKind::Removed, ChangeKind::Added]);
    assert_eq!(opacity.masks[0].params[0].param, "opacity");
    assert!(diff.bin_changes.iter().any(|b| b.bin.fields.iter().any(|f| f.field == "parent")));
    assert!(diff.item_changes[0].item.fields.iter().any(|f| f.field == "offline"));
    assert!(diff.project_changes.iter().any(|c| matches!(c, ProjectChange::Narration { .. })));
    assert!(diff.project_changes.iter().any(|c| matches!(c, ProjectChange::NotesChanged { .. })));
}

#[test]
fn repository_compares_commits_and_worktree_after_rebasing_local_paths() {
    let (_temp, repo, initial) = new_repo();
    let opts = DiffOptions::default();
    let main = filmcraft_vcs::DEFAULT_WORKTREE;
    assert!(repo.diff_worktree(main, &opts).unwrap().is_empty());
    let next = checkpoint(&repo, main, "New name");
    assert!(repo.diff_worktree(main, &opts).unwrap().is_empty());
    assert!(matches!(repo.diff_commits(initial.id, next.id, &opts).unwrap().project_changes.as_slice(), [ProjectChange::NameChanged { .. }]));

    let temp = tempfile::tempdir().unwrap();
    let mut p = Project::new("Relative paths");
    add_file(&mut p, "media/local.mov", MediaKind::Movie);
    let (repo, _) = Repository::init(temp.path().join("repo"), &p, InitOptions::default()).unwrap();
    assert!(repo.diff_worktree(main, &opts).unwrap().is_empty());
    let (mut working, expected_revision, _) = repo.load_working(main).unwrap();
    working.notes = "Local edit".into();
    repo.save_working(main, &working, SaveOptions { expected_revision }).unwrap();
    let diff = repo.diff_worktree(main, &opts).unwrap();
    assert!(diff.item_changes.is_empty());
    assert!(matches!(diff.project_changes.as_slice(), [ProjectChange::NotesChanged { .. }]));
    repo.commit(main, CommitOptions { message: "Notes".into(), ..Default::default() }).unwrap();
    assert!(repo.diff_worktree(main, &opts).unwrap().is_empty());
}
