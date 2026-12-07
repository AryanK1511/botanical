use std::collections::{BTreeMap, BTreeSet};

use filmcraft_project::{Caption, ClipId, EntityUid, TrackItem};
use filmcraft_time::{Tick, TimeRange};

use crate::diff::SequenceDiff;

use super::tracks::{Clips, On, apply_timing, caption_properties, clip_properties};
use super::{ClipTimingSnapshot, ConflictKind, ConflictPayload, Context, Side, SplitTimingConflict, Triple, Uid, equivalent, uid, value};

fn index<T>(list: &[On<T>], identity: impl Fn(&T) -> Option<Uid>) -> BTreeMap<Uid, &On<T>> {
    list.iter().map(|c| (uid(identity(&c.value)), c)).collect()
}

fn descendants<'a, T>(base: &BTreeMap<Uid, &On<T>>, side: &BTreeMap<Uid, &'a On<T>>, parents: impl Fn(&T) -> &[Uid]) -> BTreeMap<Uid, Vec<&'a On<T>>> {
    let mut out = BTreeMap::<_, Vec<_>>::new();
    for (&id, &entry) in side {
        if !base.contains_key(&id)
            && let Some(&parent) = parents(&entry.value).iter().rev().find(|parent| base.contains_key(parent) && !side.contains_key(parent))
        {
            out.entry(parent).or_default().push(entry);
        }
    }
    out
}

