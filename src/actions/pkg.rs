//! `pkg` — ensure packages through one manager. Spec §6.5.
//!
//! One table, one row per manager. Everything below the table is
//! manager-agnostic: it asks a row for its query, install, remove, upgrade
//! and refresh argv, and for how to read the query's output. Adding a manager
//! later is one row, not a module — which is also why the row carries a
//! parser function rather than the rest of the file carrying a `match`.

use super::{Acted, Ctx, Effect};
use crate::config::model::Step;
use crate::error::Result;
use crate::report::Failure;
use crate::template::Engine;
use minijinja::Value;
use minijinja::value::ValueKind;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Present,
    Absent,
    Latest,
}

/// Everything that differs between managers, and nothing that does not.
#[derive(Debug)]
pub(crate) struct Manager {
    pub name: &'static str,
    /// The binary that must be on PATH.
    pub bin: &'static str,
    query: &'static [&'static str],
    /// brew keeps casks in a separate list; nobody else has the concept.
    query_cask: Option<&'static [&'static str]>,
    /// Read `name version` pairs out of the query's stdout.
    parse: fn(&str) -> BTreeMap<String, String>,
    install: &'static [&'static str],
    remove: &'static [&'static str],
    upgrade: &'static [&'static str],
    /// `update_cache: true`. None where the manager has no such thing.
    refresh: Option<&'static [&'static str]>,
    cask_flag: Option<&'static str>,
    /// winget installs and uninstalls exactly one id per invocation, so a
    /// `names:` list is a loop rather than one call.
    one_per_call: bool,
    /// Refuses to run as root, so `sudo: true` is a validation error.
    rejects_root: bool,
    /// Never chosen when `manager` is absent (spec §6.5: the AUR is a
    /// decision a plan should have to write down).
    never_default: bool,
}

/// Spec §6.5. The default order is the order of this table, minus the rows
/// marked `never_default`.
pub(crate) const MANAGERS: &[Manager] = &[
    Manager {
        name: "pacman",
        bin: "pacman",
        query: &["pacman", "-Q"],
        query_cask: None,
        parse: parse_space_pairs,
        install: &["pacman", "-S", "--noconfirm", "--needed"],
        remove: &["pacman", "-R", "--noconfirm"],
        upgrade: &["pacman", "-S", "--noconfirm"],
        refresh: Some(&["pacman", "-Sy"]),
        cask_flag: None,
        one_per_call: false,
        rejects_root: false,
        never_default: false,
    },
    Manager {
        name: "yay",
        // Both read the same database, so the query is pacman's (spec §6.5).
        bin: "yay",
        query: &["pacman", "-Q"],
        query_cask: None,
        parse: parse_space_pairs,
        install: &["yay", "-S", "--noconfirm", "--needed"],
        remove: &["yay", "-R", "--noconfirm"],
        upgrade: &["yay", "-S", "--noconfirm"],
        refresh: Some(&["yay", "-Sy"]),
        cask_flag: None,
        one_per_call: false,
        rejects_root: true,
        never_default: true,
    },
    Manager {
        name: "apt",
        bin: "apt-get",
        // Plain `-W` also lists removed-but-config packages, which would read
        // as present and make `present` a silent no-op on a package that is
        // not installed. The status column is what rules those out.
        query: &[
            "dpkg-query",
            "-W",
            "-f",
            "${Package}\\t${Version}\\t${Status}\\n",
        ],
        query_cask: None,
        parse: parse_dpkg,
        // `env VAR=…` in front rather than a row field: it survives the
        // sudo wrapper with no new machinery. Without it a fresh machine
        // hits a debconf prompt, which waits on a stdin nobody is holding
        // until the watchdog kills the step ten minutes later.
        install: &[
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "install",
            "-y",
        ],
        remove: &[
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "remove",
            "-y",
        ],
        upgrade: &[
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "install",
            "-y",
            "--only-upgrade",
        ],
        refresh: Some(&["env", "DEBIAN_FRONTEND=noninteractive", "apt-get", "update"]),
        cask_flag: None,
        one_per_call: false,
        rejects_root: false,
        never_default: false,
    },
    Manager {
        name: "brew",
        bin: "brew",
        query: &["brew", "list", "--formula", "--versions"],
        query_cask: Some(&["brew", "list", "--cask", "--versions"]),
        parse: parse_space_pairs,
        install: &["brew", "install"],
        remove: &["brew", "uninstall"],
        upgrade: &["brew", "upgrade"],
        refresh: Some(&["brew", "update"]),
        cask_flag: Some("--cask"),
        one_per_call: false,
        rejects_root: true,
        never_default: false,
    },
    Manager {
        name: "winget",
        bin: "winget",
        query: &["winget", "list"],
        query_cask: None,
        parse: parse_winget,
        install: &[
            "winget",
            "install",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--id",
        ],
        remove: &["winget", "uninstall", "-e", "--id"],
        upgrade: &["winget", "upgrade", "-e", "--id"],
        refresh: None,
        cask_flag: None,
        one_per_call: true,
        rejects_root: false,
        never_default: false,
    },
];

