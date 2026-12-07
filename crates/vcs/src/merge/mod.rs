//! Three-way merge of editable project snapshots.
use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{EntityUid, ItemKind, Project};
use filmcraft_time::TimeRange;
use serde::Serialize;
use serde_json::Value;

use crate::{DiffOptions, Result, VcsError, diff_projects};

mod effects;
mod model;
mod project_items;
mod remap;
mod resolve;
mod split;
mod tracks;
mod warp;

pub use model::*;
pub use resolve::*;

type Uid = EntityUid;
type Triple<T> = [T; 3];

macro_rules! fields {
    ($ctx:expr, $uid:expr, $out:expr, [$b:expr, $o:expr, $t:expr]; $($field:ident),+ $(,)?) => {
        $($out.$field = $ctx.field($uid, stringify!($field), [&$b.$field, &$o.$field, &$t.$field]);)+
    };
}

pub(super) use fields;

fn invalid(detail: impl Into<String>) -> VcsError {
    VcsError::Merge { detail: detail.into() }
}

/// Combine three playable snapshots using permanent entity identities. Conflict sites prefer
/// the current branch, and the returned payloads use the merged project's numeric ID space.
pub fn merge_projects(base: &Project, ours: &Project, theirs: &Project, opts: &ProjectMergeOptions) -> Result<ProjectMergeResult> {
    let base = crate::diff::stamped(base);
    let ours = crate::diff::stamped(ours);
    let theirs = crate::diff::stamped(theirs);
    for project in [&*base, &*ours, &*theirs] {
        validate(project)?;
    }
    let diff = [diff_projects(&base, &ours, &DiffOptions::default()), diff_projects(&base, &theirs, &DiffOptions::default())];
    let (base, theirs, next_id) = remap::normalize(&base, &ours, &theirs)?;
    let mut ctx = Context { next_id, ..Context::default() };
    let project = project_items::merge(&mut ctx, [&base, &ours, &theirs], &diff)?;
    validate(&project)?;
    if opts.check_invariants && matches!(crate::diff::stamped(&project), std::borrow::Cow::Owned(_)) {
        return Err(invalid("merged project has missing or duplicate entity identities"));
    }
    ctx.stats.conflicts = ctx.conflicts.len();
    ctx.stats.warnings = ctx.warnings.len();
    Ok(ProjectMergeResult { project, conflicts: ctx.conflicts, warnings: ctx.warnings, stats: ctx.stats })
}

fn validate(project: &Project) -> Result<()> {
    if project.max_id() >= Project::MAX_NEXT_ID || project.next_id > Project::MAX_NEXT_ID {
        return Err(invalid("project ID space exhausted"));
    }
    for item in project.sequences() {
        if let ItemKind::Sequence(sequence) = &item.kind {
            sequence.check().map_err(invalid)?;
            for track in &sequence.submix_tracks {
                track.check().map_err(invalid)?;
            }
        }
    }
    if project.nest_cycle().is_some() {
        return Err(invalid("project contains a nested sequence cycle"));
    }
    Ok(())
}

#[derive(Default)]
struct Context {
    next_id: u64,
    sequence: Option<Uid>,
    track: Option<Uid>,
    range: Option<TimeRange>,
    conflicts: Vec<MergeConflict>,
    warnings: Vec<MergeWarning>,
    stats: MergeStats,
    owner: Option<Uid>,
    target: Vec<String>,
    short_ids: BTreeSet<String>,
    conflict_ids: BTreeMap<String, usize>,
}

impl Context {
    fn at<T>(&mut self, owner: Option<Uid>, target: &[&str], run: impl FnOnce(&mut Self) -> T) -> T {
        let old_target = std::mem::replace(&mut self.target, target.iter().map(|part| (*part).to_owned()).collect());
        let old_owner = std::mem::replace(&mut self.owner, owner);
        let result = run(self);
        self.target = old_target;
        self.owner = old_owner;
        result
    }

