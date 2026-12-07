use filmcraft_project::{Bin, BinEntry, Caption, EntityUid, ItemId, Project};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{ConflictKind, ConflictPayload, MergeConflict, Result, Side, invalid};

#[derive(Deserialize)]
pub(super) struct CaptionLocation {
    pub track: EntityUid,
    pub value: Caption,
}

pub(super) fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|error| invalid(format!("invalid resolution payload: {error}")))
}

fn encode(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| invalid(error.to_string()))
}

pub(super) fn caption_payload(payload: &ConflictPayload, track: Option<EntityUid>) -> Result<(EntityUid, Caption)> {
    match payload {
        ConflictPayload::Caption(caption) => Ok((track.ok_or_else(|| invalid("caption track is missing"))?, caption.clone())),
        ConflictPayload::Value(value) => {
            let location: CaptionLocation = decode(value.clone())?;
            Ok((location.track, location.value))
        }
        _ => Err(invalid("invalid caption payload")),
    }
}

pub(super) fn apply(project: &mut Project, conflict: &MergeConflict, theirs: bool) -> Result<()> {
    use ConflictKind::*;
    if let CompetingField { entity_uid, field, ours, theirs: alternate, .. } = &conflict.kind {
        let selected = if theirs { alternate } else { ours };
        if matches!(field.as_str(), "item bin" | "parent") {
            return move_bin_entry(project, *entity_uid, decode(selected.clone())?);
        }
        if matches!(field.as_str(), "clip track" | "caption track" | "transition track") && selected.is_string() {
            return move_timeline_entry(project, conflict, *entity_uid, field, decode(selected.clone())?);
        }
    }
    let mut doc = encode(&*project)?;
    match &conflict.kind {
        CompetingField { entity_uid, owner_uid, field, target, base, ours, theirs: alternate } => {
            let selected = if theirs { alternate } else { ours };
            let owner = owner_uid.unwrap_or(*entity_uid);
            match field.as_str() {
                "root bin name" => set(&mut doc["root"], "name", Some(selected.clone()))?,
                "sequence settings" => set(&mut entity(&mut doc, *entity_uid)?["kind"]["Sequence"], "settings", Some(selected.clone()))?,
                "metadata" | "mixer send" | "LUT" | "custom color name" | "transcript" | "narration" | "source graphic" => {
                    set_path(&mut doc, owner, target, Some(selected.clone()))?;
                }
                "meta" if target.first().is_some_and(|t| t == "$project") => {
                    let mut target = target.clone();
                    target.push(field.clone());
                    set_path(&mut doc, owner, &target, Some(selected.clone()))?;
                }
                "caption" | "transition" if base.is_none() && selected.get("value").is_some() => {
                    *entity(&mut doc, *entity_uid)? = selected["value"].clone();
                }
                "bin" => {
                    if let Some(parent) = selected.get("parent") {
                        move_bin_entry(project, *entity_uid, decode(parent.clone())?)?;
                        doc = encode(&*project)?;
                    }
                    let name = selected.get("name").ok_or_else(|| invalid("missing bin name"))?;
                    set(entity(&mut doc, *entity_uid)?, "name", Some(name.clone()))?;
                }
                _ if base.is_none() && !target.is_empty() => {
                    let owner = path(&mut doc, owner, target)?;
                    if owner.is_array() {
                        replace_entry(owner, "uid", &encode(entity_uid)?, Some(selected.clone()))?;
                    } else {
                        *entity(owner, *entity_uid)? = selected.clone();
                    }
                }
                _ if base.is_none() => *entity(&mut doc, *entity_uid)? = selected.clone(),
                _ => {
                    let mut target = target.clone();
                    target.push(field.clone());
                    set_path(&mut doc, owner, &target, Some(selected.clone()))?;
                }
            }
        }
        CompetingProjectItem { item_uid, field, ours, theirs: alternate, .. } => {
            set(entity(&mut doc, *item_uid)?, field, Some(if theirs { alternate } else { ours }.clone()))?;
        }
        CompetingCaption { caption_uid, field, ours, theirs: alternate, .. } => {
            apply_field(&mut doc, *caption_uid, field, if theirs { alternate } else { ours })?;
        }
        CompetingTransition { transition_uid, field, ours, theirs: alternate, .. } => {
            apply_field(&mut doc, *transition_uid, field, if theirs { alternate } else { ours }.as_ref())?;
        }
        CompetingEffect { .. } => apply_effect(&mut doc, &conflict.kind, theirs)?,
        EditVsDelete { entity_uid, entity_kind, owner_uid, target, edited_side, surviving_payload, .. } => {
            let keep = theirs == (*edited_side == Side::Theirs);
            if entity_kind == "caption" || entity_kind == "transition" {
                #[derive(Deserialize)]
                struct Location {
                    track: EntityUid,
                    value: Value,
                }
                let location: Location = match surviving_payload {
                    ConflictPayload::Value(value) => decode(value.clone())?,
                    ConflictPayload::Caption(value) => {
                        Location { track: conflict.track_uid.ok_or_else(|| invalid("caption track is missing"))?, value: encode(value)? }
                    }
                    _ => return Err(invalid("invalid timeline payload")),
                };
                let track = entity(&mut doc, location.track)?;
                let collection = if entity_kind == "caption" { "captions" } else { "transitions" };
                replace_entry(&mut track[collection], "uid", &encode(entity_uid)?, keep.then_some(location.value))?;
            } else if entity_kind == "bin" {
                return resolve_bin(project, *entity_uid, keep, surviving_payload);
            } else {
                let value = match surviving_payload {
                    ConflictPayload::Value(value) => value.clone(),
                    _ => return Err(invalid("invalid entity resolution payload")),
                };
                if matches!(entity_kind.as_str(), "referenced project item" | "project item") {
                    let item: filmcraft_project::ProjectItem = decode(value.clone())?;
                    if !keep && project.items.values().any(|other| other.id != item.id && super::super::project_items::references(other).contains(&item.id)) {
                        return Err(invalid(format!("project item {:?} is still referenced; remove or replace the references first", item.name)));
                    }
                    set(&mut doc["items"], &item.id.0.to_string(), keep.then_some(value))?;
                    let mut updated: Project = decode(doc)?;
                    if !keep {
                        take_bin_entry(&mut updated.root, *entity_uid, Some(item.id));
                        updated.transcripts.remove(&item.id);
                        updated.narrations.remove(&item.id);
                        updated.source_graphics.remove(&item.id);
                    } else if !has_item(&updated.root, item.id) {
                        updated.root.children.push(BinEntry::Item(item.id));
                    }
                    *project = updated;
                    return Ok(());
                }
                if target.is_empty() {
                    return Err(invalid("the deleted entity does not have an owner in this conflict"));
                }
                if matches!(entity_kind.as_str(), "effect" | "mask" | "marker" | "sequence marker" | "track" | "caption track" | "search bin") {
                    let collection = path(&mut doc, owner_uid.unwrap_or(*entity_uid), target)?;
                    replace_entry(collection, "uid", &encode(entity_uid)?, keep.then_some(value))?;
                } else {
                    set_path(&mut doc, owner_uid.unwrap_or(*entity_uid), target, keep.then_some(value))?;
                }
            }
        }
        _ => return Err(invalid("this resolution has no target")),
    }
    *project = decode(doc)?;
    sort_timeline(project);
    if matches!(&conflict.kind, EditVsDelete { entity_kind, .. } if entity_kind == "track")
        && let Some(id) = conflict.sequence_uid
    {
        super::super::tracks::reconcile_track_refs(&mut super::super::Context::default(), id, super::sequence(project, Some(id))?);
    }
    Ok(())
}

