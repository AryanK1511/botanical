use filmcraft_project::{EntityUid, Sequence, TrackKind};
use filmcraft_time::{Tick, format_time};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeStamp {
    pub tick: Tick,
    pub timecode: String,
}

impl TimeStamp {
    pub(crate) fn at(sequence: &Sequence, tick: Tick) -> Self {
        let s = &sequence.settings;
        let display_tick = Tick(tick.0.saturating_add(s.frame_rate.tick_of(sequence.start_timecode).0));
        Self { tick, timecode: format_time(display_tick, s.frame_rate, s.drop_frame, s.display, s.sample_rate.into()) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

pub type SequenceStatus = ChangeKind;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldChange {
    pub field: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntityChange {
    pub uid: EntityUid,
    pub name: String,
    pub status: ChangeKind,
    pub fields: Vec<FieldChange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectChange {
    NameChanged { before: String, after: String },
    NotesChanged { before: String, after: String },
    SettingsChanged { fields: Vec<FieldChange> },
    CustomColorsChanged { fields: Vec<FieldChange> },
    Lut { id: String, name: String, status: ChangeKind, fields: Vec<FieldChange> },
    Transcript { item: EntityChange },
    Narration { item: EntityChange },
    SourceGraphic { item: EntityChange, effects: Vec<EffectChange> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BinChange {
    pub bin: EntityChange,
    pub search_bin: bool,
    pub added_items: Vec<EntityUid>,
    pub removed_items: Vec<EntityUid>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemChange {
    pub item: EntityChange,
    pub marker_changes: Vec<MarkerChange>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectDiff {
    pub project_changes: Vec<ProjectChange>,
    pub bin_changes: Vec<BinChange>,
    pub item_changes: Vec<ItemChange>,
    pub sequence_diffs: Vec<SequenceDiff>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SequenceDiff {
    pub sequence_uid: EntityUid,
    pub sequence_name: String,
    pub status: SequenceStatus,
    pub name_changed: Option<(String, String)>,
    pub item_fields: Vec<FieldChange>,
    pub settings_changed: Vec<FieldChange>,
    pub marks_changed: Vec<FieldChange>,
    pub master_audio_changed: Vec<FieldChange>,
    pub master_effect_changes: Vec<EffectChange>,
    pub track_reorders: Vec<TrackOrderChange>,
    pub track_diffs: Vec<TrackDiff>,
    pub ripple_shifts: Vec<RippleShift>,
    pub clip_changes: Vec<ClipChange>,
    pub clip_splits: Vec<ClipSplit>,
    pub clip_joins: Vec<ClipJoin>,
    pub transition_changes: Vec<TransitionChange>,
    pub caption_changes: Vec<CaptionChange>,
    pub caption_splits: Vec<CaptionSplit>,
    pub caption_joins: Vec<CaptionJoin>,
    pub marker_changes: Vec<MarkerChange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RippleShift {
    pub from_time: TimeStamp,
    pub to_time: Option<TimeStamp>,
    /// Cumulative offset relative to the original timeline in this region.
    pub delta: Tick,
    pub delta_seconds: f64,
    pub affected_tracks: Vec<EntityUid>,
    pub shifted_clips: Vec<EntityUid>,
    pub shifted_transitions: Vec<EntityUid>,
    pub shifted_captions: Vec<EntityUid>,
    pub shifted_markers: Vec<EntityUid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackType {
    Video,
    Audio,
    Submix,
    Caption,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackOrderChange {
    pub kind: TrackType,
    pub before: Vec<EntityUid>,
    pub after: Vec<EntityUid>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackDiff {
    pub track: EntityChange,
    pub kind: TrackType,
    pub effect_changes: Vec<EffectChange>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingKind {
    HeadTrim,
    TailTrim,
    Slip,
    Move,
    Retime,
    Combined,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimingChange {
    pub kind: TimingKind,
    pub old_start: TimeStamp,
    /// Start after factoring out the ripple offset.
    pub new_start: TimeStamp,
    pub old_duration: Tick,
    pub new_duration: Tick,
    pub old_source_in: Tick,
    pub new_source_in: Tick,
    pub old_speed: f64,
    pub new_speed: f64,
    pub old_reverse: bool,
    pub new_reverse: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: TimeStamp,
    pub duration: Tick,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipChange {
    pub clip_uid: EntityUid,
    pub name: String,
    pub status: ChangeKind,
    pub track_kind: TrackKind,
    pub track_uid: EntityUid,
    pub old_track_uid: Option<EntityUid>,
    pub moved_track: bool,
    pub before: Option<Span>,
    pub after: Option<Span>,
    pub timing: Option<TimingChange>,
    pub field_changes: Vec<FieldChange>,
    pub effect_changes: Vec<EffectChange>,
    pub marker_changes: Vec<MarkerChange>,
    pub shifted_by_ripple: Option<Tick>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitPieceDiff {
    pub uid: EntityUid,
    pub track_uid: EntityUid,
    pub start: TimeStamp,
    pub duration: Tick,
    pub source_in: Tick,
    pub extra_timing_change: Option<TimingChange>,
    pub field_changes: Vec<FieldChange>,
    pub effect_changes: Vec<EffectChange>,
    pub marker_changes: Vec<MarkerChange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipSplit {
    pub origin_uid: EntityUid,
    pub origin_name: String,
    pub track_kind: TrackKind,
    pub origin_track_uid: EntityUid,
    pub origin_start: TimeStamp,
    pub origin_duration: Tick,
    pub cut_times: Vec<TimeStamp>,
    pub pieces: Vec<SplitPieceDiff>,
    pub dropped_ranges: Vec<(TimeStamp, TimeStamp)>,
}

/// The same geometry as a split, with the result as origin and the old clips as pieces.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipJoin {
    pub sources: Vec<EntityUid>,
    pub result_uid: EntityUid,
    pub comparison: ClipSplit,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptionSplit {
    pub origin_uid: EntityUid,
    pub origin_text: String,
    pub origin_track_uid: EntityUid,
    pub origin: Span,
    pub cut_times: Vec<TimeStamp>,
    pub pieces: Vec<CaptionChange>,
    pub dropped_ranges: Vec<(TimeStamp, TimeStamp)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptionJoin {
    pub sources: Vec<EntityUid>,
    pub result_uid: EntityUid,
    pub comparison: CaptionSplit,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaptionChange {
    pub caption: EntityChange,
    pub old_track_uid: Option<EntityUid>,
    pub track_uid: EntityUid,
    pub before: Option<Span>,
    pub after: Option<Span>,
    pub shifted_by_ripple: Option<Tick>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransitionChange {
    pub transition: EntityChange,
    pub track_kind: TrackKind,
    pub old_track_uid: Option<EntityUid>,
    pub track_uid: EntityUid,
    pub before: Option<Span>,
    pub after: Option<Span>,
    pub effect_changes: Vec<EffectChange>,
    pub shifted_by_ripple: Option<Tick>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MarkerChange {
    pub marker: EntityChange,
    pub before: Option<Span>,
    pub after: Option<Span>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectChange {
    pub uid: EntityUid,
    pub effect: String,
    pub status: ChangeKind,
    pub order: Option<(usize, usize)>,
    pub fields: Vec<FieldChange>,
    pub params: Vec<ParamChange>,
    pub masks: Vec<MaskChange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamChange {
    pub param: String,
    pub status: ChangeKind,
    pub value: Option<FieldChange>,
    pub keyframes: Vec<KeyframeChange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeyframeChange {
    pub time: Tick,
    pub status: ChangeKind,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaskChange {
    pub mask: EntityChange,
    pub order: Option<(usize, usize)>,
    pub params: Vec<ParamChange>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStats {
    pub project_changes: usize,
    pub bins: usize,
    pub items: usize,
    pub sequences: usize,
    pub tracks: usize,
    pub ripple_shifts: usize,
    pub clips: usize,
    pub clip_splits: usize,
    pub clip_joins: usize,
    pub transitions: usize,
    pub captions: usize,
    pub caption_splits: usize,
    pub caption_joins: usize,
    pub markers: usize,
}