/// Rows are unique by name and live in one static table, so the name is the
/// identity. Deriving this would compare the parser function pointers, which
/// the compiler rightly says means nothing.
impl PartialEq for Manager {
    fn eq(&self, other: &Manager) -> bool {
        self.name == other.name
    }
}

impl Eq for Manager {}

fn find(name: &str) -> Option<&'static Manager> {
    MANAGERS.iter().find(|m| m.name == name)
}

// ── query parsers, one per row ────────────────────────────────────────────

/// `name version`, one per line. pacman and brew both speak this.
fn parse_space_pairs(out: &str) -> BTreeMap<String, String> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let name = it.next()?;
            // brew prints every installed version; the first is enough to
            // tell "changed" from "not changed".
            Some((name.to_string(), it.next().unwrap_or("").to_string()))
        })
        .collect()
}

/// `name<TAB>version<TAB>status`, keeping what is installed.
///
/// dpkg's status is three words: what was asked for, an error flag, and what
/// is on disk. Installed is flag `ok` and state `installed`, whatever was
/// asked for — a `hold`, or a `deinstall` not yet carried out, is still on
/// disk. Matching the whole string as `install ok installed` called a held
/// package missing on every apply.
fn parse_dpkg(out: &str) -> BTreeMap<String, String> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            let name = it.next()?;
            let version = it.next().unwrap_or("");
            let status: Vec<&str> = it.next().unwrap_or("").split_whitespace().collect();
            matches!(status.as_slice(), [_, "ok", "installed"])
                .then(|| (name.to_string(), version.to_string()))
        })
        .collect()
}

/// winget prints a fixed-width table. Splitting on whitespace would take the
/// second *word* of the name — "Google Chrome" and "Visual Studio Code" are
/// the common case — so the columns are cut at the offsets the header gives.
/// Read against a live `winget list` on `mini_pc` on 2026-10-20; the gate has
/// only the fixture tests below.
fn parse_winget(out: &str) -> BTreeMap<String, String> {
    let mut lines = out.lines();
    let Some(header) = lines.find(|l| l.contains("Id") && l.contains("Version")) else {
        return BTreeMap::new();
    };
    // Char offsets, because the rows below are cut in `char`s: a non-ASCII
    // name earlier in a row shifts every byte offset after it. The header
    // itself is ASCII, so this converts nothing today and stops the two
    // halves from disagreeing if that ever stops being true.
    let head: Vec<char> = header.chars().collect();
    let at = |word: &str| {
        header
            .find(word)
            .and_then(|b| header.get(..b))
            .map(|before| before.chars().count())
    };
    let (Some(id_at), Some(version_at)) = (at("Id"), at("Version")) else {
        return BTreeMap::new();
    };
    // Where the Version column ends: the start of whatever column comes
    // next. It used to run to end of line, so every version carried the rest
    // of the row with it -- `120.0.6099.129  winget`, and a row with a blank
    // Version parsed as the version `winget`, which `Floor::satisfied_by`
    // then called unreadable and failed the step over (#55).
    //
    // The next column rather than `Source` by name: `winget list` inserts an
    // `Available` column when an upgrade exists, so naming `Source` would be
    // right only on the machines with nothing to upgrade.
    let version_end = (version_at + 1..head.len()).find(|&i| {
        head.get(i).is_some_and(|c| !c.is_whitespace())
            && head.get(i - 1).is_some_and(|c| c.is_whitespace())
    });
    let cut = |l: &str, from: usize, to: Option<usize>| -> String {
        let chars: Vec<char> = l.chars().collect();
        if from >= chars.len() {
            return String::new();
        }
        let end = to.unwrap_or(chars.len()).min(chars.len());
        chars
            .get(from..end.max(from))
            .unwrap_or_default()
            .iter()
            .collect::<String>()
            .trim()
            .to_string()
    };
    lines
        .skip_while(|l| l.starts_with('-'))
        .filter_map(|l| {
            let id = cut(l, id_at, Some(version_at));
            (!id.is_empty()).then(|| (id, cut(l, version_at, version_end)))
        })
        .collect()
}

// ── parsing ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spec {
    pub names: Vec<String>,
    pub state: State,
    pub manager: &'static Manager,
    pub cask: bool,
    /// `--adopt` on the brew cask install call (spec §6.5).
    pub adopt: bool,
    pub update_cache: bool,
    /// Spec §6.5: a `>=` floor. `None` is plain presence. It changes the
    /// question the step asks, never the call it makes — which is what lets
    /// it work on pacman, which has no floor syntax, and winget, whose
    /// `--version` is exact rather than a range.
    pub floor: Option<Floor>,
}

/// A `>=` version floor, parsed once. Spec §6.5 defines the comparison, and
/// `Floor::satisfied_by` is the whole of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Floor {
    /// As written, for the error message. The numbers are what is compared.
    pub text: String,
    want: Vec<u64>,
}

