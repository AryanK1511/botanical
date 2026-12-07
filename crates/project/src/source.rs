use std::collections::BTreeSet;

use super::item::{Bin, BinEntry, ItemKind, MediaClip, ProjectItem};
use super::sequence::{Sequence, conformed_size, sane_par};
use super::track::Track;
use super::{BTreeMap, ClipId, EffectInstance, EntityUid, ItemId, ParamValue, Project, TimeRange, Vec2, effect};

/// Resolve NaN "auto" point defaults (frame centre / source centre) in an effect instance.
pub fn resolve_auto_points(e: &mut EffectInstance, frame: (u32, u32), source: (u32, u32)) {
    resolve_auto_points_sized(e, frame, Some(source));
}

/// [`resolve_auto_points`] for a source whose size may not be known yet (`None`): the points
/// measured in the source (`anchor`) then stay "auto".
fn resolve_auto_points_sized(e: &mut EffectInstance, frame: (u32, u32), source: Option<(u32, u32)>) {
    for (k, p) in e.params.iter_mut() {
        if let ParamValue::Vec2(v) = &mut p.value {
            let Some((w, h)) = (if k == "anchor" { source } else { Some(frame) }) else { continue };
            if let Some((fx, fy)) = effect::auto_point(&e.effect, k) {
                if v.x.is_nan() {
                    v.x = w as f64 * fx;
                }
                if v.y.is_nan() {
                    v.y = h as f64 * fy;
                }
            }
            if v.x.is_nan() {
                v.x = w as f64 / 2.0;
            }
            if v.y.is_nan() {
                v.y = if k == "end" { h as f64 } else { h as f64 / 2.0 };
            }
        }
    }
    let _ = Vec2::ZERO;
}

impl Project {
    /// Lazy upgrade for graphic layers written before they had stable uids: assign a unique
    /// [`crate::graphic_design::LayerExtra::uid`] to every uid-less or duplicated graphic layer
    /// in sequences and source graphics.
    ///
    /// Called when a project file is opened, before undo history starts, so every later undo
    /// snapshot carries the same identity. The field is already optional in the file schema, so
    /// this changes no schema version and older builds still read the file. Returns whether any
    /// layer changed.
    pub fn ensure_graphic_layer_uids(&mut self) -> bool {
        let mut changed = false;
        for item in self.items.values_mut() {
            if let ItemKind::Sequence(seq) = &mut item.kind {
                let seq = std::sync::Arc::make_mut(seq);
                for track in seq.video_tracks.iter_mut().chain(seq.audio_tracks.iter_mut()) {
                    for it in &mut track.items {
                        changed |= crate::graphic::ensure_layer_uids(&mut it.effects);
                    }
                }
            }
        }
        for graphic in self.source_graphics.values_mut() {
            changed |= crate::graphic::ensure_layer_uids(&mut graphic.layers);
        }
        changed
    }

    /// Assign deterministic [`EntityUid`] stamps to any unstamped, zero, or duplicated entity in
    /// the project (legacy backfill and hostile-duplicate repair on load). Returns whether any
    /// field changed.
    pub fn ensure_entity_uids(&mut self) -> bool {
        let mut seen = BTreeSet::new();
        let mut changed = stamp_bin(&mut self.root, &mut seen);
        for sb in &mut self.search_bins {
            changed |= stamp_uid(&mut sb.uid, &mut seen, "search_bin", &[sb.id.0]);
        }
        for (&item_id, item) in &mut self.items {
            changed |= stamp_uid(&mut item.uid, &mut seen, "item", &[item_id.0]);
            match &mut item.kind {
                ItemKind::Media(m) => {
                    for mk in &mut m.markers {
                        changed |= stamp_uid(&mut mk.uid, &mut seen, "media_marker", &[item_id.0, mk.id.0]);
                    }
                }
                ItemKind::Sequence(seq) => {
                    changed |= stamp_sequence(std::sync::Arc::make_mut(seq), item_id.0, &mut seen);
                }
                _ => {}
            }
        }
        for (&item_id, sg) in &mut self.source_graphics {
            changed |= stamp_effects(&mut sg.layers, "source_graphic_effect", "source_graphic_mask", &[item_id.0]);
        }
        changed
    }

    /// Available picture and sound, resolving a subclip to its parent media. Missing parents,
    /// cycles and overly deep subclip chains carry neither stream.
    pub fn source_streams(&self, item: ItemId) -> (bool, bool) {
        let Some(pi) = self.item(item) else { return (false, false) };
        match &pi.kind {
            ItemKind::Subclip { .. } => self.resolve_media(item).map_or((false, false), |(_, m, _)| (m.info.has_video(), m.info.has_audio())),
            _ => (pi.has_video(), pi.has_audio()),
        }
    }

