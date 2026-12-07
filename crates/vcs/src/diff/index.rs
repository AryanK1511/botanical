use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{
    Bin, BinEntry, Caption, CaptionTrack, ClipId, EffectInstance, EntityUid, ItemId, ItemKind, Marker, Project, ProjectItem, Sequence, Track, TrackId,
    TrackItem, Transition,
};

type Uid = EntityUid;

pub(crate) fn stamped(project: &Project) -> Cow<'_, Project> {
    if StampCheck::default().project(project) {
        return Cow::Borrowed(project);
    }
    let mut owned = project.clone();
    owned.ensure_entity_uids();
    Cow::Owned(owned)
}

#[derive(Default)]
struct StampCheck(BTreeSet<Uid>);

impl StampCheck {
    fn has(&mut self, uid: Option<Uid>) -> bool {
        uid.is_some_and(|uid| !uid.is_zero() && self.0.insert(uid))
    }

    fn bin(&mut self, bin: &Bin) -> bool {
        self.has(bin.uid)
            && bin.children.iter().all(|child| match child {
                BinEntry::Bin(bin) => self.bin(bin),
                BinEntry::Item(_) => true,
            })
    }

    fn project(&mut self, project: &Project) -> bool {
        self.bin(&project.root)
            && project.search_bins.iter().all(|bin| self.has(bin.uid))
            && project.items.values().all(|item| {
                self.has(item.uid)
                    && match &item.kind {
                        ItemKind::Media(media) => media.markers.iter().all(|m| self.has(m.uid)),
                        ItemKind::Sequence(seq) => self.sequence(seq),
                        _ => true,
                    }
            })
            && project.source_graphics.values().all(|graphic| stamped_effects(&graphic.layers))
    }

    fn sequence(&mut self, seq: &Sequence) -> bool {
        seq.markers.iter().all(|m| self.has(m.uid))
            && stamped_effects(&seq.master_effects)
            && seq.all_tracks().chain(&seq.submix_tracks).all(|track| self.track(track))
            && seq.caption_tracks.iter().all(|track| self.has(track.uid) && track.captions.iter().all(|c| self.has(c.uid)))
    }

    fn track(&mut self, track: &Track) -> bool {
        self.has(track.uid)
            && stamped_effects(&track.effects)
            && track.items.iter().all(|clip| self.has(clip.uid) && stamped_effects(&clip.effects) && unique(clip.markers.iter().map(|m| m.uid)))
            && track.transitions.iter().all(|t| self.has(t.uid) && stamped_effects(std::slice::from_ref(&t.effect)))
    }
}

fn unique(uids: impl Iterator<Item = Option<Uid>>) -> bool {
    let mut check = StampCheck::default();
    uids.into_iter().all(|uid| check.has(uid))
}

fn stamped_effects(effects: &[EffectInstance]) -> bool {
    unique(effects.iter().map(|e| e.uid)) && effects.iter().all(|e| unique(e.masks.iter().map(|m| m.uid)))
}

pub(super) fn keys<K: Copy + Ord, A, B>(a: &BTreeMap<K, A>, b: &BTreeMap<K, B>) -> impl Iterator<Item = K> {
    a.keys().chain(b.keys()).copied().collect::<BTreeSet<_>>().into_iter()
}

