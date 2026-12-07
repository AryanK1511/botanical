use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use filmcraft_project::{Bin, BinEntry, ItemId, ItemKind, Project, ProjectItem};
use filmcraft_time::TimeRange;
use serde::Serialize;

use crate::{ProjectDiff, Result};

use super::{ConflictKind, ConflictPayload, Context, Side, Triple, Uid, effects, fields, invalid, merge_map, ordered, tracks, uid, value};

pub(super) fn merge(ctx: &mut Context, sides: Triple<&Project>, diffs: &[ProjectDiff; 2]) -> Result<Project> {
    let [b, o, t] = sides;
    let root = uid(o.root.uid);
    let mut out = o.clone();
    ctx.at(None, &["$project"], |ctx| {
        fields!(ctx, root, out, [b,o,t]; name, notes);
    });
    let [bs, os, ts] = [&b.settings, &o.settings, &t.settings];
    ctx.at(None, &["$project", "settings"], |ctx| {
        fields!(ctx, root, out.settings, [bs,os,ts]; renderer, video_display, audio_display_samples, default_still_duration,
        default_transition_duration_frames, default_audio_transition_duration, ingest, title_safe, action_safe, capture_format, scratch);
    });
    out.custom_colors = ordered(
        [&b.custom_colors, &o.custom_colors, &t.custom_colors],
        |c| *c,
        |_, [b, o, t]| {
            if b.is_some() && (o.is_none() || t.is_none()) { None } else { o.or(t).copied() }
        },
    );
    out.custom_color_names = merge_map([&b.custom_color_names, &o.custom_color_names, &t.custom_color_names], |key, sides| {
        let key = value(key);
        let key = key.as_str()?;
        ctx.at(Some(root), &["$project", "custom_color_names", key], |ctx| {
            ctx.entity(root, "custom color name", sides, |ctx, sides| ctx.field(root, "custom color name", sides))
        })
    });
    out.luts = ordered(
        [&b.luts, &o.luts, &t.luts],
        |l| l.id.clone(),
        |id, sides| {
            let key = format!("@{id}");
            ctx.at(Some(root), &["$project", "luts", &key], |ctx| ctx.entity(root, "LUT", sides, |ctx, sides| ctx.field(root, "LUT", sides)))
        },
    );
    out.search_bins = ordered(
        [&b.search_bins, &o.search_bins, &t.search_bins],
        |bin| uid(bin.uid),
        |id, sides| {
            ctx.at(None, &["$project", "search_bins"], |ctx| {
                ctx.entity(id, "search bin", sides, |ctx, [b, o, t]| {
                    let mut out = o.clone();
                    ctx.at(None, &[], |ctx| {
                        fields!(ctx,id,out,[b,o,t]; name, query);
                    });
                    out
                })
            })
        },
    );
    out.items = merge_map([&b.items, &o.items, &t.items], |key, sides| {
        let id = uid(sides[1].or(sides[2]).or(sides[0])?.uid);
        if let [Some(b), Some(o), Some(t)] = sides
            && [&b.kind, &o.kind, &t.kind].iter().all(|kind| matches!(kind, ItemKind::Sequence(_)))
            && !super::equivalent(o, t)
        {
            Some(item(ctx, id, [b, o, t], diffs))
        } else {
            ctx.at(None, &["$project", "items", &key.0.to_string()], |ctx| {
                ctx.entity(id, "project item", sides, |ctx, sides| ctx.at(None, &[], |ctx| item(ctx, id, sides, diffs)))
            })
        }
    });
    restore_references(ctx, sides, &mut out)?;
    out.transcripts = merge_map([&b.transcripts, &o.transcripts, &t.transcripts], |key, sides| {
        let id = uid(out.item(*key)?.uid);
        ctx.at(None, &["$project", "transcripts", &key.0.to_string()], |ctx| {
            ctx.entity(id, "transcript", sides, |ctx, sides| ctx.field(id, "transcript", sides))
        })
    });
    out.narrations = merge_map([&b.narrations, &o.narrations, &t.narrations], |key, sides| {
        let id = uid(out.item(*key)?.uid);
        ctx.at(None, &["$project", "narrations", &key.0.to_string()], |ctx| ctx.entity(id, "narration", sides, |ctx, sides| ctx.field(id, "narration", sides)))
    });
    out.source_graphics = merge_map([&b.source_graphics, &o.source_graphics, &t.source_graphics], |key, sides| {
        let id = uid(out.item(*key)?.uid);
        ctx.at(None, &["$project", "source_graphics", &key.0.to_string()], |ctx| {
            ctx.entity(id, "source graphic", sides, |ctx, [b, o, t]| {
                let mut out = o.clone();
                fields!(ctx,id,out,[b,o,t]; meta);
                out.layers = effects::effects(ctx, id, &["$project", "source_graphics", &key.0.to_string(), "layers"], [&b.layers, &o.layers, &t.layers]);
                out
            })
        })
    });
    // If an item was kept for a reference, retain its associated data from the surviving side.
    for (&id, _) in out.items.iter().filter(|(id, _)| b.items.contains_key(id) && (!o.items.contains_key(id) || !t.items.contains_key(id))) {
        let src = if o.items.contains_key(&id) { o } else { t };
        if let Some(data) = src.transcripts.get(&id) {
            out.transcripts.entry(id).or_insert_with(|| data.clone());
        }
        if let Some(data) = src.narrations.get(&id) {
            out.narrations.entry(id).or_insert_with(|| data.clone());
        }
        if let Some(data) = src.source_graphics.get(&id) {
            out.source_graphics.entry(id).or_insert_with(|| data.clone());
        }
    }
    out.root = merge_bins(ctx, sides, &out.items);
    remove_cycles(ctx, o, &mut out)?;
    out.next_id = ctx.next_id.max(out.max_id() + 1);
    Ok(out)
}

