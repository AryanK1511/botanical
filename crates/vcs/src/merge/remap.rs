use std::{collections::BTreeMap, sync::Arc};

use filmcraft_project::{
    Bin, BinEntry, BinId, ClipId, EffectInstance, ItemId, ItemKind, Marker, MarkerId, MixerStrip, ParamValue, Project, TrackId, TransitionId,
};

use super::{Uid, invalid, uid};
use crate::Result;

type Ids = BTreeMap<u64, u64>;

struct Registry {
    next: u64,
    ids: BTreeMap<Uid, u64>,
}

impl Registry {
    fn fresh(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }

    fn register(&mut self, stamps: &[(Uid, u64)], keep: bool) {
        for &(uid, id) in stamps {
            if !self.ids.contains_key(&uid) {
                let id = if keep { id } else { self.fresh() };
                self.ids.insert(uid, id);
            }
        }
    }
}

pub(super) fn normalize(base: &Project, ours: &Project, theirs: &Project) -> Result<(Project, Project, u64)> {
    let mut registry = Registry { next: [base, ours, theirs].into_iter().map(|p| p.next_id.max(p.max_id() + 1)).max().unwrap_or(1), ids: BTreeMap::new() };
    for (project, keep) in [(ours, true), (base, false), (theirs, false)] {
        registry.register(&stamps(project), keep);
    }
    let base = rewrite(base, base, ours, &mut registry, true);
    let mut theirs = rewrite(theirs, &base, ours, &mut registry, false);
    isolate_luts(&base, ours, &mut theirs, &mut registry);
    if registry.next > Project::MAX_NEXT_ID {
        return Err(invalid("project ID space exhausted"));
    }
    Ok((base, theirs, registry.next))
}

fn stamps(project: &Project) -> Vec<(Uid, u64)> {
    fn bins(bin: &Bin, out: &mut Vec<(Uid, u64)>) {
        out.push((uid(bin.uid), bin.id.0));
        for child in &bin.children {
            if let BinEntry::Bin(child) = child {
                bins(child, out);
            }
        }
    }
    fn markers(markers: &[Marker]) -> impl Iterator<Item = (Uid, u64)> + '_ {
        markers.iter().map(|m| (uid(m.uid), m.id.0))
    }
    let mut out = Vec::new();
    bins(&project.root, &mut out);
    out.extend(project.search_bins.iter().map(|b| (uid(b.uid), b.id.0)));
    for item in project.items.values() {
        out.push((uid(item.uid), item.id.0));
        match &item.kind {
            ItemKind::Media(media) => out.extend(markers(&media.markers)),
            ItemKind::Sequence(seq) => {
                out.extend(markers(&seq.markers));
                for track in seq.all_tracks().chain(&seq.submix_tracks) {
                    out.push((uid(track.uid), track.id.0));
                    out.extend(track.transitions.iter().map(|tr| (uid(tr.uid), tr.id.0)));
                    for clip in &track.items {
                        out.push((uid(clip.uid), clip.id.0));
                        out.extend(markers(&clip.markers));
                    }
                }
                for track in &seq.caption_tracks {
                    out.push((uid(track.uid), track.id.0));
                    out.extend(track.captions.iter().map(|c| (uid(c.uid), c.id.0)));
                }
            }
            _ => {}
        }
    }
    out
}

fn lookup(ids: &Ids, id: u64) -> u64 {
    ids.get(&id).copied().unwrap_or(id)
}

fn bins(bin: &mut Bin, items: &Ids, registry: &Registry) {
    bin.id = BinId(registry.ids[&uid(bin.uid)]);
    for child in &mut bin.children {
        match child {
            BinEntry::Bin(bin) => bins(bin, items, registry),
            BinEntry::Item(id) => *id = ItemId(lookup(items, id.0)),
        }
    }
}

