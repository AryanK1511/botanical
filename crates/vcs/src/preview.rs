//! Sample and render aligned, ephemeral visual comparisons of a project diff.

use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{EffectKind, EntityUid, ItemId, Project, Sequence, TrackItem, TrackKind, find_effect};
use filmcraft_render::{RenderOptions, SourceProvider, output_size, render_sequence_rgba8};
use filmcraft_time::Tick;
use serde::{Deserialize, Serialize};

use crate::diff::{ChangeKind, ClipSplit, EffectChange, FieldChange, ProjectChange, ProjectDiff, SequenceDiff, Span, TimeStamp, TimingKind, TrackType};
use crate::{Result, VcsError};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PreviewOptions {
    /// Maximum width of either frame. Frames keep their own aspect ratio.
    pub max_width: u32,
    /// Maximum number of sample pairs selected per sequence.
    pub max_previews_per_sequence: usize,
    /// Merge nearby candidates whose timestamps are close on both timelines.
    pub min_gap_seconds: f64,
    /// Include a combined PNG with the before frame on the left.
    pub side_by_side: bool,
    /// Sample caption edits and render visible caption overlays.
    pub include_captions: bool,
    /// Omit pairs with identical dimensions and RGBA bytes.
    pub skip_identical: bool,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self { max_width: 640, max_previews_per_sequence: 8, min_gap_seconds: 1.0, side_by_side: true, include_captions: true, skip_identical: false }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplePoint {
    pub sequence_uid: EntityUid,
    pub sequence_name: String,
    pub before_time: TimeStamp,
    pub after_time: TimeStamp,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiffPreview {
    pub sample: SamplePoint,
    /// Maximum width and height across the two frames.
    pub width: u32,
    pub height: u32,
    pub changed_pixel_ratio: f32,
    pub mean_abs_diff: f32,
    #[serde(skip)]
    pub before_png: Vec<u8>,
    #[serde(skip)]
    pub after_png: Vec<u8>,
    #[serde(skip)]
    pub side_by_side_png: Option<Vec<u8>>,
}

type Sequences<'a> = BTreeMap<EntityUid, (ItemId, &'a Sequence)>;

fn sequences(project: &Project) -> Sequences<'_> {
    project.sequences().filter_map(|item| Some((item.uid?, (item.id, item.as_sequence()?)))).collect()
}

/// Select visual changes and pair timestamps from the two timeline versions.
pub fn extract_visual_sample_points(old: &Project, new: &Project, diff: &ProjectDiff, opts: &PreviewOptions) -> Vec<SamplePoint> {
    let old = crate::diff::stamped(old);
    let new = crate::diff::stamped(new);
    sample_points(&old, &new, diff, opts)
}

fn sample_points(old: &Project, new: &Project, diff: &ProjectDiff, opts: &PreviewOptions) -> Vec<SamplePoint> {
    let before = sequences(old);
    let after = sequences(new);
    let seq_diffs: BTreeMap<_, _> = diff.sequence_diffs.iter().map(|s| (s.sequence_uid, s)).collect();
    let assets = VisualAssets::new(diff, old, new);
    let ids: BTreeSet<_> = before.keys().chain(after.keys()).copied().collect();
    let mut samples = Vec::new();
    for uid in ids {
        let a = before.get(&uid).copied();
        let b = after.get(&uid).copied();
        let Some((id, seq)) = b.or(a) else { continue };
        let seq_diff = seq_diffs.get(&uid).copied();
        let mut scene = Scene {
            uid,
            name: (if b.is_some() { new } else { old }).item(id).map_or("", |i| &i.name),
            old: a.map_or(seq, |(_, s)| s),
            new: b.map_or(seq, |(_, s)| s),
            diff: seq_diff,
            points: Vec::new(),
        };
        if let Some(change) = seq_diff {
            scene.timeline(change, opts);
        }
        scene.asset_changes(old, new, &assets);
        samples.extend(select(scene.points, opts));
    }
    samples
}

struct VisualAssets {
    items: BTreeSet<EntityUid>,
    luts: BTreeSet<String>,
}

