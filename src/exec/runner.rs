//! The step pipeline: gates, retry, timeout, and the verdict.
//!
//! Spec §4 fixes the order — `when` → `unless` → `creates` → action →
//! `failed_when` → `changed_when` → `register`. `when` belongs to expansion,
//! because it decides whether the step exists at all; everything from
//! `unless` onward lives here.
//!
//! Expression evaluation is not here. The runner asks a `Judge` — implemented
//! by the expander, which owns the template engine and the scope — so that
//! `failed_when` can be consulted *inside* the retry loop. That is what makes
//! `retry` on an `assert` a readiness gate (spec §6.7) rather than a rerun of
//! something already deemed fine.

use crate::actions::{self, Acted, Action, Effect, Interpreter};
use crate::config::model::Retry;
use crate::error::{Diag, Result};
use crate::exec::process::{self, How, Output, Spawn};
use crate::exec::sudo::Sudo;
use crate::report::{Failure, Status};
use crate::template::expanduser;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// One step, rendered, ready to run.
pub(crate) struct Prepared {
    pub action: Action,
    pub unless: Option<String>,
    pub creates: Option<String>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub sudo: bool,
    pub timeout: Duration,
    pub retry: Option<Retry>,
    pub has_changed_when: bool,
    /// Spec §8: `timeout` above is the run's remaining `--deadline` rather
    /// than anything the file asked for, because the deadline was the smaller
    /// of the two. Only the wording of a timeout message depends on it.
    pub deadline_bound: bool,
    /// The step's own `timeout:`, unclamped. The retry loop needs this
    /// alongside `deadline` to reclamp before every attempt — `timeout`
    /// above is only ever right for the first one.
    pub own_timeout: Duration,
    /// Spec §8: the run's `--deadline`, as an absolute instant. `None` is no
    /// deadline. The retry loop rechecks this before each attempt, because a
    /// step admitted with time to spare can still run out of it between
    /// retries — the clamp at prepare time only ever priced in attempt one.
    pub deadline: Option<Instant>,
}

impl Prepared {
    /// Spec §6.1: a step is judged `changed` only when something declared what
    /// changing means. Without a gate the honest answer is `unknown`.
    fn gated(&self) -> bool {
        self.unless.is_some() || self.creates.is_some() || self.has_changed_when
    }

    /// Spec §8's clamp, taken now rather than at prepare time: the lesser of
    /// the step's own `timeout` and the time left on the run's clock, and
    /// whether the clock is the smaller. `None` once the clock has run out.
    ///
    /// Now, because anything that ran in between — an earlier attempt, a
    /// retry `delay`, an `unless` — spent time the prepare-time `timeout`
    /// still counts as left.
    fn budget(&self) -> Option<(Duration, bool)> {
        process::clamp(self.deadline, self.own_timeout)
    }

    /// What to call a timeout, which depends on whose clock ran out (spec §8).
    /// Naming a step timeout the file does not contain would send a reader
    /// hunting for a number nobody wrote, and §4's per-step number earns its
    /// keep precisely because it can be found.
    fn timed_out(&self) -> String {
        timed_out_msg(self.timeout, self.deadline_bound)
    }
}

fn timed_out_msg(timeout: Duration, deadline_bound: bool) -> String {
    let d = crate::report::human(timeout);
    if deadline_bound {
        format!("deadline exceeded after {d}")
    } else {
        format!("timed out after {d}")
    }
}

/// What the runner needs from the expander's scope. Three questions, so the
/// runner never has to know about scopes or templates.
pub(crate) trait Judge {
    /// `failed_when`, or the default `result.rc != 0`.
    fn failed(&self, out: &Output) -> Result<bool>;
    /// `changed_when`, when the step declares one.
    fn changed(&self, out: &Output) -> Result<Option<bool>>;
    /// `assert: {expr: …}`.
    fn expr(&self, src: &str) -> Result<bool>;
}

