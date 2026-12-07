use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{BinEntry, EntityUid, ItemKind, Project, ProjectItem, ScriptDocument, Sequence};

use super::effects::{diff_effects, diff_markers, json_fields};
use super::index::{self, ProjectIndex};
use super::sequence::{self, Clocks};
use super::{BinChange, ChangeKind, DiffOptions, FieldChange, ItemChange, ProjectChange, ProjectDiff, entity, field, optional_fields, status};

pub(super) fn diff(old: &Project, new: &Project, opts: &DiffOptions) -> ProjectDiff {
    let a = ProjectIndex::new(old);
    let b = ProjectIndex::new(new);
    let mut diff = ProjectDiff { project_changes: metadata(old, new, &a, &b), bin_changes: bins(old, new, &a, &b), ..ProjectDiff::default() };
    let selected: BTreeSet<_> = opts.only_sequences.iter().copied().collect();
    for uid in index::keys(&a.items, &b.items) {
        let before = a.items.get(&uid).copied();
        let after = b.items.get(&uid).copied();
        let old_seq = before.filter(|i| i.as_sequence().is_some());
        let new_seq = after.filter(|i| i.as_sequence().is_some());
        if (selected.is_empty() || selected.contains(&uid))
            && let Some(change) = sequence::diff(uid, old_seq, new_seq, (&a, &b), opts)
        {
            diff.sequence_diffs.push(change);
        }
        if let Some(change) = item_diff(uid, before.filter(|i| i.as_sequence().is_none()), after.filter(|i| i.as_sequence().is_none()), (&a, &b)) {
            diff.item_changes.push(change);
        }
    }
    diff
}

fn metadata(old: &Project, new: &Project, a: &ProjectIndex<'_>, b: &ProjectIndex<'_>) -> Vec<ProjectChange> {
    let mut out = Vec::new();
    if old.name != new.name {
        out.push(ProjectChange::NameChanged { before: old.name.clone(), after: new.name.clone() });
    }
    if old.notes != new.notes {
        out.push(ProjectChange::NotesChanged { before: old.notes.clone(), after: new.notes.clone() });
    }
    if old.settings != new.settings {
        out.push(ProjectChange::SettingsChanged { fields: json_fields(&old.settings, &new.settings) });
    }
    let fields = fields!(old, new; custom_colors, custom_color_names);
    if !fields.is_empty() {
        out.push(ProjectChange::CustomColorsChanged { fields });
    }
    let old_luts: BTreeMap<_, _> = old.luts.iter().map(|lut| (lut.id.as_str(), lut)).collect();
    let new_luts: BTreeMap<_, _> = new.luts.iter().map(|lut| (lut.id.as_str(), lut)).collect();
    for id in index::keys(&old_luts, &new_luts) {
        let x = old_luts.get(id).copied();
        let y = new_luts.get(id).copied();
        if x != y
            && let Some(lut) = y.or(x)
        {
            out.push(ProjectChange::Lut {
                id: id.into(),
                name: lut.name.clone(),
                status: status(x, y),
                fields: optional_fields(x, y, |x, y| fields!(x,y; name, source_path, format, text)),
            });
        }
    }
    let transcripts = resources(&old.transcripts, &new.transcripts, a, b);
    out.extend(transcripts.into_iter().map(|item| ProjectChange::Transcript { item }));
    let narrations = resources(&old.narrations, &new.narrations, a, b);
    out.extend(narrations.into_iter().map(|item| ProjectChange::Narration { item }));
    let old_graphics = rekey(&old.source_graphics, a);
    let new_graphics = rekey(&new.source_graphics, b);
    for uid in index::keys(&old_graphics, &new_graphics) {
        let x = old_graphics.get(&uid).copied();
        let y = new_graphics.get(&uid).copied();
        let fields = optional_fields(x, y, |x, y| fields!(x,y; meta));
        let effects = diff_effects(x.map_or(&[], |g| &g.layers), y.map_or(&[], |g| &g.layers));
        let status = status(x, y);
        if status != ChangeKind::Modified || !effects.is_empty() || !fields.is_empty() {
            out.push(ProjectChange::SourceGraphic { item: entity(uid, item_name(uid, a, b), status, fields), effects });
        }
    }
    out
}