fn apply_effect(doc: &mut Value, kind: &ConflictKind, theirs: bool) -> Result<()> {
    let ConflictKind::CompetingEffect { effect_uid, target_uid, target, effect_id, mask_uid, field, param_id, keyframe_time, ours_value, theirs_value, .. } =
        kind
    else {
        return Err(invalid("invalid effect resolution"));
    };

    let selected = if theirs { theirs_value } else { ours_value }.clone();
    let effect = if target.is_empty() {
        entity(doc, mask_uid.unwrap_or(*effect_uid))?
    } else {
        let effect = path(doc, *target_uid, target)?;
        if let Some(mask) = mask_uid { entity(effect, *mask)? } else { effect }
    };
    if let Some(name) = param_id {
        let params = if effect_id == "mixer" || mask_uid.is_some() { effect } else { &mut effect["params"] };
        if matches!(field.as_str(), "param" | "animation") {
            set(params, name, (!selected.is_null()).then_some(selected))?;
        } else {
            let param = params.get_mut(name).ok_or_else(|| invalid(format!("effect parameter {name:?} no longer exists")))?;
            if field == "keyframe" {
                let keys = param.as_object_mut().ok_or_else(|| invalid("invalid parameter"))?.entry("keyframes").or_insert_with(|| Value::Array(vec![]));
                let time = encode(keyframe_time)?;
                replace_entry(keys, "time", &time, (!selected.is_null()).then_some(selected))?;
                if let Some(keys) = keys.as_array_mut() {
                    keys.sort_by_key(|key| key["time"].as_i64());
                }
            } else {
                set(param, field, Some(selected))?;
            }
        }
    } else {
        set(effect, field, Some(selected))?;
    }
    Ok(())
}