pub(super) fn clips(
    ctx: &mut Context,
    staged: &mut Clips<'_>,
    originals: &Triple<Vec<On<TrackItem>>>,
    diffs: [Option<&SequenceDiff>; 2],
) -> (Vec<On<TrackItem>>, BTreeSet<Uid>) {
    let maps = originals.each_ref().map(|list| index(list, |c| c.uid));
    let [b, o, t] = &maps;
    let splits = [descendants(b, o, |c| &c.split_parents), descendants(b, t, |c| &c.split_parents)];
    let mut out = Vec::new();
    let mut used = BTreeSet::new();
    for (&id, &base) in b {
        let mut pieces = splits.each_ref().map(|splits| splits.get(&id).cloned().unwrap_or_default());
        if pieces.iter().all(Vec::is_empty) {
            continue;
        }
        ctx.track = Some(base.track);
        ctx.range = Some(TimeRange { start: base.value.start, duration: base.value.duration });
        used.insert(id);
        for side in &mut pieces {
            side.sort_by_key(|p| p.value.start);
            used.extend(side.iter().map(|p| uid(p.value.uid)));
        }
        let direct = [o.get(&id).copied(), t.get(&id).copied()];
        let [ours, theirs] = &pieces;
        if !ours.is_empty() && !theirs.is_empty() {
            if let Some(combined) = dual(ctx, staged, base, [ours, theirs]) {
                out.extend(combined);
            } else {
                competing(ctx, base, &[base], ours, theirs);
                out.extend(ours.iter().map(|p| (*p).clone()));
            }
            continue;
        }
        let side = if ours.is_empty() { 2 } else { 1 };
        let pieces = &pieces[side - 1];
        let Some(edit) = direct[2 - side] else {
            ctx.conflict(
                id,
                "split deletion",
                "One branch split a clip deleted by the other",
                ConflictKind::EditVsDelete {
                    entity_uid: id,
                    entity_kind: "split clip".into(),
                    target: Vec::new(),
                    owner_uid: ctx.owner,
                    edited_side: if side == 1 { Side::Ours } else { Side::Theirs },
                    base: Some(ConflictPayload::Clip(Box::new(base.value.clone()))),
                    surviving_payload: ConflictPayload::Value(value(pieces.iter().map(|piece| piece.held()).collect::<Vec<_>>())),
                },
            );
            if side == 1 {
                out.extend(pieces.iter().map(|p| (*p).clone()));
            }
            continue;
        };
        if let Some(combined) = single(ctx, staged, base, pieces, edit, side) {
            out.extend(combined);
        } else {
            let (ours, theirs) = if side == 1 { (pieces.as_slice(), &[edit][..]) } else { (&[edit][..], pieces.as_slice()) };
            let b = ClipTimingSnapshot::from(&base.value);
            let e = ClipTimingSnapshot::from(&edit.value);
            let local_start = staged.timeline.local(3 - side, id, e.start);
            if same_rate(&base.value, &edit.value) && edit.track == base.track && (local_start != b.start || e.duration != b.duration) {
                let split = SplitTimingConflict {
                    side: if side == 1 { Side::Ours } else { Side::Theirs },
                    pieces: pieces.iter().map(|p| p.held()).collect(),
                    unsplit: Box::new(edit.held()),
                };
                let exemplar = if local_start == b.start { pieces.last() } else { pieces.first() };
                let timing = exemplar.map_or(b, |piece| ClipTimingSnapshot::from(&piece.value));
                let [ours, theirs] = if side == 1 { [timing, e] } else { [e, timing] };
                ctx.conflict(
                    id,
                    "split trim",
                    "The trim crosses a split or replaces a deleted edge",
                    ConflictKind::CompetingTrim { clip_uid: id, track_uid: base.track, base: b, ours, theirs, split: Some(split) },
                );
            } else {
                competing(ctx, base, &[base], ours, theirs);
            }
            out.extend(ours.iter().map(|p| (*p).clone()));
        }
    }

    for side in [1, 2] {
        for join in diffs[side - 1].into_iter().flat_map(|d| &d.clip_joins) {
            if used.contains(&join.result_uid) || join.sources.iter().any(|id| used.contains(id)) {
                continue;
            }
            let Some(&joined) = maps[side].get(&join.result_uid) else { continue };
            let bases: Vec<_> = join.sources.iter().filter_map(|id| b.get(id).copied()).collect();
            let other: Vec<_> = join.sources.iter().filter_map(|id| maps[3 - side].get(id).copied()).collect();
            if bases.is_empty() {
                continue;
            }
            used.insert(join.result_uid);
            used.extend(&join.sources);
            ctx.track = Some(joined.track);
            ctx.range = Some(TimeRange { start: joined.value.start, duration: joined.value.duration });
            let before = ctx.conflicts.len();
            let mut result = joined.clone();
            let compatible = bases.len() == other.len()
                && bases.iter().zip(&other).all(|(b, e)| {
                    let mut timing = ClipTimingSnapshot::from(&e.value);
                    timing.start = staged.timeline.local(3 - side, uid(e.value.uid), timing.start);
                    b.track == e.track && timing == ClipTimingSnapshot::from(&b.value)
                });
            if compatible {
                for (b, e) in bases.iter().zip(&other) {
                    let [ours, theirs] = if side == 1 { [&result.value, &e.value] } else { [&e.value, &result.value] };
                    let mut merged = clip_properties(ctx, [&b.value, ours, theirs], join.result_uid);
                    merged.id = joined.value.id;
                    merged.uid = joined.value.uid;
                    merged.split_parents = joined.value.split_parents.clone();
                    apply_timing(&mut merged, ClipTimingSnapshot::from(&joined.value));
                    result.value = merged;
                }
            }
            if compatible && ctx.conflicts.len() == before {
                staged.warp_clip(ctx, &mut result, side);
                for piece in &bases {
                    staged.endpoints.insert(piece.value.id, (result.value.id, result.value.id));
                }
                out.push(result);
            } else {
                let (ours, theirs) = if side == 1 { (&[joined][..], other.as_slice()) } else { (other.as_slice(), &[joined][..]) };
                competing(ctx, joined, &bases, ours, theirs);
                out.extend(ours.iter().map(|p| (*p).clone()));
            }
        }
    }
    (out, used)
}

