use filmcraft_project::{Caption, EntityUid, Project, TrackItem, TrackKind, Transition};
use filmcraft_time::{Tick, TimeRange};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Author, CommitId, RevisionId};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectMergeOptions {
    pub check_invariants: bool,
}

impl Default for ProjectMergeOptions {
    fn default() -> Self {
        Self { check_invariants: true }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeStats {
    pub auto_merged_clips: usize,
    pub propagated_split_edits: usize,
    pub dual_splits_combined: usize,
    pub opposite_trims_combined: usize,
    pub slid_overlays: usize,
    pub slid_captions: usize,
    pub slid_markers: usize,
    pub slid_transitions: usize,
    pub auto_merged_effects: usize,
    pub auto_merged_keyframes: usize,
    pub conflicts: usize,
    pub warnings: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MergeWarning {
    StraddlesRipple { sequence_uid: EntityUid, entity_uid: EntityUid, entity_name: String, track_uid: Option<EntityUid>, ripple_cut: Tick, delta: Tick },
    TransitionDropped { sequence_uid: EntityUid, transition_uid: EntityUid, reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub id: String,
    pub sequence_uid: Option<EntityUid>,
    pub track_uid: Option<EntityUid>,
    pub time_range: Option<TimeRange>,
    pub summary: String,
    pub kind: ConflictKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Ours,
    Theirs,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldClip {
    pub track_uid: EntityUid,
    pub clip: TrackItem,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipTimingSnapshot {
    pub start: Tick,
    pub duration: Tick,
    pub source_in: Tick,
    pub speed: f64,
    pub reverse: bool,
    pub frame_hold: Option<Tick>,
}

impl From<&TrackItem> for ClipTimingSnapshot {
    fn from(clip: &TrackItem) -> Self {
        Self { start: clip.start, duration: clip.duration, source_in: clip.source_in, speed: clip.speed, reverse: clip.reverse, frame_hold: clip.frame_hold }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ConflictPayload {
    Clip(Box<TrackItem>),
    Caption(Caption),
    Value(Value),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SplitTimingConflict {
    pub side: Side,
    pub pieces: Vec<HeldClip>,
    pub unsplit: Box<HeldClip>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ConflictKind {
    CompetingTrim {
        clip_uid: EntityUid,
        track_uid: EntityUid,
        base: ClipTimingSnapshot,
        ours: ClipTimingSnapshot,
        theirs: ClipTimingSnapshot,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        split: Option<SplitTimingConflict>,
    },
    EditVsDelete {
        entity_uid: EntityUid,
        entity_kind: String,
        #[serde(default)]
        target: Vec<String>,
        edited_side: Side,
        #[serde(default)]
        owner_uid: Option<EntityUid>,
        base: Option<ConflictPayload>,
        surviving_payload: ConflictPayload,
    },
    TrackOverlap {
        track_uid: EntityUid,
        track_kind: TrackKind,
        kept_ours_uid: EntityUid,
        held_theirs_clips: Vec<HeldClip>,
        overlap: TimeRange,
    },
    CaptionOverlap {
        caption_track_uid: EntityUid,
        kept_ours_uid: EntityUid,
        held_theirs: Caption,
        overlap: TimeRange,
    },
    CompetingEffect {
        target_uid: EntityUid,
        #[serde(default)]
        target: Vec<String>,
        effect_uid: EntityUid,
        effect_id: String,
        param_id: Option<String>,
        mask_uid: Option<EntityUid>,
        keyframe_time: Option<Tick>,
        field: String,
        base_value: Option<Value>,
        ours_value: Value,
        theirs_value: Value,
    },
    CompetingSplit {
        origin_uid: EntityUid,
        track_uid: EntityUid,
        base_pieces: Vec<HeldClip>,
        ours_pieces: Vec<HeldClip>,
        theirs_pieces: Vec<HeldClip>,
    },
    LinkedSyncBroken {
        video_uid: EntityUid,
        audio_uid: EntityUid,
        expected_offset: Tick,
        actual_offset: Tick,
        reason: String,
        ours_starts: Option<(Tick, Tick)>,
        theirs_starts: Option<(Tick, Tick)>,
    },
    CompetingCaption {
        caption_uid: EntityUid,
        field: String,
        caption_track_uid: EntityUid,
        base: Option<Caption>,
        ours: Caption,
        theirs: Caption,
    },
    CompetingField {
        entity_uid: EntityUid,
        #[serde(default)]
        owner_uid: Option<EntityUid>,
        #[serde(default)]
        target: Vec<String>,
        field: String,
        base: Option<Value>,
        ours: Value,
        theirs: Value,
    },
    CompetingTransition {
        transition_uid: EntityUid,
        field: String,
        track_uid: EntityUid,
        base: Option<Box<Transition>>,
        ours: Box<Transition>,
        theirs: Box<Transition>,
    },
    CompetingProjectItem {
        item_uid: EntityUid,
        field: String,
        base: Option<Value>,
        ours: Value,
        theirs: Value,
    },
    NestCycle {
        sequence_uid: EntityUid,
        held_theirs_clip: Box<TrackItem>,
        track_uid: EntityUid,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectMergeResult {
    pub project: Project,
    pub conflicts: Vec<MergeConflict>,
    pub stats: MergeStats,
    pub warnings: Vec<MergeWarning>,
}

impl ProjectMergeResult {
    pub fn is_clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

#[derive(Clone, Debug)]
pub enum MergeSource {
    Branch(String),
    Commit(CommitId),
}

#[derive(Clone, Debug)]
pub struct MergeOptions {
    pub project: ProjectMergeOptions,
    pub allow_fast_forward: bool,
    pub auto_commit: bool,
    pub dry_run: bool,
    pub expected_head: Option<CommitId>,
    pub expected_revision: Option<RevisionId>,
    pub message: String,
    pub author: Author,
}

impl Default for MergeOptions {
    fn default() -> Self {
        Self {
            project: ProjectMergeOptions::default(),
            allow_fast_forward: true,
            auto_commit: true,
            dry_run: false,
            expected_head: None,
            expected_revision: None,
            message: "Merge checkpoints".into(),
            author: Author::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MergeOutcome {
    AlreadyUpToDate {
        head: CommitId,
    },
    FastForward {
        from: CommitId,
        to: CommitId,
    },
    Merged {
        base: CommitId,
        ours: CommitId,
        theirs: CommitId,
        commit: Option<CommitId>,
        working_revision: Option<RevisionId>,
        stats: MergeStats,
        warnings: Vec<MergeWarning>,
    },
    Conflicts {
        base: CommitId,
        ours: CommitId,
        theirs: CommitId,
        working_revision: Option<RevisionId>,
        project: Box<Project>,
        conflicts: Vec<MergeConflict>,
        stats: MergeStats,
        warnings: Vec<MergeWarning>,
    },
}