fn apply_field(doc: &mut Value, uid: EntityUid, field: &str, selected: impl Serialize) -> Result<()> {
    let selected = encode(selected)?;
    set(entity(doc, uid)?, field, selected.get(field).cloned())
}

fn entity(doc: &mut Value, uid: EntityUid) -> Result<&mut Value> {
    fn find<'a>(value: &'a mut Value, id: &Value) -> Option<&'a mut Value> {
        if value.get("uid") == Some(id) {
            return Some(value);
        }
        match value {
            Value::Object(map) => map.values_mut().find_map(|v| find(v, id)),
            Value::Array(list) => list.iter_mut().find_map(|v| find(v, id)),
            _ => None,
        }
    }
    find(doc, &encode(uid)?).ok_or_else(|| invalid(format!("entity {uid} no longer exists")))
}

fn path<'a>(doc: &'a mut Value, owner: EntityUid, parts: &[String]) -> Result<&'a mut Value> {
    let (mut value, parts) = if parts.first().is_some_and(|s| s == "$project") { (doc, &parts[1..]) } else { (entity(doc, owner)?, parts) };
    for part in parts {
        if value.is_array()
            && let Some(uid) = part.strip_prefix('#')
        {
            let id = Value::String(uid.into());
            value = value
                .as_array_mut()
                .and_then(|list| list.iter_mut().find(|entry| entry.get("uid") == Some(&id)))
                .ok_or_else(|| invalid(format!("resolution entity {uid:?} no longer exists in its owner")))?;
        } else if value.is_array()
            && let Some(key) = part.strip_prefix('@')
        {
            let numeric = key.parse::<u64>().ok().map(Value::from);
            let name = Value::String(key.into());
            value = value
                .as_array_mut()
                .and_then(|list| {
                    list.iter_mut().find(|entry| entry.get("id") == Some(&name) || numeric.as_ref().is_some_and(|id| entry.get("target") == Some(id)))
                })
                .ok_or_else(|| invalid(format!("resolution entry {key:?} no longer exists")))?;
        } else {
            value =
                value.as_object_mut().ok_or_else(|| invalid(format!("resolution target {part:?} is unavailable")))?.entry(part.clone()).or_insert_with(|| {
                    if matches!(part.as_str(), "luts" | "search_bins" | "masks" | "master_effects" | "sends" | "layers" | "markers") {
                        Value::Array(vec![])
                    } else {
                        Value::Object(Default::default())
                    }
                });
        }
    }
    Ok(value)
}

fn set_path(doc: &mut Value, owner: EntityUid, parts: &[String], selected: Option<Value>) -> Result<()> {
    let (last, parents) = parts.split_last().ok_or_else(|| invalid("missing field path"))?;
    let parent = path(doc, owner, parents)?;
    if parent.is_array()
        && let Some(key) = last.strip_prefix('@')
    {
        let (field, id) = if parents.last().is_some_and(|p| p == "sends") {
            ("target", Value::from(key.parse::<u64>().map_err(|error| invalid(error.to_string()))?))
        } else {
            ("id", Value::String(key.into()))
        };
        replace_entry(parent, field, &id, selected)
    } else {
        set(parent, last, selected)
    }
}

fn set(value: &mut Value, key: &str, selected: Option<Value>) -> Result<()> {
    let map = value.as_object_mut().ok_or_else(|| invalid(format!("field {key:?} has no object owner")))?;
    if let Some(selected) = selected {
        map.insert(key.into(), selected);
    } else {
        map.remove(key);
    }
    Ok(())
}

fn replace_entry(list: &mut Value, field: &str, key: &Value, selected: Option<Value>) -> Result<()> {
    let list = list.as_array_mut().ok_or_else(|| invalid("resolution collection is unavailable"))?;
    if let Some(index) = list.iter().position(|v| v.get(field) == Some(key)) {
        if let Some(selected) = selected {
            list[index] = selected;
        } else {
            list.remove(index);
        }
    } else if let Some(selected) = selected {
        list.push(selected);
    }
    Ok(())
}