fn markers(markers: &mut [Marker], identities: &BTreeMap<Uid, u64>) {
    for marker in markers {
        marker.id = MarkerId(identities[&uid(marker.uid)]);
    }
}

fn mixer(mixer: &mut MixerStrip, tracks: &Ids) {
    mixer.output = mixer.output.map(|t| TrackId(lookup(tracks, t.0)));
    for send in &mut mixer.sends {
        send.target = TrackId(lookup(tracks, send.target.0));
    }
}

fn relationships(project: &Project, key: fn(&filmcraft_project::TrackItem) -> Option<u64>) -> BTreeMap<u64, Vec<Uid>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for item in project.sequences() {
        if let ItemKind::Sequence(sequence) = &item.kind {
            for clip in sequence.all_tracks().chain(&sequence.submix_tracks).flat_map(|t| &t.items) {
                if let Some(id) = key(clip) {
                    groups.entry(id).or_default().push(uid(clip.uid));
                }
            }
        }
    }
    groups
}

fn relationship_ids(
    project: &Project,
    base: &Project,
    ours: &Project,
    registry: &mut Registry,
    is_base: bool,
    key: fn(&filmcraft_project::TrackItem) -> Option<u64>,
) -> Ids {
    let ours = relationships(ours, key);
    let base = relationships(base, key);
    let mut used = std::collections::BTreeSet::new();
    relationships(project, key)
        .into_iter()
        .map(|(id, members)| {
            // A shared raw ID is meaningful only if inherited from the base or supported by
            // shared member identities. Two branches can allocate the same ID independently.
            let existing = base
                .contains_key(&id)
                .then_some(id)
                .or_else(|| ours.iter().find(|(_, group)| group.iter().any(|uid| members.contains(uid))).map(|(&id, _)| id));
            let mapped = existing.filter(|id| used.insert(*id)).unwrap_or_else(|| if is_base { id } else { registry.fresh() });
            (id, mapped)
        })
        .collect()
}

