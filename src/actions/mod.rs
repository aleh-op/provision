//! The rendered actions. Three reduce to "run a command and judge it by its
//! exit code": `shell`, `cmd`, `assert`.
//!
//! Those share one implementation because they genuinely are one — the
//! differences are which argv gets built and what a success means. The typed
//! actions (`file`, `template`, `pkg`, `service`, `git`, `defaults`,
//! `download`, `json`) each need real state inspection and have their own
//! modules.

pub(crate) mod defaults;
pub(crate) mod download;
pub(crate) mod file;
pub(crate) mod git;
pub(crate) mod json;
pub(crate) mod pkg;
mod place;
pub(crate) mod service;
pub(crate) mod template;

use crate::config::model::{self, ActionDoc, Step};
use crate::error::{Diag, Result};
use crate::exec::process;
use crate::exec::sudo::Sudo;
use crate::report::Failure;
use crate::template::Engine;
use crate::yaml::N;
use minijinja::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Shell {
        script: String,
        interpreter: Interpreter,
        login: bool,
    },
    Cmd(Vec<String>),
    Assert {
        command: Option<String>,
        expr: Option<String>,
        msg: Option<String>,
    },
    Defaults(defaults::Spec),
    Download(download::Spec),
    File(file::Spec),
    Git(git::Spec),
    Json(json::Spec),
    Template(template::Spec),
    Service(service::Spec),
    Pkg(pkg::Spec),
    /// The stand-in a gate's spawn context carries. `unless` runs an argv
    /// the runner builds itself, so `gate_context` needs an `Action` it will
    /// never look at — and naming that honestly beats reusing a real variant.
    Gate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interpreter {
    Bash,
    Sh,
    Zsh,
    PowerShell,
    Pwsh,
}

impl Interpreter {
    /// Spec §6.1: bash on unix, powershell on Windows.
    pub(crate) fn default_for_host() -> Interpreter {
        if cfg!(windows) {
            Interpreter::PowerShell
        } else {
            Interpreter::Bash
        }
    }

    pub(crate) fn parse(name: &str, at: N<'_>) -> Result<Interpreter> {
        Ok(match name {
            "bash" => Interpreter::Bash,
            "sh" => Interpreter::Sh,
            "zsh" => Interpreter::Zsh,
            "powershell" => Interpreter::PowerShell,
            "pwsh" => Interpreter::Pwsh,
            other => {
                return Err(at
                    .err(format!("unknown interpreter `{other}`"))
                    .with_note("one of: bash, sh, zsh, powershell, pwsh"));
            }
        })
    }

    pub(crate) fn argv(self, script: &str, login: bool) -> Vec<String> {
        let s = |v: &str| v.to_string();
        match self {
            Interpreter::Bash | Interpreter::Sh | Interpreter::Zsh => {
                let prog = match self {
                    Interpreter::Bash => "bash",
                    Interpreter::Sh => "sh",
                    _ => "zsh",
                };
                let mut v = vec![s(prog)];
                if login {
                    v.push(s("-l"));
                }
                v.push(s("-c"));
                v.push(script.to_string());
                v
            }
            Interpreter::PowerShell | Interpreter::Pwsh => {
                let prog = if self == Interpreter::Pwsh {
                    "pwsh"
                } else {
                    "powershell"
                };
                // -NonInteractive so a step that would prompt fails instead of
                // hanging behind a spinner with no way to type at it.
                vec![
                    s(prog),
                    s("-NoProfile"),
                    s("-NonInteractive"),
                    s("-Command"),
                    script.to_string(),
                ]
            }
        }
    }
}

impl Action {
    /// The command to run, if this action runs one. `assert` with an `expr`
    /// and every typed action return `None`.
    pub(crate) fn argv(&self) -> Option<Vec<String>> {
        match self {
            Action::Shell {
                script,
                interpreter,
                login,
            } => Some(interpreter.argv(script, *login)),
            Action::Cmd(argv) => Some(argv.clone()),
            Action::Assert {
                command: Some(c), ..
            } => Some(Interpreter::default_for_host().argv(c, false)),
            // Named rather than `_`, for the reason the runner's typed
            // dispatch is: the only caller does `.expect("every remaining
            // action runs a command")`, so an action that runs one and is
            // missed here panics at run time instead of failing the build.
            // `assert` with an `expr` runs nothing, and a typed action does
            // its own work without an argv.
            Action::Assert { command: None, .. }
            | Action::Defaults(_)
            | Action::Download(_)
            | Action::File(_)
            | Action::Git(_)
            | Action::Json(_)
            | Action::Pkg(_)
            | Action::Service(_)
            | Action::Template(_)
            | Action::Gate => None,
        }
    }