impl VisualAssets {
    fn new(diff: &ProjectDiff, old: &Project, new: &Project) -> Self {
        let mut items: BTreeSet<_> = diff
            .item_changes
            .iter()
            .filter(|c| c.item.status != ChangeKind::Modified || c.item.fields.iter().any(visual_asset_field))
            .map(|c| c.item.uid)
            .collect();
        for change in &diff.project_changes {
            if let ProjectChange::SourceGraphic { item, .. } = change {
                items.insert(item.uid);
            }
        }
        // Clips referencing subclips are affected by a relink or interpretation change on the parent.
        for project in [old, new] {
            for item in project.items.values() {
                if project.resolve_media(item.id).is_some_and(|(id, _, _)| project.item(id).and_then(|item| item.uid).is_some_and(|uid| items.contains(&uid)))
                    && let Some(uid) = item.uid
                {
                    items.insert(uid);
                }
            }
        }
        let luts = diff
            .project_changes
            .iter()
            .filter_map(|change| match change {
                ProjectChange::Lut { id, status, fields, .. } if *status != ChangeKind::Modified || has_field(fields, &["format", "text"]) => Some(id.clone()),
                _ => None,
            })
            .collect();
        Self { items, luts }
    }

    fn contains(&self, project: &Project, clip: &filmcraft_project::TrackItem) -> bool {
        project.item(clip.item).and_then(|i| i.uid).is_some_and(|uid| self.items.contains(&uid))
            || (!self.luts.is_empty()
                && clip.effects.iter().flat_map(|e| e.params.values()).any(|p| {
                    let uses_lut = |v: &filmcraft_project::ParamValue| matches!(v, filmcraft_project::ParamValue::Text(s) if s.strip_prefix("lib:").is_some_and(|id| self.luts.contains(id)));
                    uses_lut(&p.value) || p.keyframes.iter().any(|k| uses_lut(&k.value))
                }))
    }
}

fn visual_asset_field(field: &FieldChange) -> bool {
    let properties: &[&str] = match field.field.as_str() {
        "info" => &["video", "duration", "kind"],
        "interpret" => &["frame_rate", "par", "ignore_alpha", "invert_alpha", "color_space", "raw"],
        "media" | "offline" | "proxy" | "parent" | "range" | "kind" => return true,
        _ => return false,
    };
    properties.iter().any(|name| field.before.get(name) != field.after.get(name))
}

struct Scene<'a> {
    uid: EntityUid,
    name: &'a str,
    old: &'a Sequence,
    new: &'a Sequence,
    diff: Option<&'a SequenceDiff>,
    points: Vec<SamplePoint>,
}

