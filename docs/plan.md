# provision — build plan

Status: phases 0–7 code complete · 2026-10-21

## Where this stands

| Phase | Gate | Closed at |
|---|---|---|
| 0 — parse, validate, plan | five machine plans validate and render | `c5a310b` |
| 1 — execution core | `shell`/`cmd`/`assert` run twice, changed then ok | `e88c41f` |
| 2 — typed actions | `file`/`template`/`pkg`/`service`, container tests green | `0cb5e2f` |
| 3 — tags, polish, Windows | Windows all-targets clean, self-contained `.exe` | `1a5c5f6` |
| 4 — migration and cut-over | dotfiles applies with provision, main_pc reports no `unknown` | dotfiles `91415fc` |
| 5 — `run`: tasks and CI steps | moongit CI execs `provision run --step`; moongit's `tasks.yml` runs as `tasks/` | `3d293fa` — code; superseded by 5b |
| 5b — one meaning per file | no `run` verb; `apply`/`plan`/`validate` take a component; moongit runs a job as `provision apply job.yml --json` | `e00862a` — review verified; moongit `apply job.yml --json` in moongit is the owner's |
| 6 — `git`, `download`, `defaults` | the six fleet clones, twelve fetches and twenty mac defaults are typed; mac plan `unknown` count drops to zero for that step; main_pc numbers unchanged | `2edd4e6`, `7dbe36a`, `2a76521` — code; the mac's probed plan is the owner's |
| 7 — the runner's contract | a job can be cancelled (SIGTERM, 143), bounded (`--deadline`, 124), and asked what it takes (`list <component.yml>`) | `d660619` — D19 |

After phase 7, `json` (spec §6.11, D31) shipped in `v0.10.0` — an eleventh
action, and not a phase: it closed the deferred "Agent-host typed actions"
row at the bottom of this file rather than opening a new one.

Windows was exercised natively on main_pc's host on 2026-09-08, from WSL via
`powershell.exe`, with the cross-compiled `x86_64-pc-windows-gnu` binary run
from a Windows path: `facts` reports the right `os`/`home`/`username`,
`validate` and `plan` (both with and without probing) run against
`platforms\windows\bootstrap.yml`, and a throwaway plan under `%TEMP%`
applied twice — changed, then ok — covering the powershell interpreter,
`file`, `template`, `register`, a `when` reading it, `creates`, `unless` and
`failed_when`. Exit codes 0, 2 and 3 all correct. What is still untested
there: `service`. `pkg` against winget was run by hand on mini_pc on
2026-10-20 (`jqlang.jq`: install and remove, each changed then ok). It is
still not in the gate, because the test would have to install something. That
run fixed a failure that read `winget failed: failed`, because winget reports
on stdout. mini_pc's host plan was applied the same day with the rebuilt
binary: 33 steps, nothing to change. Ctrl-C was tested natively on
2026-10-20 and had never worked. With no console handler, provision died
with `0xC000013A` and printed no summary. It is fixed, and the gate's
Windows job now drives it (`tests/apply_cross_platform.rs`). A fourth thing
real Windows use found, this one from a plan rather than a probe:
`state: link` had never worked there at all — the `symlink` helper had no
Windows body, so every link step failed with "symlinks are not supported on
this platform" (#124), and a dotfiles component carried a PowerShell
junction step with an `unless:` as the workaround. Fixed 2026-10-21: a
file or directory symlink by what `src` names, falling back to an NTFS
junction for a directory when Windows refuses the privilege, and the target
stored with `\` because the filesystem does not read `/` as a separator in
one (spec §6.3). Three native Windows bugs in two days, none of which the
gate could have found: the privilege, the console handler and the separator
are all properties of the host, not of the build.

Since 2026-10-15 the gate runs `tasks/tests.yml` natively on `windows-latest`
(D24), which adds `cli.rs`, `component.rs`, `list.rs` and the unit tests on a
real Windows host and catches a build break there on every push. It does not
add the two that remain: `tests/apply.rs` is `#![cfg(unix)]`, so the suite that
would exercise them does not compile on Windows, and closing that is a change
to the suite rather than to a workflow file.

Open, and all of it the owner's — none of it can close from this machine:

- Apply to the remaining machines, x1 last (migration.md §7 steps 4–6).
  main_pc WSL is done: applied 2026-09-08, `0 would change` on the re-plan.
  The Windows host is tested but not bootstrapped.
- Plan each of the five machine plans on a machine mooncake has already
  converged: `provision plan` reports zero changes, except for steps
  migration.md predicts.
- Merge the dotfiles `provision` branch. `provision-ci:latest` exists on
  main_pc now, so CI is no longer red-by-construction.
- ~~Rulings~~ — all six settled 2026-09-08. D1's windows-gnu amendment and
  D16 confirmed as written. The hung-`unless` failure confirmed.
  `--explain-var` stays spec'd and unbuilt, marked as such in §10.
  mooncake stays installed everywhere: a tool, not a dependency.
  `--keep-going` built — spec §8, `main.rs` and `expand.rs`.
- ~~A tag~~ — `v0.9.1`, `v0.9.2` and `v0.10.0` are all cut. `main` lives at
  `github.com/aleh-op/provision`, public since 2026-09-08.
- go-quality drops `name:` and `version:` from every preset and tags. Both
  are root keys provision rejects, and it stays strict: a `version:` in a
  file provision would never read is a lie to the reader. Then moongit's
  runner switches to `provision apply job.yml --json` — `--step` was phase
  5's contract and 5b withdrew it — then moongit's `tasks.yml` converts. In
  that order: each one needs the one before it.

  Phase 7 finished provision's half of that switch. The runner can cancel a
  job (SIGTERM), bound it (`--deadline`) and ask a component what it takes
  (`list <component.yml>`), so nothing on this side is now blocking it.