    /// Spec §6.7: an assert never changes anything, so its success is `ok`
    /// and never `changed`. `shell` and `cmd` are judged by their gate.
    pub(crate) fn never_changes(&self) -> bool {
        matches!(self, Action::Assert { .. })
    }

    /// The table row this variant belongs to, or `None` for the gate's
    /// stand-in. No wildcard, and each arm names its row's static: a new
    /// variant fails the build until it points at a row.
    pub(crate) fn doc(&self) -> Option<&'static ActionDoc> {
        match self {
            Action::Shell { .. } => Some(&model::SHELL),
            Action::Cmd(_) => Some(&model::CMD),
            Action::Assert { .. } => Some(&model::ASSERT),
            Action::Defaults(_) => Some(&model::DEFAULTS),
            Action::Download(_) => Some(&model::DOWNLOAD),
            Action::File(_) => Some(&model::FILE),
            Action::Git(_) => Some(&model::GIT),
            Action::Json(_) => Some(&model::JSON),
            Action::Template(_) => Some(&model::TEMPLATE),
            Action::Service(_) => Some(&model::SERVICE),
            Action::Pkg(_) => Some(&model::PKG),
            Action::Gate => None,
        }
    }

    /// An action that inspects and changes state itself, rather than reporting
    /// through an exit code. It never reaches the runner's argv path. Read from
    /// the action's own table row, which the compiler guarantees it has.
    pub(crate) fn is_typed(&self) -> bool {
        self.doc().is_some_and(|d| d.typed)
    }
}

impl Action {
    /// Parse and render one step's action body.
    ///
    /// `defer_src` says a `file` step's `src` may not exist yet: an earlier
    /// `shell` or `cmd` step in the same plan can create any path, and on a
    /// walk that runs nothing it has not created it. Such a step parses to
    /// `Unparsed::Unresolved` rather than broken, and the walk that executes
    /// passes `false`, so a source that is still missing when the step runs is
    /// the error it always was (spec §6.3, D18).
    pub(crate) fn parse(
        engine: &Engine,
        step: &Step<'_>,
        ctx: &Value,
        raw: bool,
        defer_src: bool,
    ) -> Parsed<Action> {
        let f = Fields {
            engine,
            step,
            ctx,
            raw,
            defer_src,
        };
        let body = step.body;

        let action = match step.key {
            "shell" => {
                let long = body.as_str().is_err();
                let script_at = if long {
                    f.require("script")
                        .map_err(|d| d.with_note("or write the script directly: `shell: |`"))?
                } else {
                    body
                };
                let script = f.text(script_at)?;
                let interpreter = match f.get("interpreter") {
                    Some(n) => Interpreter::parse(&f.text(n)?, n)?,
                    None => Interpreter::default_for_host(),
                };
                // A YAML boolean or an error, not a silent `false` (see `pkg`'s
                // `cask`): `login: "true"` ran a non-login shell.
                let login = f.flag("login")?;
                Action::Shell {
                    script,
                    interpreter,
                    login,
                }
            }

            "cmd" => {
                // A single expression may hold the whole argv, which is how a
                // list built in `vars` reaches a `cmd` (spec §3.4).
                #[expect(
                    clippy::single_match_else,
                    reason = "both arms build the same Vec by different routes; an if-let hides that"
                )]
                let items: Vec<Value> = match body.as_seq() {
                    Ok(nodes) => nodes
                        .into_iter()
                        .map(|n| f.value(n))
                        .collect::<Parsed<_>>()?,
                    Err(_) => {
                        let value = f.value(body)?;
                        // A string answers `try_iter` with its characters, so
                        // `cmd: "echo hi"` became the argv `e c h o …` and
                        // failed at run time as `cannot run e`. `pkg`'s
                        // `names` guards the same trap the same way.
                        if value.kind() != minijinja::value::ValueKind::Seq {
                            return Err(body
                                .err("`cmd` is a list of arguments")
                                .with_note("cmd: [mv, src, dest] — use `shell` for a script")
                                .into());
                        }
                        match value.try_iter() {
                            Ok(it) => it.collect(),
                            Err(_) => {
                                return Err(body
                                    .err("`cmd` is a list of arguments")
                                    .with_note("cmd: [mv, src, dest] — use `shell` for a script")
                                    .into());
                            }
                        }
                    }
                };
                if items.is_empty() {
                    return Err(body.err("`cmd` is empty").into());
                }
                Action::Cmd(items.iter().map(ToString::to_string).collect())
            }