impl Floor {
    /// Spec §6.5: `>=` and nothing else. An exact pin is not a floor and
    /// would need the manager's own syntax; `<=` is not something a plan can
    /// act on.
    fn parse(src: &str) -> std::result::Result<Floor, String> {
        let Some(rest) = src.trim().strip_prefix(">=") else {
            return Err(format!("`{src}` is not a version floor"));
        };
        let text = rest.trim().to_string();
        let want = numeric_parts(&text);
        if want.is_empty() {
            return Err(format!("`{src}` names no version to compare"));
        }
        Ok(Floor { text, want })
    }

    /// `None` when the installed version has no leading number at all, which
    /// spec §6.5 makes a failure rather than a guess.
    fn satisfied_by(&self, installed: &str) -> Option<bool> {
        let have = numeric_parts(installed);
        if have.is_empty() {
            return None;
        }
        // Component by component, left to right, stopping where either side
        // runs out: a floor of `24` is about the major version and says
        // nothing about what follows it, so `24.0.0` clears `>=24` on the
        // first component and is not then failed for having no second one.
        for (h, w) in have.iter().zip(self.want.iter()) {
            if h != w {
                return Some(h > w);
            }
        }
        // Every shared component equal. `24.1` clears `>=24`; `24` clears
        // `>=24`; `24` does not clear `>=24.1`, because the floor asked for a
        // component the installed version does not reach.
        Some(have.len() >= self.want.len())
    }
}

/// Spec §6.5: drop a leading `epoch:`, split on `.` and `-`, and take whole
/// numbers from the left until one is not. Deliberately not Debian or rpm
/// ordering — a floor is a coarse question, those orderings disagree with
/// each other, and implementing either badly is worse than naming the rule.
fn numeric_parts(v: &str) -> Vec<u64> {
    let body = v.split_once(':').map_or(v, |(_, rest)| rest);
    body.split(['.', '-'])
        // The LEADING DIGITS of each component, not the whole component.
        // Requiring the whole of it was the bug: `map_while(parse)` stopped at
        // the first component carrying any suffix, so brew's `1.5.7_1` rebuild
        // marker read as `[1,5]` (`_` is not a split character), `3.6b` as
        // `[3]`, and a cask's `12.8,282010` as `[12]`. Each was then judged
        // BELOW the floor it already met -- 22 formulae and 2 casks on one
        // ordinary machine -- and apply did not merely misreport it: the
        // upgrade no-ops because the package is current, `verify_floor`
        // re-reads the same string, and the step is red on every apply,
        // forever.
        //
        // Taking the leading digits reads `1.5.7_1` as `[1,5,7]` and `3.6b` as
        // `[3,6]`, which is what the suffix means. A component with no leading
        // digit at all still ends the parse, so `latest` yields nothing and is
        // reported unreadable rather than guessed (D28).
        .map_while(|c| {
            let digits: String = c.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })
        .collect()
}