Nothing is open and the builder's. Phase 5's code landed 2026-09-08
(`2c4d4ed`, `3d293fa`); its gate is a real moongit run and therefore the
owner's. The dotfiles justfile stays until `tasks/` replaces it.

This repo is D17's first consumer: its own `justfile` is gone, replaced by
`tasks/`, and its quality gate is
[rust-quality](https://github.com/aleh-op/rust-quality), pinned in
`tasks/tools.yml` and `use`d by file path from that checkout -- each gate task
is a `description:` and one `use:` line, not a script called by path.
`provision apply tasks/ci.yml` is what runs before a push.
That is the dogfood — it found `component_dir` (§3.2), the working-directory
rule (§4), that an `apt-get install` reporting success can install nothing
(§6.5), and finally that the `run` verb itself was the wrong shape (phase
5b), and none of that would have surfaced from the machine plans. Running the
tool the way the README tells a reader to run it is what found all four.

Since 2026-10-15 the same gate runs on GitHub Actions as one job in one
process — `provision apply tasks/ci.yml --json --deadline 40m`, after a
separate `tasks/tools.yml` invocation for setup — with the stream read back
by a checker that is not provision, and a second job that cancels a run with
SIGTERM and bounds one with `--deadline` (D24). That is the first time the
contract phase 7 built has been used by a runner. It is not moongit, so D19's
reopen check reads it as partial credit.

**The gate cannot say whether a given test ran (#126), and that is
accepted.** `tasks/ci.yml` is one `use`, and the rust-quality component it
uses is one `shell` step, so the stream and the job log both read `1 step ·
1 ok`. provision captures a shell step's output, and `cargo test`'s counts
and skip lines go with it. A test that degrades to a no-op — `#[ignore]`,
an env or `cfg` gate, a `--skip` that matches nothing — passes the gate
exactly as a test that ran. #52 (six container tests that ran nowhere) and
#107 (were the `service` tests skipped on `ubuntu-latest`?) are this shape.
So "does test X run in CI" is answered by a probe, not by the gate: a
throwaway branch whose CI prints what is needed, as #109 did for #107. The
fix belongs upstream — a test count in rust-quality's findings, or its
`ci.yml` split into steps — and is that repo's call.

The first cold run paid for itself twice. It found that a file cannot both
create a `use` path and use it (#27), which the dogfood on a warm machine
could not have shown, and the Windows job found a unit test asserting a Unix
path literal (#28) — a test that had never run on Windows in the project's
life.

Rust, one crate, one binary, all eleven actions, three platforms. **There is no
line budget.** There was one — 6–9k lines in `src/`, stop and cut at 12k —
and it was dropped 2026-10-12, because it measured the wrong thing. A line
count cannot tell a `pkg` backend rule moving to the host where it is true
from a non-goal creeping in, and by the time it reads 12k whatever it was
supposed to catch has been in for months.

What keeps this small is qualitative and already written down: the non-goals
(spec §2), the deferred list at the end of this file with the condition that
reopens each, and D19's closed noun budget — plan, component, step, fact, and
no fifth. Those have overruled shipped code twice. The number never overruled
anything.

## Ground rules

- Spec first. `docs/spec.md` changes before the code does.
- No phase starts until the previous phase's gate is green.
- No feature enters without a line in the spec and a step in `~/dotfiles`
  that needs it. "Might be useful" is a non-goal by definition.
- Every action: an idempotency test (run twice, `changed` then `ok`).
- Every output form: a snapshot test (insta), TTY and non-TTY.
- Boring crates, pinned. No async runtime.

## Crates

| Need | Crate | Why |
|---|---|---|
| CLI | `clap` (derive) | standard |
| YAML | `saphyr` (`MarkedYaml`) | spanned nodes, map keys included — the only way the "every error carries file:line" gate holds. Replaces the planned `serde_yaml`; see D13 |
| Templates + expressions | `minijinja` | Jinja2-compatible, evaluates `when` expressions too, one engine for both |
| Errors | one `Diag` type (`file:line:col` + message + note) | no `anyhow`/`thiserror`: every user-facing error is positional, and a collector reports all of them in one pass rather than the first |
| Process | `std::process` + `libc` (unix) | no tokio. `wait-timeout` was dropped: a watchdog thread gives one kill path for both `timeout` and Ctrl-C, and the kill itself needs `libc::killpg` either way. `Command::process_group` is std |
| Diff | `similar` | unified diffs with color |
| Terminal | `anstyle` + `anstream` | NO_COLOR, non-TTY fallback for free. `indicatif` was dropped: the spinner is one live line, and `\r` + erase is 40 lines against several transitive deps |
| Paths | `home` for `~`, `which` for manager detection | |
| Host name | `gethostname` | the `hostname` fact; std has no portable call |
| JSON | `serde_json` | `--json` output (`output/json.rs`) and the `json` action, which edits a document in place |
| Checksums | `sha2` | `download`'s `sha256`. Owner-approved 2026-09-08, in `Cargo.toml` |
| Secrets | `zeroize` | the `--ask-sudo-pass` password is zeroed on drop. Owner-approved 2026-09-12 (#5), in `Cargo.toml` |
| Temp files | `tempfile` | atomic writes |
| Tests | `assert_cmd`, `insta`, `tempfile` | |

Not used: any plugin system, any async, any config-format abstraction,
any procedural-macro registry of actions. Actions are a Rust `enum`; the
dispatcher is a `match`.

## Architecture (small on purpose)

```
src/
  main.rs          clap, command dispatch, exit codes
  error.rs         Diag (file:line:col) and the collector
  yaml.rs          spanned nodes over saphyr, typed accessors, unknown-key check
  config/
    model.rs       Step, Mods, key vocabulary, modifier checks
    load.rs        file resolution, doc cache, component + prop schemas
  expand.rs        the sequential walk: scope, when, import/use, tags
  scope.rs         variable scopes, precedence, props, facts, env
  template.rs      minijinja env, filters, strict undefined, expr eval
  facts.rs
  exec/
    runner.rs      sequential loop, when/unless/creates, retry, timeout, register
    sudo.rs
    process.rs     spawn, capture, kill process group
  actions/
    mod.rs         enum Action, the parse dispatch, shell/cmd/assert inline
    file.rs template.rs pkg.rs service.rs git.rs download.rs defaults.rs json.rs
  report.rs        the event vocabulary apply and plan both emit, and Manifest
  output/
    mod.rs         trait Sink
    text.rs json.rs window.rs
tests/
  fixtures/        small plans, one directory per command
  snapshots/       output (insta)
  apply.rs apply_cross_platform.rs cli.rs component.rs list.rs
```

A `Probe` is what `plan` prints; an `Outcome` is what `apply` prints. Both
carry `status` ∈ {ok, changed, skipped, unknown, failed} and an optional
diff or message. The output layer does not branch on what kind of action
produced an event — a step reaches it as a name, a status and a duration —
and it owns none of the vocabulary: `Status`, `Event`, `Summary`, `Manifest`
and `human` live in `report`, which `expand`, `exec/`, `actions/` and
`output/` all import. `output/` depends on `report` and on `error::Diag`
(for `Sink::diagnostic`), and the only thing the walk takes from
`output/` is the `Sink` it reports into (`expand.rs`).

**Where this differs from the sketch it started as**, because the shape the
code took is the one worth describing:

- **There is no `trait Action`.** `Action` is an `enum` and the dispatch is a
  `match` on the step's key, which is what "actions are a Rust `enum`; the
  dispatcher is a `match`" above already said. A trait would buy dynamic
  dispatch for a closed set of eleven.
- **`shell`, `cmd` and `assert` have no file.** They parse to an `Action`
  variant in `actions/mod.rs` and are executed by `exec/`, because none of
  them inspects state — which is the whole of D4's rule for what gets a typed
  action, applied to the file layout.
- **One `output/text.rs`, not `tty.rs` plus `plain.rs`.** `anstream` makes the
  TTY and the pipe the same code path with a different style resolution, which
  is why that crate was picked (above).
- **The traits that do exist** are `Sink` (`output/mod.rs`) — what a
  command writes events to — and `Judge` (`exec/runner.rs`) — what turns a
  finished process into a verdict.
- **No `tests/idempotency/`.** The run-twice tests live beside the rest in
  `tests/apply.rs`; the ground rule that every action has one is unchanged.

## Phases

### Phase 0 — parse, validate, render, plan-without-probe

**Status: done. Phase 0 is closed.** 46 tests green. What shipped differs
from the plan below in three places, each recorded: `saphyr` replaced
`serde_yaml` (D13), `plan` binds registers to a placeholder (D14), and
`validate.rs` folded into `expand.rs` — validate and plan are the same walk
with different reporting, so a plan cannot succeed on a config validate
rejects.

The `~/dotfiles` rewrite (migration.md §7 step 1) is done on that repo's
`provision` branch: all 58 YAML files, all five machine plans plus the
standalone Windows bootstrap `validate` clean and render every template
under `plan --plan-no-probe`. It found one hole here — action bodies were
not key-checked — now closed by `model::action_body_keys`. See
migration.md §8 and §9.

Phase 1 was next; phases 1–7 have since shipped (see the table at the top).

Deliverables

- `config`: parse a plan list, one action key per step, unknown keys error,
  file:line in every error.
- `scope` + `template`: facts, `vars`, `vars_file`, `--var`, `--vars-file`,
  strict undefined, filters `expanduser` `basename` `dirname` `quote`.
- `when` evaluation. `import` expansion with cycle detection. `use` with
  prop schemas.
- `validate` and `plan --plan-no-probe` commands, plain output only.
- `facts` command.

Gate

- `provision validate` passes on all five `~/dotfiles` machine plans after
  the migration rewrite of structural keys (see migration.md §2). Every
  template in the 27 `.j2` files renders with `--plan-no-probe`.
- 100% of validation errors carry file:line. Snapshot-tested.

### Phase 1 — execution core, `shell`, `cmd`, `assert`

**Status: done. Phase 1 is closed.** 69 tests green. Four things differ from
the plan below, each recorded:

- `output/tty.rs` and `output/plain.rs` are one `output/text.rs` with two
  switches. §9.1 and §9.2 describe the same lines twice — once with a spinner
  and color, once without — and two renderers for that would drift apart.
- `actions/{shell,cmd,assert}.rs` are one `actions/mod.rs`. In phase 1 the
  three genuinely are one thing: build an argv, judge it by its exit code.
  Phase 2's actions each need real state inspection and get their own files;
  `Action::parse` is where their bodies go, and it already lives there.
- `trait Action { plan, apply }` became `trait Judge` pointing the other way.
  The runner asks the expander to evaluate `failed_when` *inside* the retry
  loop, which is what makes `retry` on an `assert` a readiness gate rather
  than a rerun of something already deemed fine.
- Expansion and execution interleave rather than running as two passes,
  because a `when` that reads a `register` needs the registering step to have
  actually run (D14). `apply` still walks twice: once exactly as `validate`
  does, which is what lets the sudo preflight happen before the first step.

Deliverables

- `runner`: sequential execution, `unless`, `creates`, `timeout` with
  process-group kill, `retry`, `env`, `cwd`, `register`, `changed_when`,
  `failed_when`, Ctrl-C handling.
- `sudo`: `-n` preflight, `--ask-sudo-pass`.
- `shell` (bash/sh/zsh/powershell/pwsh), `cmd`, `assert`.
- TTY output with spinner, plain output, `--json`. Failure block with
  stderr tail.
- `apply` command.

Gate

- Idempotency tests for `shell` with `creates` and with `unless`, and for
  `cmd` — applied twice, changed then skipped.
- Snapshot tests: plain, json, failure block, retry rendering. The TTY
  snapshot is not part of the gate: a captured run has no terminal, so what
  it would pin is the color mapping, not the spinner. That test exists
  anyway, because the color mapping is worth pinning.
- Timeout test proves the child's children die.
- `env` reaches the step and, under `sudo`, nothing else does.
- `cwd` defaults to the plan file's own directory and `cwd:` overrides it.
- A scratch-`$HOME` fixture applies twice — changed, then ok — carrying the
  three shapes `components/ssh/index.yml` uses: an `unless`-gated shell, a
  `creates`-gated shell, and an `assert` with `retry`.

Two things are not covered by a test, and are said plainly rather than counted
as green. `--ask-sudo-pass` needs a terminal to type into. And `plan`'s soft
sudo preflight — the path where root is *not* reachable and a root gate leaves
its step unprobed — could not be exercised on the development machine, which
is configured `NOPASSWD`, so `sudo -n` succeeds even after `sudo -k`. Both
want the privileged container phase 2's `pkg` tests bring. `--preserve-env` is
tested where a warm `sudo -n` exists and skips itself where it does not.

The ssh component itself is a **Phase 2** gate, not this one: its first step
is `file: {path: ~/.ssh, state: dir, mode: '0700'}`, and `file` does not
exist until Phase 2. Gating Phase 1 on it would mean shipping `file` half
built across two phases. Decided 2026-09-08.

### Phase 2 — `file`, `template`, `pkg`, `service`

Deliverables

- `file`: file/dir/absent/link, content/src, mode, owner, atomic write,
  sudo install path, diff in plan.
- `template`: render + `file` semantics, diff in plan.
- `pkg`: apt, pacman, yay, brew (+cask), winget. Query-before-install, one
  install call per step, `latest`.
- `service`: systemd system/user, launchd.

Semantics are settled in spec §6.3–§6.6 and gathered in D16, confirmed by
the owner 2026-09-08.

Gate

- Idempotency tests for all four, run twice on a scratch directory: changed,
  then ok or skipped. For `file` that means each state — file, dir, link,
  absent — plus a mode change on an existing directory and the sudo `install`
  path. The sudo test skips itself where `sudo -n true` fails.
- `examples/components/ssh/index.yml` applies on a scratch `$HOME` twice:
  changed, then ok. Moved here from Phase 1, because its first step is a
  `file` action. The `~/dotfiles` copy is the owner's repo and his to run.
- `pkg` runs in containers, never on the host: `docker run --rm` against
  `ubuntu:24.04` and `archlinux:latest` with the debug binary and a fixture
  directory mounted, installing something small. These tests are `#[ignore]`
  unless **`PROVISION_CONTAINER_TESTS=1`** is set, so a plain `cargo test`
  never needs a daemon. brew and winget are manual and documented as such.
- `service` uses a throwaway unit in the **runtime** unit directory
  (`$XDG_RUNTIME_DIR/systemd/user`), never `~/.config/systemd/user` — that
  directory holds the owner's live units, and a test process killed between
  writing and cleaning up would leave a stray unit in his config forever.
  Runtime state disappears at logout, so the worst case cleans itself. It
  works: systemd reads `$XDG_RUNTIME_DIR/systemd/user`, and start, stop and
  restart are all covered, applied twice.

  Setting `enabled` is **not** covered and is manual. `systemctl --user
  enable` writes its symlink into `~/.config/systemd/user` whatever the unit's
  own directory, and no test of ours may write there. `--runtime` would move
  the symlink but also change the meaning — enablement that does not survive a
  reboot is not what a provisioning tool means by enabled — so the action does
  not pass it. The `enabled` *probe* is read-only and is tested.
- launchd is manual. The development machine is a mac, but no test drives a
  real launchd job.

Not part of the gate, and said plainly rather than counted green: `provision
plan` on x1 showing zero changes against a mooncake-converged machine. x1 is
not the development box and cannot be reached from it. It waits for the owner.

### Phase 3 — tags, polish, Windows

Deliverables

- **Done** (`df451a8`, `e88c41f`) `--tags`, `--skip-tags`, `always`, applied
  post-expansion. `Selection::selects` in `expand.rs`.
- **Done** (`df451a8`) `--hide-skipped`, `--no-diff`, `--stream`,
  `--verbose`, `--color`. All in `main.rs`.
- **Not implemented, deliberately** `--explain-var`. Nothing in the fleet
  asks for it: `validate`'s undefined-variable diagnostics already carry
  `file:line:col` and the name. Ruled 2026-09-08 — it stays written down in
  §10, marked there as spec'd but unbuilt, rather than being built or cut.
- **Done** Windows build: PowerShell is the default interpreter
  (`Interpreter::default_for_host` in `actions/mod.rs`), `~` expands, `sudo`
  is rejected on Windows in `config/model.rs` (D8), and the process-group and
  `taskkill` paths exist (the `cfg(unix)`/`cfg(windows)` pair of `kill_group`
  in `exec/process.rs`).
- **Done** (`df451a8`) `validate --strict`.

Gate

- **Done** (`a_positive_tag_filter_excludes_untagged_steps` and
  `an_excluded_step_is_never_rendered` in `tests/cli.rs`) tag tests for the two mooncake bugs
  (#191, #196): a positive tag filter excludes untagged steps; plan with a
  tag does not touch excluded steps.
- **Done** the binary cross-compiles and is self-contained.
  `cargo check --target x86_64-pc-windows-gnu --all-targets` is clean, and
  the 2.6 MB `.exe` imports system DLLs only — no `libgcc`, no
  `libwinpthread`. See the D1 amendment.
- **Partly.** Windows bootstrap plan validates and plans *on Linux*:
  `validate --vars-file machines/main_pc/vars.yml platforms/windows/bootstrap.yml`
  exits 0 for both Windows machines, and `plan --plan-no-probe` reports 18
  steps, 16 unprobed, 2 skipped, exit 0. Without a vars file it is 10
  undefined variables and exit 3, which is the file header's own
  instruction being enforced. Running `validate` and `plan` **on a Windows
  box** was not possible from this machine when this gate was written. It
  was done natively on 2026-09-08 (see "Where this stands" above), and
  `tests (windows)` has run on `windows-latest` on every push since D24.

### Phase 4 — migration and cut-over

Deliverables

- **Rewritten 2026-09-08 by review, confirmed by the owner the same day:
  mooncake is a tool, not a dependency, and stays installed.** This used to
  say "mooncake removed from every machine's plan and from
  `shared/bootstrap.yml`" and "`mooncake` binary uninstalled from all five
  machines". Both are dead as written, and migration.md §5 says why:
  mooncake stays a tool these plans provision around. `components/mooncake`
  builds a CI image, `components/fleet-peer` runs `mooncake agentd
  bootstrap`, the machine vars feed that agentd — and moongit's runner execs
  every CI step as `mooncake step '<yaml>'`, so the CI image has to carry
  mooncake no matter which tool applies the dotfiles. What phase 4 actually
  delivers is that **provision is the applier**. Whether the owner uninstalls
  anything afterwards is his call and not a gate.
- **Done** (dotfiles `6ff625f`…`91415fc`) `~/dotfiles` applies with
  provision. `tasks.yml` and `mooncake.yml` are gone from the branch, the
  `justfile` carries the apply recipes with `--json` run logs (D9), and
  every machine plan validates.
- **Done** (dotfiles `91415fc`) dotfiles CI runs `provision validate` +
  `provision plan --plan-no-probe` on all five machine plans, in an image
  built by `components/provision`.
- **Done** (dotfiles `d92ed9c`) every step on main_pc answers what it did:
  `plan` reports no `unknown`, and `validate --strict main_pc.yml` is clean.

Gate

- `provision apply` converges each machine from its mooncake-converged state
  with zero unexpected changes, then `plan` shows nothing to do. **Owner's**,
  and the substance of migration.md §7 steps 2–6: every one of these is a
  real apply on a machine, x1 first.
- One fresh machine (a VM or the next reinstall) bootstraps end to end.
  **Owner's**, for the same reason.
- Building `provision-ci:latest` on main_pc. **Owner's** — CI stays red
  until it exists, which is why that switch landed last and alone.
- `just` was a new fleet dependency and the owner's call. Ruled 2026-09-08:
  it goes in all three platform package lists. Closed. D17, later the same
  day, removed the reason: provision runs the task lists itself. The lists
  keep `just` until the owner says otherwise; the justfile is interim.

### Phase 5 — `run`: tasks and CI steps

**Superseded by Phase 5b below.** `provision run`, `run <dir>/` and `--step`
described here were built and then withdrawn; the verb does not exist. Read
what follows as history.

D17. Provisioning, repo tasks and CI steps share one executor; this phase
adds the entry point and the verdict rule that let the other two use it,
and nothing else. Budget was "under 300 lines including tests"; it landed
at 295 lines of src and 164 of tests, accepted by review because each of the
four entry points is near-minimal and nothing in it is padding.

Deliverables

- `provision run <component.yml> [--prop k=v]...`: a component as the root
  scope, props from the CLI through the same schema checks a `use` site
  gets. `validate` accepts a component file.
- `provision run <dir>/`: list `.yml` files with their `description`.
  Optional `description:` at the component root; any other root key is
  still an error.
- `provision run --step '<yaml>'`: one step from a string, facts plus
  `--var`, reported like any step. moongit's runner contract.
- Verdict: under `run`, an ungated `shell`/`cmd` exiting 0 is `ok`. One arm
  where the judge already consults the mode; `apply` and `plan` untouched.
- Snapshot tests for the listing and for a run; a test that the `unknown`
  verdict is unchanged under `apply`.

Gate

- moongit `mgitci.yml` for dotfiles runs with the runner exec'ing
  `provision run --step`, in an image that does not carry mooncake. The
  moongit side is a separate change in that repo, **owner's**.
- moongit's `tasks.yml` converted to `tasks/*.yml` and every task runs with
  the same effect as `mooncake task`. **Owner's**.
- go-quality presets carry `description:` and are used by path from a
  checkout the machine plan pins. **Owner's**, in that repo and dotfiles.

### Phase 5b — one meaning per file

D17 as amended 2026-09-08. Phase 5 shipped, was dogfooded on this repo,
and the owner's verdict on the result was that `run` and `apply` should be
one thing: the verb had become a switch that changed what a file meant.
This phase removes the switch. Net code should shrink.

Deliverables

- `validate`, `plan` and `apply` accept a component as the root, with
  `--prop`, through the code that sits behind `run` today. `plan
  tasks/ci.yml` previews a task's gates.
- One working-directory rule (spec §4): the invocation directory, for
  every command and every step. The `Mode::Run` arm in `prepare` and the
  `ungated_ok` field in the judge go away. Zero fleet steps depend on the
  old default (measured); the dotfiles snapshots that render a cwd, if
  any, change and are listed.
- `list <dir>/` replaces `run <dir>/`, byte-identical output.
- `run` and `--step` removed, with their tests. `Mode::Run` removed.
- Step events carry `rc`, `stdout`, `stderr` for every step that ran a
  command, not only on failure (spec §9.3). The JSON snapshot changes and
  is listed.
- The eight `tasks/` components in this repo: their command steps say
  `changed_when: false`; `provision apply tasks/ci.yml` reads `ok`, and
  `validate --strict tasks/*.yml` is clean.
- README, D17 consequences, migration §6: `run` → `apply`, `list` where the
  listing is meant.

Gate

- `provision apply tasks/ci.yml` and `provision apply tasks/ci-fast.yml`
  exit 0 on this box after rust-quality's stage 2. `provision list tasks/`
  matches the phase 5 listing.
- moongit runs a dotfiles CI job as `provision apply job.yml --json` in an
  image without mooncake, reading `rc`/`stdout`/`stderr` off the stream.
  **Owner's**, in moongit.
- The phase 5 gate bullets above, read with `apply` for `run`.

Result, 2026-09-08

Code closed at `47450ed`, five commits, net **-227 lines** across the
`run` removal alone. 141 tests green throughout, clippy 0 under
rust-quality's block, windows-gnu all-targets clean.

- Fleet, before and after the working-directory change (dotfiles `f68a784`):
  `validate --strict main_pc.yml` ok both times; `plan
  machines/main_pc/index.yml` reports 160 steps · 5 would run · 6 would run
  (unprobed) · 88 ok · 61 skipped, **identical**. No step in the fleet
  depended on the old default and no snapshot in the suite renders a cwd.
- Snapshots that moved, all additions: `apply__json` gains `rc`, `stdout`
  and `stderr` on its four command steps and leaves the skipped one alone;
  `apply__plan_all_verdicts_json` gains them on the assert, the only step
  `plan` actually runs. `run__listing` was renamed `list__listing` with its
  content byte-identical, because the harness names a snapshot after the
  test file it lives in.
- `provision list tasks/` matches the phase 5 listing exactly.
- `provision apply tasks/ci-fast.yml` and `provision apply tasks/ci.yml`
  both exit 0. The full gate was red for two owner's-call reasons and both
  were answered on 2026-09-08: step 5 wanted a licence, which is MIT, and
  step 6 wanted the unused `serde` gone. All eight steps pass. The soft caps
  at step 8 are informational and always did:
  no lint-block drift, and the soft caps are informational (expand.rs 1313,
  actions/file.rs 903, main.rs 688, actions/pkg.rs 610, exec/runner.rs 516).

### Phase 6 — `git`, `download`, `defaults`

D4 as amended 2026-09-08. The owner named the three mooncake actions he
wanted back; review held the whole catalogue against D4's rule and these are
the three the fleet counts support. Spec §6.8, §6.9, §6.10 are the contract;
nothing is built that the spec does not say.

Deliverables

- `git` (§6.8): `repo`, `dest`, `ref`. Tag and sha converge offline; branch
  fetches and fast-forwards under apply, `unknown` under plan. Fails on a
  foreign or dirty `dest`, never resets. Compared by `rev-parse` with the
  `^{commit}` peel; a test with an annotated tag is mandatory, that is the
  bug tools.yml nearly shipped.
- `download` (§6.9): `url`, `dest`, `sha256`, `mode`. Temp file, hash,
  rename; mismatch fails and leaves `dest` alone. Transport is `curl`,
  confirmed by review and settled in spec §6.9. `retry` is a validation
  error on the step, as on every typed action.
- `defaults` (§6.10): `domain`, `key`, `type`, `value`, `current_host`.
  Read, compare typed, write. Four types. Non-macOS fails at apply.
- Tests: fixtures under tests/fixtures/apply for each; `git` against a local
  bare repository with a lightweight tag, an annotated tag and a moving
  branch; `download` against a file URL or a local listener, with a good
  hash, a bad hash and a 404; `defaults` cannot run here — its parser and
  compare are unit-tested on captured `defaults read` output and the action
  is exercised on a mac by the owner.
- Fleet conversion, in the dotfiles worktree, branch off main: zplug, tpm and
  both `tasks/tools.yml` clone-and-pin blocks (provision, teleport) become
  `git`; the tree-sitter, zk, win32yank and keyring fetches become
  `download` plus, where an archive follows, a `creates`-gated shell step;
  the macos defaults block becomes one `defaults` step per key, with the
  `menuExtras` array left in shell. Every converted `creates`/`unless` goes
  away with the shell it guarded.
- README: seven → ten where it counts them; the sample regenerated if a
  converted step is in it.

Gate

- Every new action reads `ok` on the second apply and `changed` on the
  first, in the container tests and, for `git`/`download`, on this box.
- main_pc: `validate --strict` ok; probed plan numbers identical to before
  the conversion except where a converted step's verdict is now real.
- mac.yml and work_mac.yml: `validate --strict` ok; `plan --plan-no-probe`
  shows one line per defaults key. Probed plan on a mac is the owner's.
- provision's own `tasks/tools.yml` uses `git` and the full gate stays
  green; teleport's follows in its branch.
- LOC: measured on landing, **1181** for the three actions (git 479,
  download 372, defaults 330) against a 900 written before any line
  existed; `actions/` gained three files and dispatch grew by 79 lines
  across mod.rs, model.rs, runner.rs and expand.rs. Accepted by review with
  the comments intact rather than compressed: each file carries the
  reasoning the fleet conversion needed (the `^{commit}` peel, the
  temp-hash-rename order, typed comparison), and the budget was the guess,
  not the code.

### Phase 7 — the runner's contract

D19. D17 settled that provisioning, tasks and CI share one executor; phase 7
is what reading provision *as* moongit's runner then found, and nothing else.
Three obligations, each a flag or a signal handler, none a new noun.

Deliverables

- **SIGTERM** (spec §10): the same path as Ctrl-C, exit 143. `exec/process.rs`
  caught SIGINT only, so a cancelled job killed provision where it stood and
  orphaned the step's process group — measured against `main`, not inferred.
  The flag becomes the signal number, because the exit code is `128 + it`.
- **`--deadline`** (spec §8) on `plan` and `apply`: the walk stops before a
  step it has no time for, and each step's `timeout` is clamped to the time
  left. A step the clock kills says `deadline exceeded`, never a step timeout
  the file does not contain. Exit 124. `--keep-going` does not override it.
- **`list <component.yml>`** (spec §8): the component's props, with defaults
  printed as written (§3.2). The directory form said what could be run
  without saying what any of it took.
- `tasks/install.yml` stops copying `build.yml`'s step and `use`s it.

Gate

- **Done.** 182 tests green, `provision apply tasks/ci.yml` exit 0, every
  commit clippy-clean standalone. The SIGTERM test asserts the *orphan*, not
  the exit code: the shell reports 143 for an unhandled TERM too, so the code
  alone cannot tell the fix from the bug.
- **Closed 2026-10-15 (D24):** the Windows cross-check. `exec/process.rs`
  has `cfg(unix)`/`cfg(windows)` split paths and the mac this was built on
  has no such target, so the answer was never a local `cargo check
  --target x86_64-pc-windows-gnu`. The gate's `tests (windows)` job builds
  and runs the suite on a real `windows-latest` host on every push
  (`.github/workflows/gate.yml`), which is strictly more than the
  cross-check asked for. See "Where this stands" above.
- **Decided 2026-10-17 (#52): what the fleet tests, and what GitHub tests.**
  The 0.9.2 coverage audit found two paths CI never runs, and neither is
  being moved into CI. They run on the fleet's own machines, which is where
  this tool is used.
  - *macOS.* `defaults` (§6.10) and the macOS `stat` format
    (`stat_format` in `src/actions/file.rs`) are exercised by
    `defaults_applies_twice_changed_then_ok` and the branch at
    `every_file_state_applies_twice_changed_then_ok` in `tests/apply.rs` — on every local suite run, because the machine
    this is developed on is the macOS machine. A `macos-latest` gate job
    would re-run on GitHub what already runs here before every push. Free on
    a public repo and still not worth the wall-clock.
  - *The container package tests.* Six tests put a real apt and pacman in a
    throwaway container (`tests/apply.rs`, "pkg, in a container"). They ran
    nowhere: `#[ignore]`d, env-gated, and no workflow or task set the
    variable. `tasks/container-tests.yml` is now that task, for the PCs'
    WSL side. They cannot run from the mac at all — the harness mounts this
    host's test binary into a Linux image — and the harness now says so and
    skips instead of failing as `Exec format error`.
  - Wiring either into `gate.yml` stays a one-line change if the fleet ever
    stops being the place they run.
- ~~**Known and open (#60, carved out of #52 when that closed):** no `apply`
  snapshot renders on Windows~~ — **closed 2026-10-19, and not the way this
  row expected.** The cost that kept it open was a per-platform snapshot
  suffix, a second file per snapshot. That was not paid: the render cannot
  diverge, and the fix was to show it. `NAME_WIDTH` is a const in
  `output/text.rs`, not the console's; the glyphs are unconditional; a
  printed path goes through `error::show` per D29. So three snapshots — the
  step render, a `file` diff block, a `template` tree's — went into
  `tests/apply_cross_platform.rs`, the file the Windows job already runs,
  with zero forks. The one real divergence was fixed in `src` rather than
  snapshotted around it: `actions/template.rs` labelled a tree's diff with
  `rel.display()`, which spells `sub\x.conf` on Windows. The Windows verdict
  still comes from the gate job, not from a local run — the confidence rests
  on `tests/cli.rs`, which is not `cfg(unix)` and has pinned a relative `/`
  path on the Windows job since #31. `tests/apply.rs` is still `#![cfg(unix)]`
  and of the three untested things above only `service` is still wholly
  untested: Ctrl-C closed 2026-10-20, and winget was run by hand that day.
- **Owner's:** moongit's runner actually reading the stream, cancelling with
  TERM and passing `--deadline`. That is the real gate and it lives in that
  repo. **Check on 2026-12-12**: unexercised by then means D17's CI half and
  D19 are unvalidated, not settled (D19).

## Order and dependencies

```
P0 → P1 → P2 → P3 → P4 → P5 → P5b → P6 → P7
```

Strictly linear. P2 could start before P1's output polish is done, but
not before the runner exists. Do not parallelize with agents; the codebase
is small enough that merge cost exceeds the gain.

## What to measure

- `provision apply` wall time on x1 versus `mooncake apply`. Should be equal
  or better; the shell steps dominate both.
- Number of `validate --strict` errors on a converged machine. Target: zero
  after migration. Each one is a shell step missing its gate. This used to
  count `unknown` verdicts on a plan, which measured the same thing only
  while an ungated shell step produced one; since 2026-09-12 it does not
  (spec §6.1), and `--strict` is where that count now lives.

## Deferred, with the condition that reopens each

A condition nobody measures is a condition that never fires. Censused
against `~/dotfiles` @ `6d5a63e` on **2026-10-20**: two tripped, both
recorded in place below and neither built. Checked and **not** tripped:
`defaults` array/dict (zero `type: array` keys), Termux (`pixel.yml` has no
`shell: pkg install` and no `pkg` step), Windows typed actions (no single
bootstrap near 500 lines, though "the bootstrap" is now seven files under
`platforms/windows/host/` and wants a sharper reading if anyone calls it),
and all four `json` rows (one `json:` step exists in the whole fleet).

Three cannot be answered by reading files and were not guessed at: loops
(near-identical-modulo-one-value is a judgment, not a count), the run log
(a question going unanswered twice leaves no artifact), and `pkg`
repo/tap/PPA (needs a real run per machine).

| Item | Reopens when |
|---|---|
| `line_in_file` / `text.replace` action | **Tripped 2026-10-20, not built.** Five, each a `sed -i` under an `unless:`: `platforms/arch/index.yml:21` and `:189`, `platforms/windows/index.yml:287`, `machines/x1/thermal.yml:128` and `:139`. All five edit a system config in place — `pacman.conf`, `vconsole.conf`, `/etc/environment`, two boot cmdlines. The trigger is a prompt to decide, not a decision: D4 asks whether this earns a typed action by needing state inspection, and the `unless:` guards are that inspection already, written by hand |
| `download` unarchive | **Tripped 2026-10-20, not built.** Five, each a typed `download:` then a `creates`-gated extract: tree-sitter (`gunzip`) and zk (`tar`) in `components/nvim/index.yml`, win32yank (`unzip`) in `components/nvim/win32yank.yml`, lazygit in `components/cli/index.yml`, uv in `components/languages/index.yml`. Four components, three archive formats, one shape. Same D4 question: the `creates:` gate is the state inspection, and an `unarchive:` would be absorbing it |
| `defaults` `array`/`dict` types | a second array key appears in the mac plans. **Dict entries reopened 2026-12-22 by #131** (dotfiles#130, `NSUserKeyEquivalents`), built as one `entry` of a dict (§6.10), not a whole-dict type; whole arrays and dicts stay deferred on this condition |
| `pkg` repo/tap/PPA management | a shell recipe from migration.md fails idempotency in practice |
| Loops | any step repeats itself more than 3 times by copy-paste |
| ~~`verdict: exit_code`, and a file-level default for it~~ | **Closed 2026-09-12, not built — superseded.** The condition tripped: `mgitci.yml` exists, ten steps, every one a bare command, and written in moongit's own schema because provision's surface could not carry that shape without ten lines of ceremony. But a `verdict:` modifier is that same ceremony under a truer name, and a file-level default is a second place to look for a step's meaning. The census that closed it also priced the thing `verdict:` was protecting: `validate --strict` over all five machine plans found **one** ungated shell step in the whole fleet, a `killall` that reads better as `ok` than as `unknown`. So the default moved instead — a bare `shell` step's exit code is its whole contract (spec §6.1) — and `--strict` keeps D3 as an opt-in lint. No mode flag, no second dialect: nothing about a file changed, only one default verdict, in the language, under every verb |
| Windows typed actions | the PowerShell bootstrap exceeds 500 lines or breaks idempotency |
| Termux rules for `pkg` and `sudo` | the phone plan carries more than 3 `shell: pkg install` steps, **or** a `pkg` step on Termux fails idempotency. `os: android` and `is_termux` name the machine (spec §5) and naming it is not supporting it (D23); a phone plan gates on `is_termux` and writes `shell` until one of those trips |
| Run log | a real question "what did the last apply do" goes unanswered twice |
| Remote apply (`ssh host provision apply`) | never as a feature; a shell alias suffices |
| Remote `use` (fetch by URL, version pin, cache) | never as a feature; the machine plan checks the repo out at a pinned tag (D17) |
| Task dependencies, positional task arguments | never; a task is a component and props are its arguments (D17) |
| Parallel steps | a real gate's wall time is dominated by independent steps **and** splitting it into two `provision apply` invocations runner-side is measured worse. Sequential execution is a semantic guarantee — `register` chaining rests on it (D19) |
| `use` deduplication | never as stated; running a component twice is a performance question, not a correctness one, and the fix is a graph, and a graph is `needs:` (D19) |
| Secret masking | a real secret reaches a real log through provision **and** the runner could not have caught it at the log-write boundary. A promise to redact that a step can defeat by base64-ing a token is worse than no promise (D19) |
| ~~Agent-host typed actions (`mcp:`, model/agent config, key delivery)~~ | **Closed 2026-10-17, superseded by D31.** The condition tripped and the row's own test is what tripped it: `~/.claude/settings.json` is written by both `components/claude` and the application, so staying idempotent needs state inspection no `creates`/`unless` gate can express — the question is not whether a file exists but whether a subtree of it matches, and the answer changes every time `/model` runs (#54). What shipped is not the agent-host action this row contemplated: an agent host is still a set of files, and a per-application action would be a family that grows forever. `json` (spec §6.11) is the general form — a file with two owners, and a declaration that names the half the plan owns |
| `json` key removal ("this key is absent") | a real plan needs to un-declare a key it wrote, twice. D31 ships with the same gap `defaults` has, and for a sharper reason: a declaration that names what it owns has no form in which to say "and not this" |
| `json` array union (append-if-missing) | a declared list must survive the application appending to it **and** declaring at a deeper key is not the answer. D31 made an array a leaf because a union can add and never remove |
| `json` for YAML or TOML | a target in either needs merging **and** its comments and layout can be shown to be unimportant. A rewrite discards both, which makes the action most dangerous on exactly the files it would be reached for |
| A merged-scope dump (`--show-vars` and friends) | never as stated — the scope holds `{{ env.TOKEN }}` in clear, and D19 already declined to promise masking because a promise a step can defeat by base64-ing a token is worse than no promise. A dump is that same undefendable promise wearing a debugging hat. If the gap has to close it closes on a *named* variable, not a dump (D25) |
