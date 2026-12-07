use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{Caption, CaptionTrack, EntityUid, TrackItem};
use filmcraft_time::Tick;

use super::effects::{diff_effects, diff_markers};
use super::index::{self, Located, ProjectIndex, SequenceIndex};
use super::lineage::{Lineage, geometry};
use super::sequence::Clocks;
use super::{
    CaptionChange, CaptionJoin, CaptionSplit, ChangeKind, ClipChange, ClipJoin, ClipSplit, FieldChange, SplitPieceDiff, TimingChange, TimingKind,
    TransitionChange, entity, field, optional_fields, position, status,
};

type Uid = EntityUid;
type Clip<'a> = Located<'a, TrackItem>;
type Cue<'a> = Located<'a, Caption, CaptionTrack>;

pub(super) struct ClipContext<'a> {
    pub clocks: Clocks<'a>,
    pub projects: (&'a ProjectIndex<'a>, &'a ProjectIndex<'a>),
    pub indexes: (&'a SequenceIndex<'a>, &'a SequenceIndex<'a>),
    pub lineage: &'a Lineage,
}

impl ClipContext<'_> {
    pub fn changes(&self, shifts: &BTreeMap<Uid, Tick>) -> Vec<ClipChange> {
        let (old, new) = self.indexes;
        let mut changes: Vec<_> = index::keys(&old.clips, &new.clips)
            .filter(|uid| !self.lineage.consumed(*uid))
            .filter_map(|uid| {
                let a = old.clips.get(&uid);
                let b = new.clips.get(&uid);
                let clip = b.or(a)?;
                let status = status(a, b);
                let shifted_by_ripple = shifts.get(&uid).copied();
                let delta = shifted_by_ripple.unwrap_or(Tick::ZERO);
                let timing = a.zip(b).and_then(|(a, b)| timing(a.value, b.value, delta, self.clocks));
                let moved_track = a.zip(b).is_some_and(|(a, b)| a.track_uid != b.track_uid);
                let field_changes = optional_fields(a, b, |a, b| self.fields(a.value, b.value, false));
                let effect_changes = diff_effects(a.map_or(&[], |a| &a.value.effects), b.map_or(&[], |b| &b.value.effects));
                let marker_changes = diff_markers(a.map_or(&[], |a| &a.value.markers), b.map_or(&[], |b| &b.value.markers), self.clocks, &BTreeMap::new());
                if status == ChangeKind::Modified
                    && !moved_track
                    && timing.is_none()
                    && field_changes.is_empty()
                    && effect_changes.is_empty()
                    && marker_changes.is_empty()
                {
                    return None;
                }
                Some(ClipChange {
                    clip_uid: uid,
                    name: clip.value.name.clone(),
                    status,
                    track_kind: clip.track.kind,
                    track_uid: clip.track_uid,
                    old_track_uid: a.map(|a| a.track_uid),
                    moved_track,
                    before: a.map(|a| self.clocks.span(a.value.start, a.value.duration, false)),
                    after: b.map(|b| self.clocks.span(b.value.start, b.value.duration, true)),
                    timing,
                    field_changes,
                    effect_changes,
                    marker_changes,
                    shifted_by_ripple,
                })
            })
            .collect();
        changes.sort_by_key(|c| (position(&c.before, &c.after), c.clip_uid));
        changes
    }

    fn fields(&self, a: &TrackItem, b: &TrackItem, part: bool) -> Vec<FieldChange> {
        let mut out = fields!(a,b; name, label, custom_label_color, enabled, gain_db, frame_hold, scale_to_frame, essential, multicam,
            time_interpolation, maintain_pitch, hold_filters, field_options, source_channels, audio_stream, graphic);
        if !part {
            field(&mut out, "split_parents", &a.split_parents, &b.split_parents);
        }
        field(&mut out, "item", &self.projects.0.item(a.item), &self.projects.1.item(b.item));
        let (old, new) = self.indexes;
        let partners = |clip: &TrackItem, set: Option<&BTreeSet<Uid>>| -> BTreeSet<_> {
            let own = clip.uid.map(|u| self.lineage.canonical(u));
            set.into_iter().flatten().map(|uid| self.lineage.canonical(*uid)).filter(|uid| Some(*uid) != own).collect()
        };
        field(&mut out, "link", &partners(a, old.links(a)), &partners(b, new.links(b)));
        field(&mut out, "group", &partners(a, old.groups(a)), &partners(b, new.groups(b)));
        out
    }

    pub fn transitions(&self, shifts: &BTreeMap<Uid, Tick>) -> Vec<TransitionChange> {
        let (old, new) = self.indexes;
        let mut changes: Vec<_> = index::keys(&old.transitions, &new.transitions)
            .filter_map(|uid| {
                let a = old.transitions.get(&uid);
                let b = new.transitions.get(&uid);
                let located = b.or(a)?;
                let status = status(a, b);
                let shifted_by_ripple = shifts.get(&uid).copied();
                let fields = optional_fields(a, b, |a, b| {
                    let mut fields = fields!(a.value,b.value; duration, align, reverse);
                    field(&mut fields, "start", &a.value.start, &(b.value.start - shifted_by_ripple.unwrap_or(Tick::ZERO)));
                    field(&mut fields, "track", &a.track_uid, &b.track_uid);
                    let clip = |idx: &SequenceIndex<'_>, id: filmcraft_project::ClipId| self.lineage.canonical(idx.clip(id));
                    field(&mut fields, "from", &a.value.from.map(|id| clip(old, id)), &b.value.from.map(|id| clip(new, id)));
                    field(&mut fields, "to", &a.value.to.map(|id| clip(old, id)), &b.value.to.map(|id| clip(new, id)));
                    fields
                });
                let effect_changes =
                    diff_effects(a.map_or(&[], |a| std::slice::from_ref(&a.value.effect)), b.map_or(&[], |b| std::slice::from_ref(&b.value.effect)));
                if status == ChangeKind::Modified && fields.is_empty() && effect_changes.is_empty() {
                    return None;
                }
                Some(TransitionChange {
                    transition: entity(uid, &located.value.effect.effect, status, fields),
                    track_kind: located.track.kind,
                    track_uid: located.track_uid,
                    old_track_uid: a.map(|a| a.track_uid),
                    before: a.map(|a| self.clocks.span(a.value.start, a.value.duration, false)),
                    after: b.map(|b| self.clocks.span(b.value.start, b.value.duration, true)),
                    effect_changes,
                    shifted_by_ripple,
                })
            })
            .collect();
        changes.sort_by_key(|c| (position(&c.before, &c.after), c.transition.uid));
        changes
    }

    pub fn splits_and_joins(&self) -> (Vec<ClipSplit>, Vec<ClipJoin>) {
        let (a, b) = self.indexes;
        let mut splits: Vec<_> = self.lineage.splits.iter().map(|(&uid, pieces)| self.split(uid, &a.clips[&uid], pieces.iter().map(|p| &b.clips[p]))).collect();
        let reverse = Self {
            clocks: Clocks { old: self.clocks.new, new: self.clocks.old },
            projects: (self.projects.1, self.projects.0),
            indexes: (b, a),
            lineage: self.lineage,
        };
        let mut joins: Vec<_> = self
            .lineage
            .joins
            .iter()
            .map(|(&uid, pieces)| ClipJoin {
                sources: pieces.clone(),
                result_uid: uid,
                comparison: reverse.split(uid, &b.clips[&uid], pieces.iter().map(|p| &a.clips[p])),
            })
            .collect();
        splits.sort_by_key(|s| (s.origin_start.tick, s.origin_uid));
        joins.sort_by_key(|j| (j.comparison.origin_start.tick, j.result_uid));
        (splits, joins)
    }

    fn split<'a>(&self, uid: Uid, origin: &Clip<'_>, pieces: impl Iterator<Item = &'a Clip<'a>>) -> ClipSplit {
        let old = origin.value;
        let mut pieces: Vec<_> = pieces.collect();
        pieces.sort_by_key(|p| (p.value.start, p.value.uid));
        // If the pieces still tile the original timeline interval, a changed source point
        // is a slip on a piece. Source continuity alone would mistake it for a displaced cut.
        let tiles_origin = pieces.first().is_some_and(|p| p.value.start == old.start)
            && pieces.last().is_some_and(|p| p.value.end() == old.end())
            && pieces.windows(2).all(|p| p[0].value.end() == p[1].value.start);
        let (expected, intervals): (Vec<_>, Vec<_>) = pieces
            .iter()
            .map(|piece| {
                let clip = piece.value;
                let start = if tiles_origin { clip.start } else { piece_start(old, clip) };
                let end = start + clip.duration;
                let mut base = old.clone();
                base.start = start;
                base.duration = clip.duration;
                base.source_in = split_source_in(old, start, clip.duration);
                (base, (start, end))
            })
            .unzip();
        let (cuts, gaps) = geometry(old.start, old.duration, intervals.into_iter());
        let pieces = pieces
            .into_iter()
            .zip(expected)
            .filter_map(|(piece, base)| {
                let clip = piece.value;
                Some(SplitPieceDiff {
                    uid: clip.uid?,
                    track_uid: piece.track_uid,
                    start: self.clocks.time(clip.start, true),
                    duration: clip.duration,
                    source_in: clip.source_in,
                    extra_timing_change: timing(&base, clip, Tick::ZERO, self.clocks),
                    field_changes: self.fields(old, clip, true),
                    effect_changes: diff_effects(&old.effects, &clip.effects),
                    marker_changes: diff_markers(&old.markers, &clip.markers, self.clocks, &BTreeMap::new()),
                })
            })
            .collect();
        ClipSplit {
            origin_uid: uid,
            origin_name: old.name.clone(),
            track_kind: origin.track.kind,
            origin_track_uid: origin.track_uid,
            origin_start: self.clocks.time(old.start, false),
            origin_duration: old.duration,
            cut_times: cuts.into_iter().map(|t| self.clocks.time(t, false)).collect(),
            pieces,
            dropped_ranges: gaps.into_iter().map(|(a, b)| (self.clocks.time(a, false), self.clocks.time(b, false))).collect(),
        }
    }
}

