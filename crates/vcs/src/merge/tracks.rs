use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{Caption, ClipId, Marker, Sequence, Track, TrackItem, TrackKind, Transition};
use filmcraft_time::{Tick, TimeRange};
use serde::Serialize;

use crate::diff::SequenceDiff;

use super::{
    ClipTimingSnapshot, ConflictKind, ConflictPayload, Context, HeldClip, MergeConflict, MergeWarning, Side, Triple, Uid, choose, effects, equivalent, fields,
    ordered, split, uid,
    warp::{Timeline, TimelineWarp},
};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct On<T> {
    pub track: Uid,
    pub value: T,
}

impl On<TrackItem> {
    pub fn held(&self) -> HeldClip {
        HeldClip { track_uid: self.track, clip: self.value.clone() }
    }
}

pub(super) fn merge(ctx: &mut Context, id: Uid, [b, o, t]: Triple<&Sequence>, diffs: [Option<&SequenceDiff>; 2]) -> Sequence {
    ctx.sequence = Some(id);
    let mut out = o.clone();
    ctx.at(None, &["kind", "Sequence"], |ctx| {
        fields!(ctx, id, out, [b,o,t]; mark_in, mark_out, work_area, start_timecode, master_volume_db, multicam, merged, split);
    });
    let [bs, os, ts] = [&b.settings, &o.settings, &t.settings];
    ctx.at(None, &["kind", "Sequence", "settings"], |ctx| { fields!(ctx, id, out.settings, [bs,os,ts]; width, height, frame_rate, par, sample_rate, drop_frame, display, preset, audio_master, preview_codec, max_bit_depth, max_render_quality, working_space, color); });
    if out.settings.validate().is_err() {
        out.settings = ctx.pick(id, "sequence settings", [bs, os, ts], |[b, o, t]| ConflictKind::CompetingField {
            entity_uid: id,
            owner_uid: None,
            target: Vec::new(),
            field: "sequence settings".into(),
            base: Some(super::value(b)),
            ours: super::value(o),
            theirs: super::value(t),
        });
    }
    out.master_effects = effects::effects(ctx, id, &["kind", "Sequence", "master_effects"], [&b.master_effects, &o.master_effects, &t.master_effects]);
    out.master_mixer = effects::mixer(ctx, id, &["kind", "Sequence", "master_mixer"], [&b.master_mixer, &o.master_mixer, &t.master_mixer]);
    out.video_tracks = track_list(ctx, "video_tracks", [&b.video_tracks, &o.video_tracks, &t.video_tracks]);
    out.audio_tracks = track_list(ctx, "audio_tracks", [&b.audio_tracks, &o.audio_tracks, &t.audio_tracks]);
    out.submix_tracks = track_list(ctx, "submix_tracks", [&b.submix_tracks, &o.submix_tracks, &t.submix_tracks]);
    out.caption_tracks = ordered(
        [&b.caption_tracks, &o.caption_tracks, &t.caption_tracks],
        |track| uid(track.uid),
        |id, sides| {
            ctx.track = Some(id);
            let mut track = ctx.at(ctx.sequence, &["kind", "Sequence", "caption_tracks"], |ctx| {
                ctx.entity(id, "caption track", sides, |ctx, [b, o, t]| {
                    let mut out = o.clone();
                    ctx.at(None, &[], |ctx| {
                        fields!(ctx, id, out, [b,o,t]; name, format, language, style, enabled, locked, sync_lock, vtt_blocks);
                    });
                    out
                })
            })?;
            track.captions.clear();
            Some(track)
        },
    );
    ctx.track = None;

    let timeline = Timeline([TimelineWarp::default(), TimelineWarp::new(diffs[0], b, o), TimelineWarp::new(diffs[1], b, t)]);
    let sync = out
        .all_tracks()
        .chain(&out.submix_tracks)
        .map(|t| (uid(t.uid), !t.locked && t.sync_lock))
        .chain(out.caption_tracks.iter().map(|t| (uid(t.uid), !t.locked && t.sync_lock)))
        .collect::<BTreeMap<_, _>>();
    let originals = [b, o, t].map(clips);
    let mut staged = Clips { timeline: &timeline, sync: &sync, endpoints: BTreeMap::new(), refined_links: BTreeMap::new() };
    let (mut candidates, consumed) = split::clips(ctx, &mut staged, &originals, diffs);
    candidates.extend(ordered(
        originals.each_ref().map(Vec::as_slice),
        |c| uid(c.value.uid),
        |uid, sides| {
            if consumed.contains(&uid) {
                return None;
            }
            let mut result = staged.clip(ctx, uid, sides)?;
            if !sync.contains_key(&result.track) {
                result = sides[1].filter(|c| sync.contains_key(&c.track))?.clone();
            }
            Some(result)
        },
    ));
    sort_clips(&mut candidates);
    sync_links(ctx, &out, &originals, &timeline, &mut candidates, true);
    let mut candidates = avoid_overlaps(ctx, &out, &originals[1], candidates);
    sync_links(ctx, &out, &originals, &timeline, &mut candidates, false);
    for candidate in candidates {
        if let Some(track) = out.video_tracks.iter_mut().chain(&mut out.audio_tracks).chain(&mut out.submix_tracks).find(|t| uid(t.uid) == candidate.track) {
            track.items.push(candidate.value);
        }
    }

    let original_captions = [b, o, t].map(captions);
    let (mut candidates, consumed) = split::captions(ctx, &staged, &original_captions, diffs);
    candidates.extend(ordered(
        original_captions.each_ref().map(Vec::as_slice),
        |c| uid(c.value.uid),
        |id, sides| {
            if consumed.contains(&id) {
                return None;
            }
            staged.caption(ctx, id, sides)
        },
    ));
    for track in &mut out.caption_tracks {
        ctx.track = track.uid;
        let id = uid(track.uid);
        let original = &original_captions[1];
        let mut pending: Vec<_> = candidates.iter().filter(|c| c.track == id).cloned().collect();
        // A fallback caption can collide with another accepted edit, so retry placement.
        loop {
            pending.sort_by_key(|c| (c.value.start, c.value.id));
            let Some(index) = pending.windows(2).position(|p| p[0].value.end() > p[1].value.start) else { break };
            let [a, b] = [&pending[index], &pending[index + 1]];
            let original_of = |c: &On<Caption>| original.iter().find(|o| o.value.uid == c.value.uid);
            let unchanged = |c: &On<Caption>| original_of(c).is_some_and(|o| equivalent(o, c));
            let (keep, reject, index) =
                if unchanged(b) || (!unchanged(a) && original_of(b).is_some() && original_of(a).is_none()) { (b, a, index) } else { (a, b, index + 1) };
            let overlap = intersection(keep.value.start, keep.value.end(), reject.value.start, reject.value.end());
            ctx.range = Some(overlap);
            ctx.conflict(
                uid(reject.value.uid),
                "caption overlap",
                "Two captions overlap on the same track",
                ConflictKind::CaptionOverlap { caption_track_uid: id, kept_ours_uid: uid(keep.value.uid), held_theirs: reject.value.clone(), overlap },
            );
            let rejected = pending.remove(index);
            if let Some(original) = original_of(&rejected).filter(|o| o.track == id && !equivalent(*o, &rejected)) {
                pending.push(original.clone());
            }
        }
        track.captions = pending.into_iter().map(|c| c.value).collect();
    }
    ctx.range = None;
    ctx.track = None;
    out.markers = markers(ctx, [&b.markers, &o.markers, &t.markers], &timeline);

    let trs = [b, o, t].map(transitions);
    for mut entry in ordered(trs.each_ref().map(Vec::as_slice), |tr| uid(tr.value.uid), |id, sides| staged.transition(ctx, id, sides)) {
        if let Some(track) = out.video_tracks.iter_mut().chain(&mut out.audio_tracks).chain(&mut out.submix_tracks).find(|t| uid(t.uid) == entry.track) {
            for (endpoint, tail) in [(&mut entry.value.from, true), (&mut entry.value.to, false)] {
                if let Some((first, last)) = endpoint.and_then(|id| staged.endpoints.get(&id)) {
                    *endpoint = Some(if tail { *last } else { *first });
                }
            }
            track.transitions.push(entry.value);
        }
    }
    reconcile_track_refs(ctx, id, &mut out);
    ctx.sequence = None;
    ctx.track = None;
    ctx.range = None;
    out
}

