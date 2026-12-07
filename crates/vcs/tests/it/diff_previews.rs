use filmcraft_media::{Generator, MediaSource, generators::GeneratorSource};
use filmcraft_project::{ItemId, ItemKind, Label, MediaClip, MediaRef, ParamValue, Project, TrackKind};
use filmcraft_render::{SourceMap, arc_source};
use filmcraft_time::FrameRate;
use filmcraft_vcs::preview::{SamplePoint, WrittenPreview, write_previews};
use filmcraft_vcs::{DiffOptions, PreviewOptions, diff_projects, extract_visual_sample_points, render_diff_previews};

use super::diff_engine::{add_caption, add_clip, project, razor, t};

fn matte(p: &mut Project, color: [f32; 4]) -> (ItemId, SourceMap) {
    let source = GeneratorSource::new(Generator::ColorMatte { color }, 160, 90, FrameRate::FPS_24, t(120));
    let item = p.add_item(
        "Matte",
        Label::Blue,
        ItemKind::Media(Box::new(MediaClip {
            media: MediaRef::Generator(source.generator.clone()),
            info: source.info().clone(),
            interpret: Default::default(),
            mark_in: None,
            mark_out: None,
            markers: Vec::new(),
            offline: false,
            proxy: None,
            identity: None,
        })),
        None,
    );
    let mut map = SourceMap::default();
    map.0.insert(item, arc_source(source));
    (item, map)
}

fn samples(old: &Project, new: &Project, options: &PreviewOptions) -> Vec<SamplePoint> {
    let diff = diff_projects(old, new, &DiffOptions::default());
    extract_visual_sample_points(old, new, &diff, options)
}

fn image_width(png: &[u8]) -> u32 {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    u32::from_be_bytes(png[16..20].try_into().unwrap())
}

#[test]
fn opacity_edit_after_ripple_renders_the_same_shot_on_both_sides() {
    let (mut old, seq, _) = project();
    let (matte, map) = matte(&mut old, [1.0, 0.2, 0.05, 1.0]);
    for at in [12, 20] {
        add_clip(&mut old, seq, matte, TrackKind::Video, 0, at, 4);
    }
    old.ensure_entity_uids();
    let mut new = old.clone();
    let track = &mut new.sequence_mut(seq).unwrap().video_tracks[0];
    for clip in &mut track.items {
        clip.start -= t(2);
    }
    track.items[1].effect_mut("opacity").unwrap().params.get_mut("opacity").unwrap().value = ParamValue::Float(50.0);
    let opts = PreviewOptions::default();
    let diff = diff_projects(&old, &new, &DiffOptions::default());
    let previews = render_diff_previews(&old, &new, &diff, &map, &map, &opts).unwrap();
    let [preview] = previews.as_slice() else {
        panic!("expected one visible edit, got {}", previews.len());
    };
    assert_eq!((preview.sample.before_time.tick, preview.sample.after_time.tick), (t(22), t(20)));
    let left = image_width(&preview.before_png);
    let right = image_width(&preview.after_png);
    assert_eq!(image_width(preview.side_by_side_png.as_ref().unwrap()), left + 2 + right);
    assert!(preview.changed_pixel_ratio > 0.9 && preview.mean_abs_diff > 0.0);

    let out = tempfile::tempdir().unwrap();
    let written = write_previews(&previews, out.path()).unwrap();
    let manifest: Vec<WrittenPreview> = serde_json::from_slice(&std::fs::read(out.path().join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest, written);
    assert_eq!(std::fs::read(out.path().join(&written[0].before)).unwrap(), preview.before_png);
    assert_eq!(std::fs::read(out.path().join(written[0].side_by_side.as_ref().unwrap())).unwrap(), *preview.side_by_side_png.as_ref().unwrap());
}

#[test]
fn keyframe_sample_maps_media_time_through_the_source_in_and_speed() {
    let (mut old, seq, _) = project();
    let (matte, _) = matte(&mut old, [0.5, 0.2, 0.1, 1.0]);
    add_clip(&mut old, seq, matte, TrackKind::Video, 0, 10, 8);
    let c = &mut old.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    c.source_in = t(30);
    c.speed = 2.0;
    old.ensure_entity_uids();
    let mut new = old.clone();
    let c = &mut new.sequence_mut(seq).unwrap().video_tracks[0].items[0];
    c.effect_mut("opacity").unwrap().param_mut("opacity").unwrap().put_keyframe(t(34), ParamValue::Float(50.0));
    let points = samples(&old, &new, &PreviewOptions::default());
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].before_time.tick, t(12));
    assert_eq!(points[0].after_time.tick, t(12));
}