fn item(ctx: &mut Context, id: Uid, [b, o, t]: Triple<&ProjectItem>, diffs: &[ProjectDiff; 2]) -> ProjectItem {
    let mut out = o.clone();
    fields!(ctx,id,out,[b,o,t]; name,label,custom_label_color,created,split);
    out.metadata = merge_map([&b.metadata, &o.metadata, &t.metadata], |name, sides| {
        ctx.at(Some(id), &["metadata", name], |ctx| ctx.entity(id, "metadata", sides, |ctx, sides| ctx.field(id, "metadata", sides)))
    });
    out.kind = match [&b.kind, &o.kind, &t.kind] {
        [ItemKind::Sequence(b), ItemKind::Sequence(o), ItemKind::Sequence(t)] => {
            let diffs = diffs.each_ref().map(|d| d.sequence_diffs.iter().find(|d| d.sequence_uid == id));
            ItemKind::Sequence(Arc::new(tracks::merge(ctx, id, [b, o, t], diffs)))
        }
        [ItemKind::Media(b), ItemKind::Media(o), ItemKind::Media(t)] => {
            let mut out = o.clone();
            ctx.at(None, &["kind", "Media"], |ctx| {
                fields!(ctx,id,out,[b,o,t]; media, info, interpret, mark_in, mark_out, offline, proxy, identity);
            });
            out.markers = effects::markers(ctx, id, &["kind", "Media", "markers"], [&b.markers, &o.markers, &t.markers]);
            ItemKind::Media(out)
        }
        kinds => ctx.pick(id, "item kind", kinds, |[b, o, t]| ConflictKind::CompetingProjectItem {
            item_uid: id,
            field: "kind".into(),
            base: Some(value(b)),
            ours: value(o),
            theirs: value(t),
        }),
    };
    out
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
enum Entry {
    Bin(Uid),
    Item(ItemId),
}

#[derive(Clone, PartialEq, Eq, Serialize)]
struct Location {
    key: Entry,
    parent: Uid,
    name: String,
    id: filmcraft_project::BinId,
}

fn bin_layout(bin: &Bin, entries: &mut Vec<Location>) {
    let parent = uid(bin.uid);
    for child in &bin.children {
        match child {
            BinEntry::Item(id) => entries.push(Location { key: Entry::Item(*id), parent, name: String::new(), id: bin.id }),
            BinEntry::Bin(bin) => {
                entries.push(Location { key: Entry::Bin(uid(bin.uid)), parent, name: bin.name.clone(), id: bin.id });
                bin_layout(bin, entries);
            }
        }
    }
}

fn merge_bins(ctx: &mut Context, sides: Triple<&Project>, items: &BTreeMap<ItemId, ProjectItem>) -> Bin {
    let [b, o, t] = sides.map(|p| &p.root);
    let root = uid(o.uid);
    let entries = sides.map(|p| {
        let mut entries = Vec::new();
        bin_layout(&p.root, &mut entries);
        entries
    });
    let mut locations = ordered(
        entries.each_ref().map(Vec::as_slice),
        |entry| entry.key,
        |key, sides| match key {
            Entry::Bin(id) => ctx.entity(id, "bin", sides, |ctx, [b, o, t]| {
                let mut out = o.clone();
                fields!(ctx,id,out,[b,o,t];name,parent);
                out
            }),
            Entry::Item(id) => {
                let item = items.get(&id)?;
                let [b, o, t] = sides.map(|v| v.map(|e| e.parent));
                let parent = ctx.field(uid(item.uid), "item bin", [&b, &o, &t]);
                let mut entry = sides[1].or(sides[2]).or(sides[0])?.clone();
                entry.parent = parent.unwrap_or(root);
                Some(entry)
            }
        },
    );
    let parents: BTreeMap<_, _> = locations
        .iter()
        .filter_map(|l| match l.key {
            Entry::Bin(id) => Some((id, l.parent)),
            Entry::Item(_) => None,
        })
        .collect();
    for l in &mut locations {
        let mut seen = BTreeSet::new();
        let mut parent = l.parent;
        while parent != root && seen.insert(parent) {
            let Some(&next) = parents.get(&parent) else { break };
            parent = next;
        }
        if parent != root {
            if parents.contains_key(&parent) {
                let target = match l.key {
                    Entry::Bin(id) => id,
                    Entry::Item(id) => uid(items.get(&id).and_then(|i| i.uid)),
                };
                ctx.conflict(
                    target,
                    "bin cycle",
                    "The merged bin moves create a cycle",
                    ConflictKind::CompetingField {
                        entity_uid: target,
                        owner_uid: None,
                        target: Vec::new(),
                        field: "parent".into(),
                        base: None,
                        ours: value(root),
                        theirs: value(l.parent),
                    },
                );
            }
            l.parent = root;
        }
    }
    let placed: BTreeSet<_> = locations
        .iter()
        .filter_map(|l| match l.key {
            Entry::Item(id) => Some(id),
            _ => None,
        })
        .collect();
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for l in locations {
        children.entry(l.parent).or_default().push(l);
    }
    fn build(bin: &mut Bin, children: &mut BTreeMap<Uid, Vec<Location>>) {
        bin.children = children
            .remove(&uid(bin.uid))
            .unwrap_or_default()
            .into_iter()
            .map(|l| match l.key {
                Entry::Item(id) => BinEntry::Item(id),
                Entry::Bin(id) => {
                    let mut bin = Bin { id: l.id, uid: Some(id), name: l.name, children: Vec::new() };
                    build(&mut bin, children);
                    BinEntry::Bin(bin)
                }
            })
            .collect();
    }
    let mut result = o.clone();
    result.name = ctx.field(root, "root bin name", [&b.name, &o.name, &t.name]);
    build(&mut result, &mut children);
    // Graphics and other hidden source items are deliberately absent from all three bin trees.
    let previously_visible: BTreeSet<_> = entries
        .iter()
        .flatten()
        .filter_map(|l| match l.key {
            Entry::Item(id) => Some(id),
            _ => None,
        })
        .collect();
    result.children.extend(previously_visible.difference(&placed).filter(|id| items.contains_key(id)).copied().map(BinEntry::Item));
    result
}

pub(super) fn references(item: &ProjectItem) -> Vec<ItemId> {
    match &item.kind {
        ItemKind::Subclip { parent, .. } => vec![*parent],
        ItemKind::Script(script) => script.slates.iter().flat_map(|s| &s.takes).filter_map(|t| t.source).collect(),
        ItemKind::Sequence(seq) => seq
            .all_tracks()
            .chain(&seq.submix_tracks)
            .flat_map(|t| t.items.iter().map(|c| c.item))
            .chain(seq.multicam.iter().flat_map(|m| m.cameras.iter().filter_map(|c| c.source)))
            .chain(seq.merged.iter().flat_map(|m| m.video.into_iter().chain(m.audio.iter().copied())))
            .collect(),
        _ => vec![],
    }
}

fn restore_references(ctx: &mut Context, [b, o, t]: Triple<&Project>, out: &mut Project) -> Result<()> {
    let mut todo: Vec<_> = out.items.values().flat_map(references).collect();
    for conflict in &ctx.conflicts {
        match &conflict.kind {
            ConflictKind::TrackOverlap { held_theirs_clips, .. } => todo.extend(held_theirs_clips.iter().map(|held| held.clip.item)),
            ConflictKind::CompetingSplit { ours_pieces, theirs_pieces, .. } => {
                todo.extend(ours_pieces.iter().chain(theirs_pieces).map(|held| held.clip.item));
            }
            ConflictKind::CompetingTrim { split: Some(split), .. } => {
                todo.extend(split.pieces.iter().chain(std::iter::once(split.unsplit.as_ref())).map(|held| held.clip.item));
            }
            ConflictKind::EditVsDelete { entity_kind, surviving_payload: ConflictPayload::Value(pieces), .. } if entity_kind == "split clip" => {
                let pieces: Vec<super::HeldClip> = serde_json::from_value(pieces.clone()).map_err(|error| invalid(error.to_string()))?;
                todo.extend(pieces.iter().map(|held| held.clip.item));
            }
            ConflictKind::EditVsDelete { surviving_payload: ConflictPayload::Clip(clip), .. } => todo.push(clip.item),
            _ => {}
        }
    }
    while let Some(id) = todo.pop() {
        if out.items.contains_key(&id) {
            continue;
        }
        let Some(item) = o.item(id).or_else(|| t.item(id)).or_else(|| b.item(id)) else {
            return Err(invalid(format!("referenced project item {} is missing from every snapshot", id.0)));
        };
        let uid = uid(item.uid);
        ctx.conflict(
            uid,
            "referenced item deletion",
            "A surviving edit still references a deleted project item",
            ConflictKind::EditVsDelete {
                entity_uid: uid,
                entity_kind: "referenced project item".into(),
                target: Vec::new(),
                owner_uid: ctx.owner,
                edited_side: if o.item(id).is_some() { Side::Ours } else { Side::Theirs },
                base: b.item(id).map(|item| ConflictPayload::Value(value(item))),
                surviving_payload: ConflictPayload::Value(value(item)),
            },
        );
        todo.extend(references(item));
        out.items.insert(id, item.clone());
    }
    Ok(())
}

fn remove_cycles(ctx: &mut Context, ours: &Project, out: &mut Project) -> Result<()> {
    let sequences: BTreeSet<_> = out.sequences().map(|i| i.id).collect();
    let mut edges = BTreeMap::<ItemId, Vec<ItemId>>::new();
    let mut pending = Vec::new();
    for item in out.sequences() {
        let ItemKind::Sequence(seq) = &item.kind else { continue };
        let ours = ours.sequence(item.id);
        let old: BTreeSet<_> = ours.into_iter().flat_map(|q| q.all_tracks()).flat_map(|t| &t.items).map(|c| (c.uid, c.item)).collect();
        for track in seq.all_tracks() {
            for clip in track.items.iter().filter(|c| sequences.contains(&c.item)) {
                if old.contains(&(clip.uid, clip.item)) {
                    edges.entry(item.id).or_default().push(clip.item);
                } else {
                    pending.push((item.id, uid(item.uid), uid(track.uid), clip.id, clip.item, clip.link));
                }
            }
        }
    }
    for (outer, sequence_uid, track_uid, clip_id, inner, link) in pending {
        let Some(sequence) = out.sequence(outer) else {
            continue;
        };
        if !sequence.all_tracks().any(|t| t.items.iter().any(|c| c.id == clip_id)) {
            continue;
        }
        if !would_cycle(&edges, outer, inner) {
            edges.entry(outer).or_default().push(inner);
            continue;
        }
        let ours = ours.sequence(outer);
        let Some(seq) = out.sequence_mut(outer) else {
            continue;
        };
        for track in seq.all_tracks_mut() {
            let track_uid = track.uid.unwrap_or(track_uid);
            track.items.retain(|c| {
                let from_ours = ours.is_some_and(|q| q.all_tracks().any(|t| t.items.iter().any(|old| old.uid == c.uid && old.item == c.item)));
                if c.id != clip_id && (link.is_none() || c.link != link || from_ours) {
                    return true;
                }
                ctx.sequence = Some(sequence_uid);
                ctx.track = Some(track_uid);
                ctx.range = Some(TimeRange { start: c.start, duration: c.duration });
                ctx.conflict(
                    uid(c.uid),
                    "nested sequence cycle",
                    "A nested clip would create a sequence cycle",
                    ConflictKind::NestCycle { sequence_uid, held_theirs_clip: Box::new(c.clone()), track_uid },
                );
                false
            });
        }
        tracks::reconcile_track_refs(ctx, sequence_uid, seq);
    }
    ctx.sequence = None;
    ctx.track = None;
    ctx.range = None;
    if out.nest_cycle().is_some() {
        return Err(invalid("could not resolve a nested sequence cycle"));
    }
    Ok(())
}

fn would_cycle(edges: &BTreeMap<ItemId, Vec<ItemId>>, outer: ItemId, inner: ItemId) -> bool {
    let mut walk = vec![inner];
    let mut seen = BTreeSet::new();
    while let Some(id) = walk.pop() {
        if id == outer {
            return true;
        }
        if seen.insert(id) {
            walk.extend(edges.get(&id).into_iter().flatten().copied());
        }
    }
    false
}
