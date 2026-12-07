use std::fmt::Write as _;

use super::{ChangeKind, DiffStats, EffectChange, EntityChange, FieldChange, ProjectChange, ProjectDiff, SequenceDiff, Span};

impl ProjectDiff {
    pub fn is_empty(&self) -> bool {
        self.project_changes.is_empty() && self.bin_changes.is_empty() && self.item_changes.is_empty() && self.sequence_diffs.is_empty()
    }

    pub fn stats(&self) -> DiffStats {
        let mut stats = DiffStats {
            project_changes: self.project_changes.len(),
            bins: self.bin_changes.len(),
            items: self.item_changes.len(),
            sequences: self.sequence_diffs.len(),
            markers: self.item_changes.iter().map(|c| c.marker_changes.len()).sum(),
            ..DiffStats::default()
        };
        for seq in &self.sequence_diffs {
            stats.tracks += seq.track_diffs.len() + seq.track_reorders.len();
            stats.ripple_shifts += seq.ripple_shifts.len();
            stats.clips += seq.clip_changes.len();
            stats.clip_splits += seq.clip_splits.len();
            stats.clip_joins += seq.clip_joins.len();
            stats.transitions += seq.transition_changes.len();
            stats.captions += seq.caption_changes.len();
            stats.caption_splits += seq.caption_splits.len();
            stats.caption_joins += seq.caption_joins.len();
            stats.markers += seq.marker_changes.len() + seq.clip_changes.iter().map(|c| c.marker_changes.len()).sum::<usize>();
            stats.markers += seq
                .clip_splits
                .iter()
                .chain(seq.clip_joins.iter().map(|j| &j.comparison))
                .flat_map(|s| &s.pieces)
                .map(|p| p.marker_changes.len())
                .sum::<usize>();
        }
        stats
    }

    /// A plain-text, timecoded change list for humans and automation logs.
    pub fn format_summary(&self) -> String {
        if self.is_empty() {
            return "No changes.".into();
        }
        let s = self.stats();
        let mut out = [
            (s.sequences, "sequence", "sequences"),
            (s.ripple_shifts, "ripple shift", "ripple shifts"),
            (s.clips, "clip edit", "clip edits"),
            (s.clip_splits, "clip split", "clip splits"),
            (s.clip_joins, "clip join", "clip joins"),
            (s.transitions, "transition edit", "transition edits"),
            (s.captions, "caption edit", "caption edits"),
            (s.caption_splits, "caption split", "caption splits"),
            (s.caption_joins, "caption join", "caption joins"),
            (s.markers, "marker edit", "marker edits"),
            (s.tracks, "track edit", "track edits"),
            (s.items, "item edit", "item edits"),
            (s.bins, "bin edit", "bin edits"),
            (s.project_changes, "project edit", "project edits"),
        ]
        .into_iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| format!("{n} {}", if n == 1 { one } else { many }))
        .collect::<Vec<_>>()
        .join(", ");
        out.push('\n');
        for change in &self.project_changes {
            match change {
                ProjectChange::NameChanged { before, after } => {
                    let _ = writeln!(out, "~ Project name {before:?} → {after:?}");
                }
                ProjectChange::NotesChanged { .. } => out.push_str("~ Project notes\n"),
                ProjectChange::SettingsChanged { fields } => line(&mut out, "", ChangeKind::Modified, "Project settings", fields),
                ProjectChange::CustomColorsChanged { fields } => line(&mut out, "", ChangeKind::Modified, "Custom colors", fields),
                ProjectChange::Lut { name, status, fields, .. } => line(&mut out, "", *status, &format!("LUT {name}"), fields),
                ProjectChange::Transcript { item } => entity_line(&mut out, "", "Transcript", item),
                ProjectChange::Narration { item } => entity_line(&mut out, "", "Narration", item),
                ProjectChange::SourceGraphic { item, effects } => {
                    entity_line(&mut out, "", "Source graphic", item);
                    effect_lines(&mut out, "  ", effects);
                }
            }
        }
        for change in &self.bin_changes {
            entity_line(&mut out, "", if change.search_bin { "Search bin" } else { "Bin" }, &change.bin);
            if !change.added_items.is_empty() || !change.removed_items.is_empty() {
                let _ = writeln!(out, "  {} items added, {} removed", change.added_items.len(), change.removed_items.len());
            }
        }
        for change in &self.item_changes {
            entity_line(&mut out, "", "Item", &change.item);
            for marker in &change.marker_changes {
                entity_line(&mut out, "  ", "Marker", &marker.marker);
            }
        }
        for seq in &self.sequence_diffs {
            seq.format_into(&mut out);
        }
        out
    }
}

impl SequenceDiff {
    pub fn is_empty(&self) -> bool {
        self.status == ChangeKind::Modified
            && self.name_changed.is_none()
            && self.item_fields.is_empty()
            && self.settings_changed.is_empty()
            && self.marks_changed.is_empty()
            && self.master_audio_changed.is_empty()
            && self.master_effect_changes.is_empty()
            && self.track_reorders.is_empty()
            && self.track_diffs.is_empty()
            && self.ripple_shifts.is_empty()
            && self.clip_changes.is_empty()
            && self.clip_splits.is_empty()
            && self.clip_joins.is_empty()
            && self.transition_changes.is_empty()
            && self.caption_changes.is_empty()
            && self.caption_splits.is_empty()
            && self.caption_joins.is_empty()
            && self.marker_changes.is_empty()
    }

