//! Through edits, gaps and range copies.
//!
//! - A **through edit** is a cut between two adjacent pieces of the same source that continue each
//!   other in media time (what Add Edit leaves behind). The timeline can mark them (Sequence ▸ Show
//!   Through Edits) and Join Through Edits heals them; the left piece's attributes win.
//! - A **gap** is empty time followed by material: on one track, or on every track at once (Sequence
//!   ▸ Go to Gap).
//! - [`clip_item_to`] trims a copy of an item to a time range (Make Subsequence).

use filmcraft_project::{ClipId, EntityUid, Sequence, Track, TrackId, TrackItem};
use filmcraft_time::{Tick, TimeRange};

use crate::remove_orphan_transitions;

/// Media-time slack when comparing the pieces of a cut (speed changes round each piece's source
/// range to whole ticks).
const MEDIA_SLACK: i64 = 2;

/// Whether the cut between adjacent items `a` (left) and `b` (right) is a through edit: same
/// source, same speed and direction, and `b` continues `a` in media time.
pub fn is_through_edit(a: &TrackItem, b: &TrackItem) -> bool {
    if a.end() != b.start || a.item != b.item || a.speed != b.speed || a.reverse != b.reverse || a.multicam != b.multicam {
        return false;
    }
    if a.enabled != b.enabled
        || a.gain_db != b.gain_db
        || a.effects.len() != b.effects.len()
        || !a.effects.iter().zip(&b.effects).all(|(x, y)| x.eq_ignoring_uid(y))
        || a.scale_to_frame != b.scale_to_frame
        || a.hold_filters != b.hold_filters
        || a.time_interpolation != b.time_interpolation
        || a.field_options != b.field_options
        || a.audio_stream != b.audio_stream
        || a.source_channels != b.source_channels
        || a.maintain_pitch != b.maintain_pitch
    {
        return false;
    }
    match (a.frame_hold, b.frame_hold) {
        (None, None) => {}
        (Some(x), Some(y)) => return x == y,
        _ => return false,
    }
    let diff = if a.reverse { b.source_out() - a.source_in } else { b.source_in - a.source_out() };
    diff.0.abs() <= MEDIA_SLACK
}

/// One through edit on a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThroughEdit {
    pub track: TrackId,
    pub left: ClipId,
    pub right: ClipId,
    pub time: Tick,
}

/// Through edits on one track, left to right.
pub fn track_through_edits(track: &Track) -> Vec<ThroughEdit> {
    track
        .items
        .windows(2)
        .filter(|w| is_through_edit(&w[0], &w[1]))
        .map(|w| ThroughEdit { track: track.id, left: w[0].id, right: w[1].id, time: w[1].start })
        .collect()
}

/// Through edits on every video and audio track.
pub fn through_edits(seq: &Sequence) -> Vec<ThroughEdit> {
    seq.all_tracks().flat_map(track_through_edits).collect()
}

/// Join through edits on unlocked tracks. With `only` non-empty, just the edits whose left or right
/// piece is listed. The left piece absorbs the right one (keeping its own effects and attributes);
/// a transition sitting on the cut is removed. Returns the number of edits joined.
pub fn join_through_edits(seq: &mut Sequence, only: &[ClipId]) -> usize {
    join_through_edits_where(seq, |a, b| only.is_empty() || only.contains(&a) || only.contains(&b))
}

/// Join the through edits on unlocked tracks whose (left, right) pieces `wanted` accepts.
pub fn join_through_edits_where(seq: &mut Sequence, wanted: impl Fn(ClipId, ClipId) -> bool) -> usize {
    let mut n = 0;
    for tr in seq.all_tracks_mut() {
        if tr.locked {
            continue;
        }
        let mut i = 0;
        while i + 1 < tr.items.len() {
            let (a, b) = (&tr.items[i], &tr.items[i + 1]);
            if !(wanted(a.id, b.id) && is_through_edit(a, b)) {
                i += 1;
                continue;
            }
            let (aid, bid) = (a.id, b.id);
            let (dur, b_source_in) = (b.duration, b.source_in);
            let b_uid = b.uid;
            let b_parents = b.split_parents.clone();
            let left = &mut tr.items[i];
            merge_split_lineage(left, b_uid, &b_parents);
            left.duration += dur;
            if left.reverse {
                // reversed: the right piece shows the earlier media
                left.source_in = b_source_in;
            }
            tr.items.remove(i + 1);
            tr.transitions.retain(|t| !(t.from == Some(aid) && t.to == Some(bid)));
            for t in &mut tr.transitions {
                if t.from == Some(bid) {
                    t.from = Some(aid);
                }
                if t.to == Some(bid) {
                    t.to = Some(aid);
                }
            }
            n += 1;
        }
        remove_orphan_transitions(tr);
    }
    n
}