fn rewrite(project: &Project, base: &Project, ours: &Project, registry: &mut Registry, is_base: bool) -> Project {
    let links = relationship_ids(project, base, ours, registry, is_base, |c| c.link);
    let groups = relationship_ids(project, base, ours, registry, is_base, |c| c.group);
    let mut items: Ids = project.items.values().map(|i| (i.id.0, registry.ids[&uid(i.uid)])).collect();
    // Reserve orphaned numeric references too. They must never bind to an unrelated item.
    let orphan_ids = project.transcripts.keys().chain(project.source_graphics.keys()).chain(project.narrations.keys());
    for id in orphan_ids {
        items.entry(id.0).or_insert_with(|| registry.fresh());
    }
    let mut out = project.clone();
    bins(&mut out.root, &items, registry);
    for bin in &mut out.search_bins {
        bin.id = BinId(registry.ids[&uid(bin.uid)]);
    }
    let item_id = |id: ItemId| ItemId(lookup(&items, id.0));
    out.items = std::mem::take(&mut out.items)
        .into_values()
        .map(|mut item| {
            item.id = item_id(item.id);
            match &mut item.kind {
                ItemKind::Media(media) => markers(&mut media.markers, &registry.ids),
                ItemKind::Subclip { parent, .. } => *parent = item_id(*parent),
                ItemKind::Script(script) => {
                    for take in Arc::make_mut(script).slates.iter_mut().flat_map(|slate| &mut slate.takes) {
                        take.source = take.source.map(item_id);
                    }
                }
                ItemKind::Sequence(sequence) => {
                    let seq = Arc::make_mut(sequence);
                    let tracks: Ids = seq.all_tracks().chain(&seq.submix_tracks).map(|t| (t.id.0, registry.ids[&uid(t.uid)])).collect();
                    let clips: Ids = seq.all_tracks().chain(&seq.submix_tracks).flat_map(|t| &t.items).map(|c| (c.id.0, registry.ids[&uid(c.uid)])).collect();
                    let clip_id = |id: ClipId| ClipId(lookup(&clips, id.0));
                    let track_id = |id: TrackId| TrackId(lookup(&tracks, id.0));
                    markers(&mut seq.markers, &registry.ids);
                    mixer(&mut seq.master_mixer, &tracks);
                    for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
                        track.id = track_id(track.id);
                        mixer(&mut track.mixer, &tracks);
                        for clip in &mut track.items {
                            clip.id = clip_id(clip.id);
                            clip.item = item_id(clip.item);
                            clip.link = clip.link.map(|id| lookup(&links, id));
                            clip.group = clip.group.map(|id| lookup(&groups, id));
                            markers(&mut clip.markers, &registry.ids);
                        }
                        for tr in &mut track.transitions {
                            tr.id = TransitionId(registry.ids[&uid(tr.uid)]);
                            tr.from = tr.from.map(clip_id);
                            tr.to = tr.to.map(clip_id);
                        }
                    }
                    for track in &mut seq.caption_tracks {
                        track.id = TrackId(registry.ids[&uid(track.uid)]);
                        for caption in &mut track.captions {
                            caption.id = ClipId(registry.ids[&uid(caption.uid)]);
                        }
                    }
                    for camera in seq.multicam.iter_mut().flat_map(|multi| &mut multi.cameras) {
                        camera.source = camera.source.map(item_id);
                        camera.video_track = camera.video_track.map(track_id);
                        camera.audio_tracks.iter_mut().for_each(|id| *id = track_id(*id));
                    }
                    if let Some(merged) = &mut seq.merged {
                        merged.video = merged.video.map(item_id);
                        merged.audio.iter_mut().for_each(|id| *id = item_id(*id));
                    }
                }
                _ => {}
            }
            (item.id, item)
        })
        .collect();
    out.transcripts = out.transcripts.into_iter().map(|(id, v)| (item_id(id), v)).collect();
    out.source_graphics = out.source_graphics.into_iter().map(|(id, v)| (item_id(id), v)).collect();
    out.narrations = out.narrations.into_iter().map(|(id, v)| (item_id(id), v)).collect();
    out
}

// Presets reference project LUTs by a string containing a project-allocated numeric ID.
fn isolate_luts(base: &Project, ours: &Project, theirs: &mut Project, registry: &mut Registry) {
    let mut rewrites = BTreeMap::new();
    for lut in &mut theirs.luts {
        if !base.luts.iter().any(|old| old.id == lut.id) && ours.luts.iter().any(|old| old.id == lut.id && old != lut) {
            let new = format!("lut{}", registry.fresh());
            rewrites.insert(format!("lib:{}", lut.id), format!("lib:{new}"));
            lut.id = new;
        }
    }
    if rewrites.is_empty() {
        return;
    }
    let rewrite = |effect: &mut EffectInstance| {
        if effect.effect != "lumetri" {
            return;
        }
        for name in ["input_lut", "look_lut"] {
            if let Some(param) = effect.params.get_mut(name) {
                for value in std::iter::once(&mut param.value).chain(param.keyframes.iter_mut().map(|key| &mut key.value)) {
                    if let ParamValue::Text(value) = value
                        && let Some(new) = rewrites.get(value)
                    {
                        value.clone_from(new);
                    }
                }
            }
        }
    };
    for item in theirs.items.values_mut() {
        if let ItemKind::Sequence(seq) = &mut item.kind {
            let seq = Arc::make_mut(seq);
            seq.master_effects.iter_mut().for_each(rewrite);
            for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
                track.effects.iter_mut().for_each(rewrite);
                track.items.iter_mut().flat_map(|clip| &mut clip.effects).for_each(rewrite);
                track.transitions.iter_mut().map(|transition| &mut transition.effect).for_each(rewrite);
            }
        }
    }
    for graphic in theirs.source_graphics.values_mut() {
        graphic.layers.iter_mut().for_each(rewrite);
    }
}