fn track_list(ctx: &mut Context, collection: &str, sides: Triple<&[Track]>) -> Vec<Track> {
    ordered(
        sides,
        |track| uid(track.uid),
        |id, sides| {
            ctx.track = Some(id);
            let mut track = ctx.at(ctx.sequence, &["kind", "Sequence", collection], |ctx| {
                ctx.entity(id, "track", sides, |ctx, [b, o, t]| {
                    let mut out = o.clone();
                    ctx.at(None, &[], |ctx| {
                        fields!(ctx, id, out, [b,o,t]; kind, name, locked, sync_lock, enabled, muted, solo, channels, volume_db, pan, label);
                    });
                    out.effects = effects::effects(ctx, id, &["effects"], [&b.effects, &o.effects, &t.effects]);
                    out.mixer = effects::mixer(ctx, id, &["mixer"], [&b.mixer, &o.mixer, &t.mixer]);
                    out
                })
            })?;
            track.items.clear();
            track.transitions.clear();
            Some(track)
        },
    )
}

fn clips(seq: &Sequence) -> Vec<On<TrackItem>> {
    seq.all_tracks().chain(&seq.submix_tracks).flat_map(|t| t.items.iter().map(|c| On { track: uid(t.uid), value: c.clone() })).collect()
}

fn captions(seq: &Sequence) -> Vec<On<Caption>> {
    seq.caption_tracks.iter().flat_map(|t| t.captions.iter().map(|c| On { track: uid(t.uid), value: c.clone() })).collect()
}