impl Scene<'_> {
    fn add(&mut self, before: Tick, after: Tick, reason: impl Into<String>) {
        self.points.push(SamplePoint {
            sequence_uid: self.uid,
            sequence_name: self.name.into(),
            before_time: TimeStamp::at(self.old, before.max(Tick::ZERO)),
            after_time: TimeStamp::at(self.new, after.max(Tick::ZERO)),
            reasons: vec![reason.into()],
        });
    }

    fn after(&self, before: Tick) -> Tick {
        self.diff
            .into_iter()
            .flat_map(|s| &s.ripple_shifts)
            .find(|s| s.from_time.tick <= before && s.to_time.as_ref().is_none_or(|end| before < end.tick))
            .map_or(before, |s| before + s.delta)
    }

    fn before(&self, after: Tick) -> Tick {
        self.diff
            .into_iter()
            .flat_map(|s| &s.ripple_shifts)
            .rev()
            .find(|s| s.from_time.tick + s.delta <= after && s.to_time.as_ref().is_none_or(|end| after < end.tick + s.delta))
            .map_or(after, |s| after - s.delta)
    }

    fn pair(&mut self, a: Option<Tick>, b: Option<Tick>, reason: impl Into<String>) {
        match (a, b) {
            (Some(a), Some(b)) => self.add(a, b, reason),
            (None, Some(b)) => self.add(self.before(b), b, reason),
            (Some(a), None) => self.add(a, self.after(a), reason),
            (None, None) => {}
        }
    }

    fn spans(&mut self, a: Option<&Span>, b: Option<&Span>, reason: impl Into<String>) {
        self.pair(a.map(midpoint), b.map(midpoint), reason);
    }

    fn timeline(&mut self, diff: &SequenceDiff, opts: &PreviewOptions) {
        let before = video_clips(self.old);
        let after = video_clips(self.new);
        for clip in &diff.clip_changes {
            if clip.track_kind != TrackKind::Video {
                continue;
            }
            let effects = visual_effects(&clip.effect_changes);
            if clip.status != ChangeKind::Modified || clip.timing.is_some() || clip.moved_track || visual_clip_fields(&clip.field_changes) || effects {
                let (a, b) = clip_sample(clip, before.get(&clip.clip_uid).copied(), after.get(&clip.clip_uid).copied());
                self.pair(a, b, format!("Clip {}", clip.name));
            }
        }
        for split in &diff.clip_splits {
            self.split(split, false);
        }
        for join in &diff.clip_joins {
            self.split(&join.comparison, true);
        }
        for transition in &diff.transition_changes {
            if transition.track_kind == TrackKind::Video {
                self.spans(transition.before.as_ref(), transition.after.as_ref(), format!("Transition {}", transition.transition.name));
            }
        }
        if opts.include_captions {
            self.captions(diff);
        }
        self.sequence_changes(diff, opts.include_captions);
    }

    fn split(&mut self, split: &ClipSplit, reverse: bool) {
        if split.track_kind != TrackKind::Video {
            return;
        }
        let name = &split.origin_name;
        for piece in &split.pieces {
            if piece.track_uid != split.origin_track_uid
                || piece.extra_timing_change.is_some()
                || visual_clip_fields(&piece.field_changes)
                || visual_effects(&piece.effect_changes)
            {
                let start = piece.extra_timing_change.as_ref().map_or(piece.start.tick, |t| t.old_start.tick);
                let a = start + piece.duration / 2;
                let b = piece.start.tick + piece.duration / 2;
                if reverse {
                    self.add(b, a, format!("Joined piece of {name}"));
                } else {
                    self.add(a, b, format!("Split piece of {name}"));
                }
            }
        }
        for (a, b) in &split.dropped_ranges {
            let t = a.tick + (b.tick - a.tick) / 2;
            if reverse {
                self.pair(None, Some(t), format!("Joined range of {name}"));
            } else {
                self.pair(Some(t), None, format!("Removed range of {name}"));
            }
        }
    }

    fn captions(&mut self, diff: &SequenceDiff) {
        for caption in &diff.caption_changes {
            if caption.caption.status != ChangeKind::Modified || has_field(&caption.caption.fields, &["text", "start", "duration", "track"]) {
                self.spans(caption.before.as_ref(), caption.after.as_ref(), "Caption changed");
            }
        }
        for (reverse, lineage) in diff.caption_splits.iter().map(|s| (false, s)).chain(diff.caption_joins.iter().map(|j| (true, &j.comparison))) {
            for piece in &lineage.pieces {
                if has_field(&piece.caption.fields, &["text", "track"]) {
                    let (a, b) = if reverse { (&piece.after, &piece.before) } else { (&piece.before, &piece.after) };
                    self.spans(a.as_ref(), b.as_ref(), "Caption piece changed");
                }
            }
            for (a, b) in &lineage.dropped_ranges {
                let time = a.tick + (b.tick - a.tick) / 2;
                if reverse {
                    self.pair(None, Some(time), "Joined caption range");
                } else {
                    self.pair(Some(time), None, "Removed caption range");
                }
            }
        }
    }

    fn sequence_changes(&mut self, diff: &SequenceDiff, captions: bool) {
        if has_field(&diff.settings_changed, &["width", "height", "par", "color", "working_space"])
            || visual_effects(&diff.master_effect_changes)
            || has_field(&diff.marks_changed, &["multicam", "merged"])
            || diff.track_reorders.iter().any(|r| r.kind == TrackType::Video || (captions && r.kind == TrackType::Caption))
        {
            self.pair(None, Some(first_frame(self.new)), "Sequence picture changed");
        }
        for track in &diff.track_diffs {
            let uid = Some(track.track.uid);
            let found = match track.kind {
                TrackType::Video if has_field(&track.track.fields, &["enabled", "muted", "solo", "kind"]) || visual_effects(&track.effect_changes) => {
                    self.new.video_tracks.iter().find(|t| t.uid == uid).and_then(|t| t.items.first()).map(|c| c.start + c.duration / 2)
                }
                TrackType::Caption if captions && has_field(&track.track.fields, &["style", "enabled", "format"]) => {
                    self.new.caption_tracks.iter().find(|t| t.uid == uid).and_then(|t| t.captions.first()).map(|c| c.start + c.duration / 2)
                }
                _ => None,
            };
            if let Some(t) = found {
                self.pair(None, Some(t), "Track picture changed");
            }
        }
    }

    fn asset_changes(&mut self, old: &Project, new: &Project, assets: &VisualAssets) {
        if assets.items.is_empty() && assets.luts.is_empty() {
            return;
        }
        let clips = |seq: &Sequence| -> BTreeMap<_, _> {
            seq.video_tracks.iter().flat_map(|t| &t.items).filter_map(|c| Some((c.uid?, (c.start, c.duration)))).collect()
        };
        let before = clips(self.old);
        let after = clips(self.new);
        let changed: BTreeSet<_> = [(old, self.old), (new, self.new)]
            .into_iter()
            .flat_map(|(p, s)| s.video_tracks.iter().flat_map(|t| &t.items).filter(move |c| assets.contains(p, c)).filter_map(|c| c.uid))
            .collect();
        for uid in changed {
            let time = |span: &(Tick, Tick)| span.0 + span.1 / 2;
            self.pair(before.get(&uid).map(time), after.get(&uid).map(time), "Clip source changed");
        }
    }
}

