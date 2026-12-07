use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{EntityUid, Sequence, TrackItem};
use filmcraft_time::Tick;

use super::index::SequenceIndex;
use super::lineage::TimelineEntity;
use super::{RippleShift, TimeStamp};

type Uid = EntityUid;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
    Clips(Uid),
    Captions(Uid),
    Transitions(Uid),
    Markers,
}

impl Lane {
    fn track(self) -> Option<Uid> {
        match self {
            Self::Clips(uid) | Self::Captions(uid) | Self::Transitions(uid) => Some(uid),
            Self::Markers => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Motion {
    uid: Uid,
    lane: Lane,
    from: Tick,
    delta: Tick,
    link: Option<u64>,
}

impl Motion {
    fn new(uid: Uid, lane: Lane, from: Tick, to: Tick, before: Tick, after: Tick) -> Self {
        let delta = if before != after && from + before == to + after { Tick::ZERO } else { to - from };
        Self { uid, lane, from, delta, link: None }
    }
}

struct Run {
    from: Tick,
    to: Option<Tick>,
    delta: Tick,
    motions: Vec<Motion>,
}

impl Run {
    fn continues(&self, from: Tick, delta: Tick) -> bool {
        self.delta == delta && self.to.is_none_or(|to| from < to)
    }
}

pub(super) fn detect(
    seq: &Sequence,
    a: &SequenceIndex<'_>,
    b: &SequenceIndex<'_>,
    clip_lineage: &super::lineage::Lineage,
    caption_lineage: &super::lineage::Lineage,
) -> (Vec<RippleShift>, BTreeMap<Uid, Tick>) {
    let motions = matching(a, b);
    let runs = lane_runs(motions);
    let evidence = boundary_edits(a, b, clip_lineage, caption_lineage);
    let mut runs = runs;
    runs.sort_by_key(|run| (run.from, run.delta));
    let mut retained: Vec<Run> = Vec::new();
    for run in runs {
        let previous = retained.last().filter(|p| p.to.is_none_or(|end| end >= run.from)).map_or(Tick::ZERO, |p| p.delta);
        if independent_positions(&run) || evidence.supports(&run, previous) {
            retained.push(run);
        }
    }
    let mut shifts = Vec::new();
    let mut applied = BTreeMap::new();
    for (i, run) in retained.iter().enumerate() {
        let last_motion = run.motions.iter().map(|m| m.from).max().unwrap_or(run.from);
        let to = [run.to, retained.get(i + 1).map(|next| next.from)].into_iter().flatten().filter(|&to| to > last_motion).min();
        let mut shift = RippleShift {
            from_time: TimeStamp::at(seq, run.from),
            to_time: to.map(|end| TimeStamp::at(seq, end)),
            delta: run.delta,
            delta_seconds: run.delta.seconds(),
            affected_tracks: Vec::new(),
            shifted_clips: Vec::new(),
            shifted_transitions: Vec::new(),
            shifted_captions: Vec::new(),
            shifted_markers: Vec::new(),
        };
        for motion in &run.motions {
            applied.insert(motion.uid, motion.delta);
            shift.affected_tracks.extend(motion.lane.track());
            match motion.lane {
                Lane::Clips(_) => &mut shift.shifted_clips,
                Lane::Captions(_) => &mut shift.shifted_captions,
                Lane::Transitions(_) => &mut shift.shifted_transitions,
                Lane::Markers => &mut shift.shifted_markers,
            }
            .push(motion.uid);
        }
        shift.affected_tracks.sort_unstable();
        shift.affected_tracks.dedup();
        shifts.push(shift);
    }
    (shifts, applied)
}

fn matching(a: &SequenceIndex<'_>, b: &SequenceIndex<'_>) -> Vec<Motion> {
    let mut result = Vec::new();
    for (&uid, x) in &a.clips {
        if let Some(y) = b.clips.get(&uid).filter(|y| x.track_uid == y.track_uid) {
            let mut motion = Motion::new(uid, Lane::Clips(x.track_uid), x.value.start, y.value.start, x.value.duration, y.value.duration);
            motion.delta = clip_delta(x.value, y.value, motion.delta);
            motion.link = x.value.link;
            result.push(motion);
        }
    }
    for (&uid, x) in &a.transitions {
        if let Some(y) = b.transitions.get(&uid).filter(|y| x.track_uid == y.track_uid) {
            result.push(Motion::new(uid, Lane::Transitions(x.track_uid), x.value.start, y.value.start, x.value.duration, y.value.duration));
        }
    }
    for (&uid, x) in &a.captions {
        if let Some(y) = b.captions.get(&uid).filter(|y| x.track_uid == y.track_uid) {
            result.push(Motion::new(uid, Lane::Captions(x.track_uid), x.value.start, y.value.start, x.value.duration, y.value.duration));
        }
    }
    for (&uid, x) in &a.markers {
        if let Some(y) = b.markers.get(&uid) {
            result.push(Motion::new(uid, Lane::Markers, x.start, y.start, x.duration, y.duration));
        }
    }
    result
}

fn clip_delta(old: &TrackItem, new: &TrackItem, start_delta: Tick) -> Tick {
    if start_delta == Tick::ZERO || old.reverse || new.reverse || old.speed != new.speed || old.duration == new.duration {
        return start_delta;
    }
    let trim = old.duration - new.duration;
    let consumed = Tick((trim.0 as f64 * old.speed.abs()).round() as i64);
    if consumed != Tick::ZERO && (new.source_in - old.source_in).0.abs_diff(consumed.0) <= 2 {
        // A simultaneous head trim shortens the clip while consuming the same amount of source.
        // Its tail is the stable timeline anchor.
        new.end() - old.end()
    } else {
        start_delta
    }
}

fn lane_runs(mut motions: Vec<Motion>) -> Vec<Run> {
    motions.sort_by_key(|m| (m.lane, m.from, m.uid));
    let mut runs = Vec::new();
    let mut breaks = BTreeMap::<Tick, BTreeSet<Tick>>::new();
    for lane in motions.chunk_by(|a, b| a.lane == b.lane) {
        let mut from = 0;
        let mut previous_ends = BTreeMap::new();
        for group in lane.chunk_by(|a, b| a.delta == b.delta) {
            from += group.len();
            if group[0].delta != Tick::ZERO {
                let to = lane.get(from).map(|m| m.from);
                let delta = group[0].delta;
                if let Some(Some(end)) = previous_ends.insert(delta, to) {
                    breaks.entry(delta).or_default().insert(end);
                }
                runs.push(Run { from: group[0].from, to, delta, motions: group.to_vec() });
            }
        }
    }
    // A sparse lane must not bridge two occurrences of an offset already separated on a denser lane.
    let mut runs: Vec<_> = runs.into_iter().flat_map(|run| separate(run, &breaks)).collect();
    // For a particular delta, merge overlapping runs. A stationary or differently shifted item
    // ends its lane's run. Use the union so sparse lanes can contribute to a continuous ripple.
    runs.sort_by_key(|r| (r.delta, r.from));
    let mut merged: Vec<Run> = Vec::new();
    for run in runs {
        if let Some(last) = merged.last_mut().filter(|last| last.continues(run.from, run.delta) || (last.delta == run.delta && last.from == run.from)) {
            last.to = last.to.zip(run.to).map(|(a, b)| a.max(b));
            last.motions.extend(run.motions);
        } else {
            merged.push(run);
        }
    }
    merged
}

fn separate(run: Run, breaks: &BTreeMap<Tick, BTreeSet<Tick>>) -> Vec<Run> {
    let Some(breaks) = breaks.get(&run.delta) else { return vec![run] };
    let next_break = |t| breaks.range((std::ops::Bound::Excluded(t), std::ops::Bound::Unbounded)).next().copied();
    run.motions
        .chunk_by(|a, b| next_break(a.from) == next_break(b.from))
        .map(|group| {
            let from = group[0].from;
            let to = [run.to, next_break(from)].into_iter().flatten().min();
            Run { from, to, delta: run.delta, motions: group.to_vec() }
        })
        .collect()
}

fn independent_positions(run: &Run) -> bool {
    // Overlaid entities at the same cut move as one position. A linked A/V pair, including
    // asymmetrically trimmed partners, is also a single edit.
    let mut clip_positions = BTreeSet::new();
    let mut links = BTreeSet::new();
    for m in run.motions.iter().filter(|m| matches!(m.lane, Lane::Clips(_) | Lane::Captions(_))) {
        if m.link.is_none_or(|link| links.insert(link)) {
            clip_positions.insert(m.from);
        }
    }
    if clip_positions.len() >= 2 {
        return true;
    }
    // Transitions and markers may establish a ripple when there are no media survivors.
    clip_positions.is_empty() && run.motions.iter().map(|m| m.from).collect::<BTreeSet<_>>().len() >= 2
}

#[derive(Default)]
struct BoundaryEdits {
    old: BTreeSet<(Tick, Tick)>,
    new: BTreeSet<(Tick, Tick)>,
}

impl BoundaryEdits {
    fn supports(&self, run: &Run, previous: Tick) -> bool {
        let delta = run.delta - previous;
        self.old.contains(&(run.from, delta)) || self.new.contains(&(run.from + previous, delta))
    }
}

fn boundary_edits(a: &SequenceIndex<'_>, b: &SequenceIndex<'_>, clips: &super::lineage::Lineage, captions: &super::lineage::Lineage) -> BoundaryEdits {
    let mut evidence = BoundaryEdits::default();
    edited_ranges(&a.clips, &b.clips, clips, &mut evidence);
    edited_ranges(&a.captions, &b.captions, captions, &mut evidence);
    evidence
}

fn edited_ranges<T: TimelineEntity, U>(
    a: &BTreeMap<Uid, super::index::Located<'_, T, U>>,
    b: &BTreeMap<Uid, super::index::Located<'_, T, U>>,
    lineage: &super::lineage::Lineage,
    evidence: &mut BoundaryEdits,
) {
    let joined: BTreeSet<_> = lineage.joins.values().flatten().copied().collect();
    for (&uid, old) in a {
        let end = old.value.start() + old.value.duration();
        let surviving = if let Some(pieces) = lineage.splits.get(&uid) {
            pieces.iter().filter_map(|u| b.get(u)).map(|p| p.value.duration()).fold(Tick::ZERO, |a, b| a + b)
        } else {
            b.get(&uid).map_or(Tick::ZERO, |p| p.value.duration())
        };
        let delta = surviving - old.value.duration();
        if delta != Tick::ZERO && !joined.contains(&uid) {
            evidence.old.insert((end, delta));
        }
    }
    for (&uid, new) in b {
        if !a.contains_key(&uid) && !lineage.consumed(uid) {
            evidence.new.insert((new.value.start(), new.value.duration()));
        }
    }
}