fn transitions(seq: &Sequence) -> Vec<On<Transition>> {
    seq.all_tracks().chain(&seq.submix_tracks).flat_map(|t| t.transitions.iter().map(|tr| On { track: uid(t.uid), value: tr.clone() })).collect()
}

pub(super) struct Clips<'a> {
    pub timeline: &'a Timeline,
    pub sync: &'a BTreeMap<Uid, bool>,
    pub endpoints: BTreeMap<ClipId, (ClipId, ClipId)>,
    pub refined_links: BTreeMap<(Option<u64>, Option<u64>), u64>,
}

impl Clips<'_> {
    pub fn clip(&self, ctx: &mut Context, id: Uid, sides: Triple<Option<&On<TrackItem>>>) -> Option<On<TrackItem>> {
        ctx.track = sides[1].or(sides[2]).or(sides[0]).map(|c| c.track);
        ctx.range = sides[1].or(sides[2]).or(sides[0]).map(|c| TimeRange { start: c.value.start, duration: c.value.duration });
        match sides {
            [Some(b), Some(o), Some(t)] => {
                let before = ctx.conflicts.len();
                let track = ctx.field(id, "clip track", [&b.track, &o.track, &t.track]);
                ctx.track = Some(track);
                let enabled = self.sync.get(&track).copied().unwrap_or(false);
                let starts = [b.value.start, o.value.start, t.value.start];
                let mut out = clip_properties(ctx, [&b.value, &o.value, &t.value], id);
                let mut timing = [&b.value, &o.value, &t.value].map(ClipTimingSnapshot::from);
                if enabled {
                    for (side, timing) in timing.iter_mut().enumerate().skip(1) {
                        timing.start = self.timeline.local(side, id, timing.start);
                    }
                }
                let before_timing = ctx.conflicts.len();
                let selected = clip_timing(ctx, id, track, timing, [&b.value, &o.value, &t.value]);
                if let Some(MergeConflict { kind: ConflictKind::CompetingTrim { ours, theirs, .. }, .. }) = ctx.conflicts.get_mut(before_timing) {
                    ours.start = self.timeline.existing(id, starts, timing[1].start, enabled);
                    theirs.start = self.timeline.existing(id, starts, timing[2].start, enabled);
                }
                let start = self.timeline.existing(id, starts, selected.start, enabled);
                apply_timing(&mut out, ClipTimingSnapshot { start, ..selected });
                if ctx.conflicts.len() == before && !equivalent(&out, &o.value) {
                    ctx.stats.auto_merged_clips += 1;
                }
                ctx.stats.slid_overlays += usize::from(start != starts[1] && start != starts[2]);
                Some(On { track, value: out })
            }
            [Some(b), o, t] if o.is_none() != t.is_none() => {
                let (side, edited) = if let Some(o) = o { (1, o) } else { (2, t?) };
                let mut local = edited.clone();
                local.value.start = self.timeline.local(side, id, edited.value.start);
                if !equivalent(b, &local) {
                    ctx.conflict(
                        id,
                        "clip deletion",
                        "One branch edited a clip deleted by the other",
                        ConflictKind::EditVsDelete {
                            entity_uid: id,
                            entity_kind: "clip".into(),
                            target: Vec::new(),
                            owner_uid: Some(edited.track),
                            edited_side: if side == 1 { Side::Ours } else { Side::Theirs },
                            base: Some(ConflictPayload::Clip(Box::new(b.value.clone()))),
                            surviving_payload: ConflictPayload::Clip(Box::new(edited.value.clone())),
                        },
                    );
                }
                o.filter(|_| !equivalent(b, &local)).cloned()
            }
            _ => {
                let mut out = ctx.entity(id, "clip", sides, |_, [_, o, _]| o.clone())?;
                let previous = out.value.start;
                self.warp_clip(ctx, &mut out, if sides[1].is_some() { 1 } else { 2 });
                ctx.stats.slid_overlays += usize::from(previous != out.value.start);
                Some(out)
            }
        }
    }

    pub fn warp_clip(&self, ctx: &mut Context, out: &mut On<TrackItem>, side: usize) {
        if self.sync.get(&out.track) == Some(&true) {
            ctx.track = Some(out.track);
            out.value.start = self.timeline.added(ctx, uid(out.value.uid), &out.value.name, side, out.value.start, out.value.duration);
        }
    }

    pub fn caption(&self, ctx: &mut Context, id: Uid, sides: Triple<Option<&On<Caption>>>) -> Option<On<Caption>> {
        ctx.track = sides[1].or(sides[2]).or(sides[0]).map(|c| c.track);
        ctx.range = sides[1].or(sides[2]).or(sides[0]).map(|c| TimeRange { start: c.value.start, duration: c.value.duration });
        let mut result = if let [Some(b), Some(o), Some(t)] = sides {
            let track = ctx.field(id, "caption track", [&b.track, &o.track, &t.track]);
            let enabled = self.sync.get(&track) == Some(&true);
            let mut result = caption_properties(ctx, track, [&b.value, &o.value, &t.value]);
            let starts = [b.value.start, o.value.start, t.value.start];
            let locals = if enabled { [starts[0], self.timeline.local(1, id, starts[1]), self.timeline.local(2, id, starts[2])] } else { starts };
            let local = ctx.pick(id, "caption start", locals.each_ref(), |_| {
                let mut ours = o.value.clone();
                let mut theirs = t.value.clone();
                ours.start = self.timeline.existing(id, starts, locals[1], enabled);
                theirs.start = self.timeline.existing(id, starts, locals[2], enabled);
                caption_conflict("start", track, [&b.value, &ours, &theirs])
            });
            result.start = self.timeline.existing(id, starts, local, enabled);
            result.duration = ctx.pick(id, "caption duration", [&b.value.duration, &o.value.duration, &t.value.duration], |_| {
                caption_conflict("duration", track, [&b.value, &o.value, &t.value])
            });
            ctx.stats.slid_captions += usize::from(result.start != starts[1] && result.start != starts[2]);
            On { track, value: result }
        } else {
            let normalized = sides.enumerate_refs(|(side, c)| {
                let mut c = c.clone();
                if sides[0].is_some() {
                    c.value.start = self.timeline.local(side, id, c.value.start);
                }
                c
            });
            let mut result =
                ctx.at(ctx.track, &["captions"], |ctx| ctx.entity(id, "caption", normalized.each_ref().map(Option::as_ref), |_, [_, o, _]| o.clone()))?;
            if sides[0].is_none() {
                let previous = result.value.start;
                self.warp_caption(ctx, &mut result, if sides[1].is_some() { 1 } else { 2 });
                ctx.stats.slid_captions += usize::from(previous != result.value.start);
            } else if let Some(ours) = sides[1] {
                result.value.start = ours.value.start;
            }
            result
        };
        if !self.sync.contains_key(&result.track) {
            result = sides[1].filter(|c| self.sync.contains_key(&c.track))?.clone();
        }
        Some(result)
    }

    pub fn warp_caption(&self, ctx: &mut Context, result: &mut On<Caption>, side: usize) {
        if self.sync.get(&result.track) == Some(&true) {
            ctx.track = Some(result.track);
            result.value.start = self.timeline.added(ctx, uid(result.value.uid), &result.value.text, side, result.value.start, result.value.duration);
        }
    }

    fn transition(&self, ctx: &mut Context, id: Uid, sides: Triple<Option<&On<Transition>>>) -> Option<On<Transition>> {
        let selected = sides[1].or(sides[2]).or(sides[0])?;
        ctx.track = Some(selected.track);
        ctx.range = Some(selected.value.range());
        let normalized = sides.enumerate_refs(|(side, tr)| {
            let mut tr = tr.clone();
            if self.sync.get(&tr.track) == Some(&true) {
                tr.value.start = self.timeline.local(side, id, tr.value.start);
            }
            tr
        });
        let mut result = ctx.at(ctx.track, &["transitions"], |ctx| {
            ctx.entity(id, "transition", normalized.each_ref().map(Option::as_ref), |ctx, [b, o, t]| {
                let mut out = o.clone();
                macro_rules! transition_fields {
                ($($field:ident),+) => {$(
                    out.value.$field = ctx.pick(id, stringify!($field), [&b.value.$field, &o.value.$field, &t.value.$field], |_| {
                        let original = |side: usize| sides[side].map(|v: &On<Transition>| Box::new(v.value.clone()));
                        ConflictKind::CompetingTransition {
                            transition_uid: id, field: stringify!($field).into(), track_uid: o.track, base: original(0),
                            ours: original(1).unwrap_or_else(||Box::new(o.value.clone())),
                            theirs: original(2).unwrap_or_else(||Box::new(t.value.clone())),
                        }
                    });
                )+};
            }
                out.track = ctx.at(None, &[], |ctx| ctx.field(id, "transition track", [&b.track, &o.track, &t.track]));
                transition_fields!(start, duration, from, to, align, reverse);
                out.value.effect = effects::effect(ctx, id, &["effect"], [&b.value.effect, &o.value.effect, &t.value.effect]);
                out
            })
        })?;
        if let [Some(b), Some(o), Some(t)] = sides {
            let starts = [b.value.start, o.value.start, t.value.start];
            result.value.start = self.timeline.existing(id, starts, result.value.start, self.sync.get(&result.track) == Some(&true));
            ctx.stats.slid_transitions += usize::from(result.value.start != starts[1] && result.value.start != starts[2]);
        } else if sides[0].is_none() && self.sync.get(&result.track) == Some(&true) {
            let before = result.value.start;
            result.value.start =
                self.timeline.added(ctx, id, &result.value.effect.effect, if sides[1].is_some() { 1 } else { 2 }, before, result.value.duration);
            ctx.stats.slid_transitions += usize::from(before != result.value.start);
        } else if let Some(ours) = sides[1] {
            result.value.start = ours.value.start;
        }
        Some(result)
    }
}

