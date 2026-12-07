use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{Caption, EntityUid, TrackItem};
use filmcraft_time::Tick;

use super::index::Located;

type Uid = EntityUid;

pub(super) trait TimelineEntity {
    fn start(&self) -> Tick;
    fn duration(&self) -> Tick;
    fn parents(&self) -> &[Uid];
}

macro_rules! timeline_entity {
    ($($ty:ty),+ $(,)?) => {$(
        impl TimelineEntity for $ty {
            fn start(&self) -> Tick { self.start }
            fn duration(&self) -> Tick { self.duration }
            fn parents(&self) -> &[Uid] { &self.split_parents }
        }
    )+};
}
timeline_entity!(TrackItem, Caption);

#[derive(Default)]
pub(super) struct Lineage {
    pub splits: BTreeMap<Uid, Vec<Uid>>,
    pub joins: BTreeMap<Uid, Vec<Uid>>,
    old_consumed: BTreeSet<Uid>,
    new_consumed: BTreeSet<Uid>,
    aliases: BTreeMap<Uid, Uid>,
}

impl Lineage {
    pub fn consumed(&self, uid: Uid) -> bool {
        self.old_consumed.contains(&uid) || self.new_consumed.contains(&uid)
    }

    pub fn canonical(&self, uid: Uid) -> Uid {
        self.aliases.get(&uid).copied().unwrap_or(uid)
    }
}

pub(super) fn match_lineage<T: TimelineEntity, U>(old: &BTreeMap<Uid, Located<'_, T, U>>, new: &BTreeMap<Uid, Located<'_, T, U>>) -> Lineage {
    let mut found = Lineage::default();
    let mut restored = BTreeMap::<Uid, Vec<Uid>>::new();
    for (&uid, piece) in old.iter().filter(|(uid, _)| !new.contains_key(uid)) {
        if let Some(parent) = piece.value.parents().iter().rev().find(|p| new.contains_key(p) && !old.contains_key(p)) {
            restored.entry(*parent).or_default().push(uid);
        }
    }
    for (&uid, result) in new {
        let mut sources = restored.remove(&uid).unwrap_or_default();
        sources.extend(result.value.parents().iter().copied().filter(|p| old.contains_key(p) && !new.contains_key(p)));
        if old.contains_key(&uid) {
            sources.push(uid);
        }
        sources.sort_unstable();
        sources.dedup();
        sources.retain(|u| !found.old_consumed.contains(u));
        if sources.len() >= 2 {
            sources.sort_by_key(|u| (old[u].value.start(), *u));
            found.old_consumed.extend(sources.iter().copied());
            found.new_consumed.insert(uid);
            found.aliases.extend(sources.iter().map(|source| (*source, uid)));
            found.joins.insert(uid, sources);
        }
    }
    for (&uid, piece) in new.iter().filter(|(uid, _)| !old.contains_key(uid)) {
        if found.new_consumed.contains(&uid) {
            continue;
        }
        if let Some(&origin) = piece.value.parents().iter().rev().find(|p| old.contains_key(p) && !new.contains_key(p) && !found.old_consumed.contains(p)) {
            found.splits.entry(origin).or_default().push(uid);
            found.new_consumed.insert(uid);
            found.aliases.insert(uid, origin);
        }
    }
    for (&origin, pieces) in &mut found.splits {
        pieces.sort_by_key(|u| (new[u].value.start(), *u));
        found.old_consumed.insert(origin);
    }
    found
}

/// Partition the original interval by the pieces that still cover it.
pub(super) fn geometry(start: Tick, duration: Tick, intervals: impl Iterator<Item = (Tick, Tick)>) -> (Vec<Tick>, Vec<(Tick, Tick)>) {
    let end = start + duration.max(Tick::ZERO);
    let mut intervals: Vec<_> = intervals.map(|(a, b)| (a.clamp(start, end), b.clamp(start, end))).filter(|(a, b)| a < b).collect();
    intervals.sort_unstable();
    let cuts = intervals.iter().flat_map(|(a, b)| [*a, *b]).filter(|&t| start < t && t < end).collect::<BTreeSet<_>>();
    let mut cursor = start;
    let mut gaps = Vec::new();
    for (a, b) in intervals {
        if a > cursor {
            gaps.push((cursor, a));
        }
        cursor = cursor.max(b);
    }
    if cursor < end {
        gaps.push((cursor, end));
    }
    (cuts.into_iter().collect(), gaps)
}