            "assert" => {
                // The second of the two in document order, whichever it is.
                let mut forms = body
                    .keys()?
                    .into_iter()
                    .filter(|(k, _)| matches!(*k, "command" | "expr"));
                if let (Some(_), Some((_, second))) = (forms.next(), forms.next()) {
                    return Err(second
                        .err("`command` and `expr` are mutually exclusive")
                        .with_note("command runs a shell command; expr is evaluated, nothing runs")
                        .into());
                }
                let command = f.optional("command")?;
                // An `expr` is an expression, not a template: it is evaluated
                // against the scope at run time, not rendered into text first.
                let expr = body
                    .get("expr")
                    .and_then(|n| n.as_str().ok())
                    .map(str::to_string);
                if command.is_none() && expr.is_none() {
                    return Err(body
                        .err("`assert` needs `command` or `expr`")
                        .with_note("command: a shell command that exits 0 · expr: an expression")
                        .into());
                }
                Action::Assert {
                    command,
                    expr,
                    msg: f.optional("msg")?,
                }
            }

            "file" => Action::File(file::parse(&f)?),
            "defaults" => Action::Defaults(defaults::parse(&f)?),
            "download" => Action::Download(download::parse(&f)?),
            "json" => Action::Json(json::parse(&f)?),
            "git" => Action::Git(git::parse(&f)?),
            "pkg" => Action::Pkg(pkg::parse(&f)?),
            "service" => Action::Service(service::parse(&f)?),
            "template" => Action::Template(template::parse(&f)?),
            // Unreachable in practice: `model` rejects any key that is not
            // an action, a structural keyword or a modifier before parsing
            // gets here, and every action key above is handled. An error
            // rather than `unreachable!` because a provisioning tool that
            // panics on a plan file is worse than one that explains itself.
            other => return Err(step.at.err(format!("`{other}` is not an action")).into()),
        };
        Ok(action)
    }
}

/// Why an action body gave no action.
pub(crate) enum Unparsed {
    Bad(Diag),
    /// A field would not render, or a `src` may not be judged yet. Nothing to
    /// report here: the expander's own sweep has already said what there is to
    /// say, with a position, and one bad `{{ … }}` is one diagnostic.
    Unresolved,
}

impl From<Diag> for Unparsed {
    fn from(d: Diag) -> Unparsed {
        Unparsed::Bad(d)
    }
}

pub(crate) type Parsed<T> = std::result::Result<T, Unparsed>;

/// A step's body as its action reads it.
pub(crate) struct Fields<'a, 'y> {
    pub engine: &'a Engine,
    pub step: &'a Step<'y>,
    pub ctx: &'a Value,
    /// `raw: true` means the body is not a template (spec §4): it still
    /// reaches the action, just as written.
    pub raw: bool,
    pub defer_src: bool,
}

