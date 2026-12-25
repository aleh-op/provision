//! `file` — ensure a filesystem entry. Spec §6.3.
//!
//! Two rules shape everything here. Reading obeys `sudo` as much as writing
//! does, because a target the step needs root to write is usually one it
//! needs root to read. And the atomic-write staging directory depends on
//! which path is taken: without sudo the temp file must sit next to the
//! destination, because rename is only atomic within one filesystem; with
//! sudo it must not, because being unable to create a file next to the
//! destination is the whole reason the step said sudo.

use super::{Acted, Ctx, Effect, place};
use crate::config::model::Step;
use crate::error::Result;
use crate::report::Failure;
use crate::template::{Engine, expanduser, expanduser_in};
use crate::yaml::N;
use minijinja::Value;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    File,
    Dir,
    Link,
    Absent,
}

impl State {
    fn parse(name: &str, at: N<'_>) -> Result<State> {
        Ok(match name {
            "file" => State::File,
            "dir" => State::Dir,
            "link" => State::Link,
            "absent" => State::Absent,
            other => {
                return Err(at
                    .err(format!("unknown file state `{other}`"))
                    .with_note("one of: file, dir, absent, link"));
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spec {
    pub path: String,
    pub state: State,
    /// The bytes the target must hold, resolved at parse time from `content`
    /// or by reading `src`, so probe and apply compare the same thing.
    pub content: Option<Vec<u8>>,
    /// `state: link` only: the target, stored exactly as written. No
    /// canonicalisation, so a relative link stays relative.
    pub link_to: Option<String>,
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub force: bool,
    /// What to call this file in a diff header. `template` in directory mode
    /// sets the path relative to `src`, which is what §6.4 asks a per-file
    /// diff to be headed by; everything else uses the destination.
    pub label: Option<String>,
}

/// Read a target's bytes the way `file` reads them — through `sudo` when the
/// step said so (§6.3) — for an action that has to look before it can say
/// what the file should hold. `Ok(None)` is "not there".
///
/// `json` needs this and `file` does not: `file` knows its content at parse
/// time, and a merge cannot know its own until it has read the disk (§6.11).
/// It goes through a `Spec` rather than a second copy of the sudo rule,
/// because two readers that drift are two answers to "what is on disk".
pub(crate) fn probe(path: &str, ctx: &Ctx<'_>) -> Acted<Option<Vec<u8>>> {
    let reader = Spec {
        path: path.to_string(),
        state: State::File,
        content: None,
        link_to: None,
        mode: None,
        owner: None,
        group: None,
        force: false,
        label: None,
    };
    match stat(path, ctx)?.kind {
        Kind::Missing => Ok(None),
        Kind::File => reader.read(ctx).map(Some),
        _ => Err(Failure::new(format!(
            "{path} exists and is not a regular file"
        ))),
    }
}

/// The `mode`/`owner`/`group` trio. `template` takes all three with the same
/// meaning and the same sudo requirement (spec §6.4), so it parses them here
/// rather than growing a second set of rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Metadata {
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
}

impl Metadata {
    /// A rendered template is a `file` whose content was computed.
    pub(crate) fn into_file(self, path: String, content: Vec<u8>, label: Option<String>) -> Spec {
        Spec {
            path,
            state: State::File,
            content: Some(content),
            link_to: None,
            mode: self.mode,
            owner: self.owner,
            group: self.group,
            force: false,
            label,
        }
    }
}

/// Parse `mode`, `owner` and `group` from any action body that takes them.
pub(crate) fn parse_metadata(
    step: &Step<'_>,
    engine: &Engine,
    ctx: &Value,
    raw: bool,
) -> Result<Option<Metadata>> {
    let body = step.body;
    let render = |src: &str| super::rendered(engine, ctx, raw, src);

    let mode = match body.get("mode") {
        Some(n) => {
            // `mode: 0644` unquoted is a number, and which number depends on
            // whether the reader thinks it is YAML 1.1 (octal 420) or 1.2
            // (decimal 644). Neither is what was meant, so the error says to
            // quote it rather than picking one.
            let Ok(raw_text) = n.as_str() else {
                return Err(n.err("`mode` must be a quoted string").with_note(
                    "octal, quoted so YAML keeps the leading zero \
                     and does not read it as a number: \"0644\"",
                ));
            };
            let Some(text) = render(raw_text) else {
                return Ok(None);
            };
            Some(parse_mode(&text, n)?)
        }
        None => None,
    };

    // Spec §6.3: owner and group are independent, and both need sudo.
    let sudo = step
        .mods
        .sudo
        .is_some_and(|n| crate::config::model::mod_bool(n, engine, ctx).unwrap_or(false));
    for (name, node) in [("owner", body.get("owner")), ("group", body.get("group"))] {
        if let Some(n) = node.filter(|_| !sudo) {
            return Err(n
                .err(format!("`{name}` requires `sudo: true`"))
                .with_note("only root may change a file's owner or group"));
        }
    }

    let field = |k: &str| -> Result<Option<String>> {
        let src = body.get(k).map(|n| n.as_str()).transpose()?;
        Ok(src.and_then(render))
    };
    Ok(Some(Metadata {
        mode,
        owner: field("owner")?,
        group: field("group")?,
    }))
}

// ── parsing ───────────────────────────────────────────────────────────────

pub(crate) fn parse(
    step: &Step<'_>,
    engine: &Engine,
    ctx: &Value,
    raw: bool,
    defer_src: bool,
) -> Result<Option<Spec>> {
    let body = step.body;
    let render = |src: &str| super::rendered(engine, ctx, raw, src);
    let Some(path_at) = body.get("path") else {
        return Err(body.err("`file` requires `path`"));
    };
    let Some(path) = render(path_at.as_str()?) else {
        return Ok(None);
    };

    let state = match body.get("state") {
        Some(n) => {
            let Some(name) = render(n.as_str()?) else {
                return Ok(None);
            };
            State::parse(&name, n)?
        }
        None => State::File,
    };

    let Some(meta) = parse_metadata(step, engine, ctx, raw)? else {
        return Ok(None);
    };
    let (mode, owner, group) = (meta.mode, meta.owner, meta.group);

    let src_at = body.get("src");
    let content_at = body.get("content");
    // A YAML boolean or an error, like `pkg`'s `cask` and `shell`'s `login`:
    // `.ok()` swallowed the type error, so `force: "true"` read as false.
    let force = match body.get("force") {
        Some(n) => n.as_bool()?,
        None => false,
    };

    let mut link_to = None;
    let mut content = None;

    match state {
        State::File => match (content_at, src_at) {
            (Some(_), Some(s)) => {
                return Err(s
                    .err("`content` and `src` are mutually exclusive")
                    .with_note("content is the bytes; src is a file to copy them from"));
            }
            (None, None) => {
                return Err(body
                    .err("`file` state file needs `content` or `src`")
                    .with_note("an empty file is `content: \"\"` — there is no touch"));
            }
            (Some(c), None) => {
                let Some(text) = render(c.as_str()?) else {
                    return Ok(None);
                };
                content = Some(text.into_bytes());
            }
            (None, Some(s)) => {
                let Some(rel) = render(s.as_str()?) else {
                    return Ok(None);
                };
                let from = crate::config::load::resolve(s.file, &expanduser(&rel));
                // Spec §6.3, D18: on a walk that runs nothing, a source an
                // earlier `shell` or `cmd` step has yet to build is unresolved,
                // not missing. The bytes are the whole reason to parse this
                // step, so there is no half-parsed spec to hand back — the walk
                // that executes reads them after that step has run.
                if defer_src && !from.exists() {
                    return Ok(None);
                }
                match std::fs::read(&from) {
                    Ok(bytes) => content = Some(bytes),
                    Err(e) => {
                        return Err(s.err(format!("cannot read {}: {e}", from.display())));
                    }
                }
            }
        },
        State::Link => {
            let Some(s) = src_at else {
                return Err(body
                    .err("`file` state link needs `src`")
                    .with_note("src is what the link points at"));
            };
            let Some(target) = render(s.as_str()?) else {
                return Ok(None);
            };
            // Spec §3: `~` expands in every path field the tool owns, and
            // `src` is one of them. "Stored as given" in §6.3 rules out
            // canonicalising — resolving `..`, following links, making a
            // relative target absolute — not this. Without it a link written
            // `~/.local/bin/moongit` never matches the absolute target on
            // disk and the step reports changed forever.
            link_to = Some(expanduser_in(ctx, &target));
            // Spec §6.3: `content` is `state: file` only. On a link it was
            // accepted and did nothing.
            if let Some(n) = content_at {
                return Err(n
                    .err("`content` does not apply to `state: link`")
                    .with_note("a link has no bytes of its own; `src` is what it points at"));
            }
            // Spec §6.3: a symlink has no mode of its own worth setting, and
            // silently ignoring one is how a plan grows a line that does
            // nothing for a year.
            for (name, node) in [
                ("mode", body.get("mode")),
                ("owner", body.get("owner")),
                ("group", body.get("group")),
            ] {
                if let Some(n) = node {
                    return Err(n
                        .err(format!("`{name}` does not apply to `state: link`"))
                        .with_note("set it on the file the link points at instead"));
                }
            }
        }
        State::Dir | State::Absent => {
            if let Some(n) = content_at {
                return Err(n.err(format!(
                    "`content` does not apply to `state: {}`",
                    state_name(state)
                )));
            }
            // The same for `src`, which is a file to copy or a link target and
            // nothing else. On a directory or an absence it did nothing.
            if let Some(n) = src_at {
                return Err(n
                    .err(format!(
                        "`src` does not apply to `state: {}`",
                        state_name(state)
                    ))
                    .with_note(
                        "src is a file to copy for `state: file`, or the target of `state: link`",
                    ));
            }
        }
    }

    Ok(Some(Spec {
        path: expanduser_in(ctx, &path),
        state,
        content,
        link_to,
        mode,
        owner,
        group,
        force,
        label: None,
    }))
}

fn state_name(s: State) -> &'static str {
    match s {
        State::File => "file",
        State::Dir => "dir",
        State::Link => "link",
        State::Absent => "absent",
    }
}

// ParseIntError says "invalid digit"; the note below says what a mode is.
#[expect(
    clippy::map_err_ignore,
    reason = "the replacement diagnostic restates the cause"
)]
fn parse_mode(text: &str, at: N<'_>) -> Result<u32> {
    u32::from_str_radix(text.trim(), 8).map_err(|_| {
        at.err(format!("`{text}` is not a file mode"))
            .with_note("octal, quoted so YAML keeps the leading zero: \"0644\"")
    })
}

// ── what is there now ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Missing,
    File,
    Dir,
    Link,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Meta {
    kind: Kind,
    mode: u32,
    owner: String,
    group: String,
}

impl Meta {
    fn missing() -> Meta {
        Meta {
            kind: Kind::Missing,
            mode: 0,
            owner: String::new(),
            group: String::new(),
        }
    }
}

/// The mode of an existing regular file at `path`, or `None` when there is no
/// such file. For an action that keeps an existing target's mode (spec §6.3).
pub(crate) fn existing_mode(path: &str, ctx: &Ctx<'_>) -> Acted<Option<u32>> {
    let meta = stat(path, ctx)?;
    Ok((meta.kind == Kind::File).then_some(meta.mode))
}

/// Read the target's type, mode, owner and group — as root when the step said
/// sudo. `stat` does not follow symlinks by default on either platform, which
/// is what `state: link` needs.
fn stat(path: &str, ctx: &Ctx<'_>) -> Acted<Meta> {
    if ctx.reads_as_root() {
        let got = ctx.as_root(&["stat", stat_format(), path])?;
        if got.rc != 0 {
            ctx.confirm_root(path)?;
            return Ok(Meta::missing());
        }
        return Ok(parse_stat(&String::from_utf8_lossy(&got.stdout)));
    }

    match std::fs::symlink_metadata(path) {
        Ok(m) => Ok(Meta {
            kind: kind_of(&m),
            mode: mode_of(&m),
            owner: String::new(),
            group: String::new(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Meta::missing()),
        Err(e) => Err(cannot_read(path, &e)),
    }
}

fn cannot_read(path: &str, e: &std::io::Error) -> Failure {
    Failure::new(if e.kind() == std::io::ErrorKind::PermissionDenied {
        format!("cannot read {path} ({e}); add `sudo: true` to read it as root")
    } else {
        format!("cannot read {path}: {e}")
    })
}

// The raw `st_mode`, not a type name and a permission string. It was
// `%HT|%Lp` on macOS and `%F|%a` on Linux, and both lost something the
// unprivileged path (`mode_of`) keeps: `%Lp` prints only the low nine bits,
// so a setuid binary or a sticky directory read as changed forever under
// sudo; and `%F` is a localized sentence, so a German locale's
// "Verzeichnis" read as no known type, and "character special file"
// contained "file" and read as a regular one. One number carries both the
// type and every permission bit, in every locale. macOS prints it in octal,
// GNU in hex.
#[cfg(target_os = "macos")]
fn stat_format() -> &'static str {
    "-f%p|%Su|%Sg"
}

#[cfg(target_os = "macos")]
const STAT_MODE_RADIX: u32 = 8;

#[cfg(not(target_os = "macos"))]
fn stat_format() -> &'static str {
    "-c%f|%U|%G"
}

#[cfg(not(target_os = "macos"))]
const STAT_MODE_RADIX: u32 = 16;

fn parse_stat(text: &str) -> Meta {
    parse_stat_in(text, STAT_MODE_RADIX)
}

/// `parse_stat` for a given radix, so both platforms' output is testable on
/// either.
fn parse_stat_in(text: &str, radix: u32) -> Meta {
    const S_IFMT: u32 = 0o170_000;
    let mut parts = text.trim().split('|');
    let Some(raw) = parts
        .next()
        .and_then(|m| u32::from_str_radix(m.trim(), radix).ok())
    else {
        return Meta::missing();
    };
    let kind = match raw & S_IFMT {
        0o100_000 => Kind::File,
        0o040_000 => Kind::Dir,
        0o120_000 => Kind::Link,
        _ => Kind::Other,
    };
    Meta {
        kind,
        mode: raw & 0o7777,
        owner: parts.next().unwrap_or("").to_string(),
        group: parts.next().unwrap_or("").to_string(),
    }
}

#[cfg(unix)]
fn mode_of(m: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode_of(_m: &std::fs::Metadata) -> u32 {
    0
}

/// Whether this platform has file modes at all.
///
/// Off unix `mode_of` reads `0` for every target and `set_mode` writes
/// nothing, so a declared `mode` differs from what is read, applying it
/// changes nothing, and the delta is reported again on the next apply. A
/// `file` step with `mode:` was `changed` forever on Windows — including
/// `tasks/install.yml`, the step the README tells a Windows user to run —
/// which breaks §2's idempotency for the whole class (#57).
///
/// Accepted and ignored rather than refused: `mode: "0755"` is right on
/// every machine that has modes, and a plan that is correct on three
/// platforms should not need a `when:` to stay correct on the fourth.
/// `set_mode` has always silently done nothing here; this is the report
/// agreeing with it instead of claiming a change that never happened.
const MODE_APPLIES: bool = cfg!(unix);

fn kind_of(m: &std::fs::Metadata) -> Kind {
    let t = m.file_type();
    if t.is_symlink() {
        Kind::Link
    } else if t.is_dir() {
        Kind::Dir
    } else if t.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

// ── probe and apply ───────────────────────────────────────────────────────

impl Spec {
    /// Probe only. Touches nothing.
    pub(crate) fn plan(&self, ctx: &Ctx<'_>) -> Acted<Effect> {
        self.reach(ctx, false)
    }

    pub(crate) fn apply(&self, ctx: &Ctx<'_>) -> Acted<Effect> {
        self.reach(ctx, true)
    }

    /// One body for both, because a plan that does not compute exactly what
    /// apply would do is a plan that can disagree with it.
    fn reach(&self, ctx: &Ctx<'_>, act: bool) -> Acted<Effect> {
        if ctx.sudo && !ctx.root_available {
            return Ok(Effect::Unprobed);
        }
        let meta = stat(&self.path, ctx)?;
        match self.state {
            State::Absent => self.absent(ctx, &meta, act),
            State::Dir => self.dir(ctx, &meta, act),
            State::Link => self.link(ctx, &meta, act),
            State::File => self.file(ctx, &meta, act),
        }
    }

    // Spec §6.3: a path that is already gone is `ok`, not `changed`. That is
    // the case the second run of every idempotency test lands on.
    fn absent(&self, ctx: &Ctx<'_>, meta: &Meta, act: bool) -> Acted<Effect> {
        if meta.kind == Kind::Missing {
            return Ok(Effect::Ok);
        }
        if meta.kind == Kind::Dir && !self.force && !self.dir_is_empty(ctx)? {
            return Err(Failure::new(format!(
                "{} is a directory and is not empty; set `force: true` to remove it",
                self.path
            )));
        }
        if act {
            self.remove(ctx, meta.kind)?;
        }
        Ok(Effect::Changed(Some(format!("remove {}", self.path))))
    }

    fn dir(&self, ctx: &Ctx<'_>, meta: &Meta, act: bool) -> Acted<Effect> {
        match meta.kind {
            Kind::Missing => {
                let mode = self.mode.unwrap_or(0o755);
                if act {
                    self.make_dir(ctx, mode)?;
                }
                Ok(Effect::Changed(Some(format!(
                    "create directory {} mode {mode:04o}",
                    self.path
                ))))
            }
            Kind::Dir => self.metadata_only(ctx, meta, act),
            _ => Err(Failure::new(format!(
                "{} exists and is not a directory",
                self.path
            ))),
        }
    }

    fn link(&self, ctx: &Ctx<'_>, meta: &Meta, act: bool) -> Acted<Effect> {
        let want = self.link_to.as_deref().unwrap_or_default();
        match meta.kind {
            Kind::Link => {
                let have = self.read_link(ctx)?;
                if have
                    .as_deref()
                    .is_some_and(|h| same_target(h, want, &self.path))
                {
                    return Ok(Effect::Ok);
                }
                if act {
                    self.make_link(ctx, want)?;
                }
                Ok(Effect::Changed(Some(format!(
                    "link {} → {want} (was {})",
                    self.path,
                    have.unwrap_or_else(|| "?".into())
                ))))
            }
            Kind::Missing => {
                if act {
                    self.make_link(ctx, want)?;
                }
                Ok(Effect::Changed(Some(format!(
                    "link {} → {want}",
                    self.path
                ))))
            }
            // Spec §6.3: replacing a real file or directory with a link is
            // destructive enough to have to be asked for.
            _ => {
                if !self.force {
                    return Err(Failure::new(format!(
                        "{} exists and is not a symlink; set `force: true` to replace it",
                        self.path
                    )));
                }
                if act {
                    self.remove(ctx, meta.kind)?;
                    self.make_link(ctx, want)?;
                }
                Ok(Effect::Changed(Some(format!(
                    "replace {} with a link to {want}",
                    self.path
                ))))
            }
        }
    }

    fn file(&self, ctx: &Ctx<'_>, meta: &Meta, act: bool) -> Acted<Effect> {
        let want = self.content.as_deref().unwrap_or_default();
        let (have, kept_mode) = match meta.kind {
            Kind::Missing => (Vec::new(), 0o644),
            Kind::File => {
                let have = self.read(ctx)?;
                if have == want {
                    return self.metadata_only(ctx, meta, act);
                }
                // An existing target keeps the mode it has unless `mode` says
                // otherwise (spec §6.3).
                (have, meta.mode)
            }
            _ => {
                return Err(Failure::new(format!(
                    "{} exists and is not a regular file",
                    self.path
                )));
            }
        };
        if act {
            self.write(ctx, want, self.mode.unwrap_or(kept_mode))?;
        }
        Ok(Effect::Changed(Some(diff(
            &String::from_utf8_lossy(&have),
            &String::from_utf8_lossy(want),
            self.label.as_deref().unwrap_or(&self.path),
        ))))
    }

    /// The content already matches, or there is none: only mode, owner and
    /// group are left to compare.
    fn metadata_only(&self, ctx: &Ctx<'_>, meta: &Meta, act: bool) -> Acted<Effect> {
        let mode = self.mode.filter(|m| MODE_APPLIES && *m != meta.mode);
        let owner = self.owner.as_deref().filter(|o| *o != meta.owner);
        let group = self.group.as_deref().filter(|g| *g != meta.group);

        let mut deltas = Vec::new();
        if let Some(m) = mode {
            deltas.push(format!("mode {:04o} → {m:04o}", meta.mode));
        }
        if let Some(o) = owner {
            deltas.push(format!("owner {} → {o}", blank(&meta.owner)));
        }
        if let Some(g) = group {
            deltas.push(format!("group {} → {g}", blank(&meta.group)));
        }
        if deltas.is_empty() {
            return Ok(Effect::Ok);
        }
        if act {
            let owned = owner.is_some() || group.is_some();
            if owned {
                self.own(ctx)?;
            }
            // After `chown`, which clears setuid and setgid on Linux.
            if owned || mode.is_some() {
                self.chmod(ctx, self.mode.unwrap_or(meta.mode))?;
            }
        }
        Ok(Effect::Changed(Some(deltas.join("\n"))))
    }

    // ── the operations, once each, sudo and not ──────────────────────────

    fn read(&self, ctx: &Ctx<'_>) -> Acted<Vec<u8>> {
        if ctx.reads_as_root() {
            let got = ctx.as_root(&["cat", &self.path])?;
            if got.rc != 0 {
                return Err(Failure::new(format!(
                    "cannot read {} as root: {}",
                    self.path,
                    got.stderr_text().trim()
                )));
            }
            return Ok(got.stdout);
        }
        std::fs::read(&self.path).map_err(|e| cannot_read(&self.path, &e))
    }

    fn read_link(&self, ctx: &Ctx<'_>) -> Acted<Option<String>> {
        if ctx.reads_as_root() {
            let got = ctx.as_root(&["readlink", &self.path])?;
            let target = String::from_utf8_lossy(&got.stdout).trim_end().to_string();
            return Ok((got.rc == 0).then_some(target));
        }
        Ok(std::fs::read_link(&self.path)
            .ok()
            .map(|p| p.display().to_string()))
    }

    fn dir_is_empty(&self, ctx: &Ctx<'_>) -> Acted<bool> {
        if ctx.reads_as_root() {
            let got = ctx.as_root(&["ls", "-A", &self.path])?;
            if got.rc != 0 {
                return Err(Failure::new(format!(
                    "cannot list {} as root: {}",
                    self.path,
                    got.stderr_text().trim()
                )));
            }
            return Ok(got.stdout.iter().all(u8::is_ascii_whitespace));
        }
        Ok(std::fs::read_dir(&self.path).is_ok_and(|mut d| d.next().is_none()))
    }

    fn write(&self, ctx: &Ctx<'_>, bytes: &[u8], mode: u32) -> Acted<()> {
        use std::io::Write;
        let mut staged = place::stage(ctx, &self.path)?;
        staged
            .write_all(bytes)
            .and_then(|()| staged.flush())
            .map_err(|e| Failure::new(format!("cannot write the temp file: {e}")))?;
        let (owner, group) = (self.owner.as_deref(), self.group.as_deref());
        place::install(ctx, staged, &self.path, mode, owner, group)
    }

    fn make_dir(&self, ctx: &Ctx<'_>, mode: u32) -> Acted<()> {
        if ctx.sudo {
            let m = format!("{mode:04o}");
            let mut argv = vec!["install", "-d", "-m", &m];
            argv.extend(place::ownership(
                self.owner.as_deref(),
                self.group.as_deref(),
            ));
            argv.push(&self.path);
            return ctx.perform(&argv, true);
        }
        place::create_dirs(Path::new(&self.path), mode)
            .map_err(|e| Failure::new(format!("cannot create {}: {e}", self.path)))
    }

    fn make_link(&self, ctx: &Ctx<'_>, target: &str) -> Acted<()> {
        place::parents(ctx, &self.path)?;
        if ctx.sudo {
            return ctx.perform(&["ln", "-sfn", target, &self.path], true);
        }
        // -sfn without a shell: remove whatever is there, then link.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "removing what may not exist; the symlink below is the operation"
        )]
        let _ = remove_link(&self.path);
        symlink(target, &self.path)
            .map_err(|e| Failure::new(format!("cannot link {}: {e}", self.path)))
    }

    fn remove(&self, ctx: &Ctx<'_>, kind: Kind) -> Acted<()> {
        if ctx.sudo {
            let flag = if self.force { "-rf" } else { "-r" };
            return ctx.perform(&["rm", flag, &self.path], true);
        }
        let r = match kind {
            Kind::Dir if self.force => std::fs::remove_dir_all(&self.path),
            Kind::Dir => std::fs::remove_dir(&self.path),
            Kind::Link => remove_link(&self.path),
            _ => std::fs::remove_file(&self.path),
        };
        r.map_err(|e| Failure::new(format!("cannot remove {}: {e}", self.path)))
    }

    fn chmod(&self, ctx: &Ctx<'_>, mode: u32) -> Acted<()> {
        if ctx.sudo {
            return ctx.perform(&["chmod", &format!("{mode:04o}"), &self.path], true);
        }
        place::set_mode(Path::new(&self.path), mode)
            .map_err(|e| Failure::new(format!("cannot chmod {}: {e}", self.path)))
    }

    /// `owner` and `group` are independent and both require sudo, so there is
    /// no non-sudo path here to write.
    fn own(&self, ctx: &Ctx<'_>) -> Acted<()> {
        let spec = format!(
            "{}:{}",
            self.owner.as_deref().unwrap_or(""),
            self.group.as_deref().unwrap_or("")
        );
        ctx.perform(&["chown", &spec, &self.path], true)
    }
}

// ── helpers ───────────────────────────────────────────────────────────────

fn blank(s: &str) -> &str {
    if s.is_empty() { "?" } else { s }
}

/// Unified, three lines of context (spec §9.1). Content that is not text gets
/// a sentence instead: a diff of mojibake helps nobody.
fn diff(old: &str, new: &str, path: &str) -> String {
    if old.contains('\0') || new.contains('\0') {
        return format!("{path}: binary content differs");
    }
    let d = similar::TextDiff::from_lines(old, new);
    let text = d
        .unified_diff()
        .context_radius(3)
        .header("current", path)
        .to_string();
    if text.trim().is_empty() {
        format!("{path}: content differs")
    } else {
        text
    }
}

#[cfg(unix)]
fn symlink(target: &str, path: &str) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Windows has no one symlink: a link to a directory and a link to a file are
/// different objects, so which one is made depends on what `target` names.
/// Both need `SeCreateSymbolicLinkPrivilege` — an elevated shell, or
/// Developer Mode — and a plain user has neither (#124). A directory still
/// gets a link without it: a junction, which needs no privilege at all. The
/// symlink is tried first because it is the closer match to §6.3: a junction
/// can only hold an absolute target, so a relative `src` stops being relative.
#[cfg(windows)]
fn symlink(target: &str, path: &str) -> std::io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    /// What `CreateSymbolicLinkW` fails with when the privilege is missing.
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