pub(crate) fn parse(
    step: &Step<'_>,
    engine: &Engine,
    ctx: &Value,
    raw: bool,
) -> Result<Option<Spec>> {
    let body = step.body;
    let render = |src: &str| super::rendered(engine, ctx, raw, src);

    let names = match (body.get("name"), body.get("names")) {
        (Some(_), Some(n)) => {
            return Err(n.err("`name` and `names` are mutually exclusive"));
        }
        (Some(n), None) => {
            let Some(one) = render(n.as_str()?) else {
                return Ok(None);
            };
            vec![one]
        }
        (None, Some(n)) => {
            let Ok(value) = engine.render_node(n, ctx) else {
                return Ok(None);
            };
            // A string answers `try_iter` by yielding its characters — the
            // same rule `{% for c in "abc" %}` follows — so asking only
            // whether it iterates would take `names: git` for three packages
            // called `g`, `i` and `t`. A list has to actually be a list.
            if value.kind() != ValueKind::Seq {
                return Err(n.err("`names` is a list of package names"));
            }
            match value.try_iter() {
                Ok(it) => it.map(|v| v.to_string()).collect(),
                Err(_) => return Err(n.err("`names` is a list of package names")),
            }
        }
        (None, None) => return Err(body.err("`pkg` requires `name` or `names`")),
    };
    if names.is_empty() {
        return Err(body.err("`pkg` names no packages"));
    }

    let state = match body.get("state") {
        Some(n) => {
            let Some(text) = render(n.as_str()?) else {
                return Ok(None);
            };
            match text.as_str() {
                "present" => State::Present,
                "absent" => State::Absent,
                "latest" => State::Latest,
                other => {
                    return Err(n
                        .err(format!("unknown package state `{other}`"))
                        .with_note("one of: present, absent, latest"));
                }
            }
        }
        None => State::Present,
    };

    // A YAML boolean or an error. `.ok()` used to swallow the type error, so
    // `cask: "true"` quietly installed the formula instead of the cask and
    // `update_cache: "yes"` quietly skipped the refresh. `service` and
    // `defaults` already refuse the same input.
    let cask = match body.get("cask") {
        Some(n) => n.as_bool()?,
        None => false,
    };
    let adopt = match body.get("adopt") {
        Some(n) => n.as_bool()?,
        None => false,
    };
    // Spec §6.5. Parsed here so the form is a validation error at the step's
    // own line, not a surprise at apply.
    let floor = match body.get("version") {
        Some(n) => {
            let Some(text) = render(n.as_str()?) else {
                return Ok(None);
            };
            Some(Floor::parse(&text).map_err(|e| {
                n.err(e)
                    .with_note("a floor is `>=` and a version, like `>=24` or `>=1.21.0`")
            })?)
        }
        None => None,
    };

    let update_cache = match body.get("update_cache") {
        Some(n) => n.as_bool()?,
        None => false,
    };
    let sudo = step
        .mods
        .sudo
        .is_some_and(|n| crate::config::model::mod_bool(n, engine, ctx).unwrap_or(false));

    // Spec §6.5: whether the step's backend is a fact about the *plan* or
    // about whichever host happens to be reading it. Written down, it is the
    // plan's and every host agrees. Resolved from PATH, it is this host's,
    // and a Linux plan validated from a Mac was told its `sudo: true` apt
    // steps must not run as root — because `brew` was what this machine had.
    let manager_named = body.get("manager").is_some();
    let manager = match body.get("manager") {
        Some(n) => {
            let Some(text) = render(n.as_str()?) else {
                return Ok(None);
            };
            let Some(m) = find(&text) else {
                let known: Vec<&str> = MANAGERS.iter().map(|m| m.name).collect();
                return Err(n
                    .err(format!("unknown package manager `{text}`"))
                    .with_note(format!("one of: {}", known.join(", "))));
            };
            m
        }
        // Spec §6.5: the first of the table on PATH, skipping the ones a plan
        // has to ask for by name.
        None => match MANAGERS
            .iter()
            .find(|m| !m.never_default && which::which(m.bin).is_ok())
        {
            Some(m) => m,
            None => {
                return Err(body
                    .err("no package manager found")
                    .with_note("looked for: pacman, apt-get, brew, winget"));
            }
        },
    };

    // Both rules below are about one named backend, so they are checked only
    // where the backend is named (spec §6.5). An unnamed one belongs to the
    // target machine, and the step meets it there: `reach` runs on the host
    // that will install the package, and refuses root for a manager that
    // refuses root — so plan and apply still say it, in the one place it is
    // true.
    if manager_named {
        if manager.rejects_root && sudo {
            return Err(step
                .at
                .err(format!("`{}` must not run as root", manager.name))
                .with_note(format!("{} refuses to be run under sudo", manager.name)));
        }
        if cask && manager.cask_flag.is_none() {
            return Err(body
                .err(format!("`cask` does not apply to `{}`", manager.name))
                .with_note("casks are a brew concept"));
        }
    }
    // Spec §6.5: `adopt` rides on the brew cask install call and nothing
    // else. Accepting it where it cannot be passed would leave a plan line
    // that reads like it does something and does not.
    if adopt {
        if let Some(n) = body.get("adopt").filter(|_| !cask) {
            return Err(n
                .err("`adopt` requires `cask: true`")
                .with_note("--adopt is a brew cask install option"));
        }
        if let Some(n) = body.get("adopt").filter(|_| state == State::Absent) {
            return Err(n
                .err("`adopt` does not apply to `state: absent`")
                .with_note("--adopt rides on the install call; a removal installs nothing"));
        }
    }

    // Spec §6.5: a floor belongs to `present` and nowhere else. `absent` has
    // no version; `latest` already takes the newest the manager offers, so a
    // floor on top either restates it or contradicts it.
    if let Some(n) = body.get("version").filter(|_| state != State::Present) {
        let (word, why) = match state {
            State::Absent => ("absent", "a package that is not there has no version"),
            _ => (
                "latest",
                "`latest` already takes the newest the manager offers",
            ),
        };
        return Err(n
            .err(format!("`version` does not apply to `state: {word}`"))
            .with_note(why));
    }

    Ok(Some(Spec {
        names,
        state,
        manager,
        cask,
        adopt,
        update_cache,
        floor,
    }))
}

// ── the verdict, which asks the row and never switches on it ─────────────

impl Spec {
    pub(crate) fn plan(&self, ctx: &Ctx<'_>) -> Acted<Effect> {
        self.reach(ctx, false)
    }

    pub(crate) fn apply(&self, ctx: &Ctx<'_>) -> Acted<Effect> {
        self.reach(ctx, true)
    }

