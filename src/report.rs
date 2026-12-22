//! What a run reports: the event vocabulary `plan` and `apply` both emit
//! (spec §9) and the `Manifest` the walk prints first.
//!
//! Neutral ground. `expand`, `exec` and `actions` produce these types and
//! `output` renders them; none of them owns the vocabulary, so it lives in
//! neither direction's module.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

/// The five verdicts of §9.1 plus the three `plan` uses. `Unknown` is a
/// first-class answer, not a failure: a `shell` step with no gate ran, and
/// nothing here can honestly say what it did (D3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Status {
    Ok,
    Changed,
    Unknown,
    Skipped(String),
    Failed(Failure),
    /// plan: the target was probed and differs. The plan-time twin of
    /// `Changed`, and it carries the same glyph and color.
    WouldChange,
    /// plan: a gate was probed and says the step has work to do.
    WouldRun,
    /// plan: nothing was probed, so no verdict is claimed (D11, D14).
    WouldRunUnprobed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Failure {
    pub msg: String,
    pub rc: Option<i32>,
    pub stderr: String,
    /// Ctrl-C, not the step's own fault. Changes the exit code, not the glyph.
    pub interrupted: bool,
    /// D22: provision killed the step — its own `timeout`, or `--deadline` —
    /// rather than the command exiting. `rc` is `124` either way, which is
    /// why this field and not `rc` is the discriminator. The same pair the
    /// step's `register` holds; one run does not report two exit codes for
    /// one step.
    pub timed_out: bool,
}

impl Failure {
    /// A failure with no exit code to report (D30).
    pub(crate) fn new(msg: impl Into<String>) -> Failure {
        Failure {
            msg: msg.into(),
            rc: None,
            stderr: String::new(),
            interrupted: false,
            timed_out: false,
        }
    }

    pub(crate) fn with_stderr(mut self, stderr: impl Into<String>) -> Failure {
        self.stderr = stderr.into();
        self
    }

    pub(crate) fn interrupted() -> Failure {
        Failure {
            interrupted: true,
            ..Failure::new("interrupted")
        }
    }

    pub(crate) fn timed_out(msg: impl Into<String>) -> Failure {
        Failure {
            timed_out: true,
            ..Failure::new(msg)
        }
    }
}

impl Status {
    pub(crate) fn label(&self) -> String {
        match self {
            Status::Ok => "ok".into(),
            Status::Changed => "changed".into(),
            Status::Unknown => "unknown".into(),
            Status::Skipped(why) => format!("skipped   {why}"),
            Status::Failed(_) => "FAILED".into(),
            Status::WouldChange => "would change".into(),
            Status::WouldRun => "would run".into(),
            Status::WouldRunUnprobed => "would run (unprobed)".into(),
        }
    }

    pub(crate) fn glyph(&self) -> &'static str {
        match self {
            Status::Ok => "✓",
            // Spec §9.1: a plan verdict wears its apply twin's glyph.
            Status::Changed | Status::WouldChange => "~",
            Status::Unknown | Status::WouldRunUnprobed => "?",
            Status::Skipped(_) => "-",
            Status::Failed(_) => "✗",
            Status::WouldRun => "→",
        }
    }

    pub(crate) fn failed(&self) -> bool {
        matches!(self, Status::Failed(_))
    }

    /// The word `--json` uses. Stable; the terminal wording is not.
    pub(crate) fn key(&self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Changed => "changed",
            Status::Unknown => "unknown",
            Status::Skipped(_) => "skipped",
            Status::Failed(_) => "failed",
            Status::WouldChange => "would_change",
            Status::WouldRun => "would_run",
            Status::WouldRunUnprobed => "would_run_unprobed",
        }
    }
}