trait EnumerateRefs<T> {
    fn enumerate_refs<U>(self, f: impl FnMut((usize, T)) -> U) -> Triple<Option<U>>;
}
impl<T> EnumerateRefs<T> for Triple<Option<T>> {
    fn enumerate_refs<U>(self, mut f: impl FnMut((usize, T)) -> U) -> Triple<Option<U>> {
        let [b, o, t] = self;
        [b.map(|v| f((0, v))), o.map(|v| f((1, v))), t.map(|v| f((2, v)))]
    }
}

fn markers(ctx: &mut Context, sides: Triple<&[Marker]>, timeline: &Timeline) -> Vec<Marker> {
    let mut markers = ordered(
        sides,
        |m| uid(m.uid),
        |id, sides| {
            let normalized = sides.enumerate_refs(|(side, m)| {
                let mut m = m.clone();
                m.start = timeline.local(side, id, m.start);
                m
            });
            let mut out = ctx.at(ctx.sequence, &["kind", "Sequence", "markers"], |ctx| {
                ctx.entity(id, "sequence marker", normalized.each_ref().map(Option::as_ref), effects::marker)
            })?;
            if let [Some(b), Some(o), Some(t)] = sides {
                let starts = [b.start, o.start, t.start];
                out.start = timeline.existing(id, starts, out.start, true);
                ctx.stats.slid_markers += usize::from(out.start != starts[1] && out.start != starts[2]);
            } else if sides[0].is_none() {
                let previous = out.start;
                out.start = timeline.added(ctx, id, &out.name, if sides[1].is_some() { 1 } else { 2 }, out.start, out.duration);
                ctx.stats.slid_markers += usize::from(previous != out.start);
            } else if let Some(ours) = sides[1] {
                out.start = ours.start;
            }
            Some(out)
        },
    );
    markers.sort_by_key(|m| m.start);
    markers
}