fn competing(ctx: &mut Context, origin: &On<TrackItem>, base: &[&On<TrackItem>], ours: &[&On<TrackItem>], theirs: &[&On<TrackItem>]) {
    let id = uid(origin.value.uid);
    let held = |pieces: &[&On<TrackItem>]| pieces.iter().map(|p| p.held()).collect();
    ctx.conflict(
        id,
        "split",
        "The clip's split and timing edits cannot be combined",
        ConflictKind::CompetingSplit { origin_uid: id, track_uid: origin.track, base_pieces: held(base), ours_pieces: held(ours), theirs_pieces: held(theirs) },
    );
}

fn consumed_source(duration: Tick, speed: f64) -> Tick {
    Tick((duration.0 as f64 * speed.abs()).round() as i64)
}

fn continuous_source(origin: &TrackItem, start: Tick, end: Tick) -> Tick {
    if origin.frame_hold.is_some() {
        origin.source_in
    } else if origin.reverse {
        origin.source_in + consumed_source(origin.duration - end, origin.speed)
    } else {
        origin.source_in + consumed_source(start, origin.speed)
    }
}

fn same_rate(a: &TrackItem, b: &TrackItem) -> bool {
    a.speed == b.speed && a.reverse == b.reverse && a.frame_hold == b.frame_hold && a.item == b.item
}

fn single(
    ctx: &mut Context,
    staged: &mut Clips<'_>,
    base: &On<TrackItem>,
    pieces: &[&On<TrackItem>],
    edit: &On<TrackItem>,
    side: usize,
) -> Option<Vec<On<TrackItem>>> {
    let b = &base.value;
    let e = &edit.value;
    let local_start = staged.timeline.local(3 - side, uid(b.uid), e.start);
    let head = local_start - b.start;
    let tail = local_start + e.duration - b.end();
    if !same_rate(b, e) || edit.track != base.track || e.source_in != continuous_source(b, head, b.duration + tail) {
        return None;
    }
    let mut adjusted = pieces.iter().map(|p| p.value.clone()).collect::<Vec<_>>();
    if head != Tick::ZERO {
        let first = adjusted.first_mut()?;
        if first.source_in != continuous_source(b, Tick::ZERO, first.duration) || first.duration <= head {
            return None;
        }
        first.start += head;
        first.duration -= head;
        if !b.reverse && b.frame_hold.is_none() {
            first.source_in += consumed_source(head, b.speed);
        }
    }
    if tail != Tick::ZERO {
        let last = adjusted.last_mut()?;
        let source_end = last.source_in + consumed_source(last.duration, last.speed);
        if last.duration + tail <= Tick::ZERO
            || (if b.reverse { last.source_in != b.source_in } else { source_end.0.abs_diff((b.source_in + consumed_source(b.duration, b.speed)).0) > 2 })
        {
            return None;
        }
        last.duration += tail;
        if b.reverse {
            last.source_in -= consumed_source(tail, b.speed);
        }
    }
    Some(
        pieces
            .iter()
            .zip(adjusted)
            .map(|(piece, adjusted)| {
                let [ours, theirs] = if side == 1 { [&piece.value, e] } else { [e, &piece.value] };
                let before = ctx.conflicts.len();
                ctx.track = Some(piece.track);
                let mut result = clip_properties(ctx, [b, ours, theirs], uid(piece.value.uid));
                apply_timing(&mut result, ClipTimingSnapshot::from(&adjusted));
                result.id = piece.value.id;
                result.uid = piece.value.uid;
                result.split_parents = piece.value.split_parents.clone();
                let mut result = On { track: piece.track, value: result };
                staged.warp_clip(ctx, &mut result, side);
                if ctx.conflicts.len() == before && !equivalent(b, e) {
                    ctx.stats.propagated_split_edits += 1;
                }
                result
            })
            .collect(),
    )
}