impl<'y> Fields<'_, 'y> {
    pub(crate) fn get(&self, name: &str) -> Option<N<'y>> {
        self.step.body.get(name)
    }

    pub(crate) fn require(&self, name: &str) -> Result<N<'y>> {
        self.get(name).ok_or_else(|| {
            self.step
                .body
                .err(format!("`{}` requires `{name}`", self.step.key))
        })
    }

    pub(crate) fn render(&self, src: &str) -> Parsed<String> {
        if self.raw {
            return Ok(src.to_string());
        }
        self.engine
            .render(src, self.ctx)
            .or(Err(Unparsed::Unresolved))
    }

    /// A string, rendered. Any other YAML type is an error.
    pub(crate) fn text(&self, at: N<'_>) -> Parsed<String> {
        self.render(at.as_str()?)
    }

    /// Any scalar, rendered, for a field YAML may have typed.
    pub(crate) fn scalar(&self, at: N<'_>) -> Parsed<String> {
        self.render(&at.as_scalar_string()?)
    }

    /// Rendered with its type kept: a sole expression may yield a list (§3.4).
    pub(crate) fn value(&self, at: N<'_>) -> Parsed<Value> {
        self.engine
            .render_node(at, self.ctx)
            .or(Err(Unparsed::Unresolved))
    }

    pub(crate) fn required(&self, name: &str) -> Parsed<String> {
        self.text(self.require(name)?)
    }

    pub(crate) fn optional(&self, name: &str) -> Parsed<Option<String>> {
        self.get(name).map(|n| self.text(n)).transpose()
    }

    /// A YAML boolean, `false` when absent. Any other type is an error.
    pub(crate) fn flag(&self, name: &str) -> Result<bool> {
        self.get(name).map_or(Ok(false), |n| n.as_bool())
    }

    /// The step's `sudo`. One that will not read is reported by the expander.
    pub(crate) fn sudo(&self) -> bool {
        self.step
            .mods
            .sudo
            .is_some_and(|n| model::mod_bool(n, self.engine, self.ctx).unwrap_or(false))
    }
}

// ── typed actions ─────────────────────────────────────────────────────────

/// What a typed action's operations return. The failure is the one the step
/// reports, so a kill keeps its flag and a tool keeps its stderr all the way up.
pub(crate) type Acted<T> = std::result::Result<T, Failure>;

/// What a typed action did, or would do.
///
/// `shell`, `cmd` and `assert` report through an exit code, which is why they
/// run through the runner's argv path. Typed actions do their own work and
/// have to say what they did in their own words.
pub(crate) enum Effect {
    /// Already as declared.
    Ok,
    /// Cannot tell without asking a remote. `pkg` with `state: latest` on a
    /// package that is installed: whether a newer version exists is not a
    /// question the local database answers.
    Unknown,
    /// Differs. The string is the diff or the metadata delta, if there is one
    /// worth printing.
    Changed(Option<String>),
    /// Could not look: the answer needs a root this run does not have. Plan
    /// only — `apply` proved sudo works before the first step.
    Unprobed,
}

/// The part of the run a typed action needs. Two questions and a way to ask
/// them; nothing about scopes, templates, or the walk.
pub(crate) struct Ctx<'a> {
    /// The step's own `sudo: true`.
    pub sudo: bool,
    /// Whether escalation works at all. Only `plan` ever sees this false.
    pub root_available: bool,
    pub escalate: &'a Sudo,
    /// The step's `timeout` (spec §4). Every command a typed action runs is
    /// bound by it — `systemctl start` waits on the unit's own timeout and
    /// `apt-get install` waits forever on a dpkg lock, and §4 promises the
    /// step is killed either way.
    pub timeout: Duration,
    /// Spec §8, D19: the run's `--deadline` as an absolute instant, so every
    /// command this action runs can be clamped against what is *now* left.
    /// `timeout` above was computed once, before the action's first command,
    /// and a typed action runs several — a `pkg` step queries, installs and
    /// queries again. Without reclamping, each one got the whole remaining
    /// budget in turn and the step overran the deadline by a multiple of it.
    pub deadline: Option<Instant>,
    pub env: &'a BTreeMap<String, String>,
    /// What the last command actually got and whose clock gave it, for the
    /// wording of a kill. The clamp above means the second command of an
    /// action is bound by less than `timeout`, and a message that still
    /// named `timeout` would name a number no command was given — the same
    /// fault §8 names a step timeout the file does not contain to avoid.
    ///
    /// Both halves, not just the duration: a step with its own `timeout:`
    /// enters unbound by the deadline and can be clamped by it on a later
    /// command, and reading the duration fresh while the flag stayed at what
    /// the first command saw worded a deadline kill as a step timeout —
    /// after a number neither the file nor `--deadline` contains.
    pub last: std::cell::Cell<(Duration, bool)>,
}