// The editor retains the source point for frame holds; reverse clips store the low end of their source range.
fn split_source_in(origin: &TrackItem, start: Tick, duration: Tick) -> Tick {
    let rate = origin.speed.abs();
    let shift = start - origin.start;
    if origin.reverse {
        origin.source_in + Tick((origin.duration.0 as f64 * rate).round() as i64) - Tick(((shift + duration).0 as f64 * rate).round() as i64)
    } else if origin.frame_hold.is_some() {
        origin.source_in
    } else {
        origin.source_in + Tick((shift.0 as f64 * rate).round() as i64)
    }
}

fn piece_start(origin: &TrackItem, piece: &TrackItem) -> Tick {
    if split_source_in(origin, piece.start, piece.duration).0.abs_diff(piece.source_in.0) <= 2 || origin.frame_hold.is_some() || origin.speed == 0.0 {
        return piece.start;
    }
    // Source continuity can recover the original cut location after a piece has slid.
    let offset = Tick(((piece.source_in - origin.source_in).0 as f64 / origin.speed.abs()).round() as i64);
    let candidate = origin.start + if origin.reverse { origin.duration - offset - piece.duration } else { offset };
    if candidate >= origin.start && candidate + piece.duration <= origin.end() { candidate } else { piece.start }
}

fn timing(a: &TrackItem, b: &TrackItem, shift: Tick, clocks: Clocks<'_>) -> Option<TimingChange> {
    let new_start = b.start - shift;
    let moved = a.start != new_start;
    let resized = a.duration != b.duration;
    let slipped = a.source_in != b.source_in;
    let kind = if a.speed != b.speed || a.reverse != b.reverse {
        TimingKind::Retime
    } else {
        match (moved, resized, slipped) {
            (false, false, false) => return None,
            (true, true, _) if a.end() == new_start + b.duration => TimingKind::HeadTrim,
            (false, true, false) => TimingKind::TailTrim,
            (false, true, true) if a.reverse => TimingKind::TailTrim,
            (false, false, true) => TimingKind::Slip,
            (true, false, false) => TimingKind::Move,
            _ => TimingKind::Combined,
        }
    };
    Some(TimingChange {
        kind,
        old_start: clocks.time(a.start, false),
        new_start: clocks.time(new_start, true),
        old_duration: a.duration,
        new_duration: b.duration,
        old_source_in: a.source_in,
        new_source_in: b.source_in,
        old_speed: a.speed,
        new_speed: b.speed,
        old_reverse: a.reverse,
        new_reverse: b.reverse,
    })
}