    /// Resolve media through at most sixteen items, preserving the outermost subclip range.
    /// Missing parents, cycles and longer chains are unavailable media.
    pub fn resolve_media(&self, item: ItemId) -> Option<(ItemId, &MediaClip, Option<TimeRange>)> {
        let mut id = item;
        let mut range = None;
        for _ in 0..16 {
            match &self.item(id)?.kind {
                ItemKind::Media(media) => return Some((id, media, range)),
                ItemKind::Subclip { parent, range: span, .. } => {
                    range.get_or_insert(*span);
                    id = *parent;
                }
                _ => return None,
            }
        }
        None
    }

    /// Size in pixels of what an item shows: a media clip's picture, a sequence's frame, an
    /// adjustment layer or graphic; a subclip has the size of its parent. `None` without
    /// picture. This is the size the renderer centres a clip's "auto" anchor in.
    pub fn source_size(&self, item: ItemId) -> Option<(u32, u32)> {
        let mut id = item;
        // subclips of subclips: bounded, a damaged project could point a subclip at itself
        for _ in 0..16 {
            return match &self.item(id)?.kind {
                ItemKind::Media(m) => m.info.video.as_ref().map(|v| (v.width, v.height)),
                ItemKind::Sequence(q) => Some((q.settings.width, q.settings.height)),
                ItemKind::AdjustmentLayer { width, height, .. } | ItemKind::Graphic { width, height, .. } => Some((*width, *height)),
                ItemKind::Script(_) => None,
                ItemKind::Subclip { parent, .. } => {
                    id = *parent;
                    continue;
                }
            };
        }
        None
    }

    /// Pixel aspect ratio of what an item shows, in lowest terms: a media clip's
    /// ([`MediaClip::pixel_aspect`], Interpret Footage first), a nested sequence's, a subclip its
    /// parent's. `None` for items drawn in the pixels of whatever sequence they are in (graphics,
    /// adjustment layers) and for an item that doesn't exist.
    pub fn source_par(&self, item: ItemId) -> Option<(u32, u32)> {
        let mut id = item;
        // subclips of subclips: bounded, as in `source_size`
        for _ in 0..16 {
            return match &self.item(id)?.kind {
                ItemKind::Media(m) => Some(m.pixel_aspect()),
                ItemKind::Sequence(q) => Some(sane_par(q.settings.par)),
                ItemKind::AdjustmentLayer { .. } | ItemKind::Graphic { .. } | ItemKind::Script(_) => None,
                ItemKind::Subclip { parent, .. } => {
                    id = *parent;
                    continue;
                }
            };
        }
        None
    }

    /// [`Project::source_size`] in the pixels of a frame whose pixel aspect is `frame_par`
    /// ([`conformed_size`]): what Scale to Frame Size, Set to Frame Size and Fit / Fill fit into
    /// the frame. Items without a pixel aspect of their own take the frame's.
    pub fn conformed_source_size(&self, item: ItemId, frame_par: (u32, u32)) -> Option<(f64, f64)> {
        let size = self.source_size(item)?;
        Some(conformed_size(size, self.source_par(item).unwrap_or(frame_par), frame_par))
    }

    /// Resolve the "auto" (NaN) points of the clips in the sequences `sequences` selects, for
    /// clips that did not go through a placing command (an interchange import builds them with
    /// the effect defaults). Points measured in the frame use the sequence's size. `anchor` is
    /// measured in the clip's source ([`Project::source_size`], a subclip through its parent) and
    /// is resolved only when `size_is_final` says so for that source item (the media item for a
    /// subclip); otherwise it stays "auto", which the renderer centres in whatever size the media
    /// turns out to have. Points that are not NaN are never touched, so this can run again when
    /// more sizes are known.
    pub fn resolve_placed_auto_points(&mut self, sequences: impl Fn(ItemId) -> bool, size_is_final: impl Fn(&ProjectItem) -> bool) {
        let seq_ids: Vec<ItemId> = self.items.values().filter(|i| matches!(i.kind, ItemKind::Sequence(_)) && sequences(i.id)).map(|i| i.id).collect();
        for seq_id in seq_ids {
            let Some(seq) = self.sequence(seq_id) else { continue };
            // the source size of each clip that has an unresolved point, looked up before the edit
            let sources: BTreeMap<ClipId, Option<(u32, u32)>> = seq
                .all_tracks()
                .flat_map(|t| t.items.iter())
                .filter(|c| c.effects.iter().any(has_auto_point))
                .map(|c| (c.id, self.final_source_size(c.item, &size_is_final)))
                .collect();
            if sources.is_empty() {
                continue;
            }
            let Some(seq) = self.sequence_mut(seq_id) else { continue };
            let frame = (seq.settings.width, seq.settings.height);
            for clip in seq.all_tracks_mut().flat_map(|t| t.items.iter_mut()) {
                let Some(source) = sources.get(&clip.id) else { continue };
                for e in &mut clip.effects {
                    resolve_auto_points_sized(e, frame, *source);
                }
            }
        }
    }