impl Ctx<'_> {
    pub(crate) fn as_root(&self, argv: &[&str]) -> Acted<process::Raw> {
        self.ask(argv, true)
    }

    /// Run a command, escalating only when asked.
    ///
    /// Probes usually should not: `systemctl is-active` and `dpkg-query`
    /// answer for anyone, and asking for root to read a world-readable state
    /// is how `plan` stops working on a machine with a cold credential.
    ///
    /// Probes and mutations take the same path regardless, because a hung
    /// manager hangs `is-active` exactly as it hangs `start`.
    /// What this command gets: the lesser of the step's ceiling and the time
    /// the run has left, and whether the clock is the smaller. `None` means
    /// the run has none left at all.
    fn budget(&self) -> Option<(Duration, bool)> {
        process::clamp(self.deadline, self.timeout)
    }

    pub(crate) fn exec(&self, argv: &[&str], as_root: bool) -> std::io::Result<process::Raw> {
        // The clock ran out while an earlier command of this same action was
        // running. Answered as a kill rather than as an error, because that
        // is what happened: every caller already reports a `TimedOut` command
        // the way §8 wants, and inventing a second shape for the same event
        // would be a second wording for one thing.
        let Some((timeout, deadline_bound)) = self.budget() else {
            // Nothing left at all is the deadline's doing by definition:
            // the step's own ceiling cannot reach zero mid-action.
            self.last.set((Duration::ZERO, true));
            return Ok(process::Raw {
                rc: 124,
                stdout: Vec::new(),
                stderr: Vec::new(),
                how: process::How::TimedOut,
            });
        };
        self.last.set((timeout, deadline_bound));
        let argv: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
        let (argv, stdin) = if as_root {
            // The step's own `env` keys, exactly as the shell path passes
            // them (spec §7). Without this a `file` step with `sudo` and
            // `env` loses its keys where a `shell` step with the same two
            // modifiers keeps them.
            let keys: Vec<String> = self.env.keys().cloned().collect();
            (self.escalate.wrap(argv, &keys), self.escalate.stdin())
        } else {
            (argv, None)
        };
        process::capture(&process::Spawn {
            argv: &argv,
            cwd: None,
            env: self.env,
            stdin: stdin.as_deref(),
            timeout,
            stream: false,
        })
    }

    /// Run a command that does work. Any exit but `0` is a failure.
    ///
    /// The message is the **first** non-empty stderr line, not the last:
    /// systemd ends with "See `systemctl status ...`", which is a pointer,
    /// not a reason. The whole stderr goes to the failure block.
    pub(crate) fn perform(&self, argv: &[&str], as_root: bool) -> Acted<()> {
        let got = self.ask(argv, as_root)?;
        if got.rc != 0 {
            let (why, detail) = failure_reason(&got);
            return Err(
                Failure::new(format!("{} failed: {why}", command_name(argv))).with_stderr(detail),
            );
        }
        Ok(())
    }

    /// Run a command whose exit code is an answer. One that never gave an
    /// answer — it could not start, or was killed — is a failure.
    pub(crate) fn ask(&self, argv: &[&str], as_root: bool) -> Acted<process::Raw> {
        let got = self
            .exec(argv, as_root)
            .map_err(|e| Failure::new(format!("cannot run {}: {e}", command_name(argv))))?;
        self.stopped(&got)?;
        Ok(got)
    }

    /// `ask` without root, where a tool that is not installed is `None` rather
    /// than a failure: plan can still say what apply would try.
    pub(crate) fn probe(&self, argv: &[&str]) -> Acted<Option<process::Raw>> {
        let Ok(got) = self.exec(argv, false) else {
            return Ok(None);
        };
        self.stopped(&got)?;
        Ok(Some(got))
    }

    /// Whether `path` passes `test <flag>` as root.
    pub(crate) fn root_test(&self, flag: &str, path: &str) -> Acted<bool> {
        if self.ask(&["test", flag, path], true)?.rc == 0 {
            return Ok(true);
        }
        self.confirm_root(path)?;
        Ok(false)
    }

    /// sudo refusing and a command answering "no" both exit 1, so a "no" about
    /// `path` counts only while sudo still works.
    pub(crate) fn confirm_root(&self, path: &str) -> Acted<()> {
        let got = self.ask(&["true"], true)?;
        if got.rc == 0 {
            return Ok(());
        }
        Err(
            Failure::new(format!("cannot read {path} as root: sudo refused"))
                .with_stderr(got.stderr_text().trim()),
        )
    }

    /// The wording the shell path uses for a command that did not get to
    /// finish, so a `file` step and a `shell` step read the same when the
    /// same thing happened to them.
    pub(crate) fn stopped(&self, got: &process::Raw) -> Acted<()> {
        match got.how {
            process::How::Exited => Ok(()),
            process::How::Interrupted => Err(Failure::interrupted()),
            process::How::TimedOut => {
                let (got_time, deadline_bound) = self.last.get();
                // `exec` records a zero budget with the deadline to blame only
                // when it declined to spawn, so there was no wait to name. A
                // step's own `timeout: 0s` is spawned and killed (#56).
                let msg = if deadline_bound && got_time.is_zero() {
                    "deadline exceeded before the command ran".to_string()
                } else {
                    let whose = if deadline_bound {
                        "deadline exceeded"
                    } else {
                        "timed out"
                    };
                    format!("{whose} after {}", crate::report::human(got_time))
                };
                Err(Failure::timed_out(msg).with_stderr(got.stderr_text()))
            }
        }
    }

    /// Spec §6.3: with `sudo: true` every probe of the target runs as root,
    /// because a target the step needs root to write is usually one it needs
    /// root to read.
    pub(crate) fn reads_as_root(&self) -> bool {
        self.sudo
    }
}