fn video_clips(seq: &Sequence) -> BTreeMap<EntityUid, &TrackItem> {
    seq.video_tracks.iter().flat_map(|t| &t.items).filter_map(|c| Some((c.uid?, c))).collect()
}

fn first_frame(s: &Sequence) -> Tick {
    s.video_tracks
        .iter()
        .filter(|t| t.enabled)
        .flat_map(|t| &t.items)
        .filter(|c| c.enabled)
        .min_by_key(|c| c.start)
        .map_or(Tick::ZERO, |c| c.start + c.duration / 2)
}

fn has_field(fields: &[FieldChange], names: &[&str]) -> bool {
    fields.iter().any(|f| names.contains(&f.field.as_str()))
}

fn visual_clip_fields(fields: &[FieldChange]) -> bool {
    has_field(fields, &["item", "enabled", "frame_hold", "scale_to_frame", "multicam", "time_interpolation", "hold_filters", "field_options", "graphic"])
}

fn visual_effects(effects: &[EffectChange]) -> bool {
    effects.iter().any(visual_effect)
}

fn visual_effect(effect: &EffectChange) -> bool {
    find_effect(&effect.effect).is_none_or(|e| matches!(e.kind, EffectKind::Video | EffectKind::VideoTransition))
}

fn midpoint(s: &Span) -> Tick {
    s.start.tick + s.duration / 2
}

fn clip_sample(clip: &crate::diff::ClipChange, before: Option<&TrackItem>, after: Option<&TrackItem>) -> (Option<Tick>, Option<Tick>) {
    let (Some(a), Some(b)) = (&clip.before, &clip.after) else {
        return (clip.before.as_ref().map(midpoint), clip.after.as_ref().map(midpoint));
    };
    if let Some(timing) = &clip.timing
        && let Some((old, new)) = trim_sample(a, b, timing.kind, clip.shifted_by_ripple.unwrap_or(Tick::ZERO))
    {
        return (Some(old), Some(new));
    }
    if let Some(t) = clip
        .effect_changes
        .iter()
        .filter(|e| visual_effect(e))
        .flat_map(|e| e.params.iter().chain(e.masks.iter().flat_map(|m| &m.params)))
        .flat_map(|p| &p.keyframes)
        .map(|k| k.time)
        .min()
    {
        return (
            Some(before.map_or_else(|| midpoint(a), |clip| keyframe_on_timeline(clip, t))),
            Some(after.map_or_else(|| midpoint(b), |clip| keyframe_on_timeline(clip, t))),
        );
    }
    (Some(midpoint(a)), Some(midpoint(b)))
}

fn keyframe_on_timeline(clip: &TrackItem, media: Tick) -> Tick {
    let speed = clip.speed.abs();
    if !speed.is_finite() || speed == 0.0 || (clip.frame_hold.is_some() && clip.hold_filters) {
        return clip.start + clip.duration / 2;
    }
    let first = clip.effect_time_at(clip.start);
    let elapsed = if clip.reverse { first - media } else { media - first };
    let elapsed = Tick((elapsed.0 as f64 / speed).round() as i64);
    clip.start + elapsed.clamp(Tick::ZERO, (clip.duration - Tick(1)).max(Tick::ZERO))
}