fn sort_timeline(project: &mut Project) {
    for item in project.items.values_mut() {
        if let filmcraft_project::ItemKind::Sequence(seq) = &mut item.kind {
            let seq = std::sync::Arc::make_mut(seq);
            seq.markers.sort_by_key(|marker| marker.start);
            for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
                track.sort();
                for clip in &mut track.items {
                    clip.markers.sort_by_key(|marker| marker.start);
                }
            }
            for track in &mut seq.caption_tracks {
                track.sort();
            }
        }
    }
}

fn move_timeline_entry(project: &mut Project, conflict: &MergeConflict, id: EntityUid, field: &str, dest: EntityUid) -> Result<()> {
    let seq = super::sequence(project, conflict.sequence_uid)?;
    match field {
        "clip track" => {
            let mut artifacts = super::ResolutionArtifacts::default();
            super::take_clips(seq, &std::collections::BTreeSet::from([id]), &mut artifacts);
            let mut held = artifacts.displaced_clips.pop().ok_or_else(|| invalid("clip no longer exists"))?;
            held.track_uid = dest;
            super::place_clip(seq, held)?;
            super::reconcile_transitions(seq, &mut artifacts);
        }
        "caption track" => {
            let mut artifacts = super::ResolutionArtifacts::default();
            super::take_captions(seq, &std::collections::BTreeSet::from([id]), &mut artifacts);
            let (_, caption) = artifacts.displaced_captions.pop().ok_or_else(|| invalid("caption no longer exists"))?;
            super::place_caption(seq, dest, caption)?;
        }
        _ => {
            let source =
                seq.all_tracks_mut().find(|track| track.transitions.iter().any(|t| t.uid == Some(id))).ok_or_else(|| invalid("transition no longer exists"))?;
            let pos = source.transitions.iter().position(|tr| tr.uid == Some(id)).ok_or_else(|| invalid("transition no longer exists"))?;
            let transition = source.transitions.remove(pos);
            let target = super::track_mut(seq, dest)?;
            target.transitions.push(transition);
            target.sort();
        }
    }
    Ok(())
}

fn bin_mut(bin: &mut Bin, uid: EntityUid) -> Option<&mut Bin> {
    if bin.uid == Some(uid) {
        return Some(bin);
    }
    bin.children.iter_mut().find_map(|entry| match entry {
        BinEntry::Bin(child) => bin_mut(child, uid),
        BinEntry::Item(_) => None,
    })
}

fn take_bin_entry(bin: &mut Bin, uid: EntityUid, item: Option<ItemId>) -> Option<BinEntry> {
    if let Some(index) = bin.children.iter().position(|entry| match entry {
        BinEntry::Item(id) => item == Some(*id),
        BinEntry::Bin(child) => child.uid == Some(uid),
    }) {
        return Some(bin.children.remove(index));
    }
    bin.children.iter_mut().find_map(|entry| match entry {
        BinEntry::Bin(child) => take_bin_entry(child, uid, item),
        BinEntry::Item(_) => None,
    })
}

fn has_item(bin: &Bin, id: ItemId) -> bool {
    bin.children.iter().any(|entry| match entry {
        BinEntry::Item(item) => *item == id,
        BinEntry::Bin(child) => has_item(child, id),
    })
}

fn move_bin_entry(project: &mut Project, uid: EntityUid, parent: Option<EntityUid>) -> Result<()> {
    let item = project.items.values().find(|item| item.uid == Some(uid)).map(|item| item.id);
    let entry = take_bin_entry(&mut project.root, uid, item).or_else(|| item.map(BinEntry::Item)).ok_or_else(|| invalid("bin no longer exists"))?;
    let target = match parent {
        Some(id) => bin_mut(&mut project.root, id).ok_or_else(|| invalid("destination bin is missing or would create a cycle"))?,
        None => &mut project.root,
    };
    target.children.push(entry);
    Ok(())
}

fn resolve_bin(project: &mut Project, uid: EntityUid, keep: bool, surviving: &ConflictPayload) -> Result<()> {
    #[derive(Deserialize)]
    struct Location {
        parent: EntityUid,
        id: filmcraft_project::BinId,
        name: String,
    }
    let ConflictPayload::Value(value) = surviving else { return Err(invalid("invalid bin payload")) };
    let location: Location = decode(value.clone())?;
    let existing = take_bin_entry(&mut project.root, uid, None);
    if keep {
        let target = bin_mut(&mut project.root, location.parent).ok_or_else(|| invalid("destination bin is missing or would create a cycle"))?;
        target.children.push(existing.unwrap_or(BinEntry::Bin(Bin { id: location.id, uid: Some(uid), name: location.name, children: vec![] })));
    } else if let Some(BinEntry::Bin(bin)) = existing {
        project.root.children.extend(bin.children);
    }
    Ok(())
}