/// Why a command failed, and the output to show under it.
///
/// stderr when it says anything. winget does not: it prints its errors to
/// stdout, after a progress spinner drawn with `\r`, so a failed `winget
/// uninstall` read `winget failed: failed` with nothing under it. Its last
/// stdout line is the error, which is where a tool that reports on stdout
/// puts it. The exit code when neither stream says anything at all.
fn failure_reason(got: &process::Raw) -> (String, String) {
    let stderr = got.stderr_text();
    if let Some(first) = stderr.lines().map(str::trim).find(|l| !l.is_empty()) {
        return (first.to_string(), stderr.trim().to_string());
    }
    let stdout = String::from_utf8_lossy(&got.stdout);
    // What a terminal would show of each line: the text after its last `\r`.
    let shown = |l: &'_ str| l.rsplit('\r').next().unwrap_or(l).trim().to_string();
    let last = stdout.lines().map(shown).rfind(|l| !l.is_empty());
    match last {
        Some(why) => (why, stdout.trim().to_string()),
        None => (format!("exit {}", got.rc), String::new()),
    }
}

/// The command a failure should be named after. `env VAR=… prog` is a way of
/// setting the environment, not a program anyone means to read about.
fn command_name<'a>(argv: &[&'a str]) -> &'a str {
    let mut i = 0;
    if argv.first() == Some(&"env") {
        i = 1;
        while argv.get(i).is_some_and(|a| a.contains('=')) {
            i += 1;
        }
    }
    argv.get(i).copied().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::sudo::Sudo;
    use std::time::Instant;

    fn raw(rc: i32, stdout: &str, stderr: &str) -> process::Raw {
        process::Raw {
            rc,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
            how: process::How::Exited,
        }
    }

    // What `winget uninstall` printed on a Windows host, spinner and all,
    // with nothing on stderr. It read `winget failed: failed`.
    #[test]
    fn a_failure_reported_on_stdout_names_its_last_line() {
        let (why, detail) = failure_reason(&raw(
            -1_978_335_107,
            "Found jq [jqlang.jq]\n\r   - \r   \\ \rThe package installed for user scope \
             cannot be uninstalled when running with administrator privileges.\r\n",
            "",
        ));
        assert_eq!(
            why,
            "The package installed for user scope cannot be uninstalled when running \
             with administrator privileges."
        );
        assert!(detail.starts_with("Found jq"), "{detail}");
    }

    #[test]
    fn stderr_still_wins_when_it_says_something() {
        let (why, detail) = failure_reason(&raw(1, "progress\n", "\nE: no such package\n"));
        assert_eq!(why, "E: no such package");
        assert_eq!(detail, "E: no such package");
    }

    #[test]
    fn a_silent_failure_names_its_exit_code() {
        let (why, detail) = failure_reason(&raw(3, " \n", ""));
        assert_eq!(why, "exit 3");
        assert_eq!(detail, "");
    }

    /// A context whose run clock ran out a second ago.
    fn spent<'a>(escalate: &'a Sudo, env: &'a BTreeMap<String, String>) -> Ctx<'a> {
        Ctx {
            sudo: false,
            root_available: false,
            escalate,
            timeout: Duration::from_secs(600),
            deadline: Instant::now().checked_sub(Duration::from_secs(1)),
            env,
            last: std::cell::Cell::new((Duration::from_secs(600), false)),
        }
    }

    /// Spec §8: a typed action runs several commands — `pkg` queries,
    /// installs and queries again — and each is clamped against what is
    /// *now* left. When nothing is left, the command is not spawned at all
    /// and the answer is the one every caller already handles: a kill.
    ///
    /// The third of §8's stopped-before-anything-ran shapes, and the only
    /// one that needs no process. The window is microseconds wide from
    /// outside: the command before this one is itself killed at the
    /// deadline, so an end-to-end test would be racing that kill rather
    /// than reaching here.
    #[test]
    fn a_command_reached_with_no_budget_left_is_not_spawned() {
        let sudo = Sudo::none();
        let env = BTreeMap::new();
        let ctx = spent(&sudo, &env);
        // A command that would take thirty seconds and leave a mark if it
        // ever ran. It returns instantly, which is the assertion: nothing
        // was spawned.
        let started = Instant::now();
        let got = ctx
            .exec(&["sleep", "30"], false)
            .expect("the branch answers without spawning");
        assert!(started.elapsed() < Duration::from_secs(1));
        // `124` and `TimedOut` together: the shape every caller already
        // reads for a command the clock killed, rather than a second shape
        // for the same event.
        assert_eq!(got.rc, 124);
        assert_eq!(got.how, process::How::TimedOut);
        assert!(got.stdout.is_empty());
        assert!(got.stderr.is_empty());
    }

    /// What the step then says. It names the event rather than a duration,
    /// the way `deadline exceeded before attempt 2/3` and `before the step
    /// ran` do. It used to say `deadline exceeded after 0ms` — right about
    /// whose clock, wrong about the wait, since no command ran (#56).
    #[test]
    fn the_wording_of_a_command_that_was_never_spawned() {
        let sudo = Sudo::none();
        let env = BTreeMap::new();
        let ctx = spent(&sudo, &env);
        let got = ctx.exec(&["sleep", "30"], false).expect("answered");
        assert_eq!(ctx.last.get(), (Duration::ZERO, true));
        let failure = ctx
            .stopped(&got)
            .expect_err("a killed command is a failure");
        assert_eq!(failure.msg, "deadline exceeded before the command ran");
        assert!(failure.timed_out);
    }

    /// The same context with time left spawns for real and records what the
    /// command was given, which is what a later kill's message names.
    #[test]
    fn a_command_with_budget_left_records_what_it_got() {
        let sudo = Sudo::none();
        let env = BTreeMap::new();
        let mut ctx = spent(&sudo, &env);
        ctx.deadline = Some(Instant::now() + Duration::from_secs(30));
        let got = ctx
            .exec(&[if cfg!(windows) { "cmd" } else { "true" }], false)
            .expect("a command that exists");
        assert_eq!(got.how, process::How::Exited);
        let (left, deadline_bound) = ctx.last.get();
        assert!(left <= Duration::from_secs(30));
        assert!(
            deadline_bound,
            "the run's clock was the smaller and the wording has to say so"
        );
        ctx.stopped(&got)
            .expect("a command that exited is not a kill");
    }
}
