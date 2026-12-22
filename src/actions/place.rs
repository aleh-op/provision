//! Putting a file where it belongs (spec §6.3). `file`, `download` and `git`
//! share this, because the rules about parents, staging and modes are one set
//! of rules.
//!
//! Without sudo the staged file sits next to the destination, because rename
//! is only atomic within one filesystem. With sudo it does not: being unable
//! to create a file there is usually why the step said sudo, and `install`
//! copies.

use super::{Acted, Ctx};
use crate::report::Failure;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

/// Create the directories leading to `path`, at `0755`. An existing parent is
/// left alone (§6.3).
pub(super) fn parents(ctx: &Ctx<'_>, path: &str) -> Acted<()> {
    let parent = parent_of(path);
    if ctx.sudo {
        let dir = parent.display().to_string();
        // `install -d -m` re-modes a directory that is already there.
        if ctx.root_test("-e", &dir)? {
            return Ok(());
        }
        return ctx.perform(&["install", "-d", "-m", "0755", &dir], true);
    }
    if parent.exists() {
        return Ok(());
    }
    create_dirs(&parent, 0o755)
        .map_err(|e| Failure::new(format!("cannot create {}: {e}", parent.display())))
}

/// An empty temp file to fill and hand to `install`. Creates `dest`'s parents.
/// It is removed on drop.
pub(super) fn stage(ctx: &Ctx<'_>, dest: &str) -> Acted<NamedTempFile> {
    parents(ctx, dest)?;
    let dir = if ctx.sudo {
        std::env::temp_dir()
    } else {
        parent_of(dest)
    };
    NamedTempFile::new_in(&dir)
        .map_err(|e| Failure::new(format!("cannot make a temp file in {}: {e}", dir.display())))
}

/// Move a staged file to `dest` with its mode, owner and group.
pub(super) fn install(
    ctx: &Ctx<'_>,
    staged: NamedTempFile,
    dest: &str,
    mode: u32,
    owner: Option<&str>,
    group: Option<&str>,
) -> Acted<()> {
    // Closed before it is moved or copied.
    let staged = staged.into_temp_path();
    if !ctx.sudo {
        set_mode(&staged, mode).map_err(|e| Failure::new(format!("cannot set the mode: {e}")))?;
        return staged
            .persist(dest)
            .map_err(|e| Failure::new(format!("cannot place {dest}: {e}")));
    }
    set_mode(&staged, 0o600)
        .map_err(|e| Failure::new(format!("cannot secure the temp file: {e}")))?;
    let from = staged.display().to_string();
    let mode = format!("{mode:04o}");
    let mut argv = vec!["install", "-m", &mode];
    argv.extend(ownership(owner, group));
    argv.extend([from.as_str(), dest]);
    ctx.perform(&argv, true)
}

/// `install(1)`'s owner and group flags.
pub(super) fn ownership<'a>(owner: Option<&'a str>, group: Option<&'a str>) -> Vec<&'a str> {
    let mut flags = Vec::new();
    if let Some(o) = owner {
        flags.extend(["-o", o]);
    }
    if let Some(g) = group {
        flags.extend(["-g", g]);
    }
    flags
}

/// A bare relative path has `Some("")` for a parent, which is the current
/// directory said the long way.
fn parent_of(path: &str) -> PathBuf {
    match Path::new(path).parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Create the target and any missing parents, giving the parents `0755` and
/// the leaf `mode`.
///
/// Not `create_dir_all`: that gives every level a umask-derived mode, which is
/// what §6.3 says modes are not. This matches GNU `install -d -m`.
pub(super) fn create_dirs(path: &Path, leaf_mode: u32) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut cur = Some(path);
    // `Path::new("foo").parent()` is `Some("")`, and `""` never exists.
    while let Some(p) = cur.filter(|p| !p.as_os_str().is_empty() && !p.exists()) {
        missing.push(p);
        cur = p.parent();
    }
    for (i, dir) in missing.iter().rev().enumerate() {
        std::fs::create_dir(dir)?;
        let mode = if i + 1 == missing.len() {
            leaf_mode
        } else {
            0o755
        };
        set_mode(dir, mode)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the unix twin's signature, so callers are not cfg-split"
)]
pub(super) fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_filename_stages_in_the_current_directory() {
        assert_eq!(parent_of("file.gz"), PathBuf::from("."));
        assert_eq!(parent_of("/a/b/file.gz"), PathBuf::from("/a/b"));
    }
}