    let target = &native_separators(target);
    let resolved = link_base(path).join(target);
    let is_dir = resolved.is_dir();
    let made = if is_dir {
        symlink_dir(target, path)
    } else {
        symlink_file(target, path)
    };
    match made {
        Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
            if is_dir {
                junction(&resolved, Path::new(path))
            } else {
                Err(std::io::Error::new(
                    e.kind(),
                    format!(
                        "{e}; a link to a file needs Developer Mode or an elevated shell \
                         on Windows (a link to an existing directory does not)"
                    ),
                ))
            }
        }
        other => other,
    }
}

#[cfg(not(any(unix, windows)))]
fn symlink(_target: &str, _path: &str) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "symlinks are not supported on this platform",
    ))
}

/// `src` as Windows stores a link target. Path APIs accept `/`, but a
/// relative symlink target is resolved by the filesystem, which does not:
/// a link to `./cloud` was made and then could not be followed, failing
/// with error 123, "the filename syntax is incorrect".
#[cfg(windows)]
fn native_separators(target: &str) -> String {
    target.replace('/', "\\")
}

/// The directory a relative link target is read from: the link's own.
#[cfg(windows)]
fn link_base(path: &str) -> &Path {
    Path::new(path).parent().unwrap_or_else(|| Path::new(""))
}