    fn reach(&self, ctx: &Ctx<'_>, act: bool) -> Acted<Effect> {
        let m = self.manager;
        if which::which(m.bin).is_err() {
            return Err(Failure::new(format!("`{}` is not on PATH", m.bin)));
        }
        // The backend this host actually resolved to. A plan that named it
        // was told at validate; one that did not is told here, where the
        // manager is no longer a guess about somebody else's machine
        // (spec §6.5).
        if m.rejects_root && ctx.sudo {
            return Err(Failure::new(format!(
                "`{}` must not run as root; {} refuses to be run under sudo",
                m.name, m.name
            )));
        }
        if self.cask && m.cask_flag.is_none() {
            return Err(Failure::new(format!(
                "`cask` does not apply to `{}`; casks are a brew concept",
                m.name
            )));
        }
        // No unprobed guard here, unlike `file`: the query reads a local
        // database and never escalates, plan never mutates, and
        // `update_cache` never runs under plan. There is nothing for root to
        // protect, so plan answers even with a cold credential — the same as
        // `service`, which probes this situation identically.

        let before = self.installed(ctx)?;

        match self.state {
            State::Present => {
                let missing = self.subset(&before, false);
                // Spec §6.5: with a floor the declared state is "installed,
                // and at least N", so a name that is installed below the
                // floor is work too. It is not missing, so it is upgraded
                // rather than installed -- the same call `latest` uses, on
                // that name alone.
                let stale = self.below_floor(&before)?;
                if missing.is_empty() && stale.is_empty() {
                    return Ok(Effect::Ok);
                }
                if act {
                    self.refresh_cache(ctx)?;
                    if !missing.is_empty() {
                        self.run_on(ctx, m.install, &missing)?;
                        self.verify(ctx, &missing, true)?;
                    }
                    if !stale.is_empty() {
                        self.run_on(ctx, m.upgrade, &stale)?;
                    }
                    // Spec §6.5: the floor is verified after, and failing it
                    // fails the step. `apt-get install -y nodejs` exits 0
                    // having installed a version still below the floor when
                    // the repository offering a newer one was never
                    // registered -- the plan asked for something this
                    // machine's sources cannot provide, and silently
                    // reporting `changed` would hide that forever.
                    let ran = match (missing.is_empty(), stale.is_empty()) {
                        (false, false) => "install/upgrade",
                        (false, true) => "install",
                        _ => "upgrade",
                    };
                    self.verify_floor(ctx, ran)?;
                }
                let mut what = Vec::new();
                if !missing.is_empty() {
                    what.push(format!("install {}", missing.join(" ")));
                }
                if !stale.is_empty() {
                    what.push(format!("upgrade {}", stale.join(" ")));
                }
                Ok(Effect::Changed(Some(what.join(", "))))
            }
            State::Absent => {
                let present = self.subset(&before, true);
                if present.is_empty() {
                    return Ok(Effect::Ok);
                }
                if act {
                    self.run_on(ctx, m.remove, &present)?;
                    self.verify(ctx, &present, false)?;
                }
                Ok(Effect::Changed(Some(format!(
                    "remove {}",
                    present.join(" ")
                ))))
            }
            State::Latest => {
                let missing = self.subset(&before, false);
                if !act {
                    // Whether a newer version exists is not a question the
                    // local database answers, so plan says so rather than
                    // guessing. A missing package is knowable, and reported.
                    return if missing.is_empty() {
                        Ok(Effect::Unknown)
                    } else {
                        Ok(Effect::Changed(Some(format!(
                            "install {}",
                            missing.join(" ")
                        ))))
                    };
                }
                self.refresh_cache(ctx)?;
                // Install what is absent before upgrading what is not.
                // `apt-get install --only-upgrade` silently skips a package
                // that is not installed, and brew and winget error on one, so
                // upgrading the whole list would return ok with the missing
                // package still missing — plan saying `install X` and apply
                // quietly not doing it.
                if !missing.is_empty() {
                    self.run_on(ctx, m.install, &missing)?;
                    // Spec §6.5's "present after" applies here too: a package
                    // missing before and after has no version that moved, so
                    // the compare below cannot see it.
                    self.verify(ctx, &missing, true)?;
                }
                let held: Vec<String> = self
                    .names
                    .iter()
                    .filter(|n| !missing.contains(n))
                    .cloned()
                    .collect();
                if !held.is_empty() {
                    self.run_on(ctx, m.upgrade, &held)?;
                }
                let after = self.installed(ctx)?;
                let moved: Vec<String> = self
                    .names
                    .iter()
                    .filter(|n| before.get(key(n)) != after.get(key(n)))
                    .cloned()
                    .collect();
                if moved.is_empty() {
                    Ok(Effect::Ok)
                } else {
                    Ok(Effect::Changed(Some(format!(
                        "upgrade {}",
                        moved.join(" ")
                    ))))
                }
            }
        }
    }

