use filmcraft_project::{EntityUid, MixerStrip, ProjectItem, Sequence};
use filmcraft_time::Tick;

use super::effects::{diff_effects, diff_markers};
use super::index::{self, ProjectIndex, SequenceIndex};
use super::lineage::{Lineage, match_lineage};
use super::{
    ChangeKind, DiffOptions, FieldChange, SequenceDiff, Span, TimeStamp, TrackDiff, TrackOrderChange, TrackType, entity, field, optional_fields, project,
    shifts, status, timeline,
};

#[derive(Clone, Copy, Default)]
pub(super) struct Clocks<'a> {
    pub old: Option<&'a Sequence>,
    pub new: Option<&'a Sequence>,
}

impl Clocks<'_> {
    pub fn time(self, tick: Tick, after: bool) -> TimeStamp {
        let seq = if after { self.new.or(self.old) } else { self.old.or(self.new) };
        seq.map_or_else(
            || TimeStamp {
                tick,
                timecode: filmcraft_time::format_time(tick, filmcraft_time::FrameRate::new(24, 1), false, filmcraft_time::TimeDisplay::default(), 48_000),
            },
            |seq| TimeStamp::at(seq, tick),
        )
    }

    pub fn span(self, start: Tick, duration: Tick, after: bool) -> Span {
        Span { start: self.time(start, after), duration }
    }
}

pub(super) fn diff(
    uid: EntityUid,
    old: Option<&ProjectItem>,
    new: Option<&ProjectItem>,
    projects: (&ProjectIndex<'_>, &ProjectIndex<'_>),
    opts: &DiffOptions,
) -> Option<SequenceDiff> {
    let item = new.or(old)?;
    let clocks = Clocks { old: old.and_then(ProjectItem::as_sequence), new: new.and_then(ProjectItem::as_sequence) };
    let a = SequenceIndex::new(clocks.old);
    let b = SequenceIndex::new(clocks.new);
    let name_changed = old.zip(new).filter(|(a, b)| a.name != b.name).map(|(a, b)| (a.name.clone(), b.name.clone()));
    let mut item_fields = optional_fields(old, new, project::item_fields);
    item_fields.retain(|f| f.field != "name");
    let clip_lineage = if opts.detect_splits { match_lineage(&a.clips, &b.clips) } else { Lineage::default() };
    let caption_lineage = if opts.detect_splits { match_lineage(&a.captions, &b.captions) } else { Lineage::default() };
    let (ripple_shifts, applied) = if let Some(seq) = clocks.old.filter(|_| opts.collapse_shifts && clocks.new.is_some()) {
        shifts::detect(seq, &a, &b, &clip_lineage, &caption_lineage)
    } else {
        Default::default()
    };
    let clips = timeline::ClipContext { clocks, projects, indexes: (&a, &b), lineage: &clip_lineage };
    let (clip_splits, clip_joins) = clips.splits_and_joins();
    let (caption_splits, caption_joins) = timeline::caption_lineage(&a, &b, clocks, &caption_lineage);
    let diff = SequenceDiff {
        sequence_uid: uid,
        sequence_name: item.name.clone(),
        status: status(old, new),
        name_changed,
        item_fields,
        settings_changed: optional_fields(clocks.old, clocks.new, project::sequence_settings),
        marks_changed: optional_fields(clocks.old, clocks.new, |x, y| sequence_fields(x, y, &clips)),
        master_audio_changed: optional_fields(clocks.old, clocks.new, |x, y| {
            let mut out = fields!(x,y; master_volume_db);
            mixer(&mut out, &x.master_mixer, &y.master_mixer, (&a, &b));
            out
        }),
        master_effect_changes: diff_effects(clocks.old.map_or(&[], |s| &s.master_effects), clocks.new.map_or(&[], |s| &s.master_effects)),
        track_reorders: track_reorders(clocks),
        track_diffs: tracks(&a, &b, clocks),
        ripple_shifts,
        clip_changes: clips.changes(&applied),
        clip_splits,
        clip_joins,
        transition_changes: clips.transitions(&applied),
        caption_changes: timeline::captions(&a, &b, clocks, &caption_lineage, &applied),
        caption_splits,
        caption_joins,
        marker_changes: diff_markers(clocks.old.map_or(&[], |s| &s.markers), clocks.new.map_or(&[], |s| &s.markers), clocks, &applied),
    };
    (!diff.is_empty()).then_some(diff)
}

fn sequence_fields(x: &Sequence, y: &Sequence, context: &timeline::ClipContext<'_>) -> Vec<FieldChange> {
    let mut out = fields!(x,y; mark_in, mark_out, work_area, start_timecode, split);
    let (a, b) = context.indexes;
    let (old, new) = context.projects;
    field(&mut out, "multicam", &multicam(x, a, old), &multicam(y, b, new));
    let merged = |seq: &Sequence, index: &ProjectIndex<'_>| {
        seq.merged.as_ref().map(|m| (m.video.map(|id| index.item(id)), m.audio.iter().map(|id| index.item(*id)).collect::<Vec<_>>(), m.sync.clone()))
    };
    // Owned comparison values avoid tying project and sequence borrows to each other.
    field(&mut out, "merged", &merged(x, old), &merged(y, new));
    out
}

