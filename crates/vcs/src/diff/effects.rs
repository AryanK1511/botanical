use std::collections::BTreeMap;

use filmcraft_project::{EffectInstance, EntityUid, Keyframe, Marker, Mask, Param, ParamValue};
use filmcraft_time::Tick;
use serde::Serialize;

use super::model::{ChangeKind, EffectChange, KeyframeChange, MarkerChange, MaskChange, ParamChange};
use super::sequence::Clocks;
use super::{entity, index, value};

fn number_eq(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

pub(crate) fn param_value_eq(a: &ParamValue, b: &ParamValue) -> bool {
    match (a, b) {
        (ParamValue::Float(a), ParamValue::Float(b)) => number_eq(*a, *b),
        (ParamValue::Vec2(a), ParamValue::Vec2(b)) => number_eq(a.x, b.x) && number_eq(a.y, b.y),
        (ParamValue::Color(a), ParamValue::Color(b)) => a.iter().zip(b).all(|(a, b)| number_eq((*a).into(), (*b).into())),
        (ParamValue::Curve(a), ParamValue::Curve(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| number_eq(a[0].into(), b[0].into()) && number_eq(a[1].into(), b[1].into()))
        }
        (ParamValue::Path(a), ParamValue::Path(b)) => {
            a.closed == b.closed
                && a.vertices.len() == b.vertices.len()
                && a.vertices
                    .iter()
                    .zip(&b.vertices)
                    .all(|(a, b)| [(a.p, b.p), (a.t_in, b.t_in), (a.t_out, b.t_out)].into_iter().all(|(a, b)| number_eq(a.x, b.x) && number_eq(a.y, b.y)))
        }
        _ => a == b,
    }
}

pub(crate) fn same_keyframe(a: &Keyframe, b: &Keyframe) -> bool {
    a.interp == b.interp && number_eq(a.in_influence, b.in_influence) && number_eq(a.out_influence, b.out_influence) && param_value_eq(&a.value, &b.value)
}

fn diff_param(name: &str, a: Option<&Param>, b: Option<&Param>) -> Option<ParamChange> {
    let old: BTreeMap<_, _> = a.into_iter().flat_map(|p| &p.keyframes).map(|k| (k.time, k)).collect();
    let new: BTreeMap<_, _> = b.into_iter().flat_map(|p| &p.keyframes).map(|k| (k.time, k)).collect();
    let keyframes: Vec<_> = index::keys(&old, &new)
        .filter_map(|time| {
            let a = old.get(&time).copied();
            let b = new.get(&time).copied();
            if a.zip(b).is_some_and(|(a, b)| same_keyframe(a, b)) {
                return None;
            }
            Some(KeyframeChange { time, status: super::status(a, b), before: a.map(value), after: b.map(value) })
        })
        .collect();
    let static_value = if a.zip(b).is_some_and(|(a, b)| param_value_eq(&a.value, &b.value)) {
        None
    } else {
        Some(super::FieldChange { field: name.into(), before: value(a.map(|p| &p.value)), after: value(b.map(|p| &p.value)) })
    };
    if static_value.is_none() && keyframes.is_empty() {
        return None;
    }
    Some(ParamChange { param: name.into(), status: super::status(a, b), value: static_value, keyframes })
}

pub(super) fn diff_effects(a: &[EffectInstance], b: &[EffectInstance]) -> Vec<EffectChange> {
    let old = index::by_uid(a, |e| e.uid);
    let new = index::by_uid(b, |e| e.uid);
    let order = reorders(a, b, |e| e.uid);
    index::keys(&old, &new)
        .filter_map(|uid| {
            let a = old.get(&uid).copied();
            let b = new.get(&uid).copied();
            let effect = b.or(a)?;
            let status = super::status(a, b);
            let order = order.get(&uid).copied();
            let fields = super::optional_fields(a, b, |a, b| fields!(a, b; effect, enabled, post_fader, essential, layer));
            let empty = BTreeMap::new();
            let old_params = a.map_or(&empty, |e| &e.params);
            let new_params = b.map_or(&empty, |e| &e.params);
            let params: Vec<_> = old_params
                .keys()
                .chain(new_params.keys())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .filter_map(|name| diff_param(name, old_params.get(name), new_params.get(name)))
                .collect();
            let masks = diff_masks(a.map_or(&[], |e| &e.masks), b.map_or(&[], |e| &e.masks));
            if status == ChangeKind::Modified && order.is_none() && fields.is_empty() && params.is_empty() && masks.is_empty() {
                return None;
            }
            Some(EffectChange { uid, effect: effect.effect.clone(), status, order, fields, params, masks })
        })
        .collect()
}

fn diff_masks(a: &[Mask], b: &[Mask]) -> Vec<MaskChange> {
    let old = index::by_uid(a, |m| m.uid);
    let new = index::by_uid(b, |m| m.uid);
    let order = reorders(a, b, |m| m.uid);
    index::keys(&old, &new)
        .filter_map(|uid| {
            let a = old.get(&uid).copied();
            let b = new.get(&uid).copied();
            let mask = b.or(a)?;
            let status = super::status(a, b);
            let order = order.get(&uid).copied();
            let fields = super::optional_fields(a, b, |a, b| fields!(a, b; name, inverted, mode, track_method));
            let params: Vec<_> = [
                ("path", a.map(|m| &m.path), b.map(|m| &m.path)),
                ("feather", a.map(|m| &m.feather), b.map(|m| &m.feather)),
                ("opacity", a.map(|m| &m.opacity), b.map(|m| &m.opacity)),
                ("expansion", a.map(|m| &m.expansion), b.map(|m| &m.expansion)),
            ]
            .into_iter()
            .filter_map(|(n, a, b)| diff_param(n, a, b))
            .collect();
            if status == ChangeKind::Modified && order.is_none() && fields.is_empty() && params.is_empty() {
                return None;
            }
            Some(MaskChange { mask: entity(uid, &mask.name, status, fields), order, params })
        })
        .collect()
}

fn reorders<T>(a: &[T], b: &[T], uid: impl Fn(&T) -> Option<EntityUid>) -> BTreeMap<EntityUid, (usize, usize)> {
    let a: Vec<_> = a.iter().filter_map(&uid).collect();
    let b: Vec<_> = b.iter().filter_map(&uid).collect();
    let Some((a, b)) = index::order_change(&a, &b) else { return BTreeMap::new() };
    let pos: BTreeMap<_, _> = b.into_iter().enumerate().map(|(i, u)| (u, i)).collect();
    a.into_iter()
        .enumerate()
        .filter_map(|(i, u)| {
            let j = *pos.get(&u)?;
            (i != j).then_some((u, (i, j)))
        })
        .collect()
}

pub(super) fn diff_markers(a: &[Marker], b: &[Marker], clocks: Clocks<'_>, shifts: &BTreeMap<EntityUid, Tick>) -> Vec<MarkerChange> {
    let old = index::by_uid(a, |m| m.uid);
    let new = index::by_uid(b, |m| m.uid);
    let mut changes: Vec<_> = index::keys(&old, &new)
        .filter_map(|uid| {
            let a = old.get(&uid).copied();
            let b = new.get(&uid).copied();
            let marker = b.or(a)?;
            let status = super::status(a, b);
            let fields = super::optional_fields(a, b, |a, b| {
                let mut result = fields!(a, b; name, comment, kind, color, url, author, custom_color, duration);
                let start = b.start - shifts.get(&uid).copied().unwrap_or(Tick::ZERO);
                super::field(&mut result, "start", &a.start, &start);
                result
            });
            if status == ChangeKind::Modified && fields.is_empty() {
                return None;
            }
            Some(MarkerChange {
                marker: entity(uid, &marker.name, status, fields),
                before: a.map(|m| clocks.span(m.start, m.duration, false)),
                after: b.map(|m| clocks.span(m.start, m.duration, true)),
            })
        })
        .collect();
    changes.sort_by_key(|c| (super::position(&c.before, &c.after), c.marker.uid));
    changes
}

pub(super) fn json_fields(a: impl Serialize, b: impl Serialize) -> Vec<super::FieldChange> {
    let (serde_json::Value::Object(a), serde_json::Value::Object(b)) = (value(a), value(b)) else { return Vec::new() };
    a.keys()
        .chain(b.keys())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|key| {
            let before = a.get(key).cloned().unwrap_or_default();
            let after = b.get(key).cloned().unwrap_or_default();
            (before != after).then_some(super::FieldChange { field: key.clone(), before, after })
        })
        .collect()
}