    /// Installed names that do not clear the floor (spec §6.5). Empty when
    /// there is no floor. `Err` when a version has no leading number at all,
    /// which the spec makes a failure rather than a guess.
    fn below_floor(&self, installed: &BTreeMap<String, String>) -> Acted<Vec<String>> {
        let Some(floor) = &self.floor else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for n in &self.names {
            let Some(have) = installed.get(key(n)) else {
                continue;
            };
            match floor.satisfied_by(have) {
                Some(true) => {}
                Some(false) => out.push(n.clone()),
                None => {
                    return Err(Failure::new(format!(
                        "cannot compare `{n}` version `{have}` against `>={}`: no leading number",
                        floor.text
                    )));
                }
            }
        }
        Ok(out)
    }

    /// Spec §6.5: after the calls, every name must clear the floor. The
    /// message names the version it got and the floor it wanted, because
    /// those two numbers are the whole diagnosis -- almost always a missing
    /// repository rather than a wrong plan.
    fn verify_floor(&self, ctx: &Ctx<'_>, ran: &str) -> Acted<()> {
        let Some(floor) = &self.floor else {
            return Ok(());
        };
        let after = self.installed(ctx)?;
        let short: Vec<String> = self
            .names
            .iter()
            .filter_map(|n| {
                let have = after.get(key(n))?;
                (floor.satisfied_by(have) != Some(true)).then(|| format!("{n} is {have}"))
            })
            .collect();
        if short.is_empty() {
            return Ok(());
        }
        // Names the call that actually ran: a package below the floor is
        // upgraded, not installed, and an error should name the command a
        // reader can retype -- the same rule as `verify` above.
        Err(Failure::new(format!(
            "{} after `{} {ran}` reported success, below `>={}`",
            short.join(", "),
            self.manager.bin,
            floor.text,
        )))
    }

    /// Spec §6.5: `changed` means the query said missing before *and present
    /// after*. The second half has to be checked, because a manager call can
    /// exit 0 having done nothing — `apt-get install -y yarn` succeeds on
    /// Debian and installs nothing, `yarn` being a virtual package `cmdtest`
    /// provides, and `dpkg-query` still reports the name absent. Reported as
    /// `changed`, that step never converges: every apply claims the same
    /// install. `Ok` when the call did what it said.
    fn verify(&self, ctx: &Ctx<'_>, names: &[String], want_present: bool) -> Acted<()> {
        let after = self.installed(ctx)?;
        let wrong: Vec<&str> = names
            .iter()
            .filter(|n| after.contains_key(key(n)) != want_present)
            .map(String::as_str)
            .collect();
        if wrong.is_empty() {
            return Ok(());
        }
        let (verb, call) = if want_present {
            ("still not installed", "install")
        } else {
            ("still installed", "remove")
        };
        // Named after the binary, not the row: the row is called `apt` and
        // what ran was `apt-get`, and an error should name the command a
        // reader can retype.
        Err(Failure::new(format!(
            "{} {verb} after `{} {}` reported success",
            wrong.join(" "),
            self.manager.bin,
            call,
        )))
    }

    /// One query for the whole set (spec §6.5), not one per package.
    fn installed(&self, ctx: &Ctx<'_>) -> Acted<BTreeMap<String, String>> {
        let m = self.manager;
        let argv = if self.cask {
            m.query_cask.unwrap_or(m.query)
        } else {
            m.query
        };
        // A query reads a local database and needs no privilege, so it never
        // escalates — the same rule the gates and `service` probes follow.
        let got = ctx.ask(argv, false)?;
        // Every query lists what is installed and names no package, so a
        // non-zero exit is the query failing, not an answer. Its output was
        // parsed anyway: an error with empty stdout read as "nothing
        // installed", and `absent` reported `ok` without removing anything.
        if got.rc != 0 {
            let stderr = got.stderr_text();
            return Err(Failure::new(format!(
                "`{}` exited {}: {}",
                argv.join(" "),
                got.rc,
                stderr.lines().next().unwrap_or("")
            ))
            .with_stderr(stderr));
        }
        Ok((m.parse)(&String::from_utf8_lossy(&got.stdout)))
    }

    fn subset(&self, installed: &BTreeMap<String, String>, want_present: bool) -> Vec<String> {
        self.names
            .iter()
            .filter(|n| installed.contains_key(key(n)) == want_present)
            .cloned()
            .collect()
    }

    /// Spec §6.5: `update_cache` refreshes once per step, before the first
    /// install or upgrade call. Callers reach it only with work to do, and
    /// `absent` never does.
    fn refresh_cache(&self, ctx: &Ctx<'_>) -> Acted<()> {
        if self.update_cache
            && let Some(refresh) = self.manager.refresh
        {
            ctx.perform(refresh, ctx.sudo)?;
        }
        Ok(())
    }

