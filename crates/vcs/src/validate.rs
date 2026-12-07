use crate::{Result, VcsError};

pub const DEFAULT_BRANCH: &str = "main";
pub const DEFAULT_WORKTREE: &str = "main";

pub fn validate_branch_name(name: &str) -> Result<()> {
    let valid = (1..=128).contains(&name.len())
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with(['.', '-'])
                && !part.to_ascii_lowercase().ends_with(".lock")
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        });
    if valid {
        Ok(())
    } else {
        Err(invalid("branch", name, "expected slash-separated letters, digits, dots, underscores or hyphens, with no leading dot or hyphen or .lock suffix"))
    }
}

pub fn validate_worktree_id(id: &str) -> Result<()> {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let reserved = matches!(id, "con" | "prn" | "aux" | "nul")
        || id.len() == 4 && (id.starts_with("com") || id.starts_with("lpt")) && matches!(id.as_bytes().last(), Some(b'1'..=b'9'));
    let valid =
        !reserved && id.len() <= 64 && id.bytes().next().is_some_and(alphanumeric) && id.bytes().all(|byte| alphanumeric(byte) || b"-_".contains(&byte));
    if valid {
        Ok(())
    } else {
        Err(invalid("worktree", id, "expected a lowercase ASCII name starting with a letter or digit and avoiding Windows device names"))
    }
}

pub fn sanitize_extension(ext: Option<&str>) -> String {
    match ext {
        Some(ext) if (1..=16).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()) => ext.to_ascii_lowercase(),
        _ => "bin".into(),
    }
}

fn invalid(kind: &'static str, name: &str, reason: &'static str) -> VcsError {
    VcsError::InvalidName { kind, name: name.into(), reason }
}