#[test]
fn audio_only_and_untouched_razor_do_not_sample() {
    let (mut old, seq, _) = project();
    let (matte, _) = matte(&mut old, [1.0, 0.0, 0.0, 1.0]);
    add_clip(&mut old, seq, matte, TrackKind::Video, 0, 0, 10);
    add_clip(&mut old, seq, matte, TrackKind::Audio, 0, 0, 10);
    old.ensure_entity_uids();
    let mut new = old.clone();
    razor(&mut new, seq, 5);
    let sequence = new.sequence_mut(seq).unwrap();
    sequence.audio_tracks[0].items[0].gain_db = -12.0;
    sequence.audio_tracks[0].muted = true;
    sequence.master_volume_db = -6.0;
    assert!(samples(&old, &new, &PreviewOptions::default()).is_empty());
}

#[test]
fn caption_edits_render_with_caption_overlay_only() {
    let (mut old, seq, _) = project();
    let (_, map) = matte(&mut old, [0.1, 0.1, 0.1, 1.0]);
    add_caption(&mut old, seq, 2, 4, "Before");
    old.ensure_entity_uids();
    let mut new = old.clone();
    new.sequence_mut(seq).unwrap().caption_tracks[0].captions[0].text = "A longer caption after the edit".into();
    let diff = diff_projects(&old, &new, &DiffOptions::default());
    let opts = PreviewOptions::default();
    let results = render_diff_previews(&old, &new, &diff, &map, &map, &opts).unwrap();
    assert_eq!(results.len(), 1);
    assert!(results[0].changed_pixel_ratio > 0.0);
    assert!(samples(&old, &new, &PreviewOptions { include_captions: false, ..opts }).is_empty());
}

#[test]
fn preview_limit_spans_the_timeline_and_clusters_nearby_changes() {
    let (mut old, seq, _) = project();
    let (matte, _) = matte(&mut old, [1.0, 0.0, 0.0, 1.0]);
    for i in 0..20 {
        add_clip(&mut old, seq, matte, TrackKind::Video, 0, i * 3, 2);
        add_clip(&mut old, seq, matte, TrackKind::Video, 1, i * 3, 2);
    }
    old.ensure_entity_uids();
    let mut new = old.clone();
    for (i, track) in new.sequence_mut(seq).unwrap().video_tracks.iter_mut().enumerate() {
        for clip in &mut track.items {
            clip.name = format!("Layer {i}");
            clip.enabled = false;
        }
    }
    let frames = samples(&old, &new, &PreviewOptions { max_previews_per_sequence: 5, ..Default::default() });
    assert_eq!(frames.len(), 5);
    assert!(frames.iter().all(|p| p.reasons.len() == 2));
    assert_eq!(frames.first().unwrap().after_time.tick, t(1));
    assert_eq!(frames.last().unwrap().after_time.tick, t(58));
}

#[test]
fn resizing_and_added_sequence_produce_valid_comparison_frames() {
    let (mut old, seq, _) = project();
    let (matte, map) = matte(&mut old, [0.0, 0.0, 1.0, 1.0]);
    add_clip(&mut old, seq, matte, TrackKind::Video, 0, 0, 4);
    old.ensure_entity_uids();
    let opts = PreviewOptions { max_width: 80, ..Default::default() };
    let mut new = old.clone();
    let settings = &mut new.sequence_mut(seq).unwrap().settings;
    settings.width /= 4;
    settings.height /= 4;
    let diff = diff_projects(&old, &new, &DiffOptions::default());
    let previews = render_diff_previews(&old, &new, &diff, &map, &map, &opts).unwrap();
    assert_eq!(previews.len(), 1);
    assert_eq!(image_width(&previews[0].before_png), 80);
    assert!(image_width(&previews[0].after_png) < 80);
    let empty = Project::new("Diff");
    let diff = diff_projects(&empty, &old, &DiffOptions::default());
    let previews = render_diff_previews(&empty, &old, &diff, &SourceMap::default(), &map, &opts).unwrap();
    assert_eq!(previews.len(), 1);
    assert_ne!(previews[0].before_png, previews[0].after_png);
}
