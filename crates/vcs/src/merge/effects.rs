use std::collections::BTreeMap;

use filmcraft_project::{EffectInstance, Keyframe, Marker, Mask, MixerStrip, Param};
use filmcraft_time::Tick;

use crate::diff::effects::{param_value_eq, same_keyframe};

use super::{ConflictKind, Context, Triple, Uid, choose, equivalent, fields, merge_map, ordered, uid, value};

pub(super) fn effects(ctx: &mut Context, target: Uid, path: &[&str], sides: Triple<&[EffectInstance]>) -> Vec<EffectInstance> {
    let mut result = ordered(
        sides,
        |e| uid(e.uid),
        |id, sides| {
            let selector = format!("#{id}");
            let mut effect_path = path.to_vec();
            effect_path.push(&selector);
            ctx.at(Some(target), path, |ctx| ctx.entity(id, "effect", sides, |ctx, sides| effect(ctx, target, &effect_path, sides)))
        },
    );
    result.sort_by_key(|effect| !effect.def().is_some_and(|def| def.intrinsic));
    result
}

pub(super) fn effect(ctx: &mut Context, target: Uid, path: &[&str], [b, o, t]: Triple<&EffectInstance>) -> EffectInstance {
    let mut out = o.clone();
    let scope = EffectScope { target, path, effect: uid(o.uid), name: &o.effect, mask: None };
    let before = ctx.conflicts.len();
    macro_rules! effect_fields {
        ($($field:ident),+) => {$(
            out.$field = ctx.pick(scope.effect, stringify!($field), [&b.$field, &o.$field, &t.$field],
                |[b,o,t]| scope.conflict(None, None, stringify!($field), Some(value(b)), value(o), value(t)));
        )+};
    }
    effect_fields!(effect, enabled, post_fader, essential, layer);
    out.params = params(ctx, scope, [&b.params, &o.params, &t.params]);
    out.masks = ordered(
        [&b.masks, &o.masks, &t.masks],
        |m| uid(m.uid),
        |id, sides| {
            let mut masks = path.to_vec();
            masks.push("masks");
            ctx.at(Some(target), &masks, |ctx| ctx.entity(id, "mask", sides, |ctx, sides| mask(ctx, EffectScope { mask: Some(id), ..scope }, sides)))
        },
    );
    if ctx.conflicts.len() == before && !equivalent(&out, o) {
        ctx.stats.auto_merged_effects += 1;
    }
    out
}

#[derive(Clone, Copy)]
struct EffectScope<'a> {
    target: Uid,
    path: &'a [&'a str],
    effect: Uid,
    name: &'a str,
    mask: Option<Uid>,
}

impl EffectScope<'_> {
    fn conflict(
        self,
        param: Option<&str>,
        time: Option<Tick>,
        field: &str,
        base: Option<serde_json::Value>,
        ours: serde_json::Value,
        theirs: serde_json::Value,
    ) -> ConflictKind {
        ConflictKind::CompetingEffect {
            target_uid: self.target,
            target: self.path.iter().map(|part| (*part).to_owned()).collect(),
            effect_uid: self.effect,
            effect_id: self.name.into(),
            param_id: param.map(str::to_owned),
            mask_uid: self.mask,
            keyframe_time: time,
            field: field.into(),
            base_value: base,
            ours_value: ours,
            theirs_value: theirs,
        }
    }
}

fn mask(ctx: &mut Context, scope: EffectScope<'_>, [b, o, t]: Triple<&Mask>) -> Mask {
    let mut out = o.clone();
    let id = uid(o.uid);
    macro_rules! mask_fields {
        ($($field:ident),+) => {$(
            out.$field = ctx.pick(id, stringify!($field), [&b.$field, &o.$field, &t.$field],
                |[b,o,t]| scope.conflict(None, None, stringify!($field), Some(value(b)), value(o), value(t)));
        )+};
    }
    mask_fields!(name, inverted, mode, track_method);
    out.path = param(ctx, scope, "path", [&b.path, &o.path, &t.path]);
    out.feather = param(ctx, scope, "feather", [&b.feather, &o.feather, &t.feather]);
    out.opacity = param(ctx, scope, "opacity", [&b.opacity, &o.opacity, &t.opacity]);
    out.expansion = param(ctx, scope, "expansion", [&b.expansion, &o.expansion, &t.expansion]);
    out
}

fn params(ctx: &mut Context, scope: EffectScope<'_>, sides: Triple<&BTreeMap<String, Param>>) -> BTreeMap<String, Param> {
    merge_map(sides, |name, sides| {
        if let Some(selected) = choose(sides, |a, b| match (a, b) {
            (Some(a), Some(b)) => equal_param(a, b),
            (None, None) => true,
            _ => false,
        }) {
            return selected.cloned();
        }
        if let [Some(b), Some(o), Some(t)] = sides {
            return Some(param(ctx, scope, name, [b, o, t]));
        }
        let [b, o, t] = sides;
        ctx.conflict(
            scope.effect,
            name,
            "Branches changed the same effect parameter",
            scope.conflict(Some(name), None, "param", b.map(value), value(o), value(t)),
        );
        o.cloned()
    })
}