/// Update `left`'s stamp and lineage when absorbing `right` in a through-edit join.
/// Restores the shared immediate split parent on an exact sibling heal; otherwise keeps `left.uid`
/// and appends any unseen stamps from `right`.
pub(crate) fn merge_split_lineage(left: &mut TrackItem, right_uid: Option<EntityUid>, right_parents: &[EntityUid]) {
    if left.split_parents.last().is_some() && left.split_parents.last() == right_parents.last() {
        if let Some(parent) = left.split_parents.pop() {
            left.uid = Some(parent);
        }
    } else {
        for p in right_parents.iter().copied().chain(right_uid) {
            if Some(p) != left.uid && !left.split_parents.contains(&p) {
                left.split_parents.push(p);
            }
        }
    }
}

/// Start times of the gaps on one track: empty time from 0 or from the end of an item up to the
/// next item (trailing empty time after the last item is not a gap).
pub fn track_gaps(track: &Track) -> Vec<TimeRange> {
    gaps_of(track.items.iter().map(TrackItem::range))
}

/// Gaps of the whole sequence: time where no video or audio track has material, followed by
/// material.
pub fn sequence_gaps(seq: &Sequence) -> Vec<TimeRange> {
    let mut spans: Vec<TimeRange> = seq.all_tracks().flat_map(|t| t.items.iter().map(TrackItem::range)).collect();
    spans.sort_by_key(|r| r.start);
    gaps_of(spans.into_iter())
}

/// Gaps between `spans` (sorted by start), from time 0.
fn gaps_of(spans: impl Iterator<Item = TimeRange>) -> Vec<TimeRange> {
    let mut out = Vec::new();
    let mut covered = Tick::ZERO;
    for r in spans {
        if r.start > covered {
            out.push(TimeRange::from_bounds(covered, r.start));
        }
        covered = covered.max(r.end());
    }
    out
}