fn caption_conflict(field: &str, track: Uid, [b, o, t]: Triple<&Caption>) -> ConflictKind {
    ConflictKind::CompetingCaption {
        caption_uid: uid(o.uid),
        field: field.into(),
        caption_track_uid: track,
        base: Some(b.clone()),
        ours: o.clone(),
        theirs: t.clone(),
    }
}

pub(super) fn caption_properties(ctx: &mut Context, track: Uid, [b, o, t]: Triple<&Caption>) -> Caption {
    let mut out = o.clone();
    macro_rules! caption_fields {
        ($($field:ident),+) => {$(
            out.$field = ctx.pick(uid(o.uid), stringify!($field), [&b.$field,&o.$field,&t.$field], |_| caption_conflict(stringify!($field),track,[b,o,t]));
        )+};
    }
    caption_fields!(text, speaker, cue_id, settings);
    out
}

pub(super) fn clip_properties(ctx: &mut Context, [b, o, t]: Triple<&TrackItem>, id: Uid) -> TrackItem {
    let mut out = o.clone();
    fields!(ctx, id, out, [b,o,t]; item, name, label, custom_label_color, enabled, link, group, gain_db, scale_to_frame, essential,
        multicam, time_interpolation, maintain_pitch, hold_filters, field_options, source_channels, audio_stream, graphic);
    out.effects = effects::effects(ctx, id, &["effects"], [&b.effects, &o.effects, &t.effects]);
    out.markers = effects::markers(ctx, id, &["markers"], [&b.markers, &o.markers, &t.markers]);
    out
}