fn item_name<'a>(uid: EntityUid, a: &ProjectIndex<'a>, b: &ProjectIndex<'a>) -> &'a str {
    b.items.get(&uid).or_else(|| a.items.get(&uid)).map_or("Missing project item", |i| &i.name)
}

fn rekey<'a, T>(map: &'a BTreeMap<filmcraft_project::ItemId, T>, index: &ProjectIndex<'_>) -> BTreeMap<EntityUid, &'a T> {
    map.iter().map(|(&id, v)| (index.item(id), v)).collect()
}

fn resources<T: PartialEq + serde::Serialize>(
    old: &BTreeMap<filmcraft_project::ItemId, T>,
    new: &BTreeMap<filmcraft_project::ItemId, T>,
    a: &ProjectIndex<'_>,
    b: &ProjectIndex<'_>,
) -> Vec<super::EntityChange> {
    let old = rekey(old, a);
    let new = rekey(new, b);
    index::keys(&old, &new)
        .filter_map(|uid| {
            let x = old.get(&uid).copied();
            let y = new.get(&uid).copied();
            (x != y).then(|| entity(uid, item_name(uid, a, b), status(x, y), optional_fields(x, y, json_fields)))
        })
        .collect()
}

fn bins(old: &Project, new: &Project, a: &ProjectIndex<'_>, b: &ProjectIndex<'_>) -> Vec<BinChange> {
    let mut changes: Vec<_> = index::keys(&a.bins, &b.bins)
        .filter_map(|uid| {
            let x = a.bins.get(&uid).copied();
            let y = b.bins.get(&uid).copied();
            let (bin, _) = y.or(x)?;
            let mut fields = optional_fields(x, y, |(x, parent_a), (y, parent_b)| {
                let mut fields = fields!(x,y; name);
                field(&mut fields, "parent", &parent_a, &parent_b);
                fields
            });
            let children = |bin: Option<(&filmcraft_project::Bin, Option<EntityUid>)>, idx: &ProjectIndex<'_>| -> Vec<_> {
                bin.into_iter()
                    .flat_map(|(b, _)| &b.children)
                    .filter_map(|c| match c {
                        BinEntry::Item(id) => Some((false, idx.item(*id))),
                        BinEntry::Bin(bin) => bin.uid.map(|uid| (true, uid)),
                    })
                    .collect()
            };
            let before = children(x, a);
            let after = children(y, b);
            if let Some((before, after)) = index::order_change(&before, &after) {
                field(&mut fields, "order", &before, &after);
            }
            let items = |children: Vec<(bool, EntityUid)>| -> BTreeSet<_> { children.into_iter().filter_map(|(bin, uid)| (!bin).then_some(uid)).collect() };
            let before = items(before);
            let after = items(after);
            let added_items: Vec<_> = after.difference(&before).copied().collect();
            let removed_items: Vec<_> = before.difference(&after).copied().collect();
            let status = status(x, y);
            if status == ChangeKind::Modified && fields.is_empty() && added_items.is_empty() && removed_items.is_empty() {
                return None;
            }
            Some(BinChange { bin: entity(uid, &bin.name, status, fields), search_bin: false, added_items, removed_items })
        })
        .collect();
    let old = index::by_uid(&old.search_bins, |bin| bin.uid);
    let new = index::by_uid(&new.search_bins, |bin| bin.uid);
    changes.extend(index::keys(&old, &new).filter_map(|uid| {
        let x = old.get(&uid).copied();
        let y = new.get(&uid).copied();
        let bin = y.or(x)?;
        let fields = optional_fields(x, y, |x, y| fields!(x,y; name, query));
        let status = status(x, y);
        (status != ChangeKind::Modified || !fields.is_empty()).then(|| BinChange {
            bin: entity(uid, &bin.name, status, fields),
            search_bin: true,
            added_items: Vec::new(),
            removed_items: Vec::new(),
        })
    }));
    changes
}