    fn format_into(&self, out: &mut String) {
        let _ = writeln!(out, "\n{} Sequence {}", symbol(self.status), self.sequence_name);
        if let Some((before, after)) = &self.name_changed {
            let _ = writeln!(out, "  ~ Name {before:?} → {after:?}");
        }
        for (name, fields) in [
            ("Settings", &self.settings_changed),
            ("Sequence marks and sources", &self.marks_changed),
            ("Master audio", &self.master_audio_changed),
            ("Item properties", &self.item_fields),
        ] {
            if !fields.is_empty() {
                line(out, "  ", ChangeKind::Modified, name, fields);
            }
        }
        effect_lines(out, "  ", &self.master_effect_changes);
        for order in &self.track_reorders {
            let _ = writeln!(out, "  ~ {:?} track order", order.kind);
        }
        for track in &self.track_diffs {
            entity_line(out, "  ", "Track", &track.track);
            effect_lines(out, "    ", &track.effect_changes);
        }
        for shift in &self.ripple_shifts {
            let _ = writeln!(out, "  >> {} {:+.3}s ripple shift", shift.from_time.timecode, shift.delta_seconds);
        }
        for split in self.clip_splits.iter().chain(self.clip_joins.iter().map(|j| &j.comparison)) {
            let joined = self.clip_joins.iter().any(|j| j.result_uid == split.origin_uid);
            let cuts = split.cut_times.iter().map(|t| t.timecode.as_str()).collect::<Vec<_>>().join(", ");
            let _ = writeln!(out, "  {} {} {} ({} pieces)", if joined { "><" } else { "//" }, cuts, split.origin_name, split.pieces.len());
            for p in &split.pieces {
                if p.extra_timing_change.is_some() || !p.field_changes.is_empty() || !p.effect_changes.is_empty() || !p.marker_changes.is_empty() {
                    line(out, "    ", ChangeKind::Modified, &p.start.timecode, &p.field_changes);
                    effect_lines(out, "      ", &p.effect_changes);
                }
            }
            for (a, b) in &split.dropped_ranges {
                let _ = writeln!(out, "    {} {} → {}", if joined { "+" } else { "-" }, a.timecode, b.timecode);
            }
        }
        for change in &self.clip_changes {
            line(out, "  ", change.status, &format!("{} {}", time(&change.before, &change.after), change.name), &change.field_changes);
            if let Some(timing) = &change.timing {
                let _ = writeln!(out, "    {:?} {} → {}", timing.kind, timing.old_start.timecode, timing.new_start.timecode);
            }
            if change.moved_track {
                out.push_str("    Moved to another track\n");
            }
            effect_lines(out, "    ", &change.effect_changes);
            for marker in &change.marker_changes {
                entity_line(out, "    ", "Marker", &marker.marker);
            }
        }
        for transition in &self.transition_changes {
            timed_entity(out, "Transition", &transition.transition, &transition.before, &transition.after);
            effect_lines(out, "    ", &transition.effect_changes);
        }
        for caption in &self.caption_changes {
            timed_entity(out, "Caption", &caption.caption, &caption.before, &caption.after);
        }
        for (op, split) in self.caption_splits.iter().map(|s| ("//", s)).chain(self.caption_joins.iter().map(|j| ("><", &j.comparison))) {
            let _ = writeln!(out, "  {op} {} Caption {:?} ({} pieces)", split.origin.start.timecode, split.origin_text, split.pieces.len());
        }
        for marker in &self.marker_changes {
            timed_entity(out, "Marker", &marker.marker, &marker.before, &marker.after);
        }
    }
}

fn symbol(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "+",
        ChangeKind::Removed => "-",
        ChangeKind::Modified => "~",
    }
}

fn time<'a>(before: &'a Option<Span>, after: &'a Option<Span>) -> &'a str {
    after.as_ref().or(before.as_ref()).map_or("", |s| &s.start.timecode)
}

fn timed_entity(out: &mut String, label: &str, c: &EntityChange, before: &Option<Span>, after: &Option<Span>) {
    line(out, "  ", c.status, &format!("{} {label} {}", time(before, after), c.name), &c.fields);
}

fn entity_line(out: &mut String, indent: &str, label: &str, c: &EntityChange) {
    line(out, indent, c.status, &format!("{label} {}", c.name), &c.fields);
}

fn line(out: &mut String, indent: &str, kind: ChangeKind, label: &str, fields: &[FieldChange]) {
    let _ = write!(out, "{indent}{} {label}", symbol(kind));
    if !fields.is_empty() {
        let names = fields.iter().map(|f| f.field.as_str()).collect::<Vec<_>>().join(", ");
        let _ = write!(out, " ({names})");
    }
    out.push('\n');
}

fn effect_lines(out: &mut String, indent: &str, effects: &[EffectChange]) {
    for effect in effects {
        line(out, indent, effect.status, &effect.effect, &effect.fields);
        for param in &effect.params {
            if let Some(change) = &param.value {
                let _ = writeln!(out, "{indent}  {}.{} {} → {}", effect.effect, param.param, param_text(&change.before), param_text(&change.after));
            }
            if !param.keyframes.is_empty() {
                let _ = writeln!(out, "{indent}  {} keyframe changes on {}", param.keyframes.len(), param.param);
            }
        }
        for mask in &effect.masks {
            entity_line(out, &format!("{indent}  "), "Mask", &mask.mask);
        }
    }
}

fn param_text(value: &serde_json::Value) -> String {
    for kind in ["Float", "Bool", "Text", "Choice", "Vec2", "Color"] {
        if let Some(inner) = value.get(kind) {
            return inner.to_string();
        }
    }
    value.to_string()
}