fn multicam(seq: &Sequence, index: &SequenceIndex<'_>, project: &ProjectIndex<'_>) -> Option<serde_json::Value> {
    let m = seq.multicam.as_ref()?;
    let cameras: Vec<_> = m
        .cameras
        .iter()
        .map(|c| {
            serde_json::json!({
                "name": c.name,
                "enabled": c.enabled,
                "video_track": c.video_track.map(|id| index.track(id)),
                "audio_tracks": c.audio_tracks.iter().map(|id| index.track(*id)).collect::<Vec<_>>(),
                "source": c.source.map(|id| project.item(id)),
            })
        })
        .collect();
    Some(serde_json::json!({ "audio": m.audio, "sync": m.sync, "cameras": cameras }))
}

fn mixer(out: &mut Vec<FieldChange>, a: &MixerStrip, b: &MixerStrip, (old, new): (&SequenceIndex<'_>, &SequenceIndex<'_>)) {
    for change in fields!(a,b; mode, lanes, record_arm, solo_safe, input_map) {
        out.push(FieldChange { field: format!("mixer.{}", change.field), ..change });
    }
    field(out, "mixer.output", &a.output.map(|id| old.track(id)), &b.output.map(|id| new.track(id)));
    let sends =
        |m: &MixerStrip, idx: &SequenceIndex<'_>| m.sends.iter().map(|s| (idx.track(s.target), s.level_db, s.pan, s.pre_fader, s.muted)).collect::<Vec<_>>();
    field(out, "mixer.sends", &sends(a, old), &sends(b, new));
}

fn track_reorders(clocks: Clocks<'_>) -> Vec<TrackOrderChange> {
    let Some((old, new)) = clocks.old.zip(clocks.new) else { return Vec::new() };
    let uids = |tracks: &[filmcraft_project::Track]| tracks.iter().filter_map(|t| t.uid).collect::<Vec<_>>();
    [
        (TrackType::Video, uids(&old.video_tracks), uids(&new.video_tracks)),
        (TrackType::Audio, uids(&old.audio_tracks), uids(&new.audio_tracks)),
        (TrackType::Submix, uids(&old.submix_tracks), uids(&new.submix_tracks)),
        (TrackType::Caption, old.caption_tracks.iter().filter_map(|t| t.uid).collect(), new.caption_tracks.iter().filter_map(|t| t.uid).collect()),
    ]
    .into_iter()
    .filter_map(|(kind, a, b)| {
        let (before, after) = index::order_change(&a, &b)?;
        Some(TrackOrderChange { kind, before, after })
    })
    .collect()
}

fn tracks(a: &SequenceIndex<'_>, b: &SequenceIndex<'_>, clocks: Clocks<'_>) -> Vec<TrackDiff> {
    let submix = index::by_uid(clocks.old.into_iter().chain(clocks.new).flat_map(|s| &s.submix_tracks), |t| t.uid);
    let mut changes: Vec<_> = index::keys(&a.tracks, &b.tracks)
        .filter_map(|uid| {
            let x = a.tracks.get(&uid).copied();
            let y = b.tracks.get(&uid).copied();
            let t = y.or(x)?;
            let kind = if submix.contains_key(&uid) {
                TrackType::Submix
            } else {
                match t.kind {
                    filmcraft_project::TrackKind::Video => TrackType::Video,
                    filmcraft_project::TrackKind::Audio => TrackType::Audio,
                }
            };
            let status = status(x, y);
            let fields = optional_fields(x, y, |x, y| {
                let mut out = fields!(x,y; name, kind, locked, sync_lock, enabled, muted, solo, channels, volume_db, pan, label);
                mixer(&mut out, &x.mixer, &y.mixer, (a, b));
                out
            });
            let effect_changes = diff_effects(x.map_or(&[], |t| &t.effects), y.map_or(&[], |t| &t.effects));
            (status != ChangeKind::Modified || !fields.is_empty() || !effect_changes.is_empty()).then(|| TrackDiff {
                track: entity(uid, &t.name, status, fields),
                kind,
                effect_changes,
            })
        })
        .collect();
    changes.extend(index::keys(&a.caption_tracks, &b.caption_tracks).filter_map(|uid| {
        let x = a.caption_tracks.get(&uid).copied();
        let y = b.caption_tracks.get(&uid).copied();
        let t = y.or(x)?;
        let status = status(x, y);
        let fields = optional_fields(x, y, |x, y| fields!(x,y; name, format, language, style, enabled, locked, sync_lock, vtt_blocks));
        (status != ChangeKind::Modified || !fields.is_empty()).then(|| TrackDiff {
            track: entity(uid, &t.name, status, fields),
            kind: TrackType::Caption,
            effect_changes: Vec::new(),
        })
    }));
    changes.sort_by_key(|t| (t.kind, t.track.uid));
    changes
}