pub(super) fn item_fields(a: &ProjectItem, b: &ProjectItem) -> Vec<FieldChange> {
    fields!(a, b; name, label, custom_label_color, metadata, created, split)
}

fn item_diff(uid: EntityUid, a: Option<&ProjectItem>, b: Option<&ProjectItem>, (old, new): (&ProjectIndex<'_>, &ProjectIndex<'_>)) -> Option<ItemChange> {
    let item = b.or(a)?;
    let status = status(a, b);
    let mut fields = optional_fields(a, b, item_fields);
    fields.extend(optional_fields(a, b, |a, b| kind_fields(&a.kind, &b.kind, old, new)));
    let old_media = a.and_then(ProjectItem::as_media);
    let new_media = b.and_then(ProjectItem::as_media);
    let clocks = Clocks::default();
    let marker_changes = diff_markers(old_media.map_or(&[], |m| &m.markers), new_media.map_or(&[], |m| &m.markers), clocks, &BTreeMap::new());
    if status == ChangeKind::Modified && fields.is_empty() && marker_changes.is_empty() {
        return None;
    }
    Some(ItemChange { item: entity(uid, &item.name, status, fields), marker_changes })
}

fn kind_fields(a: &ItemKind, b: &ItemKind, old: &ProjectIndex<'_>, new: &ProjectIndex<'_>) -> Vec<FieldChange> {
    match (a, b) {
        (ItemKind::Media(a), ItemKind::Media(b)) => fields!(a,b; media, info, interpret, mark_in, mark_out, offline, proxy, identity),
        (ItemKind::Subclip { parent: a, range: ar, restrict_trims: at }, ItemKind::Subclip { parent: b, range: br, restrict_trims: bt }) => {
            let mut fields = Vec::new();
            field(&mut fields, "parent", &old.item(*a), &new.item(*b));
            field(&mut fields, "range", ar, br);
            field(&mut fields, "restrict_trims", at, bt);
            fields
        }
        (ItemKind::Script(a), ItemKind::Script(b)) => json_fields(script(a, old), script(b, new)),
        (a, b) => {
            let mut fields = Vec::new();
            field(&mut fields, "kind", a, b);
            fields
        }
    }
}

fn script(doc: &ScriptDocument, index: &ProjectIndex<'_>) -> serde_json::Value {
    let mut doc = doc.clone();
    doc.next_id = 0;
    let lines: BTreeMap<_, _> = doc.lines.iter().enumerate().map(|(i, l)| (l.id, filmcraft_project::ScriptLineId(i as u64))).collect();
    let line = |id| lines.get(&id).copied().unwrap_or(id);
    for l in &mut doc.lines {
        l.id = line(l.id);
    }
    let mut sources = Vec::new();
    for slate in &mut doc.slates {
        slate.id.0 = 0;
        slate.thumbnail_line = slate.thumbnail_line.map(line);
        for take in &mut slate.takes {
            take.id.0 = 0;
            sources.push(take.source.take().map(|id| index.item(id)));
            take.start_line = line(take.start_line);
            take.end_line = line(take.end_line);
            for color in &mut take.line_colors {
                color.line = line(color.line);
            }
            for id in &mut take.offscreen_lines {
                *id = line(*id);
            }
            for mark in &mut take.marks {
                mark.id.0 = 0;
                mark.line = line(mark.line);
            }
        }
    }
    serde_json::json!({ "lines": doc.lines, "slates": doc.slates, "take_sources": sources })
}

pub(super) fn sequence_settings(a: &Sequence, b: &Sequence) -> Vec<FieldChange> {
    if a.settings == b.settings { Vec::new() } else { json_fields(&a.settings, &b.settings) }
}