fn equal_param(a: &Param, b: &Param) -> bool {
    param_value_eq(&a.value, &b.value)
        && a.keyframes.len() == b.keyframes.len()
        && a.keyframes.iter().zip(&b.keyframes).all(|(a, b)| a.time == b.time && same_keyframe(a, b))
}

fn param(ctx: &mut Context, scope: EffectScope<'_>, name: &str, sides: Triple<&Param>) -> Param {
    if let Some(selected) = choose(sides, equal_param) {
        return selected.clone();
    }
    let [b, o, t] = sides;
    if o.keyframes.is_empty() != t.keyframes.is_empty() && (b.keyframes.is_empty() || o.keyframes.is_empty() || t.keyframes.is_empty()) {
        ctx.conflict(
            scope.effect,
            name,
            "Static and animated parameter edits compete",
            scope.conflict(Some(name), None, "animation", Some(value(b)), value(o), value(t)),
        );
        return o.clone();
    }
    let static_value = choose([&b.value, &o.value, &t.value], param_value_eq)
        .unwrap_or_else(|| {
            ctx.conflict(
                scope.effect,
                name,
                "Branches changed the same effect value",
                scope.conflict(Some(name), None, "value", Some(value(&b.value)), value(&o.value), value(&t.value)),
            );
            &o.value
        })
        .clone();
    let maps = sides.map(|p| p.keyframes.iter().cloned().map(|key| (key.time, key)).collect::<BTreeMap<Tick, Keyframe>>());
    let keyframes = merge_map(maps.each_ref(), |&time, [b, o, t]| {
        if let Some(selected) = choose([b, o, t], |a, b| match (a, b) {
            (Some(a), Some(b)) => same_keyframe(a, b),
            (None, None) => true,
            _ => false,
        }) {
            if selected.is_some_and(|selected| o.is_none_or(|old| !same_keyframe(selected, old))) {
                ctx.stats.auto_merged_keyframes += 1;
            }
            return selected.cloned();
        }
        ctx.conflict(
            scope.effect,
            name,
            "Branches edited the same keyframe",
            scope.conflict(Some(name), Some(time), "keyframe", b.map(value), value(o), value(t)),
        );
        o.cloned()
    })
    .into_values()
    .collect();
    Param { value: static_value, keyframes }
}

pub(super) fn marker(ctx: &mut Context, [b, o, t]: Triple<&Marker>) -> Marker {
    let mut out = o.clone();
    let owner = ctx.owner;
    let mut path = ctx.target.clone();
    if owner.is_some() {
        path.push(format!("#{}", uid(o.uid)));
    }
    let parts = path.iter().map(String::as_str).collect::<Vec<_>>();
    ctx.at(owner, &parts, |ctx| {
        fields!(ctx, uid(o.uid), out, [b,o,t]; name, comment, kind, color, url, author, custom_color, duration, start);
    });
    out
}

pub(super) fn markers(ctx: &mut Context, owner: Uid, path: &[&str], sides: Triple<&[Marker]>) -> Vec<Marker> {
    let mut result = ordered(sides, |m| uid(m.uid), |id, sides| ctx.at(Some(owner), path, |ctx| ctx.entity(id, "marker", sides, marker)));
    result.sort_by_key(|m| m.start);
    result
}

pub(super) fn mixer(ctx: &mut Context, id: Uid, path: &[&str], [b, o, t]: Triple<&MixerStrip>) -> MixerStrip {
    let mut out = o.clone();
    ctx.at(None, path, |ctx| {
        fields!(ctx, id, out, [b,o,t]; mode, output, record_arm, solo_safe, input_map);
    });
    out.sends = ordered(
        [&b.sends, &o.sends, &t.sends],
        |send| send.target,
        |target, sides| {
            let key = format!("@{}", target.0);
            let mut send_path = path.to_vec();
            send_path.extend(["sends", &key]);
            ctx.at(Some(id), &send_path, |ctx| {
                ctx.entity(id, "mixer send", sides, |ctx, [b, o, t]| {
                    let mut out = o.clone();
                    fields!(ctx, id, out, [b,o,t]; level_db, pan, pre_fader, muted);
                    out
                })
            })
        },
    );
    let mut lanes = path.to_vec();
    lanes.push("lanes");
    out.lanes = params(ctx, EffectScope { target: id, path: &lanes, effect: id, name: "mixer", mask: None }, [&b.lanes, &o.lanes, &t.lanes]);
    out
}