fn dual(ctx: &mut Context, staged: &mut Clips<'_>, base: &On<TrackItem>, pieces: [&[&On<TrackItem>]; 2]) -> Option<Vec<On<TrackItem>>> {
    let b = &base.value;
    let mut bounds = BTreeSet::from([Tick::ZERO, b.duration]);
    let mut maps = [Vec::new(), Vec::new()];
    let mut shifts = [Tick::ZERO; 2];
    for (i, pieces) in pieces.into_iter().enumerate() {
        let expected_ripple = staged.timeline.0[i + 1].delta_at(b.start);
        let first = &pieces.first()?.value;
        let first_source_offset = first.source_in - b.source_in;
        let source_start = if b.frame_hold.is_some() || b.speed == 0.0 {
            first.start - b.start - expected_ripple
        } else {
            let elapsed = Tick((first_source_offset.0 as f64 / b.speed.abs()).round() as i64);
            if b.reverse { b.duration - first.duration - elapsed } else { elapsed }
        };
        let raw_shift = first.start - b.start - source_start;
        shifts[i] = if expected_ripple != Tick::ZERO && raw_shift.0.abs_diff(expected_ripple.0) <= 2 {
            expected_ripple
        } else if raw_shift.0.unsigned_abs() <= 2 {
            Tick::ZERO
        } else {
            return None;
        };
        let mut previous = Tick::ZERO;
        for &p in pieces {
            let from = p.value.start - b.start - shifts[i];
            let to = from + p.value.duration;
            if p.track != base.track
                || !same_rate(b, &p.value)
                || from < previous
                || to > b.duration
                || p.value.source_in.0.abs_diff(continuous_source(b, from, to).0) > 2
            {
                return None;
            }
            maps[i].push((from, to, p));
            bounds.extend([from, to]);
            previous = to;
        }
    }
    // A cut in the interior of a deleted range is incompatible. A cut at a
    // surviving edge is valid and the uncovered material stays deleted.
    let crosses_deleted_span =
        |cut: Tick, side: usize| Tick::ZERO < cut && cut < b.duration && !maps[side].iter().any(|(from, to, _)| *from <= cut && cut <= *to);
    for i in [0, 1] {
        if maps[i].windows(2).any(|p| p[0].1 == p[1].0 && crosses_deleted_span(p[0].1, 1 - i)) {
            return None;
        }
    }
    let cuts: Vec<_> = bounds.into_iter().collect();
    let spans: Vec<_> = cuts
        .windows(2)
        .filter_map(|points| {
            let [from, to] = [points[0], points[1]];
            let [o, t] = maps.each_ref().map(|m| m.iter().find(|(a, b, _)| *a <= from && to <= *b).map(|(_, _, p)| *p));
            Some((from, to, o?, t?))
        })
        .collect();
    if spans.is_empty() {
        return None;
    }
    let mut clips = Vec::new();
    for (from, to, o, t) in spans {
        let fresh = refined_uid([uid(b.uid), uid(o.value.uid), uid(t.value.uid)], from, to);
        let [mut o_value, mut t_value] = [o.value.clone(), t.value.clone()];
        let links = (o_value.link, t_value.link);
        if b.link.is_some() && links.0.is_some() && links.1.is_some() && links.0 != links.1 {
            o_value.link = b.link;
            t_value.link = b.link;
        }
        let mut result = clip_properties(ctx, [b, &o_value, &t_value], fresh);
        result.id = ClipId(ctx.alloc());
        result.uid = Some(fresh);
        result.split_parents =
            lineage([b.split_parents.as_slice(), o.value.split_parents.as_slice(), t.value.split_parents.as_slice()], [b.uid, o.value.uid, t.value.uid]);
        let foreign = if staged.sync.get(&base.track) == Some(&true) && !staged.timeline.shares_ripple() { shifts[1] } else { Tick::ZERO };
        result.start = b.start + from + shifts[0] + foreign;
        result.duration = to - from;
        result.source_in = continuous_source(b, from, to);
        if o_value.link != links.0 || t_value.link != links.1 {
            result.link = Some(*staged.refined_links.entry(links).or_insert_with(|| ctx.alloc()));
        }
        for old in [o.value.id, t.value.id] {
            staged.endpoints.entry(old).and_modify(|span| span.1 = result.id).or_insert((result.id, result.id));
        }
        clips.push(On { track: base.track, value: result });
    }
    ctx.stats.dual_splits_combined += 1;
    Some(clips)
}