pub(crate) struct Done {
    pub status: Status,
    /// What `register` binds. `None` when the step never ran.
    pub out: Option<Output>,
    /// Spec §9.3: the step's own command's exit code, and `Some` exactly when
    /// the step ran one — `shell`, `cmd`, `assert`. A typed action's `out` is
    /// synthetic, invented below so `changed_when`, `failed_when` and
    /// `register` mean the same thing on every step; it never ran a command
    /// and reports no exit code. Nor does a skipped step: a gate decides
    /// whether the step runs and its result is not the step's.
    pub rc: Option<i32>,
    pub attempt: u32,
    pub attempts: u32,
    /// A typed action's diff or metadata delta. Never set by `shell`.
    pub detail: Option<String>,
    /// Extra words for the status column, like `template`'s `3 of 14`.
    pub note: Option<String>,
}

impl Done {
    fn one(status: Status) -> Done {
        Done {
            status,
            out: None,
            rc: None,
            attempt: 1,
            attempts: 1,
            detail: None,
            note: None,
        }
    }

    /// Ctrl-C rather than the step's own fault. `--keep-going` reads this:
    /// it carries on past a failure, never past an interrupt.
    pub(crate) fn interrupted(&self) -> bool {
        matches!(&self.status, Status::Failed(f) if f.interrupted)
    }
}

/// Two ways a step can stop early. A `Diag` is provision's own fault — a bad
/// expression, a broken plan — and aborts with a position. A `Failure` is the
/// step's outcome, and belongs on the step's own line.
enum Stop {
    Bad(Diag),
    Fail(Failure),
}

impl From<Diag> for Stop {
    fn from(d: Diag) -> Stop {
        Stop::Bad(d)
    }
}

type R<T> = std::result::Result<T, Stop>;

pub(crate) struct Runner {
    pub sudo: Sudo,
    pub stream: bool,
    /// Whether `sudo` can actually escalate right now. `apply` proves this in
    /// its preflight and it is always true there. `plan` only asks — it is the
    /// read-only command and must still work on a machine with a cold sudo
    /// credential, so a root gate it cannot run is reported unprobed (D11).
    pub root_available: bool,
}

enum Gate {
    Run,
    Skip(String),
    /// A gate that needs root on a run that has none. Not an answer.
    NoRoot,
}

impl Runner {
    pub(crate) fn apply(&self, p: &Prepared, judge: &dyn Judge) -> Result<Done> {
        settle(self.apply_inner(p, judge))
    }

    /// Probe without mutating. `unless` runs — it is a question by contract —
    /// `creates` is a stat, and an `assert` is evaluated: spec §6.7 says plan
    /// runs asserts, because an assert failing at plan time is the cheapest
    /// way to learn the plan is aimed at the wrong machine.
    pub(crate) fn probe(&self, p: &Prepared, judge: &dyn Judge) -> Result<Done> {
        settle(self.probe_inner(p, judge))
    }

    fn apply_inner(&self, p: &Prepared, judge: &dyn Judge) -> R<Done> {
        match self.gate(p)? {
            Gate::Skip(why) => return Ok(Done::one(Status::Skipped(why))),
            Gate::NoRoot => return Err(Stop::Fail(no_root())),
            Gate::Run => {}
        }
        if p.action.is_typed() {
            return self.typed(p, judge, true);
        }
        let (attempts, delay) = match p.retry {
            Some(r) => (r.attempts, r.delay),
            None => (1, Duration::ZERO),
        };
        self.attempt_loop(p, judge, attempts, delay)
    }