    fn alloc(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn conflict(&mut self, uid: Uid, field: &str, summary: &str, kind: ConflictKind) {
        let scope = (self.sequence, self.track, uid);
        let key = format!("{scope:?}/{field}");
        let count = self.conflict_ids.entry(key.clone()).or_default();
        let digest = crate::ObjectId::sha256(&serde_json::to_vec(&(scope, field, *count)).unwrap_or_default()).to_string();
        *count += 1;
        let short = format!("c-{}", &digest[..8]);
        let mut id = short.clone();
        let mut suffix = 1;
        while !self.short_ids.insert(id.clone()) {
            id = format!("{short}-{suffix}");
            suffix += 1;
        }
        self.conflicts.push(MergeConflict { id, sequence_uid: self.sequence, track_uid: self.track, time_range: self.range, summary: summary.into(), kind });
    }

    fn field<T: Clone + PartialEq + Serialize>(&mut self, uid: Uid, field: &str, sides: Triple<&T>) -> T {
        let target = self.target.clone();
        let owner_uid = self.owner;
        self.pick(uid, field, sides, |[base, ours, theirs]| ConflictKind::CompetingField {
            entity_uid: uid,
            owner_uid,
            target,
            field: field.into(),
            base: Some(value(base)),
            ours: value(ours),
            theirs: value(theirs),
        })
    }

    fn pick<T: Clone + PartialEq + Serialize>(&mut self, uid: Uid, field: &str, sides: Triple<&T>, conflict: impl FnOnce(Triple<&T>) -> ConflictKind) -> T {
        choose(sides, equivalent)
            .unwrap_or_else(|| {
                self.conflict(uid, field, "Both branches changed the same value", conflict(sides));
                sides[1]
            })
            .clone()
    }

    fn entity<T: Clone + PartialEq + Serialize>(
        &mut self,
        uid: Uid,
        name: &str,
        sides: Triple<Option<&T>>,
        combine: impl FnOnce(&mut Self, Triple<&T>) -> T,
    ) -> Option<T> {
        if let Some(result) = choose(sides, |a, b| match (a, b) {
            (Some(a), Some(b)) => equivalent(a, b),
            (None, None) => true,
            _ => false,
        }) {
            return result.cloned();
        }
        match sides {
            [Some(b), Some(o), Some(t)] => Some(combine(self, [b, o, t])),
            [None, Some(o), Some(t)] => {
                self.conflict(
                    uid,
                    name,
                    "Both branches introduced the same identity with different values",
                    ConflictKind::CompetingField {
                        entity_uid: uid,
                        owner_uid: self.owner,
                        target: self.target.clone(),
                        field: name.into(),
                        base: None,
                        ours: value(o),
                        theirs: value(t),
                    },
                );
                Some(o.clone())
            }
            [Some(b), o, t] => {
                let edited = o.or(t)?;
                self.conflict(
                    uid,
                    name,
                    "One branch edited an entity deleted by the other",
                    ConflictKind::EditVsDelete {
                        entity_uid: uid,
                        entity_kind: name.into(),
                        target: self.target.clone(),
                        owner_uid: self.owner,
                        edited_side: if o.is_some() { Side::Ours } else { Side::Theirs },
                        base: Some(ConflictPayload::Value(value(b))),
                        surviving_payload: ConflictPayload::Value(value(edited)),
                    },
                );
                o.cloned()
            }
            _ => None,
        }
    }
}

fn choose<T: Copy>([base, ours, theirs]: Triple<T>, eq: impl Fn(T, T) -> bool) -> Option<T> {
    if eq(ours, theirs) || eq(base, theirs) {
        Some(ours)
    } else if eq(base, ours) {
        Some(theirs)
    } else {
        None
    }
}

fn value(input: impl Serialize) -> Value {
    crate::diff::value(input)
}

fn equivalent<T: PartialEq + Serialize>(a: &T, b: &T) -> bool {
    a == b || value(a) == value(b)
}

fn ordered<T, K: Clone + Ord>(sides: Triple<&[T]>, key: impl Fn(&T) -> K, mut merge: impl FnMut(K, Triple<Option<&T>>) -> Option<T>) -> Vec<T> {
    let maps = sides.map(|side| side.iter().map(|entry| (key(entry), entry)).collect::<BTreeMap<_, _>>());
    let common: Vec<Vec<K>> = sides.iter().map(|side| side.iter().map(&key).filter(|key| maps.iter().all(|map| map.contains_key(key))).collect()).collect();
    let [_, ours, theirs] = sides;
    let (first, second) = if common[0] == common[1] && common[1] != common[2] { (theirs, ours) } else { (ours, theirs) };
    let mut seen = BTreeSet::new();
    first
        .iter()
        .chain(second)
        .chain(sides[0])
        .map(key)
        .filter(|key| seen.insert(key.clone()))
        .filter_map(|key| {
            let sides = maps.each_ref().map(|map| map.get(&key).copied());
            merge(key, sides)
        })
        .collect()
}

fn merge_map<K: Ord + Clone, T>(sides: Triple<&BTreeMap<K, T>>, mut merge: impl FnMut(&K, Triple<Option<&T>>) -> Option<T>) -> BTreeMap<K, T> {
    let keys: BTreeSet<_> = sides.iter().flat_map(|map| map.keys()).collect();
    keys.into_iter().filter_map(|key| merge(key, sides.map(|map| map.get(key))).map(|value| (key.clone(), value))).collect()
}

fn uid(uid: Option<Uid>) -> Uid {
    uid.unwrap_or(EntityUid([0; 16]))
}