fn refined_uid(parents: [Uid; 3], from: Tick, to: Tick) -> Uid {
    let [a, b, c] = parents.map(|uid| u128::from_le_bytes(uid.0));
    EntityUid::deterministic("merge split", &[a as u64, (a >> 64) as u64, b as u64, (b >> 64) as u64, c as u64, (c >> 64) as u64, from.0 as u64, to.0 as u64])
}

fn lineage(parents: [&[Uid]; 3], immediate: [Option<Uid>; 3]) -> Vec<Uid> {
    let mut result = Vec::new();
    for (parents, uid) in parents.into_iter().zip(immediate) {
        for parent in parents.iter().copied().chain(uid) {
            if !result.contains(&parent) {
                result.push(parent);
            }
        }
    }
    result
}

pub(super) fn captions(
    ctx: &mut Context,
    staged: &Clips<'_>,
    originals: &Triple<Vec<On<Caption>>>,
    diffs: [Option<&SequenceDiff>; 2],
) -> (Vec<On<Caption>>, BTreeSet<Uid>) {
    let maps = originals.each_ref().map(|list| index(list, |c| c.uid));
    let [b, o, t] = &maps;
    let splits = [descendants(b, o, |c| &c.split_parents), descendants(b, t, |c| &c.split_parents)];
    let mut out = Vec::new();
    let mut used = BTreeSet::new();
    for (&id, &base) in b {
        let mut pieces = splits.each_ref().map(|m| m.get(&id).cloned().unwrap_or_default());
        if pieces.iter().all(Vec::is_empty) {
            continue;
        }
        used.insert(id);
        for list in &mut pieces {
            list.sort_by_key(|c| c.value.start);
            used.extend(list.iter().map(|p| uid(p.value.uid)));
        }
        ctx.track = Some(base.track);
        ctx.range = Some(TimeRange { start: base.value.start, duration: base.value.duration });
        let side = if pieces[0].is_empty() { 2 } else { 1 };
        let other = maps[3 - side].get(&id).copied();
        let local = |side: usize, c: &On<Caption>| staged.timeline.local(side, uid(c.value.uid), c.value.start);
        if pieces[0].is_empty() != pieces[1].is_empty()
            && let Some(other) = other
            && local(3 - side, other) == base.value.start
            && other.value.duration == base.value.duration
            && other.track == base.track
        {
            for &piece in &pieces[side - 1] {
                let [o, t] = if side == 1 { [&piece.value, &other.value] } else { [&other.value, &piece.value] };
                let mut result = piece.clone();
                result.value = caption_properties(ctx, piece.track, [&base.value, o, t]);
                result.value.id = piece.value.id;
                result.value.uid = piece.value.uid;
                result.value.start = piece.value.start;
                result.value.duration = piece.value.duration;
                result.value.split_parents = piece.value.split_parents.clone();
                staged.warp_caption(ctx, &mut result, side);
                out.push(result);
            }
            continue;
        }
        if !pieces[0].is_empty()
            && !pieces[1].is_empty()
            && let Some(combined) = dual_captions(ctx, staged, base, [&pieces[0], &pieces[1]])
        {
            out.extend(combined);
            continue;
        }
        let ours = if pieces[0].is_empty() { o.get(&id).copied().into_iter().collect() } else { pieces[0].clone() };
        let theirs = if pieces[1].is_empty() { t.get(&id).copied().into_iter().collect() } else { pieces[1].clone() };
        caption_lineage_conflict(ctx, id, &[base], &ours, &theirs);
        out.extend(ours.into_iter().cloned());
    }
    for side in [1, 2] {
        for join in diffs[side - 1].into_iter().flat_map(|d| &d.caption_joins) {
            if used.contains(&join.result_uid) || join.sources.iter().any(|id| used.contains(id)) {
                continue;
            }
            let Some(&joined) = maps[side].get(&join.result_uid) else { continue };
            let bases: Vec<_> = join.sources.iter().filter_map(|id| b.get(id).copied()).collect();
            let other: Vec<_> = join.sources.iter().filter_map(|id| maps[3 - side].get(id).copied()).collect();
            used.insert(join.result_uid);
            used.extend(&join.sources);
            ctx.track = Some(joined.track);
            ctx.range = Some(TimeRange { start: joined.value.start, duration: joined.value.duration });
            if bases.len() == other.len() && bases.iter().zip(&other).all(|(b, o)| equivalent(*b, *o)) {
                let mut joined = joined.clone();
                staged.warp_caption(ctx, &mut joined, side);
                out.push(joined);
            } else {
                let (ours, theirs) = if side == 1 { (&[joined][..], other.as_slice()) } else { (other.as_slice(), &[joined][..]) };
                caption_lineage_conflict(ctx, join.result_uid, &bases, ours, theirs);
                out.extend(ours.iter().map(|c| (*c).clone()));
            }
        }
    }
    (out, used)
}

