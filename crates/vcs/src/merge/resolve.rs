use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use filmcraft_project::{Caption, ClipId, EntityUid, Project, Sequence, Track, TrackId, TrackKind, Transition};
use serde::{Deserialize, Serialize};

use super::{ConflictKind, ConflictPayload, HeldClip, MergeConflict, Side, invalid, tracks::apply_timing};
use crate::{Result, RevisionId, VcsError};

mod fields;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolutionStrategy {
    #[serde(rename = "current", alias = "ours")]
    Ours,
    #[serde(rename = "incoming", alias = "theirs")]
    Theirs,
    Both,
    #[serde(rename = "working", alias = "manual")]
    Manual,
}

impl ResolutionStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ours => "current",
            Self::Theirs => "incoming",
            Self::Both => "both",
            Self::Manual => "working",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolutionArtifacts {
    pub created_tracks: Vec<EntityUid>,
    pub inserted: Vec<EntityUid>,
    displaced_clips: Vec<HeldClip>,
    displaced_captions: Vec<(EntityUid, Caption)>,
    displaced_transitions: Vec<(EntityUid, Transition)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ConflictStatus {
    Open,
    Resolved { strategy: ResolutionStrategy, resolved_at: DateTime<Utc>, note: Option<String>, artifacts: ResolutionArtifacts },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackedConflict {
    pub conflict: MergeConflict,
    pub status: ConflictStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolutionReport {
    pub conflict_id: String,
    pub strategy: ResolutionStrategy,
    pub created_tracks: Vec<EntityUid>,
    pub remaining_open: usize,
}

#[derive(Clone, Debug, Default)]
pub struct ResolveOptions {
    pub expected_revision: Option<RevisionId>,
    pub note: Option<String>,
}

impl MergeConflict {
    pub fn available_strategies(&self) -> Vec<ResolutionStrategy> {
        use ConflictKind::*;
        use ResolutionStrategy::*;
        let mut result = vec![Ours, Theirs];
        let both = match &self.kind {
            CompetingTrim { .. } | TrackOverlap { .. } | CaptionOverlap { .. } | CompetingSplit { .. } | CompetingCaption { .. } => true,
            EditVsDelete { entity_kind, .. } => matches!(entity_kind.as_str(), "clip" | "split clip" | "caption"),
            CompetingField { field, .. } => field == "caption split",
            _ => false,
        };
        if both {
            result.push(Both);
        }
        result.push(Manual);
        result
    }
}

/// Apply one decision to a candidate. A failed decision leaves the supplied project unchanged.
pub fn resolve_project_conflict(project: &mut Project, tracked: &TrackedConflict, strategy: ResolutionStrategy) -> Result<ResolutionArtifacts> {
    let conflict = &tracked.conflict;
    let allowed = conflict.available_strategies();
    if !allowed.contains(&strategy) {
        return Err(VcsError::UnsupportedResolution {
            conflict_id: conflict.id.clone(),
            strategy: strategy.as_str().into(),
            allowed: allowed.into_iter().map(ResolutionStrategy::as_str).collect::<Vec<_>>().join(", "),
        });
    }
    let mut candidate = project.clone();
    let mut artifacts = ResolutionArtifacts::default();
    if strategy == ResolutionStrategy::Manual {
        if let ConflictStatus::Resolved { artifacts: previous, .. } = &tracked.status {
            artifacts = previous.clone();
        }
    } else {
        if let ConflictStatus::Resolved { artifacts, .. } = &tracked.status
            && let Some(seq) = conflict.sequence_uid
        {
            undo_placement(&mut candidate, seq, artifacts)?;
        }
        apply(&mut candidate, conflict, strategy, &mut artifacts)?;
        candidate.next_id = candidate.next_id.max(candidate.max_id().saturating_add(1));
    }
    validate_resolution(&candidate)?;
    *project = candidate;
    Ok(artifacts)
}

pub(crate) fn validate_resolution(project: &Project) -> Result<()> {
    super::validate(project)?;
    if project.next_id <= project.max_id() || matches!(crate::diff::stamped(project), std::borrow::Cow::Owned(_)) {
        return Err(invalid("project has an invalid next ID or missing or duplicate entity identities"));
    }
    for item in project.items.values() {
        if let Some(missing) = super::project_items::references(item).into_iter().find(|id| project.item(*id).is_none()) {
            return Err(invalid(format!("project item {:?} refers to missing item {}", item.name, missing.0)));
        }
    }
    for track in project.sequences().filter_map(|item| project.sequence(item.id)).flat_map(|seq| seq.all_tracks().chain(&seq.submix_tracks)) {
        if let Some(transition) = track
            .transitions
            .iter()
            .find(|tr| tr.from.is_none() && tr.to.is_none() || tr.from.into_iter().chain(tr.to).any(|endpoint| track.item(endpoint).is_none()))
        {
            return Err(invalid(format!("transition {} has a missing endpoint on {:?}", transition.id.0, track.name)));
        }
    }
    Ok(())
}

fn sequence(project: &mut Project, id: Option<EntityUid>) -> Result<&mut Sequence> {
    let item = project.sequences().find(|item| item.uid == id).map(|item| item.id);
    item.and_then(|id| project.sequence_mut(id)).ok_or_else(|| invalid("the conflict's sequence no longer exists"))
}

fn track_mut(seq: &mut Sequence, id: EntityUid) -> Result<&mut Track> {
    seq.video_tracks
        .iter_mut()
        .chain(&mut seq.audio_tracks)
        .chain(&mut seq.submix_tracks)
        .find(|track| track.uid == Some(id))
        .ok_or_else(|| invalid(format!("track {id} no longer exists")))
}

fn take_clips(seq: &mut Sequence, ids: &BTreeSet<EntityUid>, artifacts: &mut ResolutionArtifacts) {
    for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
        if let Some(track_uid) = track.uid {
            track.items.retain(|clip| {
                let remove = clip.uid.is_some_and(|id| ids.contains(&id));
                if remove {
                    artifacts.displaced_clips.push(HeldClip { track_uid, clip: clip.clone() });
                }
                !remove
            });
        }
    }
}

fn place_clip(seq: &mut Sequence, held: HeldClip) -> Result<()> {
    let track = track_mut(seq, held.track_uid)?;
    if let Some(blocker) = track.items.iter().find(|clip| clip.start < held.clip.end() && held.clip.start < clip.end()) {
        return Err(invalid(format!(
            "clip {:?} overlaps {:?} on {:?}; move the blocking clip or use a parallel track",
            held.clip.name, blocker.name, track.name
        )));
    }
    track.items.push(held.clip);
    track.sort();
    Ok(())
}

fn place_caption(seq: &mut Sequence, id: EntityUid, caption: Caption) -> Result<()> {
    let track = seq.caption_tracks.iter_mut().find(|track| track.uid == Some(id)).ok_or_else(|| invalid("the caption track no longer exists"))?;
    if let Some(blocker) = track.captions.iter().find(|c| c.start < caption.end() && caption.start < c.end()) {
        return Err(invalid(format!(
            "caption {:?} overlaps {:?} on {:?}; move the blocking caption or use a parallel track",
            caption.text, blocker.text, track.name
        )));
    }
    track.captions.push(caption);
    track.sort();
    Ok(())
}

fn take_captions(seq: &mut Sequence, ids: &BTreeSet<EntityUid>, artifacts: &mut ResolutionArtifacts) {
    for track in &mut seq.caption_tracks {
        if let Some(track_id) = track.uid {
            track.captions.retain(|caption| {
                let remove = caption.uid.is_some_and(|id| ids.contains(&id));
                if remove {
                    artifacts.displaced_captions.push((track_id, caption.clone()));
                }
                !remove
            });
        }
    }
}

fn undo_placement(project: &mut Project, seq_id: EntityUid, previous: &ResolutionArtifacts) -> Result<()> {
    if previous == &ResolutionArtifacts::default() {
        return Ok(());
    }
    let seq = sequence(project, Some(seq_id))?;
    let inserted = previous.inserted.iter().copied().collect();
    let mut removed = ResolutionArtifacts::default();
    take_clips(seq, &inserted, &mut removed);
    take_captions(seq, &inserted, &mut removed);
    for tracks in [&mut seq.video_tracks, &mut seq.audio_tracks, &mut seq.submix_tracks] {
        tracks.retain(|track| !track.uid.is_some_and(|uid| previous.created_tracks.contains(&uid)) || !track.items.is_empty() || !track.transitions.is_empty());
    }
    seq.caption_tracks.retain(|track| !track.uid.is_some_and(|uid| previous.created_tracks.contains(&uid)) || !track.captions.is_empty());
    for held in &previous.displaced_clips {
        place_clip(seq, held.clone())?;
    }
    for (id, caption) in &previous.displaced_captions {
        place_caption(seq, *id, caption.clone())?;
    }
    for (id, transition) in &previous.displaced_transitions {
        let track = track_mut(seq, *id)?;
        if !track.transitions.iter().any(|tr| tr.uid == transition.uid) {
            track.transitions.push(transition.clone());
            track.sort();
        }
    }
    Ok(())
}

fn reconcile_transitions(seq: &mut Sequence, artifacts: &mut ResolutionArtifacts) {
    for track in seq.video_tracks.iter_mut().chain(&mut seq.audio_tracks).chain(&mut seq.submix_tracks) {
        if let Some(id) = track.uid {
            track.transitions.retain(|tr| {
                let keep = tr.from.into_iter().chain(tr.to).all(|id| track.items.iter().any(|clip| clip.id == id));
                if !keep {
                    artifacts.displaced_transitions.push((id, tr.clone()));
                }
                keep
            });
        }
        track.sort();
    }
}

fn apply(project: &mut Project, conflict: &MergeConflict, strategy: ResolutionStrategy, artifacts: &mut ResolutionArtifacts) -> Result<()> {
    use ConflictKind::*;
    let theirs = strategy == ResolutionStrategy::Theirs;
    let both = strategy == ResolutionStrategy::Both;
    let seq_id = conflict.sequence_uid;
    match &conflict.kind {
        CompetingTrim { clip_uid, track_uid, ours, theirs: their_timing, split, .. } => {
            if let Some(split) = split {
                let unsplit = std::slice::from_ref(split.unsplit.as_ref());
                let (our_clips, their_clips) = if split.side == Side::Ours { (split.pieces.as_slice(), unsplit) } else { (unsplit, split.pieces.as_slice()) };
                choose_clips(project, seq_id, strategy, our_clips, their_clips, artifacts)?;
            } else {
                let mut clip = track_mut(sequence(project, seq_id)?, *track_uid)?
                    .items
                    .iter()
                    .find(|clip| clip.uid == Some(*clip_uid))
                    .cloned()
                    .ok_or_else(|| invalid("the clip no longer exists"))?;
                apply_timing(&mut clip, if theirs || both { *their_timing } else { *ours });
                if both {
                    let seq = sequence(project, seq_id)?;
                    let mut pair = vec![HeldClip { track_uid: *track_uid, clip }];
                    if let Some(link) = pair[0].clip.link {
                        let offset = their_timing.start - ours.start;
                        pair.extend(
                            seq.all_tracks()
                                .flat_map(|track| {
                                    track.items.iter().filter_map(move |clip| {
                                        if clip.uid == Some(*clip_uid) || clip.link != Some(link) {
                                            return None;
                                        }
                                        Some(HeldClip { track_uid: track.uid?, clip: clip.clone() })
                                    })
                                })
                                .map(|mut held| {
                                    held.clip.start += offset;
                                    held
                                }),
                        );
                    }
                    parallel_clips(project, seq_id, &pair, artifacts)?;
                } else {
                    replace_clips(sequence(project, seq_id)?, BTreeSet::from([*clip_uid]), &[HeldClip { track_uid: *track_uid, clip }], artifacts)?;
                }
            }
        }
        CompetingSplit { ours_pieces, theirs_pieces, .. } => choose_clips(project, seq_id, strategy, ours_pieces, theirs_pieces, artifacts)?,
        TrackOverlap { kept_ours_uid, held_theirs_clips, .. } => {
            if both {
                parallel_clips(project, seq_id, held_theirs_clips, artifacts)?;
            } else if theirs {
                let seq = sequence(project, seq_id)?;
                let link = seq.all_tracks().flat_map(|t| &t.items).find(|c| c.uid == Some(*kept_ours_uid)).and_then(|c| c.link);
                let mut remove = BTreeSet::from([*kept_ours_uid]);
                remove.extend(held_theirs_clips.iter().filter_map(|c| c.clip.uid));
                if let Some(link) = link {
                    for held in held_theirs_clips {
                        remove.extend(
                            track_mut(seq, held.track_uid)?
                                .items
                                .iter()
                                .filter(|c| c.link == Some(link) && c.start < held.clip.end() && held.clip.start < c.end())
                                .filter_map(|c| c.uid),
                        );
                    }
                }
                replace_clips(seq, remove, held_theirs_clips, artifacts)?;
            }
        }
        EditVsDelete { entity_uid, entity_kind, owner_uid, edited_side, surviving_payload, .. } if matches!(entity_kind.as_str(), "clip" | "split clip") => {
            let held = match surviving_payload {
                ConflictPayload::Clip(clip) => {
                    vec![HeldClip { track_uid: owner_uid.or(conflict.track_uid).ok_or_else(|| invalid("clip owner is missing"))?, clip: *clip.clone() }]
                }
                ConflictPayload::Value(value) => fields::decode(value.clone())?,
                _ => return Err(invalid("invalid clip resolution payload")),
            };
            if both {
                parallel_clips(project, seq_id, &held, artifacts)?;
            } else {
                let keep = theirs == (*edited_side == Side::Theirs);
                let ids = held.iter().filter_map(|h| h.clip.uid).chain([*entity_uid]).collect();
                replace_clips(sequence(project, seq_id)?, ids, if keep { &held } else { &[] }, artifacts)?;
            }
        }
        CaptionOverlap { caption_track_uid, kept_ours_uid, held_theirs, .. } => {
            if both {
                parallel_captions(project, seq_id, &[(*caption_track_uid, held_theirs.clone())], artifacts)?;
            } else if theirs {
                let seq = sequence(project, seq_id)?;
                take_captions(seq, &held_theirs.uid.into_iter().chain([*kept_ours_uid]).collect(), artifacts);
                place_caption(seq, *caption_track_uid, held_theirs.clone())?;
                artifacts.inserted.extend(held_theirs.uid);
            }
        }
        CompetingCaption { caption_track_uid, theirs: alternative, .. } if both => {
            parallel_captions(project, seq_id, &[(*caption_track_uid, alternative.clone())], artifacts)?;
        }
        EditVsDelete { entity_kind, surviving_payload, .. } if entity_kind == "caption" && both => {
            let (track, caption) = fields::caption_payload(surviving_payload, conflict.track_uid)?;
            parallel_captions(project, seq_id, &[(track, caption)], artifacts)?;
        }
        CompetingField { field, ours, theirs: alternate, .. } if field == "caption split" => {
            let decode = |value: &serde_json::Value| {
                fields::decode::<Vec<fields::CaptionLocation>>(value.clone()).map(|v| v.into_iter().map(|x| (x.track, x.value)).collect::<Vec<_>>())
            };
            let (ours, alternative) = (decode(ours)?, decode(alternate)?);
            if both {
                parallel_captions(project, seq_id, &alternative, artifacts)?;
            } else {
                let seq = sequence(project, seq_id)?;
                take_captions(seq, &ours.iter().chain(&alternative).filter_map(|(_, c)| c.uid).collect(), artifacts);
                for (track, caption) in if theirs { alternative } else { ours } {
                    artifacts.inserted.extend(caption.uid);
                    place_caption(seq, track, caption)?;
                }
            }
        }
        LinkedSyncBroken { video_uid, audio_uid, ours_starts, theirs_starts, .. } => {
            let (v, a) = (if theirs { theirs_starts } else { ours_starts }).ok_or_else(|| invalid("the selected branch has no linked pair"))?;
            let seq = sequence(project, seq_id)?;
            for (id, start) in [(*video_uid, v), (*audio_uid, a)] {
                let track =
                    seq.all_tracks_mut().find(|track| track.items.iter().any(|c| c.uid == Some(id))).ok_or_else(|| invalid("linked clip no longer exists"))?;
                if track.locked && track.items.iter().any(|c| c.uid == Some(id) && c.start != start) {
                    return Err(invalid(format!("unlock track {:?} before moving its linked clip", track.name)));
                }
                if let Some(clip) = track.items.iter_mut().find(|c| c.uid == Some(id)) {
                    clip.start = start;
                }
                track.sort();
            }
        }
        NestCycle { held_theirs_clip, track_uid, .. } if theirs => {
            place_clip(sequence(project, seq_id)?, HeldClip { track_uid: *track_uid, clip: *held_theirs_clip.clone() })?;
            artifacts.inserted.extend(held_theirs_clip.uid);
            if let Some(cycle) = project.nest_cycle() {
                return Err(invalid(format!("break the nested sequence cycle before restoring this clip: {cycle:?}")));
            }
        }
        NestCycle { .. } => {}
        _ => fields::apply(project, conflict, theirs)?,
    }
    Ok(())
}

fn replace_clips(seq: &mut Sequence, remove: BTreeSet<EntityUid>, selected: &[HeldClip], artifacts: &mut ResolutionArtifacts) -> Result<()> {
    take_clips(seq, &remove, artifacts);
    for clip in selected {
        place_clip(seq, clip.clone())?;
        artifacts.inserted.extend(clip.clip.uid);
    }
    reconcile_transitions(seq, artifacts);
    Ok(())
}

fn choose_clips(
    project: &mut Project,
    seq_id: Option<EntityUid>,
    strategy: ResolutionStrategy,
    ours: &[HeldClip],
    theirs: &[HeldClip],
    artifacts: &mut ResolutionArtifacts,
) -> Result<()> {
    if strategy == ResolutionStrategy::Both {
        return parallel_clips(project, seq_id, theirs, artifacts);
    }
    let ids = ours.iter().chain(theirs).filter_map(|h| h.clip.uid).collect();
    replace_clips(sequence(project, seq_id)?, ids, if strategy == ResolutionStrategy::Theirs { theirs } else { ours }, artifacts)
}

fn parallel_clips(project: &mut Project, seq_id: Option<EntityUid>, clips: &[HeldClip], artifacts: &mut ResolutionArtifacts) -> Result<()> {
    let mut tracks = BTreeMap::new();
    let mut links = BTreeMap::new();
    for held in clips {
        let id = if let Some(id) = tracks.get(&held.track_uid) {
            *id
        } else {
            let numeric = TrackId(project.alloc_id());
            let seq = sequence(project, seq_id)?;
            let original = track_mut(seq, held.track_uid)?;
            let (kind, channels) = (original.kind, original.channels);
            let (target, prefix) = match kind {
                TrackKind::Video => (&mut seq.video_tracks, "V"),
                TrackKind::Audio => (&mut seq.audio_tracks, "A"),
            };
            let mut track = Track::new(numeric, kind, format!("{prefix}{} (incoming)", target.len() + 1));
            track.channels = channels;
            let id = track.uid.ok_or_else(|| invalid("new track has no identity"))?;
            target.push(track);
            tracks.insert(held.track_uid, id);
            artifacts.created_tracks.push(id);
            id
        };
        let mut clip = held.clip.clone();
        clip.id = ClipId(project.alloc_id());
        clip.reidentify_as_copy();
        clip.link = clip.link.map(|link| *links.entry(link).or_insert_with(|| project.alloc_id()));
        clip.group = None;
        artifacts.inserted.extend(clip.uid);
        place_clip(sequence(project, seq_id)?, HeldClip { track_uid: id, clip })?;
    }
    Ok(())
}

fn parallel_captions(project: &mut Project, seq_id: Option<EntityUid>, captions: &[(EntityUid, Caption)], artifacts: &mut ResolutionArtifacts) -> Result<()> {
    let mut tracks = BTreeMap::new();
    for (source, caption) in captions {
        let id = if let Some(id) = tracks.get(source) {
            *id
        } else {
            let numeric = TrackId(project.alloc_id());
            let seq = sequence(project, seq_id)?;
            let mut track = seq.caption_tracks.iter().find(|t| t.uid == Some(*source)).cloned().ok_or_else(|| invalid("caption track no longer exists"))?;
            let id = EntityUid::fresh();
            track.uid = Some(id);
            track.id = numeric;
            track.name = format!("C{} (incoming)", seq.caption_tracks.len() + 1);
            track.captions.clear();
            track.locked = false;
            seq.caption_tracks.push(track);
            tracks.insert(*source, id);
            artifacts.created_tracks.push(id);
            id
        };
        let mut caption = caption.clone();
        caption.id = ClipId(project.alloc_id());
        caption.reidentify_as_copy();
        artifacts.inserted.extend(caption.uid);
        place_caption(sequence(project, seq_id)?, id, caption)?;
    }
    Ok(())
}