pub(super) fn captions(
    a: &SequenceIndex<'_>,
    b: &SequenceIndex<'_>,
    clocks: Clocks<'_>,
    lineage: &Lineage,
    shifts: &BTreeMap<Uid, Tick>,
) -> Vec<CaptionChange> {
    let mut changes: Vec<_> = index::keys(&a.captions, &b.captions)
        .filter(|uid| !lineage.consumed(*uid))
        .filter_map(|uid| {
            let a = a.captions.get(&uid);
            let b = b.captions.get(&uid);
            let shifted_by_ripple = shifts.get(&uid).copied();
            let change = caption_change(a, b, clocks, shifted_by_ripple)?;
            (change.caption.status != ChangeKind::Modified || !change.caption.fields.is_empty()).then_some(change)
        })
        .collect();
    changes.sort_by_key(|c| (position(&c.before, &c.after), c.caption.uid));
    changes
}

fn caption_change(a: Option<&Cue<'_>>, b: Option<&Cue<'_>>, clocks: Clocks<'_>, shifted_by_ripple: Option<Tick>) -> Option<CaptionChange> {
    let located = b.or(a)?;
    let fields = optional_fields(a, b, |a, b| {
        let mut fields = fields!(a.value,b.value; text, speaker, cue_id, settings, duration);
        field(&mut fields, "start", &a.value.start, &(b.value.start - shifted_by_ripple.unwrap_or(Tick::ZERO)));
        field(&mut fields, "track", &a.track_uid, &b.track_uid);
        fields
    });
    Some(CaptionChange {
        caption: entity(located.value.uid?, &located.value.text, status(a, b), fields),
        before: a.map(|a| clocks.span(a.value.start, a.value.duration, false)),
        after: b.map(|b| clocks.span(b.value.start, b.value.duration, true)),
        old_track_uid: a.map(|a| a.track_uid),
        track_uid: located.track_uid,
        shifted_by_ripple,
    })
}