fn dual_captions(ctx: &mut Context, staged: &Clips<'_>, base: &On<Caption>, pieces: [&[&On<Caption>]; 2]) -> Option<Vec<On<Caption>>> {
    let start = base.value.start;
    let end = base.value.end();
    let mut cuts = BTreeSet::from([start, end]);
    let mut offsets = [Tick::ZERO; 2];
    for (i, pieces) in pieces.into_iter().enumerate() {
        let delta = pieces.first()?.value.start - start;
        if delta != Tick::ZERO && delta != staged.timeline.0[i + 1].delta_at(start) {
            return None;
        }
        offsets[i] = delta;
        let mut next = start;
        for p in pieces {
            if p.track != base.track || p.value.start - delta != next || p.value.end() - delta > end {
                return None;
            }
            next = p.value.end() - delta;
            cuts.insert(next);
        }
        if next != end {
            return None;
        }
    }
    let cuts: Vec<_> = cuts.into_iter().collect();
    cuts.windows(2)
        .map(|w| {
            let [o, t] = pieces.each_ref().map(|p| {
                p.iter().find(|c| c.value.start <= w[0] + (p[0].value.start - start) && c.value.end() >= w[1] + (p[0].value.start - start)).map(|c| &c.value)
            });
            let mut result = caption_properties(ctx, base.track, [&base.value, o?, t?]);
            result.id = ClipId(ctx.alloc());
            let (o, t) = (o?, t?);
            result.uid = Some(refined_uid([uid(base.value.uid), uid(o.uid), uid(t.uid)], w[0], w[1]));
            let foreign = if staged.sync.get(&base.track) == Some(&true) && !staged.timeline.shares_ripple() { offsets[1] } else { Tick::ZERO };
            result.start = w[0] + offsets[0] + foreign;
            result.duration = w[1] - w[0];
            result.split_parents = lineage([&base.value.split_parents, &o.split_parents, &t.split_parents], [base.value.uid, o.uid, t.uid]);
            Some(On { track: base.track, value: result })
        })
        .collect()
}

fn caption_lineage_conflict(ctx: &mut Context, id: Uid, b: &[&On<Caption>], o: &[&On<Caption>], t: &[&On<Caption>]) {
    ctx.conflict(
        id,
        "caption split",
        "Caption split or join edits compete",
        ConflictKind::CompetingField {
            entity_uid: id,
            owner_uid: None,
            target: Vec::new(),
            field: "caption split".into(),
            base: Some(value(b)),
            ours: value(o),
            theirs: value(t),
        },
    );
}