fn clip_timing(ctx: &mut Context, id: Uid, track: Uid, [b, o, t]: Triple<ClipTimingSnapshot>, originals: Triple<&TrackItem>) -> ClipTimingSnapshot {
    if let Some(result) = choose([b, o, t], |a, b| a == b) {
        return result;
    }
    let end = |c: ClipTimingSnapshot| c.start + c.duration;
    let unchanged_rate = |c: ClipTimingSnapshot| c.speed == b.speed && c.reverse == b.reverse && c.frame_hold == b.frame_hold;
    let source_offset = |timeline: Tick| Tick((timeline.0 as f64 * b.speed.abs()).round() as i64);
    let head = |c: ClipTimingSnapshot| {
        let consumed = if b.reverse || b.frame_hold.is_some() { Tick::ZERO } else { source_offset(c.start - b.start) };
        end(c) == end(b) && c.source_in - b.source_in == consumed
    };
    let tail = |c: ClipTimingSnapshot| {
        let consumed = if b.reverse && b.frame_hold.is_none() { source_offset(end(b) - end(c)) } else { Tick::ZERO };
        c.start == b.start && c.source_in - b.source_in == consumed
    };
    if unchanged_rate(o) && unchanged_rate(t) {
        for (h, t) in [(o, t), (t, o)] {
            if head(h) && tail(t) && end(t) > h.start {
                ctx.stats.opposite_trims_combined += 1;
                return ClipTimingSnapshot { duration: end(t) - h.start, source_in: if b.reverse { t.source_in } else { h.source_in }, ..h };
            }
        }
    }
    let [base, ours, theirs] = originals.map(ClipTimingSnapshot::from);
    ctx.conflict(
        id,
        "clip timing",
        "Both branches changed clip timing",
        ConflictKind::CompetingTrim { clip_uid: id, track_uid: track, base, ours, theirs, split: None },
    );
    o
}

pub(super) fn apply_timing(out: &mut TrackItem, timing: ClipTimingSnapshot) {
    out.start = timing.start;
    out.duration = timing.duration;
    out.source_in = timing.source_in;
    out.speed = timing.speed;
    out.reverse = timing.reverse;
    out.frame_hold = timing.frame_hold;
}

fn intersection(a: Tick, a_end: Tick, b: Tick, b_end: Tick) -> TimeRange {
    let start = a.max(b);
    TimeRange { start, duration: a_end.min(b_end) - start }
}

fn sort_clips(clips: &mut [On<TrackItem>]) {
    clips.sort_by_key(|c| (c.track, c.value.start, c.value.id));
}