/// One finished step.
#[derive(Debug, Clone)]
pub(crate) struct Event {
    pub index: usize,
    pub name: String,
    pub file: PathBuf,
    pub line: usize,
    pub depth: usize,
    pub status: Status,
    pub duration: Duration,
    /// `2` when the step succeeded on its second try. 1 for everything else.
    pub attempt: u32,
    pub attempts: u32,
    /// Captured output, kept so `--verbose` and the failure block can show it
    /// without the runner having to guess in advance which will be wanted.
    pub stdout: String,
    pub stderr: String,
    /// Spec §9.3: the step's own command's exit code, `Some` exactly when the
    /// step ran one. `--json` reports `rc`, `stdout` and `stderr` together on
    /// that condition, so this is what gates all three.
    pub rc: Option<i32>,
    /// A diff, or a metadata delta like `mode 0644 → 0600`. Printed under the
    /// step's line, and carried in `--json` as `diff`.
    pub detail: Option<String>,
    /// Extra words for the status column: `3 of 14`. Spec §6.4 wants the
    /// count on the line, not buried in the diff underneath it.
    pub note: Option<String>,
    /// §9.3: the call path from the root file down to this step, one entry
    /// per enclosing `import`/`use`. Empty at depth 0. It is what tells two
    /// invocations of one component apart — without it they emit identical
    /// `file`, `line` and `name`.
    pub via: Vec<String>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Summary {
    pub total: usize,
    pub ok: usize,
    pub changed: usize,
    pub skipped: usize,
    pub unknown: usize,
    pub failed: usize,
    pub would_change: usize,
    pub would_run: usize,
    pub unprobed: usize,
    pub duration: Duration,
    pub interrupted: bool,
    /// Spec §8 `--deadline`: the run's clock ran out. Distinct from
    /// `interrupted`, which is someone outside saying stop — the clock is the
    /// run keeping a promise it made about itself, and the two exit codes
    /// (124 against 130/143) are what a runner reads to tell them apart.
    pub deadline_exceeded: bool,
}

impl Summary {
    pub(crate) fn count(&mut self, s: &Status) {
        self.total += 1;
        match s {
            Status::Ok => self.ok += 1,
            Status::Changed => self.changed += 1,
            Status::Unknown => self.unknown += 1,
            Status::Skipped(_) => self.skipped += 1,
            Status::Failed(f) => {
                self.failed += 1;
                self.interrupted |= f.interrupted;
            }
            Status::WouldChange => self.would_change += 1,
            Status::WouldRun => self.would_run += 1,
            Status::WouldRunUnprobed => self.unprobed += 1,
        }
    }

    /// D15: `plan` exits 2 for anything it cannot call converged. Only `ok`
    /// and `skipped` are converged; `unknown` and `would run (unprobed)` are
    /// both provision admitting it does not know, which is not the same as
    /// nothing to do. `--plan-no-probe` is handled a level up: it inspected
    /// nothing, so it claims nothing.
    pub(crate) fn has_changes(&self) -> bool {
        self.total - (self.ok + self.skipped) > 0
    }

    /// The counts worth printing, in the order §9.1 shows them. A count of
    /// zero is noise, so it is left out.
    pub(crate) fn parts(&self) -> Vec<String> {
        let mut v = Vec::new();
        let mut add = |n: usize, word: &str| {
            if n > 0 {
                v.push(format!("{n} {word}"));
            }
        };
        add(self.changed, "changed");
        add(self.would_change, "would change");
        add(self.would_run, "would run");
        add(self.unprobed, "would run (unprobed)");
        add(self.ok, "ok");
        add(self.skipped, "skipped");
        add(self.unknown, "unknown");
        add(self.failed, "failed");
        v
    }
}

/// `1.7s`, `0.4s`, `12ms`. Durations in output are for a person scanning a
/// column, not for a benchmark.
pub(crate) fn human(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

/// The shape of a run, not its outcome: how many steps, spread over how many
/// files, how many of them ask for root.
///
/// Deliberately not a diff. `plan`'s verdicts are best-effort by D11 and
/// explicitly unprobed for a register-gated step by D14, so a summary of
/// *what would change* is a promise provision cannot keep before it starts.
/// How much is about to happen, and whether any of it is root, is a promise
/// it can.
#[derive(Debug, Default, Clone)]
pub(crate) struct Manifest {
    pub steps: usize,
    pub sudo: usize,
    pub files: BTreeSet<PathBuf>,
}