/// A copy of `it` trimmed to the timeline `range` (None when they don't overlap). Media time
/// follows the trim, so the copy shows the same frames at the same timeline times.
pub fn clip_item_to(it: &TrackItem, range: TimeRange) -> Option<TrackItem> {
    let a = it.start.max(range.start);
    let b = it.end().min(range.end());
    if b <= a {
        return None;
    }
    let mut c = it.clone();
    let head = a - it.start;
    let tail = it.end() - b;
    let speed = it.speed.abs();
    let src = |d: Tick| Tick((d.0 as f64 * speed).round() as i64);
    if it.frame_hold.is_none() {
        if it.reverse {
            c.source_in += src(tail);
        } else {
            c.source_in += src(head);
        }
    }
    c.start = a;
    c.duration = b - a;
    c.reidentify_as_copy();
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EditCtx, razor};
    use filmcraft_project::{ItemId, Label, SequenceSettings, TrackKind};

    fn item(id: u64, start: i64, dur: i64, src: i64) -> TrackItem {
        TrackItem {
            custom_label_color: None,
            id: ClipId(id),
            uid: Some(EntityUid::fresh()),
            split_parents: Vec::new(),
            item: ItemId(1),
            name: "c".into(),
            label: Label::Iris,
            start: Tick(start),
            duration: Tick(dur),
            source_in: Tick(src),
            speed: 1.0,
            reverse: false,
            enabled: true,
            link: None,
            group: None,
            effects: vec![],
            markers: vec![],
            gain_db: 0.0,
            frame_hold: None,
            scale_to_frame: false,
            essential: None,
            multicam: None,
            time_interpolation: Default::default(),
            maintain_pitch: false,
            hold_filters: false,
            field_options: None,
            source_channels: Vec::new(),
            audio_stream: 0,
            graphic: None,
        }
    }

    fn seq_with(items: Vec<TrackItem>) -> Sequence {
        let mut p = filmcraft_project::Project::new("t");
        let id = p.new_sequence("s", SequenceSettings::default(), 1, 1, None);
        let mut q = p.sequence(id).unwrap().clone();
        q.video_tracks[0].items = items;
        q
    }

    fn ctx(next: &mut u64) -> EditCtx<'_> {
        EditCtx { next_id: next, media_duration: &|_| None, media_start: &|_| Tick::ZERO, min_duration: Tick(1) }
    }

    #[test]
    fn razor_makes_a_through_edit_and_join_heals_it() {
        let mut q = seq_with(vec![item(10, 0, 100, 500)]);
        let orig = q.clone();
        let mut n = 1000;
        razor(&mut q, &[], Tick(40), &mut ctx(&mut n));
        let te = through_edits(&q);
        assert_eq!(te.len(), 1);
        assert_eq!(te[0].time, Tick(40));
        assert_eq!(join_through_edits(&mut q, &[]), 1);
        assert_eq!(q.video_tracks[0].items, orig.video_tracks[0].items);
    }

    #[test]
    fn pieces_with_different_settings_are_not_through_edits() {
        // Maintain Audio Pitch: joining would play one half stretched and the other resampled
        let tweaks: [fn(&mut TrackItem); 4] = [|t| t.enabled = false, |t| t.gain_db = -20.0, |t| t.scale_to_frame = true, |t| t.maintain_pitch = true];
        for tweak in tweaks {
            let mut q = seq_with(vec![item(10, 0, 100, 500)]);
            let mut n = 1000;
            razor(&mut q, &[], Tick(40), &mut ctx(&mut n));
            tweak(&mut q.video_tracks[0].items[1]);
            assert!(through_edits(&q).is_empty());
            assert_eq!(join_through_edits(&mut q, &[]), 0);
            assert_eq!(q.video_tracks[0].items.len(), 2);
        }
    }

    #[test]
    fn reversed_and_speed_changed_pieces_join() {
        for (speed, reverse) in [(1.0, true), (1.5, false), (0.7, true)] {
            let mut it = item(10, 0, 99, 500);
            it.speed = speed;
            it.reverse = reverse;
            let mut q = seq_with(vec![it.clone()]);
            let mut n = 1000;
            razor(&mut q, &[], Tick(37), &mut ctx(&mut n));
            assert_eq!(through_edits(&q).len(), 1, "speed {speed} reverse {reverse}");
            join_through_edits(&mut q, &[]);
            let j = &q.video_tracks[0].items[0];
            assert_eq!((j.start, j.duration), (it.start, it.duration));
            assert!((j.source_in - it.source_in).0.abs() <= MEDIA_SLACK, "speed {speed} reverse {reverse}: {:?} vs {:?}", j.source_in, it.source_in);
        }
    }

    #[test]
    fn discontinuous_neighbours_are_not_through_edits() {
        let q = seq_with(vec![item(10, 0, 40, 500), item(11, 40, 60, 600)]);
        assert!(through_edits(&q).is_empty());
        let mut other = item(11, 40, 60, 540);
        other.item = ItemId(2);
        let q = seq_with(vec![item(10, 0, 40, 500), other]);
        assert!(through_edits(&q).is_empty());
    }

    #[test]
    fn join_only_listed_edits() {
        let mut q = seq_with(vec![item(10, 0, 30, 0), item(11, 30, 30, 30), item(12, 60, 30, 60)]);
        assert_eq!(join_through_edits(&mut q, &[ClipId(12)]), 1);
        assert_eq!(q.video_tracks[0].items.len(), 2);
        assert_eq!(q.video_tracks[0].items[1].duration, Tick(60));
    }

    #[test]
    fn gaps_on_tracks_and_sequence() {
        let mut q = seq_with(vec![item(10, 10, 20, 0), item(11, 50, 10, 0)]);
        q.audio_tracks[0].items = vec![item(20, 0, 15, 0), item(21, 40, 15, 0)];
        assert_eq!(track_gaps(&q.video_tracks[0]), vec![TimeRange::from_bounds(Tick(0), Tick(10)), TimeRange::from_bounds(Tick(30), Tick(50))]);
        assert_eq!(sequence_gaps(&q), vec![TimeRange::from_bounds(Tick(30), Tick(40))]);
        assert_eq!(q.audio_tracks[0].kind, TrackKind::Audio);
    }

    #[test]
    fn clip_to_range_keeps_frames_in_place() {
        let it = item(10, 100, 100, 1000);
        let c = clip_item_to(&it, TimeRange::from_bounds(Tick(120), Tick(150))).unwrap();
        assert_eq!((c.start, c.duration, c.source_in), (Tick(120), Tick(30), Tick(1020)));
        assert_eq!(c.source_time_at(Tick(130)), it.source_time_at(Tick(130)));
        let mut r = it.clone();
        r.reverse = true;
        let c = clip_item_to(&r, TimeRange::from_bounds(Tick(120), Tick(150))).unwrap();
        assert_eq!(c.source_time_at(Tick(130)), r.source_time_at(Tick(130)));
        assert!(clip_item_to(&it, TimeRange::from_bounds(Tick(0), Tick(100))).is_none());
    }

    #[test]
    fn multi_level_split_and_join_track_lineage_and_share_child_stamps() {
        use filmcraft_project::{Marker, MarkerId, MarkerKind, Mask, MaskPath};
        let mut a = item(10, 0, 120, 500);
        let mut fx = filmcraft_project::find_effect("opacity").unwrap().instance();
        fx.masks.push(Mask::new("Mask (1)", MaskPath::rect(0.0, 0.0, 10.0, 10.0)));
        let fx_uid = fx.uid;
        let mask_uid = fx.masks[0].uid;
        let mk_uid = Some(EntityUid::fresh());
        a.effects.push(fx);
        a.markers.push(Marker {
            url: String::new(),
            author: String::new(),
            custom_color: None,
            id: MarkerId(1),
            uid: mk_uid,
            start: Tick(10),
            duration: Tick::ZERO,
            name: "m".into(),
            comment: String::new(),
            kind: MarkerKind::Comment,
            color: Label::Green,
        });
        let uid_a = a.uid.unwrap();
        let mut q = seq_with(vec![a]);
        let mut n = 1000;

        // First split: A -> B, C
        razor(&mut q, &[], Tick(40), &mut ctx(&mut n));
        let (b, c) = (&q.video_tracks[0].items[0], &q.video_tracks[0].items[1]);
        let (uid_b, uid_c) = (b.uid.unwrap(), c.uid.unwrap());
        assert_ne!(uid_b, uid_a);
        assert_ne!(uid_c, uid_a);
        assert_ne!(uid_b, uid_c);
        assert_eq!(b.split_parents, vec![uid_a]);
        assert_eq!(c.split_parents, vec![uid_a]);

        // Second split: C -> D, E
        razor(&mut q, &[], Tick(80), &mut ctx(&mut n));
        let items = &q.video_tracks[0].items;
        let (b, d, e) = (&items[0], &items[1], &items[2]);
        assert_eq!(b.split_parents, vec![uid_a]);
        assert_eq!(d.split_parents, vec![uid_a, uid_c]);
        assert_eq!(e.split_parents, vec![uid_a, uid_c]);
        assert_ne!(d.uid, e.uid);
        // Effects, masks, and clip markers retain identical stamps across all split descendants.
        for piece in [b, d, e] {
            assert_eq!(piece.effects[0].uid, fx_uid);
            assert_eq!(piece.effects[0].masks[0].uid, mask_uid);
            assert_eq!(piece.markers[0].uid, mk_uid);
        }

        // Heal D + E -> restores C ([A]), then heal B + C -> restores A ([]).
        let e_id = e.id;
        assert_eq!(join_through_edits(&mut q, &[e_id]), 1);
        assert_eq!(q.video_tracks[0].items[1].uid, Some(uid_c));
        assert_eq!(q.video_tracks[0].items[1].split_parents, vec![uid_a]);
        assert_eq!(join_through_edits(&mut q, &[]), 1);
        assert_eq!(q.video_tracks[0].items[0].uid, Some(uid_a));
        assert!(q.video_tracks[0].items[0].split_parents.is_empty());
    }

    #[test]
    fn through_edit_ignores_effect_uids_and_clip_item_to_reidentifies() {
        let mut x = item(10, 0, 50, 100);
        let mut y = item(11, 50, 50, 150);
        x.effects.push(filmcraft_project::find_effect("gaussian_blur").unwrap().instance());
        y.effects.push(filmcraft_project::find_effect("gaussian_blur").unwrap().instance());
        assert_ne!(x.effects[0].uid, y.effects[0].uid);
        let (uid_x, uid_y) = (x.uid.unwrap(), y.uid.unwrap());
        let mut q = seq_with(vec![x.clone(), y]);
        assert_eq!(through_edits(&q).len(), 1);
        assert_eq!(join_through_edits(&mut q, &[]), 1);
        assert_eq!(q.video_tracks[0].items[0].uid, Some(uid_x));
        assert_eq!(q.video_tracks[0].items[0].split_parents, vec![uid_y]);

        // clip_item_to creates an independent copy with fresh stamps and cleared lineage.
        let copy = clip_item_to(&q.video_tracks[0].items[0], TimeRange::from_bounds(Tick(10), Tick(40))).unwrap();
        assert_ne!(copy.uid, q.video_tracks[0].items[0].uid);
        assert!(copy.split_parents.is_empty());
        assert_ne!(copy.effects[0].uid, x.effects[0].uid);
    }
}