fn avoid_overlaps(ctx: &mut Context, seq: &Sequence, ours: &[On<TrackItem>], mut pending: Vec<On<TrackItem>>) -> Vec<On<TrackItem>> {
    let originals: BTreeMap<_, _> = ours.iter().map(|c| (uid(c.value.uid), c)).collect();
    let kinds: BTreeMap<_, _> = seq.all_tracks().chain(&seq.submix_tracks).map(|t| (uid(t.uid), t.kind)).collect();
    let mut restored = BTreeSet::new();
    loop {
        sort_clips(&mut pending);
        let Some(index) = pending.windows(2).position(|p| p[0].track == p[1].track && p[0].value.end() > p[1].value.start) else { break };
        let excerpt = [&pending[index], &pending[index + 1]];
        let priority = |c: &On<TrackItem>| {
            originals
                .get(&uid(c.value.uid))
                .map_or(0, |o| if o.track == c.track && o.value.start == c.value.start && o.value.duration == c.value.duration { 2 } else { 1 })
        };
        let (keep, reject) = if priority(excerpt[0]) >= priority(excerpt[1]) { (excerpt[0], excerpt[1]) } else { (excerpt[1], excerpt[0]) };
        let overlap = intersection(keep.value.start, keep.value.end(), reject.value.start, reject.value.end());
        let rejected = uid(reject.value.uid);
        let rejected_track = reject.track;
        let kept = uid(keep.value.uid);
        let linked = reject.value.link.filter(|_| !originals.contains_key(&rejected));
        let mut held = Vec::new();
        pending.retain(|c| {
            let id = uid(c.value.uid);
            if id == rejected || (linked.is_some() && c.value.link == linked && !originals.contains_key(&id)) {
                held.push(c.held());
                false
            } else {
                true
            }
        });
        if let Some(original) = originals.get(&rejected).filter(|o| kinds.contains_key(&o.track) && restored.insert(rejected)) {
            pending.push((*original).clone());
        }
        ctx.track = Some(rejected_track);
        ctx.range = Some(overlap);
        ctx.conflict(
            rejected,
            "track overlap",
            "Two clips overlap on the same track",
            ConflictKind::TrackOverlap {
                track_uid: rejected_track,
                track_kind: kinds.get(&rejected_track).copied().unwrap_or(TrackKind::Video),
                kept_ours_uid: kept,
                held_theirs_clips: held,
                overlap,
            },
        );
    }
    ctx.track = None;
    ctx.range = None;
    pending
}

pub(super) fn reconcile_track_refs(ctx: &mut Context, sequence_uid: Uid, seq: &mut Sequence) {
    let track_ids: BTreeSet<_> = seq.all_tracks().chain(&seq.submix_tracks).map(|t| t.id).collect();
    let prune_mixer = |m: &mut filmcraft_project::MixerStrip| {
        m.sends.retain(|s| track_ids.contains(&s.target));
        m.output = m.output.filter(|id| track_ids.contains(id));
    };
    prune_mixer(&mut seq.master_mixer);
    for camera in seq.multicam.iter_mut().flat_map(|m| &mut m.cameras) {
        camera.video_track = camera.video_track.filter(|id| track_ids.contains(id));
        camera.audio_tracks.retain(|id| track_ids.contains(id));
    }
    for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
        prune_mixer(&mut track.mixer);
        let ids: BTreeSet<_> = track.items.iter().map(|c| c.id).collect();
        track.transitions.retain(|tr| {
            let valid = (tr.from.is_some() || tr.to.is_some()) && tr.from.into_iter().chain(tr.to).all(|id| ids.contains(&id));
            if !valid {
                ctx.warnings.push(MergeWarning::TransitionDropped {
                    sequence_uid,
                    transition_uid: uid(tr.uid),
                    reason: "A transition endpoint is missing from the track".into(),
                });
            }
            valid
        });
        track.transitions.sort_by_key(|tr| (tr.start, tr.id));
    }
}

