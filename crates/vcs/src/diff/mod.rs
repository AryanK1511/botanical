//! Structural comparison of Botanical project snapshots.
use filmcraft_project::{EntityUid, Project};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use model::*;

macro_rules! fields {
    ($old:expr, $new:expr; $($field:ident),+ $(,)?) => {{
        let mut changes = Vec::new();
        $(super::field(&mut changes, stringify!($field), &$old.$field, &$new.$field);)+
        changes
    }};
}

pub(crate) mod effects;
mod format;
mod index;
mod lineage;
mod model;
mod project;
mod sequence;
mod shifts;
mod timeline;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffOptions {
    pub collapse_shifts: bool,
    pub detect_splits: bool,
    pub only_sequences: Vec<EntityUid>,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self { collapse_shifts: true, detect_splits: true, only_sequences: Vec::new() }
    }
}

/// Compare snapshots without mutating either one. Sequence filtering still includes project-level changes.
pub fn diff_projects(old: &Project, new: &Project, opts: &DiffOptions) -> ProjectDiff {
    let old = index::stamped(old);
    let new = index::stamped(new);
    project::diff(&old, &new, opts)
}

pub(crate) use index::stamped;

pub(crate) fn value(input: impl Serialize) -> Value {
    serde_json::to_value(input).unwrap_or_else(|error| Value::String(error.to_string()))
}

fn field<T: PartialEq + Serialize>(out: &mut Vec<FieldChange>, name: &str, a: &T, b: &T) {
    if a != b {
        let before = value(a);
        let after = value(b);
        if before != after {
            out.push(FieldChange { field: name.into(), before, after });
        }
    }
}

fn optional_fields<T>(a: Option<T>, b: Option<T>, diff: impl FnOnce(T, T) -> Vec<FieldChange>) -> Vec<FieldChange> {
    a.zip(b).map_or_else(Vec::new, |(a, b)| diff(a, b))
}

fn status<T>(a: Option<T>, b: Option<T>) -> ChangeKind {
    match (a, b) {
        (None, _) => ChangeKind::Added,
        (_, None) => ChangeKind::Removed,
        _ => ChangeKind::Modified,
    }
}

fn entity(uid: EntityUid, name: &str, status: ChangeKind, fields: Vec<FieldChange>) -> EntityChange {
    EntityChange { uid, name: name.into(), status, fields }
}

fn position(before: &Option<Span>, after: &Option<Span>) -> Tick {
    after.as_ref().or(before.as_ref()).map_or(Tick::ZERO, |s| s.start.tick)
}