    /// The retry loop. `attempts` is a parameter rather than read from `p`
    /// because `plan` runs asserts with exactly one attempt: a
    /// `retry: {attempts: 30, delay: 2s}` readiness gate is a sixty-second
    /// wait for work plan has not done and is not about to do.
    ///
    /// Spec §8's clamp — a step's timeout is the lesser of its own and the
    /// run's remaining `--deadline` — is reapplied on every attempt, not just
    /// the first. A gate admitted with time to spare can still burn through
    /// the deadline across `delay`s and earlier attempts; without a recheck
    /// here, a late attempt would run on a stale, too-generous timeout and
    /// the walk could outlive `--deadline` entirely.
    fn attempt_loop(
        &self,
        p: &Prepared,
        judge: &dyn Judge,
        attempts: u32,
        delay: Duration,
    ) -> R<Done> {
        // The attempt before this one, once there is one. A stop between
        // attempts reports it rather than a result with nothing in it: spec
        // §10 says the register holds the last attempt, and the attempt that
        // ran is the last one.
        let mut last: Option<Done> = None;
        for attempt in 1..=attempts {
            if attempt > 1 {
                pause(delay, p.deadline);
            }
            if process::interrupted() {
                return stopped_between(last, Failure::interrupted());
            }
            let Some((timeout, deadline_bound)) = p.budget() else {
                let msg = format!("deadline exceeded before attempt {attempt}/{attempts}");
                return stopped_between(last, Failure::timed_out(msg));
            };
            let out = self.once(p, timeout, judge)?;
            let fatal = out.how != How::Exited;
            let done = Self::verdict(p, judge, out, timeout, deadline_bound, attempt, attempts)?;
            if !done.status.failed() || fatal || attempt == attempts {
                return Ok(done);
            }
            last = Some(done);
        }
        unreachable!("the loop returns on its last attempt")
    }

    fn probe_inner(&self, p: &Prepared, judge: &dyn Judge) -> R<Done> {
        match self.gate(p)? {
            Gate::Skip(why) => return Ok(Done::one(Status::Skipped(why))),
            // A gate that needs root when there is none is not a verdict.
            Gate::NoRoot => return Ok(Done::one(Status::WouldRunUnprobed)),
            Gate::Run => {}
        }
        if p.action.is_typed() {
            return self.typed(p, judge, false);
        }
        if let Action::Assert { .. } = &p.action {
            return self.attempt_loop(p, judge, 1, Duration::ZERO);
        }
        // Spec §6.1: a gate that said "run" is a verdict, and no gate at all
        // is one too — the step carries nothing that could skip it, so plan
        // knows it will run. Whether it will exit 0 is not a question about
        // state and is not plan's to answer. This used to split, with the
        // ungated half reading `unknown` (D20).
        Ok(Done::one(Status::WouldRun))
    }

    /// Run the action once. `assert: {expr: …}` spawns nothing, so it gets a
    /// synthetic result rather than its own path through the retry loop —
    /// `retry` has to behave identically for both assert forms.
    fn once(&self, p: &Prepared, timeout: Duration, judge: &dyn Judge) -> R<Output> {
        if let Action::Assert {
            expr: Some(src), ..
        } = &p.action
        {
            let ok = judge.expr(src)?;
            return Ok(Output {
                rc: i32::from(!ok),
                stdout: String::new(),
                stderr: String::new(),
                how: How::Exited,
            });
        }
        let argv = p
            .action
            .argv()
            .expect("every remaining action runs a command");
        self.spawn(p, timeout, argv, p.sudo)
    }

    fn spawn(
        &self,
        p: &Prepared,
        timeout: Duration,
        argv: Vec<String>,
        as_root: bool,
    ) -> R<Output> {
        let keys: Vec<String> = p.env.keys().cloned().collect();
        let argv = if as_root {
            self.sudo.wrap(argv, &keys)
        } else {
            argv
        };
        let stdin = if as_root { self.sudo.stdin() } else { None };
        process::run(&Spawn {
            argv: &argv,
            cwd: p.cwd.as_deref(),
            env: &p.env,
            stdin: stdin.as_deref(),
            timeout,
            stream: self.stream,
        })
        .map_err(|e| {
            let prog = argv.first().map_or("", String::as_str);
            Stop::Fail(Failure {
                msg: format!("cannot run `{prog}`: {e}"),
                rc: None,
                stderr: String::new(),
                interrupted: false,
                timed_out: false,
            })
        })
    }