fn trim_sample(a: &Span, b: &Span, kind: TimingKind, shift: Tick) -> Option<(Tick, Tick)> {
    let old = a.start.tick;
    let new = b.start.tick - shift;
    let (x, y) = match kind {
        TimingKind::HeadTrim => (old, new),
        TimingKind::TailTrim => (old + a.duration, new + b.duration),
        _ => return None,
    };
    let time = x.min(y) + (x.max(y) - x.min(y)) / 2;
    Some((time, time + shift))
}

fn select(mut points: Vec<SamplePoint>, opts: &PreviewOptions) -> Vec<SamplePoint> {
    let cap = opts.max_previews_per_sequence;
    if cap == 0 {
        return Vec::new();
    }
    let gap = Tick::from_seconds_f64(opts.min_gap_seconds.max(0.0));
    points.sort_by_key(|s| (s.after_time.tick, s.before_time.tick));
    let mut clusters: Vec<SamplePoint> = Vec::new();
    for mut p in points {
        if let Some(last) = clusters
            .last_mut()
            .filter(|s| (p.after_time.tick - s.after_time.tick) <= gap && (p.before_time.tick - s.before_time.tick).0.unsigned_abs() <= gap.0 as u64)
        {
            last.reasons.append(&mut p.reasons);
        } else {
            clusters.push(p);
        }
    }
    for c in &mut clusters {
        c.reasons.sort_unstable();
        c.reasons.dedup();
    }
    let len = clusters.len();
    if len <= cap {
        return clusters;
    }
    if cap == 1 {
        return clusters.into_iter().skip(len / 2).take(1).collect();
    }
    let selected: BTreeSet<_> = (0..cap).map(|i| i * (len - 1) / (cap - 1)).collect();
    clusters.into_iter().enumerate().filter_map(|(i, p)| selected.contains(&i).then_some(p)).collect()
}

/// Render comparisons with each snapshot's own source provider.
pub fn render_diff_previews(
    old: &Project,
    new: &Project,
    diff: &ProjectDiff,
    before_sources: &dyn SourceProvider,
    after_sources: &dyn SourceProvider,
    opts: &PreviewOptions,
) -> Result<Vec<DiffPreview>> {
    let old = crate::diff::stamped(old);
    let new = crate::diff::stamped(new);
    let a = sequences(&old);
    let b = sequences(&new);
    let mut previews = Vec::new();
    for sample in sample_points(&old, &new, diff, opts) {
        let before = a.get(&sample.sequence_uid).copied();
        let after = b.get(&sample.sequence_uid).copied();
        let mut left = render(&old, before, sample.before_time.tick, before_sources, opts)?;
        let mut right = render(&new, after, sample.after_time.tick, after_sources, opts)?;
        if left.is_none() {
            left = right.as_ref().map(Frame::blank);
        }
        if right.is_none() {
            right = left.as_ref().map(Frame::blank);
        }
        if let (Some(left), Some(right)) = (left, right)
            && let Some(preview) = comparison(sample, left, right, opts)?
        {
            previews.push(preview);
        }
    }
    Ok(previews)
}

struct Frame {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

const BLACK: [u8; 4] = [0, 0, 0, 255];
const MAX_FRAME_PIXELS: usize = 16_777_216;

impl Frame {
    fn blank(other: &Self) -> Self {
        Self { width: other.width, height: other.height, pixels: BLACK.repeat(other.width * other.height) }
    }

    fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return BLACK;
        }
        let offset = (y * self.width + x) * 4;
        self.pixels.get(offset..offset + 4).and_then(|s| s.try_into().ok()).unwrap_or(BLACK)
    }

    fn png(&self) -> Result<Vec<u8>> {
        let mut png = Vec::new();
        craft_png::write_8bit(&mut png, self.width as u32, self.height as u32, craft_png::Layout::Rgba, &self.pixels)
            .map_err(|error| preview_error(error.to_string()))?;
        Ok(png)
    }
}

fn preview_error(detail: impl Into<String>) -> VcsError {
    VcsError::Preview { detail: detail.into() }
}

