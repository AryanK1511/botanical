use std::collections::BTreeMap;

use filmcraft_project::Sequence;
use filmcraft_time::Tick;

use crate::diff::SequenceDiff;

use super::{Context, MergeWarning, Triple, Uid};

#[derive(Default)]
pub(super) struct TimelineWarp {
    cuts: BTreeMap<Tick, Tick>,
    motions: BTreeMap<Uid, Tick>,
    causes: BTreeMap<Tick, (Uid, Tick)>,
}

impl TimelineWarp {
    pub(super) fn new(diff: Option<&SequenceDiff>, base: &Sequence, branch: &Sequence) -> Self {
        let mut result = Self::default();
        let Some(diff) = diff else { return result };
        let base_clips: BTreeMap<_, _> = base.all_tracks().flat_map(|track| &track.items).map(|clip| (clip.uid, clip)).collect();
        let branch_clips: BTreeMap<_, _> = branch.all_tracks().flat_map(|track| &track.items).map(|clip| (clip.uid, clip)).collect();
        let mut previous_from = None;
        for shift in &diff.ripple_shifts {
            let observed = shift.from_time.tick;
            let previous = result.delta_at(observed - Tick(1));
            let step = shift.delta - previous;
            let before_run = |t| t <= observed && previous_from.is_none_or(|start| t > start);
            let mut anchors = Vec::new();
            for (&uid, old) in &base_clips {
                if !before_run(old.end()) {
                    continue;
                }
                if let Some(new) = branch_clips.get(&uid) {
                    if new.duration - old.duration == step && new.start == old.start + previous && new.source_in == old.source_in {
                        anchors.push((old.end(), uid));
                    }
                } else if -old.duration == step && !branch_clips.values().any(|clip| uid.is_some_and(|uid| clip.split_parents.contains(&uid))) {
                    anchors.push((old.end(), uid));
                }
            }
            if step > Tick::ZERO {
                anchors.extend(branch_clips.iter().filter_map(|(uid, clip)| {
                    let at = clip.start - previous;
                    (!base_clips.contains_key(uid) && clip.split_parents.is_empty() && clip.duration == step && before_run(at)).then_some((at, *uid))
                }));
            }
            // A diff run begins at its first observed movement. A matching structural edit
            // supplies the cut when the first moved clip is separated from it by a gap.
            let from = if let Some((from, Some(uid))) = anchors.into_iter().max() {
                result.causes.insert(from, (uid, step));
                from
            } else {
                observed
            };
            result.cuts.insert(from, shift.delta);
            previous_from = Some(observed);
            if let Some(end) = &shift.to_time {
                result.cuts.entry(end.tick).or_insert(Tick::ZERO);
            }
            for &uid in shift.shifted_clips.iter().chain(&shift.shifted_captions).chain(&shift.shifted_transitions).chain(&shift.shifted_markers) {
                result.motions.insert(uid, shift.delta);
            }
        }
        result
    }

    pub(super) fn delta_at(&self, start: Tick) -> Tick {
        self.cuts.range(..=start).next_back().map_or(Tick::ZERO, |(_, &delta)| delta)
    }

    pub(super) fn motion(&self, uid: Uid) -> Tick {
        self.motions.get(&uid).copied().unwrap_or(Tick::ZERO)
    }

    pub(super) fn invert(&self, time: Tick) -> Tick {
        // At a deletion seam prefer the later original interval. In inserted space
        // there is no exact inverse, so use the cut as the anchor for foreign motion.
        for (&cut, &delta) in self.cuts.iter().rev() {
            if time >= cut + delta {
                return time - delta;
            }
            let previous = self.delta_at(cut - Tick(1));
            if time >= cut + previous {
                return cut;
            }
        }
        time
    }
}

pub(super) struct Timeline(pub Triple<TimelineWarp>);

impl Timeline {
    pub(super) fn shares_ripple(&self) -> bool {
        let [_, ours, theirs] = &self.0;
        !ours.causes.is_empty() && ours.causes == theirs.causes && ours.cuts == theirs.cuts
    }

    pub(super) fn local(&self, side: usize, uid: Uid, start: Tick) -> Tick {
        start - self.0[side].motion(uid)
    }

    pub(super) fn existing(&self, uid: Uid, starts: Triple<Tick>, local: Tick, enabled: bool) -> Tick {
        let motions = [self.0[1].motion(uid), self.0[2].motion(uid)];
        if !enabled {
            return local;
        }
        let [ours, theirs] =
            [1, 2].map(|i| if motions[i - 1] != Tick::ZERO || starts[i] != starts[0] { motions[i - 1] } else { self.0[i].delta_at(starts[0]) });
        let offset = if self.shares_ripple() { if ours != Tick::ZERO { ours } else { theirs } } else { ours + theirs };
        local + offset
    }

    pub(super) fn added(&self, ctx: &mut Context, uid: Uid, name: &str, side: usize, start: Tick, duration: Tick) -> Tick {
        if self.shares_ripple() {
            return start;
        }
        let base = self.0[side].invert(start);
        let foreign = &self.0[3 - side];
        let mut delta = foreign.delta_at(base);
        let end = base + duration;
        if let Some(sequence_uid) = ctx.sequence {
            for (&cut, &offset) in foreign.cuts.range((std::ops::Bound::Excluded(base), std::ops::Bound::Unbounded)).take_while(|(cut, _)| **cut < end) {
                if offset != delta {
                    ctx.warnings.push(MergeWarning::StraddlesRipple {
                        sequence_uid,
                        entity_uid: uid,
                        entity_name: name.into(),
                        track_uid: ctx.track,
                        ripple_cut: cut,
                        delta: offset - delta,
                    });
                }
                delta = offset;
            }
        }
        start + foreign.delta_at(base)
    }
}