fn sync_links(ctx: &mut Context, seq: &Sequence, originals: &Triple<Vec<On<TrackItem>>>, timeline: &Timeline, clips: &mut [On<TrackItem>], repair: bool) {
    let tracks = seq.all_tracks().map(|t| (uid(t.uid), (t.kind, t.locked))).collect::<BTreeMap<_, _>>();
    let maps = originals.each_ref().map(|list| list.iter().map(|c| (uid(c.value.uid), c)).collect::<BTreeMap<_, _>>());
    let mut groups = BTreeMap::<u64, Vec<usize>>::new();
    for (index, c) in clips.iter().enumerate() {
        if let Some(link) = c.value.link {
            groups.entry(link).or_default().push(index);
        }
    }
    for group in groups.values() {
        let videos: Vec<_> = group.iter().copied().filter(|&i| tracks.get(&clips[i].track).is_some_and(|s| s.0 == TrackKind::Video)).collect();
        let audios: Vec<_> = group.iter().copied().filter(|&i| tracks.get(&clips[i].track).is_some_and(|s| s.0 == TrackKind::Audio)).collect();
        for &audio in &audios {
            // Split link groups can contain several segments. Audit the matching source
            // interval first instead of treating every member as a pair with the first video.
            let Some(&video) = videos.iter().min_by_key(|&&i| {
                (
                    clips[i].value.item != clips[audio].value.item,
                    clips[i].value.source_in.0.abs_diff(clips[audio].value.source_in.0),
                    clips[i].value.start.0.abs_diff(clips[audio].value.start.0),
                )
            }) else {
                continue;
            };
            let v = uid(clips[video].value.uid);
            let a = uid(clips[audio].value.uid);
            let locations = maps.each_ref().map(|map| Some((*map.get(&v)?, *map.get(&a)?)));
            let offsets = locations.map(|pair| pair.map(|(v, a)| a.value.start - v.value.start));
            let local_offsets = [0, 1, 2].map(|side| {
                locations[side].map(|(v_entry, a_entry)| timeline.local(side, a, a_entry.value.start) - timeline.local(side, v, v_entry.value.start))
            });
            // A difference explained by a ripple is not an intentional J- or L-cut.
            // A pair authored together on only one side uses that side's actual offset.
            let expected = choose(local_offsets, |a, b| a == b).flatten().or(local_offsets[1]).or(local_offsets[2]);
            let Some(expected) = expected else { continue };
            let expected = if offsets[0].is_none() { offsets[1].or(offsets[2]).unwrap_or(expected) } else { expected };
            let competing = local_offsets.iter().all(Option::is_some) && choose(local_offsets, |a, b| a == b).is_none();
            let actual = clips[audio].value.start - clips[video].value.start;
            if actual == expected && !competing {
                continue;
            }
            if ctx
                .conflicts
                .iter()
                .any(|conflict| matches!(conflict.kind, ConflictKind::LinkedSyncBroken { video_uid, audio_uid, .. } if video_uid == v && audio_uid == a))
            {
                continue;
            }
            if repair && !competing {
                let movement = |index: usize, id| {
                    let authored = locations[1].or(locations[2]).map(|(v, a)| if index == video { v.value.start } else { a.value.start });
                    let detected = timeline.0[1].motion(id) + timeline.0[2].motion(id);
                    authored.map_or(0, |start| (clips[index].value.start - start + detected).0.unsigned_abs())
                };
                let (index, start) = if movement(video, v) >= movement(audio, a) {
                    (audio, clips[video].value.start + expected)
                } else {
                    (video, clips[audio].value.start - expected)
                };
                let c = &clips[index];
                if !tracks[&c.track].1
                    && clips
                        .iter()
                        .enumerate()
                        .all(|(i, p)| i == index || p.track != c.track || p.value.end() <= start || p.value.start >= start + c.value.duration)
                {
                    clips[index].value.start = start;
                    continue;
                }
            }
            ctx.track = Some(clips[video].track);
            ctx.range = Some(TimeRange { start: clips[video].value.start, duration: clips[video].value.duration });
            ctx.conflict(
                v,
                "linked sync",
                "Linked audio and video have competing timing",
                ConflictKind::LinkedSyncBroken {
                    video_uid: v,
                    audio_uid: a,
                    expected_offset: expected,
                    ours_starts: locations[1].map(|(v, a)| (v.value.start, a.value.start)),
                    theirs_starts: locations[2].map(|(v, a)| (v.value.start, a.value.start)),
                    actual_offset: actual,
                    reason: "A locked track, competing edit, or overlap prevents synchronized placement".into(),
                },
            );
            if repair
                && let Some((old_v, old_a)) = locations[1]
                    .filter(|(v, a)| a.value.start - v.value.start == expected || competing)
                    .or_else(|| locations[0].filter(|(v, a)| a.value.start - v.value.start == expected))
            {
                clips[video].value.start = old_v.value.start;
                clips[audio].value.start = old_a.value.start;
            }
        }
    }
}