pub(super) fn by_uid<'a, T: 'a>(values: impl IntoIterator<Item = &'a T>, uid: impl Fn(&T) -> Option<Uid>) -> BTreeMap<Uid, &'a T> {
    values.into_iter().filter_map(|v| Some((uid(v)?, v))).collect()
}

pub(super) fn order_change<T: Copy + Ord>(old: &[T], new: &[T]) -> Option<(Vec<T>, Vec<T>)> {
    let old_set: BTreeSet<_> = old.iter().collect();
    let new_set: BTreeSet<_> = new.iter().collect();
    let before: Vec<_> = old.iter().copied().filter(|v| new_set.contains(v)).collect();
    let after: Vec<_> = new.iter().copied().filter(|v| old_set.contains(v)).collect();
    (before != after).then_some((before, after))
}

#[derive(Default)]
pub(super) struct ProjectIndex<'a> {
    pub items: BTreeMap<Uid, &'a ProjectItem>,
    pub bins: BTreeMap<Uid, (&'a Bin, Option<Uid>)>,
    item_ids: BTreeMap<ItemId, Uid>,
}

impl<'a> ProjectIndex<'a> {
    pub fn new(project: &'a Project) -> Self {
        let mut index = Self { items: by_uid(project.items.values(), |item| item.uid), ..Self::default() };
        index.item_ids = project.items.iter().filter_map(|(id, item)| Some((*id, item.uid?))).collect();
        index.add_bin(&project.root, None);
        index
    }

    fn add_bin(&mut self, bin: &'a Bin, parent: Option<Uid>) {
        if let Some(uid) = bin.uid {
            self.bins.insert(uid, (bin, parent));
            for child in &bin.children {
                if let BinEntry::Bin(child) = child {
                    self.add_bin(child, Some(uid));
                }
            }
        }
    }

    pub fn item(&self, id: ItemId) -> Uid {
        self.item_ids.get(&id).copied().unwrap_or_else(|| Uid::deterministic("missing_item", &[id.0]))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Located<'a, T, U = Track> {
    pub value: &'a T,
    pub track: &'a U,
    pub track_uid: Uid,
}

#[derive(Default)]
pub(super) struct SequenceIndex<'a> {
    pub tracks: BTreeMap<Uid, &'a Track>,
    pub caption_tracks: BTreeMap<Uid, &'a CaptionTrack>,
    pub clips: BTreeMap<Uid, Located<'a, TrackItem>>,
    pub transitions: BTreeMap<Uid, Located<'a, Transition>>,
    pub captions: BTreeMap<Uid, Located<'a, Caption, CaptionTrack>>,
    pub markers: BTreeMap<Uid, &'a Marker>,
    track_ids: BTreeMap<TrackId, Uid>,
    clip_ids: BTreeMap<ClipId, Uid>,
    links: BTreeMap<u64, BTreeSet<Uid>>,
    groups: BTreeMap<u64, BTreeSet<Uid>>,
}

impl<'a> SequenceIndex<'a> {
    pub fn new(sequence: Option<&'a Sequence>) -> Self {
        let Some(seq) = sequence else { return Self::default() };
        let mut index = Self {
            tracks: by_uid(seq.all_tracks().chain(&seq.submix_tracks), |t| t.uid),
            caption_tracks: by_uid(&seq.caption_tracks, |t| t.uid),
            markers: by_uid(&seq.markers, |m| m.uid),
            ..Self::default()
        };
        for (&track_uid, &track) in &index.tracks {
            index.track_ids.insert(track.id, track_uid);
            for value in &track.items {
                let Some(uid) = value.uid else { continue };
                index.clips.insert(uid, Located { value, track, track_uid });
                index.clip_ids.insert(value.id, uid);
                if let Some(link) = value.link {
                    index.links.entry(link).or_default().insert(uid);
                }
                if let Some(group) = value.group {
                    index.groups.entry(group).or_default().insert(uid);
                }
            }
            for value in &track.transitions {
                if let Some(uid) = value.uid {
                    index.transitions.insert(uid, Located { value, track, track_uid });
                }
            }
        }
        for (&track_uid, &track) in &index.caption_tracks {
            index.track_ids.insert(track.id, track_uid);
            for value in &track.captions {
                if let Some(uid) = value.uid {
                    index.captions.insert(uid, Located { value, track, track_uid });
                }
            }
        }
        index
    }

    pub fn track(&self, id: TrackId) -> Uid {
        self.track_ids.get(&id).copied().unwrap_or_else(|| Uid::deterministic("missing_track", &[id.0]))
    }

    pub fn clip(&self, id: ClipId) -> Uid {
        self.clip_ids.get(&id).copied().unwrap_or_else(|| Uid::deterministic("missing_clip", &[id.0]))
    }

    pub fn links(&self, clip: &TrackItem) -> Option<&BTreeSet<Uid>> {
        self.links.get(&clip.link?)
    }

    pub fn groups(&self, clip: &TrackItem) -> Option<&BTreeSet<Uid>> {
        self.groups.get(&clip.group?)
    }
}