    /// Associated rather than a method: the verdict reads the step and the
    /// judge, and nothing about the runner. It stopped reading the runner
    /// when `ungated_ok` went.
    fn verdict(
        p: &Prepared,
        judge: &dyn Judge,
        out: Output,
        timeout: Duration,
        deadline_bound: bool,
        attempt: u32,
        attempts: u32,
    ) -> R<Done> {
        let status = match out.how {
            // D22's twin: a stop is a kill like the clock's, so the same
            // rule holds. `rc` is `process::run`'s `128 + signal` — `130`
            // for Ctrl-C, `143` for a TERM — the value the step's
            // `register` already reports, and `interrupted` is what tells
            // it apart from a command that chose to exit `130` itself.
            // `Failure::interrupted` is kept for the paths where no command of the
            // step's ran at all.
            How::Interrupted => Status::Failed(Failure {
                msg: "interrupted".into(),
                rc: Some(out.rc),
                stderr: out.stderr.clone(),
                interrupted: true,
                timed_out: false,
            }),
            // D22: the child's `rc` is `124`, the same value the step's
            // `register` reports, and `timed_out` is what tells it apart
            // from a command that chose to exit `124` itself. Reporting
            // `null` here made the stream and the register disagree about
            // one step in one run.
            How::TimedOut => Status::Failed(Failure {
                msg: timed_out_msg(timeout, deadline_bound),
                rc: Some(out.rc),
                stderr: out.stderr.clone(),
                interrupted: false,
                timed_out: true,
            }),
            How::Exited if judge.failed(&out)? => Status::Failed(Failure {
                // Spec §6.7: an assert's `msg` is what the operator reads, so
                // it replaces the generic wording rather than joining it.
                msg: match &p.action {
                    Action::Assert { msg: Some(m), .. } => m.clone(),
                    _ => "exit".into(),
                },
                rc: Some(out.rc),
                stderr: out.stderr.clone(),
                interrupted: false,
                timed_out: false,
            }),
            How::Exited => match judge.changed(&out)? {
                // `changed_when` said so; or, with no `changed_when`, a gate
                // said the work was needed and the work succeeded. An action
                // that cannot change anything is excepted — a gate on one of
                // those is only a reason to run, not evidence of an effect.
                Some(true) => Status::Changed,
                None if p.gated() && !p.action.never_changes() => Status::Changed,
                // Spec §6.1, D20: everything else declares nothing about
                // state, so the exit code is the whole contract and it
                // succeeded. `unknown` was the old answer here, and it was
                // answering a question the step had never asked; `--strict`
                // is what now holds a convergence plan to declaring what it
                // manages.
                Some(false) | None => Status::Ok,
            },
        };
        Ok(Done {
            status,
            rc: Some(out.rc),
            out: Some(out),
            attempt,
            attempts,
            detail: None,
            note: None,
        })
    }