    /// One call for the whole subset (spec §6.5).
    fn run_on(&self, ctx: &Ctx<'_>, verb: &'static [&'static str], names: &[String]) -> Acted<()> {
        let m = self.manager;
        let batches: Vec<&[String]> = if m.one_per_call {
            names.chunks(1).collect()
        } else {
            vec![names]
        };
        for batch in batches {
            let mut argv: Vec<&str> = verb.to_vec();
            if self.cask
                && let Some(flag) = m.cask_flag
            {
                argv.push(flag);
                // Install only: `brew upgrade` has no `--adopt` (spec §6.5).
                if self.adopt && verb == m.install {
                    argv.push("--adopt");
                }
            }
            argv.extend(batch.iter().map(String::as_str));
            ctx.perform(&argv, ctx.sudo)?;
        }
        Ok(())
    }
}

/// The name a query's output is keyed by.
///
/// brew accepts a tap-qualified name — `hashicorp/tap/packer` — and then
/// lists it as plain `packer`, so a step naming the qualified form would
/// never find it installed and would reinstall on every apply. Only brew puts
/// a slash in a package name, so taking the last path segment is safe for
/// every row and needs no field to say which. The *install* argv still gets
/// the name as written; only the lookup is normalised.
fn key(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::Floor;

    fn floor(src: &str) -> Floor {
        Floor::parse(src).expect("a valid floor")
    }

    // Spec §6.5 defines this comparison exactly, so it is pinned exactly.
    #[test]
    fn a_floor_compares_leading_numeric_components() {
        let f = floor(">=24");
        // The case this feature exists for: Ubuntu noble ships 18.19.1 and a
        // plan that registered NodeSource wants 24.
        assert_eq!(f.satisfied_by("18.19.1"), Some(false));
        assert_eq!(f.satisfied_by("24.1.0"), Some(true));
        assert_eq!(f.satisfied_by("24"), Some(true));
        assert_eq!(f.satisfied_by("25.0.0"), Some(true));
        // Comparison has already decided before it reaches the non-numeric
        // tail, which is what makes a distro version string usable at all.
        assert_eq!(f.satisfied_by("24.0.0-1nodesource1"), Some(true));
        assert_eq!(f.satisfied_by("23.9.9-1nodesource1"), Some(false));
        // apt epochs are dropped, so `1:8.2` is read as 8.2 -- without this
        // the epoch would be compared as the major version and everything
        // with one would clear every floor.
        assert_eq!(floor(">=8").satisfied_by("1:8.2.3"), Some(true));
        assert_eq!(floor(">=9").satisfied_by("1:8.2.3"), Some(false));
    }

    // The regression this rule was rewritten for, with the real version
    // strings it was wrong on. Requiring a whole component to parse made each
    // of these read as BELOW a floor it already met, and apply then went red
    // on every run: the upgrade no-ops because the package is current, and
    // the post-check re-reads the same string.
    #[test]
    fn a_suffix_does_not_drag_a_version_below_its_floor() {
        // brew's `_N` rebuild marker. `_` is not a split character, so the
        // whole-component rule stopped at `7_1` and reported [1, 5].
        assert_eq!(floor(">=1.5.7").satisfied_by("1.5.7_1"), Some(true));
        assert_eq!(floor(">=3.2.4").satisfied_by("3.2.4_10"), Some(true));
        assert_eq!(floor(">=1.4.0").satisfied_by("1.4.0_40"), Some(true));
        // A trailing letter.
        assert_eq!(floor(">=3.6").satisfied_by("3.6b"), Some(true));
        // A cask's `version,build` form.
        assert_eq!(floor(">=12.8").satisfied_by("12.8,282010"), Some(true));
        assert_eq!(floor(">=8.0.2").satisfied_by("8.0.2,6302"), Some(true));
        // And the suffix does not let a genuinely older version through.
        assert_eq!(floor(">=1.5.8").satisfied_by("1.5.7_1"), Some(false));
        assert_eq!(floor(">=3.7").satisfied_by("3.6b"), Some(false));
    }

    #[test]
    fn a_component_with_no_leading_digit_still_ends_the_parse() {
        // The rule reads leading digits, not whole components -- but a
        // component with no digit at all is still unreadable, so `latest`
        // fails the step rather than being guessed at (D28).
        assert_eq!(floor(">=24").satisfied_by("latest"), None);
        assert_eq!(floor(">=24").satisfied_by("stable"), None);
        // A readable prefix followed by an unreadable component just stops.
        assert_eq!(floor(">=1.2").satisfied_by("1.2.x"), Some(true));
    }

    #[test]
    fn a_floor_with_more_components_than_the_version_is_not_met() {
        // `24` does not clear `>=24.1`: the floor asked for a component the
        // installed version does not reach. The converse is fine -- `24.1`
        // clears `>=24`, which is the ordinary major-version floor.
        assert_eq!(floor(">=24.1").satisfied_by("24"), Some(false));
        assert_eq!(floor(">=24").satisfied_by("24.1"), Some(true));
        assert_eq!(floor(">=24.1").satisfied_by("24.1"), Some(true));
    }

    #[test]
    fn an_unreadable_version_is_not_guessed() {
        // Spec §6.5: no leading number means the step fails rather than
        // guessing. `None` is how that is signalled.
        assert_eq!(floor(">=24").satisfied_by("stable"), None);
        assert_eq!(floor(">=24").satisfied_by(""), None);
    }

    #[test]
    fn only_a_ge_floor_parses() {
        Floor::parse("24").unwrap_err();
        Floor::parse("<=24").unwrap_err();
        Floor::parse("==24").unwrap_err();
        Floor::parse(">=").unwrap_err();
        Floor::parse(">=stable").unwrap_err();
        // Whitespace either side of the operator is accepted.
        Floor::parse(" >= 24 ").expect("whitespace either side is accepted");
    }

    use super::*;

    // dpkg's status is three words: what was asked for (`install`, `hold`,
    // `deinstall`, …), an error flag, and what is on disk. Only the last two
    // say whether a package is installed. `apt-mark hold docker-ce` makes the
    // first word `hold`, and reading the whole string as `install ok
    // installed` called that package missing — so `apt-get install` ran, did
    // nothing, and the re-query failed the step on every apply.
    #[test]
    fn a_held_package_is_installed() {
        let out = "docker-ce\t5:27.0\thold ok installed\n\
                   git\t1:2.43\tinstall ok installed\n\
                   old\t1.0\tdeinstall ok installed\n";
        let got = parse_dpkg(out);
        assert_eq!(got.get("docker-ce").map(String::as_str), Some("5:27.0"));
        assert_eq!(got.get("git").map(String::as_str), Some("1:2.43"));
        assert_eq!(got.get("old").map(String::as_str), Some("1.0"));
    }

    // What is on disk decides it, and a package dpkg flags as broken is not
    // one to call converged.
    #[test]
    fn a_package_not_fully_installed_is_missing() {
        let out = "gone\t1.0\tdeinstall ok config-files\n\
                   half\t1.0\tinstall ok half-configured\n\
                   broken\t1.0\tinstall reinstreq installed\n\
                   never\t\tunknown ok not-installed\n";
        assert!(parse_dpkg(out).is_empty(), "{:?}", parse_dpkg(out));
    }

    // winget is the only manager Windows has, and the only coverage it had
    // ran through a shell stub inside `tests/apply.rs`, which is
    // `#![cfg(unix)]` — so the parser for the one Windows manager was
    // exercised on every platform except Windows. The table it reads is
    // column-aligned, not delimited, which is why the cut is by the header's
    // own offsets and in `char`s: the `Café` row misaligns under a byte
    // offset and the `7-Zip` row has no Version at all. Same fixture the
    // end-to-end test feeds the stub, read here with no shell in the way, so
    // this one runs on Windows too.
    #[test]
    fn parse_winget_cuts_by_the_headers_offsets() {
        let got = parse_winget(include_str!(
            "../../tests/fixtures/apply/pkg/winget_list.txt"
        ));
        // The `Id` column is cut between two header offsets and is exact.
        // Presence is keyed on it, which is the whole of what `pkg` asks
        // without a floor.
        assert_eq!(got.len(), 4, "{got:?}");
        for id in [
            "Google.Chrome",
            "Microsoft.VisualStudioCode",
            "7zip.7zip",
            "Cafe.MusicPlayer",
        ] {
            assert!(
                got.contains_key(id),
                "{id} was not read as installed: {got:?}"
            );
        }
        // The version is the Version column and nothing after it (#55). It
        // used to run to end of line and carry `Source` with it.
        assert_eq!(got["Google.Chrome"], "120.0.6099.129");
        assert_eq!(got["Microsoft.VisualStudioCode"], "1.85.1");
        // A non-ASCII name earlier in the row must not shift the cut.
        assert_eq!(got["Cafe.MusicPlayer"], "3.2.1");
        // Present with no version. The row still counts as installed: the
        // question `pkg` asks without a floor is presence, and a blank
        // Version column is not an absence. This read as the version
        // `winget` before, which `Floor::satisfied_by` called unreadable and
        // failed the step over.
        assert_eq!(got["7zip.7zip"], "");
    }

    // `winget list` grows an `Available` column when something can be
    // upgraded, so the column after Version is not always `Source`. Cutting
    // at the next column start rather than at a column named `Source` is
    // what makes both tables read the same.
    #[test]
    fn parse_winget_stops_at_the_next_column_whatever_it_is() {
        let got = parse_winget(
            "Name                    Id                            Version   Available  Source\n\
             ----------------------------------------------------------------------------------\n\
             Google Chrome           Google.Chrome                 120.0     121.0      winget\n",
        );
        assert_eq!(got["Google.Chrome"], "120.0", "{got:?}");
    }

    // No header, no table. An empty map is "nothing installed", which makes
    // the step offer every name — the safe answer. A panic or a row built
    // from the banner is not.
    #[test]
    fn parse_winget_without_a_header_reads_nothing() {
        assert!(
            parse_winget("Windows Package Manager v1.6\nNo installed package found.\n").is_empty()
        );
    }
}