pub(super) fn caption_lineage(a: &SequenceIndex<'_>, b: &SequenceIndex<'_>, clocks: Clocks<'_>, lineage: &Lineage) -> (Vec<CaptionSplit>, Vec<CaptionJoin>) {
    let mut splits: Vec<_> =
        lineage.splits.iter().map(|(&uid, pieces)| caption_split(uid, &a.captions[&uid], pieces.iter().map(|u| &b.captions[u]), clocks)).collect();
    let reversed = Clocks { old: clocks.new, new: clocks.old };
    let mut joins: Vec<_> = lineage
        .joins
        .iter()
        .map(|(&uid, pieces)| CaptionJoin {
            sources: pieces.clone(),
            result_uid: uid,
            comparison: caption_split(uid, &b.captions[&uid], pieces.iter().map(|u| &a.captions[u]), reversed),
        })
        .collect();
    splits.sort_by_key(|s| (s.origin.start.tick, s.origin_uid));
    joins.sort_by_key(|j| (j.comparison.origin.start.tick, j.result_uid));
    (splits, joins)
}

fn caption_split<'a>(uid: Uid, origin: &Cue<'_>, pieces: impl Iterator<Item = &'a Cue<'a>>, clocks: Clocks<'_>) -> CaptionSplit {
    let mut pieces: Vec<_> = pieces.collect();
    pieces.sort_by_key(|c| (c.value.start, c.value.uid));
    let (cuts, gaps) = geometry(origin.value.start, origin.value.duration, pieces.iter().map(|c| (c.value.start, c.value.end())));
    let pieces = pieces
        .into_iter()
        .filter_map(|c| {
            let base = Caption { start: c.value.start, duration: c.value.duration, ..origin.value.clone() };
            let base = Located { value: &base, track: origin.track, track_uid: origin.track_uid };
            caption_change(Some(&base), Some(c), clocks, None)
        })
        .collect();
    CaptionSplit {
        origin_uid: uid,
        origin_text: origin.value.text.clone(),
        origin_track_uid: origin.track_uid,
        origin: clocks.span(origin.value.start, origin.value.duration, false),
        cut_times: cuts.into_iter().map(|t| clocks.time(t, false)).collect(),
        pieces,
        dropped_ranges: gaps.into_iter().map(|(a, b)| (clocks.time(a, false), clocks.time(b, false))).collect(),
    }
}