    /// A typed action inspects and changes state itself, so there is no exit
    /// code to judge. It is still given one — `0` or `1` — so that
    /// `changed_when`, `failed_when` and `register` mean the same thing on a
    /// `file` step as they do on a `shell` step.
    fn typed(&self, p: &Prepared, judge: &dyn Judge, act: bool) -> R<Done> {
        // The clamp is taken here, after the gate, not at prepare time: an
        // `unless` that ran for two seconds spent two seconds of the run's
        // clock, and the action gets only what is left (spec §8).
        let Some((timeout, deadline_bound)) = p.budget() else {
            return Err(Stop::Fail(Failure::timed_out(
                "deadline exceeded before the step ran",
            )));
        };
        let ctx = actions::Ctx {
            sudo: p.sudo,
            root_available: self.root_available,
            escalate: &self.sudo,
            // The step's own ceiling, unclamped: `Ctx` reclamps it against
            // the deadline per command, and handing it the entry-clamped
            // value would make the ceiling of command two the budget of
            // command one.
            timeout: p.own_timeout,
            deadline: p.deadline,
            env: &p.env,
            // Until a command runs, the clamp taken just above is the honest
            // answer: that is what the first one will get.
            last: std::cell::Cell::new((timeout, deadline_bound)),
        };
        let plain = |r: Acted<Effect>| r.map(|e| (e, None));
        let reached = match &p.action {
            Action::File(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Json(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Service(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Defaults(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Download(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Git(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Pkg(spec) => plain(if act {
                spec.apply(&ctx)
            } else {
                spec.plan(&ctx)
            }),
            Action::Template(spec) => {
                if act {
                    spec.apply(&ctx)
                } else {
                    spec.plan(&ctx)
                }
            }
            // Named rather than `_`, because the invariant this arm asserts
            // is only half enforced otherwise. `is_typed` reads the ACTIONS
            // table, so a new typed action is one row — and that row would
            // compile, pass `Action::doc()`, flow through `is_typed`, reach
            // this match and panic at run time. Listing the untyped variants
            // puts the failure back where the rest of the table's drift
            // already fails: the build.
            Action::Shell { .. } | Action::Cmd(_) | Action::Assert { .. } | Action::Gate => {
                unreachable!("is_typed and this match are the same set")
            }
        };

        let (mut status, detail, note) = match reached {
            Ok((Effect::Ok, note)) => (Status::Ok, None, note),
            Ok((Effect::Unknown, note)) => (Status::Unknown, None, note),
            Ok((Effect::Changed(d), note)) if act => (Status::Changed, d, note),
            Ok((Effect::Changed(d), note)) => (Status::WouldChange, d, note),
            Ok((Effect::Unprobed, _)) => (Status::WouldRunUnprobed, None, None),
            Err(f) => (Status::Failed(f), None, None),
        };

        let timed_out = matches!(&status, Status::Failed(f) if f.timed_out);
        let out = Output {
            rc: i32::from(status.failed()),
            stdout: String::new(),
            stderr: String::new(),
            how: if timed_out {
                How::TimedOut
            } else {
                How::Exited
            },
        };
        // The overrides only speak where the action reached a verdict at all.
        if !status.failed() && !matches!(status, Status::WouldRunUnprobed) {
            if judge.failed(&out)? {
                status = Status::Failed(Failure::new("failed_when"));
            } else if let Some(changed) = judge.changed(&out)? {
                status = match (changed, act) {
                    (true, true) => Status::Changed,
                    (true, false) => Status::WouldChange,
                    (false, _) => Status::Ok,
                };
            }
        }

        Ok(Done {
            status,
            out: Some(out),
            // No command ran; the `0`/`1` above is the override substrate and
            // not an exit code anybody should read (§9.3).
            rc: None,
            attempt: 1,
            attempts: 1,
            detail,
            note,
        })
    }

    fn gate(&self, p: &Prepared) -> R<Gate> {
        if let Some(cmd) = &p.unless {
            // Spec §4: the gate runs with the step's sudo, env and cwd. A root
            // step's `unless: test -f /root/.x` has to see root's view, or the
            // gate answers a question nobody asked.
            if p.sudo && !self.root_available {
                return Ok(Gate::NoRoot);
            }
            let argv = Interpreter::default_for_host().argv(cmd, false);
            let out = self.spawn(&gate_context(p), p.timeout, argv, p.sudo)?;
            match out.how {
                How::Exited if out.rc == 0 => return Ok(Gate::Skip("unless".into())),
                // Spec §10: an `unless` that cannot run is an error, not a
                // licence to run the step. 127 is the interpreter saying it
                // could not find the command and 126 that it could not execute
                // it; either way "the check is broken" and "the work is not
                // done" are not the same answer, and only one of them is safe
                // to assume.
                How::Exited if out.rc == 126 || out.rc == 127 => {
                    // Name the fix, not only the fault (#42). On a fresh
                    // machine this fires at the first thing the plan
                    // installs — the gate asks the tool whether it is
                    // there, and asking is what fails — so the reader most
                    // likely to see it is the one least likely to know the
                    // idiom. 126 and 127 are different faults with
                    // different fixes and used to share one message: 127 is
                    // "no such command", 126 is "found it, could not
                    // execute it", where `command -v` would succeed and
                    // change nothing.
                    let first = cmd.lines().next().unwrap_or("");
                    let msg = if out.rc == 127 {
                        format!(
                            "`unless` could not run: {first} — the command does not exist yet; \
                             a gate for a tool the plan installs is \
                             `command -v <tool> >/dev/null 2>&1`"
                        )
                    } else {
                        format!("`unless` could not run: {first} — found, but not executable")
                    };
                    return Err(Stop::Fail(Failure {
                        msg,
                        // The terminal names the gate's own code, which is
                        // the fault the operator has to fix. §9.3 keeps it
                        // out of the stream: a gate's result is never the
                        // step's, so `--json` reports the step's `rc`, which
                        // is `null` because no command of the step's ran.
                        rc: Some(out.rc),
                        stderr: out.stderr,
                        interrupted: false,
                        timed_out: false,
                    }));
                }
                // Same rule one line up, for the other way a gate fails to
                // give an answer. A hung `unless` told us nothing, and
                // "the check never finished" is not "the work is not done".
                // Provisional (2026-09-08 review, owner to confirm): it turns
                // a silent re-run into a failure.
                How::TimedOut => {
                    return Err(Stop::Fail(Failure {
                        msg: format!(
                            "`unless` {}: {}",
                            p.timed_out(),
                            cmd.lines().next().unwrap_or("")
                        ),
                        // §9.3: a gate's own result is never the step's, so
                        // there is no `rc` to report — but the clock killed
                        // this step and the runner is owed that much.
                        rc: None,
                        stderr: out.stderr,
                        interrupted: false,
                        timed_out: true,
                    }));
                }
                How::Interrupted => return Err(Stop::Fail(Failure::interrupted())),
                How::Exited => {}
            }
        }
        if let Some(path) = &p.creates
            && std::path::Path::new(&expanduser(path)).exists()
        {
            return Ok(Gate::Skip("creates exists".into()));
        }
        Ok(Gate::Run)
    }
}

/// A gate command runs with the step's `sudo`, `env` and `cwd` (spec §4), and
/// nothing else of the step's: never its retry, never its own gates.
fn gate_context(p: &Prepared) -> Prepared {
    Prepared {
        action: Action::Gate,
        unless: None,
        creates: None,
        cwd: p.cwd.clone(),
        env: p.env.clone(),
        sudo: p.sudo,
        timeout: p.timeout,
        retry: None,
        has_changed_when: false,
        deadline_bound: p.deadline_bound,
        own_timeout: p.own_timeout,
        deadline: p.deadline,
    }
}

fn no_root() -> Failure {
    Failure::new("this step's `unless` needs root and sudo is not available")
}

/// Sleep out a retry's `delay`, waking for a stop signal or the run's clock.
///
/// The delay is part of the step, so spec §8's "no step runs past the
/// deadline it was admitted under" reaches into it, and so does a TERM. The
/// caller rechecks both on the way out; this only has to stop waiting. The
/// tick is `wait_for`'s, for the same reason: 100ms on a stop is invisible.
fn pause(delay: Duration, deadline: Option<Instant>) {
    let end = Instant::now() + delay;
    let tick = Duration::from_millis(100);
    loop {
        let now = Instant::now();
        if now >= end || process::interrupted() || deadline.is_some_and(|d| now >= d) {
            return;
        }
        std::thread::sleep(tick.min(end - now));
    }
}

/// A stop between retry attempts, reported against the attempt that ran.
///
/// That attempt failed — it is why there was a next one — so its exit code,
/// output and attempt count stand, and only the reason the loop ended is new.
/// Before the first attempt there is nothing to keep.
fn stopped_between(last: Option<Done>, mut stop: Failure) -> R<Done> {
    let Some(mut done) = last else {
        return Err(Stop::Fail(stop));
    };
    if let Status::Failed(ran) = &done.status {
        stop.rc = ran.rc;
        stop.stderr.clone_from(&ran.stderr);
    }
    done.status = Status::Failed(stop);
    Ok(done)
}

/// A `Failure` is an outcome, not an error: it lands on the step's line and
/// the walk decides what to do about it.
fn settle(r: R<Done>) -> Result<Done> {
    match r {
        Ok(d) => Ok(d),
        Err(Stop::Fail(f)) => Ok(Done::one(Status::Failed(f))),
        Err(Stop::Bad(d)) => Err(d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The runner asks three questions and this answers none of them: every
    /// test below stops before a verdict is ever judged.
    struct NoJudge;

    impl Judge for NoJudge {
        fn failed(&self, _out: &Output) -> Result<bool> {
            unreachable!("the step never reached a verdict")
        }
        fn changed(&self, _out: &Output) -> Result<Option<bool>> {
            unreachable!("the step never reached a verdict")
        }
        fn expr(&self, _src: &str) -> Result<bool> {
            unreachable!("the step never reached a verdict")
        }
    }

    /// A step whose run clock ran out `ago` before now.
    ///
    /// `Action::Gate` is the action because none of these tests reaches the
    /// match that would look at it — they return on the budget check above
    /// it, which is the branch under test. A real typed action would need a
    /// `Spec` the branch never reads.
    fn spent(ago: Duration) -> Prepared {
        Prepared {
            action: Action::Gate,
            unless: None,
            creates: None,
            cwd: None,
            env: BTreeMap::new(),
            sudo: false,
            timeout: Duration::from_secs(1),
            retry: None,
            has_changed_when: false,
            deadline_bound: true,
            own_timeout: Duration::from_secs(600),
            deadline: Instant::now().checked_sub(ago),
        }
    }

    fn runner() -> Runner {
        Runner {
            sudo: Sudo::none(),
            stream: false,
            root_available: false,
        }
    }

    /// Spec §8: a typed action is clamped after its gate, not at prepare
    /// time, so an `unless` that spent the rest of the run's clock leaves it
    /// with nothing. The branch is a few microseconds wide from outside — the
    /// gate is itself killed at the deadline, so an end-to-end test would be
    /// racing the kill — and it was the only one of §8's three
    /// stopped-before-anything-ran shapes with no coverage at all.
    #[test]
    fn a_typed_action_with_no_budget_left_never_runs() {
        let Err(Stop::Fail(f)) = runner().typed(&spent(Duration::from_secs(1)), &NoJudge, true)
        else {
            panic!("a spent clock stops the step with a failure")
        };
        assert_eq!(f.msg, "deadline exceeded before the step ran");
        // No command ran, so there is no exit code to report (D30) and
        // nothing wrote to stderr. `timed_out` is what tells a runner the
        // clock is why, and it is the only discriminator there is.
        assert_eq!(f.rc, None);
        assert_eq!(f.stderr, "");
        assert!(f.timed_out);
        assert!(!f.interrupted);
    }

    /// The same clock, the retry loop. Reachable end-to-end (the fixture
    /// `retry_delay_clock.yml` lands here when `delay` outlives the
    /// deadline), but the attempt numbers in the message are not pinned
    /// anywhere, and they are the part that says which attempt the register
    /// holds.
    #[test]
    fn a_retry_with_no_budget_left_names_the_attempt_it_stopped_before() {
        let Err(Stop::Fail(f)) =
            runner().attempt_loop(&spent(Duration::from_secs(1)), &NoJudge, 3, Duration::ZERO)
        else {
            panic!("a spent clock stops the loop with a failure")
        };
        // Attempt one: nothing ran before it, so `stopped_between` has no
        // earlier attempt to report and the failure stands on its own.
        assert_eq!(f.msg, "deadline exceeded before attempt 1/3");
        assert_eq!(f.rc, None);
        assert!(f.timed_out);
    }

    /// A step with no `--deadline` has no clock to run out of, whatever its
    /// own `timeout` says. `None` there is "no deadline", not "no time" --
    /// the two read the same at the call site and only one of them stops a
    /// step.
    #[test]
    fn no_deadline_is_not_a_spent_one() {
        let mut p = spent(Duration::from_secs(1));
        p.deadline = None;
        assert_eq!(p.budget(), Some((Duration::from_secs(600), false)));
    }
}
