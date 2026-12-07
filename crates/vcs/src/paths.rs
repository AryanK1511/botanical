use std::{
    fs,
    path::{Component, Path},
};

use craft_docpath::{PathKind, Refused};
use filmcraft_project::{MediaRef, Project};

use crate::{ArtifactId, Result, VcsError, sanitize_extension};

pub(crate) fn rebase_media_paths(project: &mut Project, from: &Path, to: &Path) -> Result<()> {
    for clip in project.items.values_mut().filter_map(|item| item.as_media_mut()) {
        for media in std::iter::once(&mut clip.media).chain(clip.proxy.iter_mut()) {
            if let MediaRef::File { path } = media
                && let Some(updated) = relocate(path, from, to)?
            {
                *path = updated;
            }
        }
    }
    Ok(())
}

// Use the project's link resolver for lexical rebasing, leaving offline media untouched.
fn relocate(stored: &str, from: &Path, to: &Path) -> Result<Option<String>> {
    if craft_docpath::classify(stored) == PathKind::Network {
        return Ok(None);
    }
    let original = craft_docpath::resolve(stored, Some(from));
    let destination = craft_docpath::resolve(stored, Some(to));
    if original == destination && (original.is_err() || craft_docpath::resolve(stored, None) == original) {
        return Ok(None);
    }
    let target = original.map_err(|error| invalid_path(format!("{stored:?}: {error}")))?;
    let base = to.parent().ok_or_else(|| invalid_path("missing destination parent"))?;
    for candidate in relative_to(&target, base).iter().map(String::as_str).chain(target.to_str()) {
        let resolved = craft_docpath::resolve(candidate, Some(to));
        if resolved.as_ref() == Ok(&target) || (Path::new(candidate) == target && resolved == Err(Refused::Network)) {
            return Ok(Some(candidate.to_owned()));
        }
    }
    Err(invalid_path(format!("cannot preserve {stored:?} at the new location")))
}

fn relative_to(target: &Path, base: &Path) -> Option<String> {
    let mut target = target.components().peekable();
    let mut base = base.components().peekable();
    while target.peek().is_some() && target.peek() == base.peek() {
        target.next();
        base.next();
    }
    let mut parts = Vec::new();
    for part in base {
        if !matches!(part, Component::Normal(_)) {
            return None;
        }
        parts.push("..");
    }
    for part in target {
        let Component::Normal(name) = part else { return None };
        parts.push(name.to_str()?);
    }
    Some(parts.join("/"))
}

pub(crate) fn artifact_rel_path(id: ArtifactId, ext: &str) -> String {
    format!("artifacts/{}/{id}.{ext}", id.0.prefix_hex())
}

pub(crate) fn parse_artifact_ref(stored: &str, doc: &Path, root: &Path) -> Option<(ArtifactId, String)> {
    let path = craft_docpath::resolve_absolute(stored, Some(doc)).ok()?;
    parse_artifact_path(path.strip_prefix(root.join("artifacts")).ok()?)
}

pub(crate) fn parse_artifact_path(relative: &Path) -> Option<(ArtifactId, String)> {
    let mut parts = relative.iter();
    let prefix = parts.next()?.to_str()?;
    let (id, ext) = parts.next()?.to_str()?.split_once('.')?;
    let id: ArtifactId = id.parse().ok()?;
    if parts.next().is_none() && prefix == id.0.prefix_hex() && ext == sanitize_extension(Some(ext)) { Some((id, ext.into())) } else { None }
}

pub(crate) fn check_generated_path(source: &Path, generated: &Path) -> Result<()> {
    super::store::require_dir(generated)?;
    let real = fs::canonicalize(source)?;
    if !real.starts_with(fs::canonicalize(generated)?) {
        return Err(invalid_path(format!("{} resolves outside the generated directory", source.display())));
    }
    Ok(())
}

pub(crate) fn invalid_path(detail: impl Into<String>) -> VcsError {
    VcsError::InvalidPath { detail: detail.into() }
}