/// Point the new directory `path` at `target` as an NTFS junction.
///
/// std makes symlinks but not junctions, and the only way to make one is to
/// write the mount-point reparse data onto an empty directory by hand. The
/// layout is `REPARSE_DATA_BUFFER`'s `MountPointReparseBuffer`: the NT path
/// (`\??\C:\…`) and then the display path, each NUL-terminated.
#[cfg(windows)]
#[expect(unsafe_code, reason = "std has no way to make a junction")]
fn junction(target: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn DeviceIoControl(
            device: *mut std::ffi::c_void,
            code: u32,
            in_buf: *const std::ffi::c_void,
            in_size: u32,
            out_buf: *mut std::ffi::c_void,
            out_size: u32,
            returned: *mut u32,
            overlapped: *mut std::ffi::c_void,
        ) -> i32;
    }

    let too_long = |e: std::num::TryFromIntError| {
        std::io::Error::other(format!("target path is too long for a junction ({e})"))
    };
    let shown: Vec<u16> = std::path::absolute(target)?
        .as_os_str()
        .encode_wide()
        .collect();
    // `absolute` keeps a `\\?\` prefix it was given; the NT path adds its own.
    let shown = match shown.strip_prefix(&r"\\?\".encode_utf16().collect::<Vec<_>>()[..]) {
        Some(rest) => rest.to_vec(),
        None => shown,
    };
    let nt: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(shown.iter().copied())
        .collect();
    let nt_len = u16::try_from(nt.len() * 2).map_err(too_long)?;
    let shown_len = u16::try_from(shown.len() * 2).map_err(too_long)?;
    // Four u16 offsets and lengths, then both strings with their NULs.
    let data_len = 8 + u32::from(nt_len) + 2 + u32::from(shown_len) + 2;
    let data_len = u16::try_from(data_len).map_err(too_long)?;

    let mut buf = Vec::with_capacity(8 + usize::from(data_len));
    buf.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend(data_len.to_le_bytes());
    buf.extend(0u16.to_le_bytes());
    buf.extend(0u16.to_le_bytes());
    buf.extend(nt_len.to_le_bytes());
    buf.extend((nt_len + 2).to_le_bytes());
    buf.extend(shown_len.to_le_bytes());
    for unit in nt.iter().chain(&[0]).chain(&shown).chain(&[0]) {
        buf.extend(unit.to_le_bytes());
    }
    let buf_len = u32::try_from(buf.len()).map_err(too_long)?;

    std::fs::create_dir(path)?;
    let set = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .and_then(|dir| {
            let mut returned = 0u32;
            // SAFETY: the handle is an open directory owned by `dir` for the
            // whole call; `buf` is a complete mount-point reparse buffer whose
            // length is `buf_len`; there is no output buffer and no overlapped
            // I/O, so nothing is written through a pointer but `returned`.
            let ok = unsafe {
                DeviceIoControl(
                    dir.as_raw_handle(),
                    FSCTL_SET_REPARSE_POINT,
                    buf.as_ptr().cast(),
                    buf_len,
                    std::ptr::null_mut(),
                    0,
                    &raw mut returned,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    if set.is_err() {
        // Leave nothing behind: an empty directory where the link was meant
        // to be would read as "exists and is not a symlink" next run.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the error being returned is the one worth reporting"
        )]
        let _ = std::fs::remove_dir(path);
    }
    set
}

/// Remove a link without touching what it points at.
///
/// To Windows a directory symlink or junction is a directory, so
/// `remove_file` refuses it and `remove_dir` is what removes the link alone.
fn remove_link(path: &str) -> std::io::Result<()> {
    let removed = std::fs::remove_file(path);
    #[cfg(windows)]
    if removed.is_err() {
        return std::fs::remove_dir(path);
    }
    removed
}

/// Whether the link read back from `path` is the one asked for.
///
/// On unix it is the same string or it is not. On Windows a junction holds
/// only an absolute path and reads back with a `\\?\` prefix, so a link this
/// made from a relative `src` is compared by where it resolves to instead.
#[cfg(not(windows))]
fn same_target(have: &str, want: &str, _path: &str) -> bool {
    have == want
}

#[cfg(windows)]
fn same_target(have: &str, want: &str, path: &str) -> bool {
    if have == want || have == native_separators(want) {
        return true;
    }
    let have = have.strip_prefix(r"\\?\").unwrap_or(have);
    std::path::absolute(link_base(path).join(want))
        .is_ok_and(|w| w.to_string_lossy().eq_ignore_ascii_case(have))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from `stat -f '%p|%Su|%Sg'` (macOS) and `gstat -c '%f|%U|%G'`
    // (GNU) on the same five paths, so each row is one file read both ways.
    const ROWS: &[(&str, &str, Kind, u32)] = &[
        // /usr/bin/sudo: setuid. `%Lp` printed 511 and dropped the 4.
        ("104511|root|wheel", "8949|root|wheel", Kind::File, 0o4511),
        // /private/tmp: sticky. `%Lp` printed 777 and dropped the 1.
        ("41777|root|wheel", "43ff|root|wheel", Kind::Dir, 0o1777),
        // /tmp on macOS is a symlink, and stat does not follow it.
        ("120755|root|wheel", "a1ed|root|wheel", Kind::Link, 0o755),
        // /dev/null: GNU's `%F` says "character special file", which
        // contains "file" and used to read as a regular one.
        ("20666|root|wheel", "21b6|root|wheel", Kind::Other, 0o666),
        ("100644|me|staff", "81a4|me|staff", Kind::File, 0o644),
    ];

    #[test]
    fn the_raw_mode_keeps_the_type_and_every_permission_bit() {
        for (mac, gnu, kind, mode) in ROWS {
            for (text, radix) in [(mac, 8), (gnu, 16)] {
                let m = parse_stat_in(text, radix);
                assert_eq!(m.kind, *kind, "{text}");
                assert_eq!(m.mode, *mode, "{text}: {:o}", m.mode);
            }
        }
        let m = parse_stat_in("100644|me|staff", 8);
        assert_eq!((m.owner.as_str(), m.group.as_str()), ("me", "staff"));
    }

    // Nothing a successful stat prints fails to parse, but an empty answer
    // is "no such file" rather than a regular file with mode 0.
    #[test]
    fn output_that_is_not_a_mode_reads_as_missing() {
        assert_eq!(parse_stat_in("", 8).kind, Kind::Missing);
        assert_eq!(
            parse_stat_in("Verzeichnis|root|root", 16).kind,
            Kind::Missing
        );
    }

    // The fallback a non-elevated Windows user lands on (#124). Called
    // directly, because whether `symlink` reaches it depends on the machine's
    // Developer Mode, and the path that only runs without it is the one a
    // developer's own box would never exercise.
    #[cfg(windows)]
    #[test]
    fn a_junction_reads_as_the_link_it_was_asked_to_be() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("cloud");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("note.md"), "kept").unwrap();
        let link = dir.path().join("notes");
        let link_s = link.to_str().unwrap();

        junction(&target, &link).unwrap();

        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert_eq!(kind_of(&meta), Kind::Link);
        assert_eq!(
            std::fs::read_to_string(link.join("note.md")).unwrap(),
            "kept"
        );
        let have = std::fs::read_link(&link).unwrap().display().to_string();
        assert!(
            same_target(&have, target.to_str().unwrap(), link_s),
            "{have}"
        );
        assert!(same_target(&have, "cloud", link_s), "{have}");
        assert!(!same_target(&have, "elsewhere", link_s), "{have}");
        // What a relative symlink to `./cloud` reads back as, on a machine
        // allowed to make one: the target as stored, separators and all.
        assert!(same_target(r".\cloud", "./cloud", link_s));

        remove_link(link_s).unwrap();
        assert!(!link.exists());
        assert!(
            target.join("note.md").exists(),
            "removing the link removed its target's contents"
        );
    }
}