fn render(project: &Project, seq: Option<(ItemId, &Sequence)>, t: Tick, sources: &dyn SourceProvider, opts: &PreviewOptions) -> Result<Option<Frame>> {
    let Some((id, seq)) = seq else { return Ok(None) };
    let scale = (opts.max_width.max(1) as f32 / seq.settings.width.max(1) as f32).min(1.0);
    let (width, height) = output_size(seq, scale);
    // The compositor uses floating-point RGBA buffers. Bound allocation even for malformed aspect ratios.
    if width.saturating_mul(height) > MAX_FRAME_PIXELS {
        return Err(preview_error("frame exceeds the 16 megapixel preview limit"));
    }
    let opts = RenderOptions { scale, captions: opts.include_captions, ..RenderOptions::default() };
    let (width, height, pixels) = render_sequence_rgba8(project, id, t, opts, sources);
    Ok(Some(Frame { width, height, pixels }))
}

fn comparison(sample: SamplePoint, left: Frame, right: Frame, opts: &PreviewOptions) -> Result<Option<DiffPreview>> {
    let width = left.width.max(right.width);
    let height = left.height.max(right.height);
    if width.saturating_mul(height) > MAX_FRAME_PIXELS {
        return Err(preview_error("combined frame bounds exceed the 16 megapixel preview limit"));
    }
    if opts.skip_identical && left.width == right.width && left.height == right.height && left.pixels == right.pixels {
        return Ok(None);
    }
    let mut changed = 0u64;
    let mut total = 0u64;
    for y in 0..height {
        for x in 0..width {
            let diff = left.pixel(x, y).into_iter().zip(right.pixel(x, y)).map(|(a, b)| a.abs_diff(b));
            changed += u64::from(diff.clone().any(|d| d > 1));
            total += diff.map(u64::from).sum::<u64>();
        }
    }
    let area = (width * height) as f32;
    let side_by_side_png = opts.side_by_side.then(|| side_by_side(&left, &right).png()).transpose()?;
    Ok(Some(DiffPreview {
        sample,
        width: width as u32,
        height: height as u32,
        changed_pixel_ratio: changed as f32 / area,
        mean_abs_diff: total as f32 / (area * 4.0 * 255.0),
        before_png: left.png()?,
        after_png: right.png()?,
        side_by_side_png,
    }))
}

fn side_by_side(left: &Frame, right: &Frame) -> Frame {
    let width = left.width + 2 + right.width;
    let height = left.height.max(right.height);
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..left.width {
            pixels.extend_from_slice(&left.pixel(x, y));
        }
        pixels.extend_from_slice(&[48, 48, 48, 255, 48, 48, 48, 255]);
        for x in 0..right.width {
            pixels.extend_from_slice(&right.pixel(x, y));
        }
    }
    Frame { width, height, pixels }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WrittenPreview {
    pub sample: SamplePoint,
    pub width: u32,
    pub height: u32,
    pub changed_pixel_ratio: f32,
    pub mean_abs_diff: f32,
    pub before: String,
    pub after: String,
    pub side_by_side: Option<String>,
}

/// Write PNGs and a manifest of their relative filenames and sample metadata.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_previews(previews: &[DiffPreview], out_dir: &std::path::Path) -> Result<Vec<WrittenPreview>> {
    std::fs::create_dir_all(out_dir)?;
    let mut written = Vec::new();
    for (i, preview) in previews.iter().enumerate() {
        let prefix = format!("{:03}", i + 1);
        let write = |suffix: &str, bytes: &[u8]| -> Result<String> {
            if bytes.is_empty() {
                return Err(preview_error("preview has no image bytes"));
            }
            let name = format!("{prefix}_{suffix}.png");
            filmcraft_format::atomic_write(&out_dir.join(&name), bytes)?;
            Ok(name)
        };
        written.push(WrittenPreview {
            sample: preview.sample.clone(),
            width: preview.width,
            height: preview.height,
            changed_pixel_ratio: preview.changed_pixel_ratio,
            mean_abs_diff: preview.mean_abs_diff,
            before: write("before", &preview.before_png)?,
            after: write("after", &preview.after_png)?,
            side_by_side: preview.side_by_side_png.as_deref().map(|png| write("compare", png)).transpose()?,
        });
    }
    let manifest = serde_json::to_vec_pretty(&written).map_err(|error| preview_error(error.to_string()))?;
    filmcraft_format::atomic_write(&out_dir.join("manifest.json"), &manifest)?;
    Ok(written)
}