    /// [`Project::source_size`] of `item` when the item that carries the size (the media item of
    /// a subclip) passes `size_is_final`.
    fn final_source_size(&self, item: ItemId, size_is_final: &impl Fn(&ProjectItem) -> bool) -> Option<(u32, u32)> {
        let mut id = item;
        for _ in 0..16 {
            let it = self.item(id)?;
            match &it.kind {
                ItemKind::Subclip { parent, .. } => id = *parent,
                _ => return if size_is_final(it) { self.source_size(id) } else { None },
            }
        }
        None
    }
}

fn has_auto_point(e: &EffectInstance) -> bool {
    e.params.values().any(|p| matches!(&p.value, ParamValue::Vec2(v) if v.x.is_nan() || v.y.is_nan()))
}

fn stamp_uid(uid: &mut Option<EntityUid>, seen: &mut BTreeSet<EntityUid>, domain: &str, base: &[u64]) -> bool {
    if let Some(u) = *uid
        && !u.is_zero()
        && seen.insert(u)
    {
        return false;
    }
    let mut parts = Vec::with_capacity(base.len() + 1);
    parts.extend_from_slice(base);
    let mut candidate = EntityUid::deterministic(domain, &parts);
    let mut attempt = 1u64;
    while !seen.insert(candidate) {
        parts.truncate(base.len());
        parts.push(attempt);
        candidate = EntityUid::deterministic(domain, &parts);
        attempt = attempt.saturating_add(1);
    }
    *uid = Some(candidate);
    true
}

fn stamp_bin(bin: &mut Bin, seen: &mut BTreeSet<EntityUid>) -> bool {
    let mut changed = stamp_uid(&mut bin.uid, seen, "bin", &[bin.id.0]);
    for child in &mut bin.children {
        if let BinEntry::Bin(sub) = child {
            changed |= stamp_bin(sub, seen);
        }
    }
    changed
}

fn stamp_effects(effects: &mut [EffectInstance], domain: &str, mask_domain: &str, owner: &[u64]) -> bool {
    let mut eff_seen = BTreeSet::new();
    let mut changed = false;
    let mut parts = Vec::with_capacity(owner.len() + 2);
    for (ei, e) in effects.iter_mut().enumerate() {
        parts.clear();
        parts.extend_from_slice(owner);
        parts.push(ei as u64);
        changed |= stamp_uid(&mut e.uid, &mut eff_seen, domain, &parts);
        let mut mask_seen = BTreeSet::new();
        for (mi, m) in e.masks.iter_mut().enumerate() {
            parts.truncate(owner.len() + 1);
            parts.push(mi as u64);
            changed |= stamp_uid(&mut m.uid, &mut mask_seen, mask_domain, &parts);
        }
    }
    changed
}

fn stamp_track(tr: &mut Track, seq_id: u64, kind_tag: u64, seen: &mut BTreeSet<EntityUid>) -> bool {
    let mut changed = stamp_uid(&mut tr.uid, seen, "track", &[seq_id, kind_tag, tr.id.0]);
    changed |= stamp_effects(&mut tr.effects, "track_effect", "track_mask", &[seq_id, tr.id.0]);
    for ti in &mut tr.items {
        changed |= stamp_uid(&mut ti.uid, seen, "clip", &[seq_id, tr.id.0, ti.id.0]);
        changed |= stamp_effects(&mut ti.effects, "clip_effect", "clip_mask", &[seq_id, tr.id.0, ti.id.0]);
        // Clip markers are per-clip unique so split siblings retain identical marker stamps across reload.
        let mut marker_seen = BTreeSet::new();
        for mk in &mut ti.markers {
            changed |= stamp_uid(&mut mk.uid, &mut marker_seen, "clip_marker", &[seq_id, tr.id.0, ti.id.0, mk.id.0]);
        }
    }
    for trn in &mut tr.transitions {
        changed |= stamp_uid(&mut trn.uid, seen, "transition", &[seq_id, tr.id.0, trn.id.0]);
        changed |= stamp_effects(std::slice::from_mut(&mut trn.effect), "transition_effect", "transition_mask", &[seq_id, tr.id.0, trn.id.0]);
    }
    changed
}

fn stamp_sequence(seq: &mut Sequence, seq_id: u64, seen: &mut BTreeSet<EntityUid>) -> bool {
    let mut changed = false;
    for mk in &mut seq.markers {
        changed |= stamp_uid(&mut mk.uid, seen, "seq_marker", &[seq_id, mk.id.0]);
    }
    changed |= stamp_effects(&mut seq.master_effects, "master_effect", "master_mask", &[seq_id]);
    for (kind_tag, tracks) in [(0u64, &mut seq.video_tracks), (1, &mut seq.audio_tracks), (2, &mut seq.submix_tracks)] {
        for tr in tracks {
            changed |= stamp_track(tr, seq_id, kind_tag, seen);
        }
    }
    for ct in &mut seq.caption_tracks {
        changed |= stamp_uid(&mut ct.uid, seen, "caption_track", &[seq_id, ct.id.0]);
        for c in &mut ct.captions {
            changed |= stamp_uid(&mut c.uid, seen, "caption", &[seq_id, ct.id.0, c.id.0]);
        }
    }
    changed
}
