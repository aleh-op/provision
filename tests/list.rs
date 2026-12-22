//! `provision list <dir>/` — spec §8. The task runner's "what can I run
//! here", and the only thing the verb does.
//!
//! Nothing below a file's root keys is parsed and nothing runs, so the
//! listing is the one command that cannot be broken by a broken file.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Spec §8: `3` is "usage or validation error".
const EXIT_VALIDATION: i32 = 3;

/// The listing has its own fixture directory rather than sharing one with the
/// component tests: a snapshot that changes whenever an unrelated fixture is
/// added is a snapshot nobody reads.
fn listing_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/list")
}

fn run(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_provision"))
        .args(args)
        .env("NO_COLOR", "1")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .output()
        .expect("provision failed to start");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

// `deploy` and `deploy-fast` are the pair that pins the sort. Sorting whole
// filenames puts `deploy-fast.yml` first, because `-` sorts below `.`; the
// stem is what the listing prints and what a reader scans for.
//
// `a_plan` is a sequence, not a component, and is named rather than dropped:
// a listing that silently omits a file is worse than one that says which
// file is wrong.
#[test]
fn a_directory_lists_its_components_by_stem() {
    let dir = format!("{}/", listing_dir().display());
    let (code, out) = run(&["list", &dir]);
    assert_eq!(code, 0, "{out}");
    insta::assert_snapshot!("listing", out);
}

// The trailing separator is how §8 writes it and how `run <dir>/` used to
// require it. The verb says what the argument is now, so both forms work and
// both give the same bytes.
#[test]
fn the_trailing_separator_is_optional_and_changes_nothing() {
    let bare = listing_dir().display().to_string();
    let (bare_code, bare_out) = run(&["list", &bare]);
    let (slash_code, slash_out) = run(&["list", &format!("{bare}/")]);
    assert_eq!(bare_code, 0, "{bare_out}");
    assert_eq!(slash_code, 0, "{slash_out}");
    assert_eq!(bare_out, slash_out);
}

// Spec §10: `provision list tasks/ | head -3` is ordinary use, and it used to
// exit 101 with a panic and a backtrace — Rust ignores SIGPIPE, so a closed
// pipe arrives as an EPIPE write error and `println!` panics on it.
//
// The pipe buffer is what makes the naive version of this test a coin flip: a
// short listing is written in one go and lands in the buffer before `head`
// ever exits, so nothing fails. This generates a listing far larger than the
// buffer, which makes provision block mid-write with the reader already gone —
// the one arrangement where EPIPE is certain.
//
// `set -o pipefail` is load-bearing too. Without it the pipeline reports
// `head`'s status, which is 0 whatever provision did.
#[test]
fn a_closed_stdout_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    // ~600 bytes of description each, 400 files: comfortably past the 64 KiB
    // a pipe holds on both Linux and macOS.
    let filler = "x".repeat(600);
    for i in 0..400 {
        std::fs::write(
            dir.path().join(format!("task{i:03}.yml")),
            format!("description: {filler}\nsteps: []\n"),
        )
        .unwrap();
    }

    // No shell. `bash` on a Windows runner is `System32\\bash.exe`, the WSL
    // launcher, which on a host with no distribution installed prints an
    // advert and exits 1 — a failure that looks exactly like provision's and
    // is not. Closing the pipe from here is also the more direct test: the
    // reader going away is the condition §10 is about, and `head` and
    // `pipefail` were only ever the way to arrange it.
    let mut child = Command::new(env!("CARGO_BIN_EXE_provision"))
        .args(["list", dir.path().to_str().expect("temp paths are UTF-8")])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("provision failed to start");

    // Read a little, then drop the handle. Provision is still writing, so the
    // next write finds no reader — EPIPE on unix, a broken pipe on Windows.
    {
        let mut some = [0u8; 64];
        let stdout = child.stdout.as_mut().expect("stdout is piped");
        #[expect(clippy::let_underscore_must_use, reason = "a short read is fine")]
        let _ = stdout.read(&mut some);
    }
    // Non-vacuity: if provision had already finished, closing the pipe would
    // prove nothing and the test would pass for the wrong reason. It is still
    // running, because 400 descriptions do not fit in a 64 KiB pipe.
    assert!(
        child
            .try_wait()
            .expect("the child is ours to ask")
            .is_none(),
        "provision finished before its reader went away, so nothing was tested"
    );
    drop(child.stdout.take());

    let out = child.wait_with_output().expect("provision was spawned");
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(
        !stderr.contains("panicked"),
        "list panicked when its reader went away:\n{stderr}"
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "the reader asking for less is not an error:\n{stderr}"
    );
}

#[test]
fn listing_a_path_that_is_not_there_is_a_usage_error() {
    let dir = format!("{}/", listing_dir().join("nosuch").display());
    let (code, out) = run(&["list", &dir]);
    assert_eq!(code, EXIT_VALIDATION, "{out}");
    // "no such directory" until the argument could also be a file. The verb
    // takes both now, so the message names both.
    assert!(out.contains("no such file or directory"), "{out}");
}

// Spec §8: the directory form says what can be run here, the file form says
// what one of them takes. `deploy.yml` carries one prop of each shape.
//
// The assertion that earns this snapshot is `dest`: its default is
// `{{ home }}/out` in the file, and §3.2 says a default is data and is never
// rendered — so the listing has to print the braces. A listing that rendered
// it would show this machine's home directory, which is both wrong and, in a
// snapshot, wrong differently on every machine.
#[test]
fn a_component_file_lists_its_props() {
    let path = listing_dir().join("deploy.yml");
    let (code, out) = run(&["list", path.to_str().expect("fixture paths are UTF-8")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("{{ home }}/out"),
        "a default was rendered:\n{out}"
    );
    insta::assert_snapshot!("component", out);
}

// An empty column would read as "props it did not bother to name". Saying it
// out loud is the difference between a component with no inputs and a listing
// that failed to find them.
#[test]
fn a_component_with_no_props_says_so() {
    let path = listing_dir().join("undescribed.yml");
    let (code, out) = run(&["list", path.to_str().expect("fixture paths are UTF-8")]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("no props"), "{out}");
}

// Spec §8: a plan declares no props, and `--prop` on one is already a usage
// error. Asking a plan for its interface is that same mistake and gets that
// same answer, rather than an empty listing implying it simply has none.
#[test]
fn listing_a_plan_is_a_usage_error() {
    let path = listing_dir().join("a_plan.yml");
    let (code, out) = run(&["list", path.to_str().expect("fixture paths are UTF-8")]);
    assert_eq!(code, EXIT_VALIDATION, "{out}");
    assert!(out.contains("is a plan, not a component"), "{out}");
}

// Spec §8: the third granularity — what a *builtin* takes. A plan's author
// asking which keys `git` accepts has no file to open, and used to have two
// options: read the source, or write a key and let `validate` reject it
// (issue #7).
#[test]
fn a_builtin_action_lists_its_fields() {
    let (code, out) = run(&["list", "git"]);
    assert_eq!(code, 0, "{out}");
    insta::assert_snapshot!("action", out);
}

// An action whose body is not a mapping has no fields to list, and an empty
// listing would read as "it takes nothing". `cmd` takes an argv.
#[test]
fn an_action_with_no_body_mapping_says_what_its_body_is() {
    let (code, out) = run(&["list", "cmd"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("a list of arguments"), "{out}");
    assert!(!out.contains("fields:"), "{out}");
}

// Spec §8: a path that exists wins, so a file named like an action is that
// file. Only a bare name matching nothing is looked up as a builtin.
#[test]
fn a_path_that_exists_wins_over_an_action_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("git");
    std::fs::write(&path, "description: not the builtin\nsteps: []\n").unwrap();
    let (code, out) = run(&["list", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("not the builtin"), "{out}");
    assert!(!out.contains("the URL to clone from"), "{out}");
}

// The error has to name all three forms, because the argument that got here
// could have been meant as any of them.
#[test]
fn a_name_that_is_neither_a_path_nor_an_action_names_both_forms() {
    let (code, out) = run(&["list", "gti"]);
    assert_eq!(code, EXIT_VALIDATION, "{out}");
    assert!(out.contains("builtin action"), "{out}");
}

/// The diagnostic an action gives, at parse, on a host it cannot run on.
fn host_gate(key: &str) -> Option<&'static str> {
    match key {
        "service" if cfg!(windows) => Some("`service` is not supported on Windows"),
        _ => None,
    }
}

// The claim §8 makes about this listing: the names it prints are the names
// `validate` accepts, because both read one table. And every row of that table
// carries a one-step `example`, which this runs through the real dispatch --
// `validate` and `plan` -- so a row whose action does not parse, or whose
// dispatch panics, fails here rather than at someone's `apply`.
#[test]
fn every_action_row_runs_its_example_through_validate_and_plan() {
    let (code, out) = run(&["list", "--json"]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("one document");
    let actions = doc["actions"].as_array().expect("actions");
    assert!(!actions.is_empty(), "the table is empty");

    // The action keys, as `validate`'s own error prints them on an unknown
    // step key -- the one place the set is visible from outside the crate.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.j2"), "hello\n").unwrap();
    let bad = dir.path().join("bad.yml");
    std::fs::write(&bad, "- name: A step\n  nosuchaction: x\n").unwrap();
    let (code, keys) = run(&["validate", bad.to_str().unwrap()]);
    assert_eq!(code, EXIT_VALIDATION, "{keys}");

    for row in actions {
        let key = row["name"].as_str().expect("a name");
        let example = row["example"].as_str().expect("an example");
        assert!(!example.is_empty(), "`{key}` has no example");
        assert!(
            keys.contains(key),
            "`{key}` is not among the keys validate knows:\n{keys}"
        );

        let plan_file = dir.path().join(format!("{key}.yml"));
        std::fs::write(
            &plan_file,
            format!("description: {key}\nsteps:\n  - name: example\n    {example}\n"),
        )
        .unwrap();
        let plan_arg = plan_file.to_str().unwrap();
        // From the tempdir: the examples name `./t.j2` and write under `./out`.
        for args in [
            vec!["validate", plan_arg],
            vec!["plan", "--plan-no-probe", plan_arg],
        ] {
            let out = Command::new(env!("CARGO_BIN_EXE_provision"))
                .args(&args)
                .env("NO_COLOR", "1")
                .current_dir(dir.path())
                .output()
                .expect("provision failed to start");
            let text = String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr);
            assert!(
                !text.contains("is not an action"),
                "`{key}` is in the table but not in the dispatch ({args:?}):\n{text}"
            );
            assert!(
                !text.contains("panicked"),
                "`{key}` panicked ({args:?}):\n{text}"
            );
            assert!(
                !text.contains("unknown key"),
                "`{key}`'s example names a key the table does not ({args:?}):\n{text}"
            );
            // The point is that the dispatch exists, not that the action runs
            // here: a host-gated action may refuse with its own diagnostic.
            let gated = host_gate(key).is_some_and(|gate| text.contains(gate));
            assert!(
                matches!(out.status.code(), Some(0 | 2)) || gated,
                "`{key}`'s example was not accepted by {args:?}:\n{text}"
            );
        }

        let (code, listed) = run(&["list", key]);
        assert_eq!(code, 0, "`list {key}` failed:\n{listed}");
        assert!(
            listed.contains(key),
            "`list {key}` named nothing:\n{listed}"
        );
    }
}

// Both layouts in one directory. `flat.yml` is a component named by its
// stem; `palette/index.yml` is a component named by its *directory*, which
// is the layout a component shipping its own `templates/` has to use.
//
// The two negatives are the point of reading one level and matching
// `index.yml` by name rather than sweeping: `palette/vars/data.yml` is a
// component's data and `no_index/` holds no component at all, and a sweep
// would name both `(not a component)`.
#[test]
fn a_directory_lists_a_name_index_component_by_its_directory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/list_nested");
    let (code, out) = run(&["list", &dir.display().to_string()]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("flat"), "{out}");
    assert!(out.contains("palette"), "{out}");
    assert!(
        out.contains("a component that ships its own templates"),
        "the directory's `index.yml` supplies the description: {out}"
    );
    assert!(
        !out.contains("index"),
        "named by the directory, not the stem: {out}"
    );
    assert!(
        !out.contains("data"),
        "a component's data is not a component: {out}"
    );
    assert!(
        !out.contains("no_index"),
        "a directory with no index.yml is not one: {out}"
    );
}

// D25: verbs that answer return a document. One call gives a writer of plan
// files the whole vocabulary -- every action *and* the step envelope,
// which is the half nothing described before: `list <action>` covered the
// actions, and the sixteen keys every step may carry were a bare name list
// inside the parser.
#[test]
fn list_json_with_no_path_dumps_the_whole_vocabulary() {
    let (code, out) = run(&["list", "--json"]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("one document");

    let actions = doc["actions"].as_array().expect("actions");
    let git = actions
        .iter()
        .find(|a| a["name"] == "git")
        .expect("git is a builtin");
    let fields: Vec<&str> = git["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(fields, ["repo", "dest", "ref", "depth", "previous_repos"]);
    assert_eq!(git["fields"][0]["need"], "required");

    // The envelope, which is the point of the issue.
    let mods = doc["modifiers"].as_array().expect("modifiers");
    let names: Vec<&str> = mods.iter().map(|m| m["name"].as_str().unwrap()).collect();
    for k in [
        "when",
        "register",
        "creates",
        "unless",
        "changed_when",
        "tags",
    ] {
        assert!(names.contains(&k), "{k} missing from {names:?}");
    }
    // `applies` is the word a reader needs most: four of these are legal on
    // one kind of step only.
    let props = mods.iter().find(|m| m["name"] == "props").unwrap();
    assert_eq!(props["applies"], "`use` only");

    assert_eq!(
        doc["structural"].as_array().unwrap().len(),
        4,
        "vars, vars_file, import, use"
    );
    assert!(doc["version"].is_string());
}

// A single action as a document, the same table the text form prints.
#[test]
fn list_json_for_one_action_is_that_action() {
    let (code, out) = run(&["list", "git", "--json"]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("one document");
    assert_eq!(doc["name"], "git");
    assert!(
        doc["summary"].as_str().unwrap().contains("checkout"),
        "{doc}"
    );
}

// `list` with neither a path nor `--json` has nothing to answer about.
#[test]
fn list_with_no_argument_at_all_is_a_usage_error() {
    let (code, out) = run(&["list"]);
    assert_eq!(code, EXIT_VALIDATION, "{out}");
    assert!(out.contains("needs a path, or `--json`"), "{out}");
}

// The listing and the validator read one table (`modifier_keys` is
// `MODIFIERS`), so this cannot fail by construction on the *names* — it is a
// smoke test that the table is wired to the parser at all, not evidence that
// the two agree. It does not assert "the other direction"; an earlier comment
// here claimed it did, which is how the table's prose drifted for months
// without a failing test.
//
// The claims that can be wrong are in `applies` and `note`, and those are
// what `the_dumps_prose_about_a_modifier_is_true` below actually checks.
#[test]
fn every_modifier_the_dump_names_is_one_the_parser_knows() {
    let (_, out) = run(&["list", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
    let dir = tempfile::tempdir().unwrap();

    for m in doc["modifiers"].as_array().unwrap() {
        let name = m["name"].as_str().unwrap();
        let plan = dir.path().join(format!("{name}.yml"));
        // A body that is wrong for most of them — the point is only that the
        // key itself is recognised, not that the value type fits.
        std::fs::write(
            &plan,
            format!("- name: a step\n  shell: \"true\"\n  changed_when: \"false\"\n  {name}: x\n"),
        )
        .unwrap();
        let (_, out) = run(&["validate", &plan.display().to_string()]);
        assert!(
            !out.contains("unknown key"),
            "`{name}` is in `list --json` but the parser does not know it: {out}"
        );
    }
}

// D25 made `list --json` a contract an agent reads, and the contract drifted
// within hours: the `sudo` row said "not templated; true or false as a
// literal" on the day templating landed, and nothing failed. Prose nothing
// can falsify is worse than no prose, because a consumer cannot tell which
// fields are load-bearing.
//
// So this asserts the dump against the binary, for the row that drifted.
#[test]
fn the_dumps_prose_about_a_modifier_is_true() {
    let (_, out) = run(&["list", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
    let sudo = doc["modifiers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "sudo")
        .expect("sudo is a documented modifier");
    let note = sudo["note"].as_str().unwrap();

    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, body: &str| {
        let p = dir.path().join(name);
        std::fs::write(&p, body).unwrap();
        p.display().to_string()
    };

    // Claim 1: "templated".
    assert!(
        note.contains("templated"),
        "the note no longer says: {note}"
    );
    let templated = write(
        "t.yml",
        "- vars: {root: false}\n- name: a\n  shell: \"true\"\n  changed_when: \"false\"\n  sudo: \"{{ root }}\"\n",
    );
    let (code, text) = run(&["validate", &templated]);
    assert_eq!(code, 0, "the note claims templated, but: {text}");

    // Claim 2: "a sole expression must yield a bool".
    let wrongtype = write(
        "w.yml",
        "- vars: {root: \"yes\"}\n- name: a\n  shell: \"true\"\n  changed_when: \"false\"\n  sudo: \"{{ root }}\"\n",
    );
    let (code, text) = run(&["validate", &wrongtype]);
    assert_eq!(
        code, EXIT_VALIDATION,
        "a string was accepted as sudo: {text}"
    );

    // Claim 3: "it cannot read a register".
    assert!(note.contains("cannot read a register"), "{note}");
    let reg = write(
        "r.yml",
        "- {name: a, shell: \"true\", changed_when: \"false\", register: r}\n\
         - {name: b, shell: \"true\", changed_when: \"false\", sudo: \"{{ r.changed }}\"}\n",
    );
    let (code, text) = run(&["validate", &reg]);
    assert_eq!(
        code, EXIT_VALIDATION,
        "a register-derived sudo was accepted: {text}"
    );
    assert!(text.contains("cannot read a register"), "{text}");
}

// #41: a component's `props:` block advertised itself as the interface and
// was not one. Nothing stops a step inside from reading a caller's `vars`
// (§3.1 gives a `use` child the parent's variables read-only), so
// `validate caller.yml` passed while `validate --prop tool=x lib/comp.yml`
// failed on a name `list` never mentioned — and the only way to learn a
// component's real arguments was to run it and read the error.
#[test]
fn list_reports_the_caller_globals_a_component_reads() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/list_globals/comp.yml");
    let (code, out) = run(&["list", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");

    // The two real caller inputs. `install_root` is read in a step field;
    // `editor` only inside the `.j2` the component renders — the same
    // fields-versus-bytes boundary D14 had, and the reason a scan of the
    // steps alone would have called this component clean.
    assert!(out.contains("reads from the caller:"), "{out}");
    assert!(out.contains("install_root"), "{out}");
    assert!(out.contains("editor"), "{out}");

    // And nothing that is not the caller's to supply:
    //   props.tool      declared, and a prop
    //   os              a fact; the machine supplies it
    //   local_thing     the component's own `vars` step
    //   r               the component's own `register`
    //   from_vars_file  bound by the os-selected `vars_file`, whose path is
    //                   templated — every candidate in that directory is read
    //                   rather than giving up, which is what stopped `zsh`
    //                   reporting its own `zsh_plugin_dir` as a caller input
    let section = out
        .split_once("reads from the caller:")
        .expect("the section is present")
        .1;
    let listed: Vec<&str> = section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    assert_eq!(listed, vec!["editor", "install_root"], "{out}");
}

#[test]
fn a_component_that_needs_nothing_from_its_caller_says_nothing() {
    // The section is absent, not empty: a component with a real interface
    // equal to its props should read exactly as it did before this existed.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/list_nested/flat.yml");
    let (code, out) = run(&["list", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("reads from the caller"), "{out}");
}

// `--json` was threaded only into the bare-action-name branch, so
// `list --json <component.yml>` and `list --json <dir>/` accepted the flag
// and printed the human listing. A flag accepted and dropped is the shape §4
// calls a typo that costs an afternoon — and D25 made this output a contract
// an agent reads, which is the consumer that cannot notice the difference.
#[test]
fn list_json_answers_for_a_component_file() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/list_globals/comp.yml");
    let (code, out) = run(&["list", "--json", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("a JSON document");

    assert_eq!(doc["name"], "comp");
    let props: Vec<&str> = doc["props"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(props, vec!["tool"]);
    // The half #41 is about: the declared interface and the real one.
    assert_eq!(doc["reads"], serde_json::json!(["editor", "install_root"]));
    assert_eq!(doc["reads_complete"], true);
}

#[test]
fn list_json_answers_for_a_directory() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/list_nested");
    let (code, out) = run(&["list", "--json", dir.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("a JSON document");
    let names: Vec<&str> = doc["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"flat"), "{out}");
    assert!(names.contains(&"palette"), "{out}");
}

// D25: `list --json` is a contract an agent reads, and its two "I am not
// sure" branches had no test at all. Both say the same thing in the house
// way (D11) — name what is not known rather than present a partial answer as
// a complete one — and both are exactly the branches a consumer cannot
// notice the absence of.

// A directory listing names the file it could not parse rather than omitting
// it, and the components around it still list. A silently short array is the
// failure mode: an agent reading it concludes the component does not exist.
#[test]
fn list_json_for_a_directory_names_a_file_it_could_not_parse() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("good.yml"),
        "description: a component that parses\n\
         props:\n\
        \x20 tool: {type: string, required: true}\n\
         steps:\n\
        \x20 - name: s\n\
        \x20   shell: \"true\"\n\
        \x20   changed_when: \"false\"\n",
    )
    .unwrap();
    // A plan, not a component: it loads and is the wrong shape, which is the
    // common way a file in a component directory is not one.
    std::fs::write(
        dir.path().join("broken.yml"),
        "- name: a plan, not a component\n  shell: \"true\"\n  changed_when: \"false\"\n",
    )
    .unwrap();

    let (code, out) = run(&["list", "--json", dir.path().to_str().unwrap()]);
    // The listing is the one command a broken file cannot break (§8), so the
    // exit code is still 0.
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("a JSON document");
    let items = doc["components"].as_array().expect("an array");
    assert_eq!(
        items.len(),
        2,
        "a file was dropped from the listing:\n{out}"
    );

    let bad = items
        .iter()
        .find(|c| c["name"] == "broken")
        .expect("the file that would not parse is named");
    assert!(
        bad["error"].as_str().is_some_and(|e| !e.is_empty()),
        "the file was named without saying what was wrong:\n{out}"
    );
    // An error entry is an error entry: no props list to mistake for an
    // interface.
    assert!(bad["props"].is_null(), "{out}");

    let good = items
        .iter()
        .find(|c| c["name"] == "good")
        .expect("the component beside it still lists");
    assert_eq!(good["props"][0]["name"], "tool", "{out}");
}

// `reads_complete: false` is the other half of #41: the props list is the
// declared interface, `reads` is the real one, and a `template` `src` that
// cannot be opened means the scan could not finish reading it. Saying so is
// the difference between a list that may be short and a list presented as
// whole.
#[test]
fn list_json_says_when_it_could_not_finish_reading_a_component() {
    let dir = tempfile::tempdir().unwrap();
    // The `src` is a fixed path that does not exist, which is the branch:
    // nothing to read, and nothing to conclude from not reading it.
    std::fs::write(
        dir.path().join("c.yml"),
        "description: renders a template that is not here\n\
         steps:\n\
        \x20 - name: render\n\
        \x20   template: { src: ./gone.j2, dest: ./out }\n",
    )
    .unwrap();
    let path = dir.path().join("c.yml");

    let (code, out) = run(&["list", "--json", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("a JSON document");
    assert_eq!(
        doc["reads_complete"], false,
        "an unreadable source was reported as a complete scan:\n{out}"
    );

    // The text form says the same thing in words, and says it even though
    // `reads` is empty — "none found" alone would read as a component with
    // no caller interface, which is the opposite of what is known.
    let (code, text) = run(&["list", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("reads from the caller"), "{text}");
    assert!(
        text.contains("could not be read"),
        "the uncertainty was not said in words:\n{text}"
    );
}

// Issue #58, settled in §4: a step modifier is any key a step carries beside
// its one action or structural key, so `props` and `optional` are modifiers
// and `list --json` returns all sixteen under one key. The alternative was a
// second category in the document, and this test is what makes the ruling
// expensive to undo by accident: it pins the whole set and the whole
// envelope, not a sample.
//
// Order is the table's order (`MODIFIERS`), which is §4's row order, because
// the dump is the table.
#[test]
fn list_json_modifiers_are_the_sixteen_keys_of_spec_4() {
    let (code, out) = run(&["list", "--json"]);
    assert_eq!(code, 0, "{out}");
    let doc: serde_json::Value = serde_json::from_str(&out).expect("one document");

    let names: Vec<&str> = doc["modifiers"]
        .as_array()
        .expect("modifiers")
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "name",
            "when",
            "unless",
            "creates",
            "sudo",
            "timeout",
            "retry",
            "env",
            "cwd",
            "tags",
            "register",
            "changed_when",
            "failed_when",
            "raw",
            "props",
            "optional",
        ],
        "spec §4 has sixteen rows and the dump is that table"
    );

    // The two the issue was about are modifiers of a structural step, and
    // `applies` is where that narrowness is said. They are not a separate
    // category, and nothing else in the document may become one.
    let applies = |n: &str| -> String {
        doc["modifiers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == n)
            .unwrap_or_else(|| panic!("{n} is a documented modifier"))["applies"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(applies("props"), "`use` only");
    assert_eq!(applies("optional"), "`vars_file` only");

    let mut keys: Vec<&str> = doc
        .as_object()
        .expect("a mapping")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["actions", "modifiers", "structural", "version"],
        "the vocabulary has four keys; a fifth would be a second table to keep true"
    );
}

// The ruling only holds if the two really are step keys: a `use` with
// `props:` and a `vars_file` with `optional:` must parse, and the modifier
// must be the thing that makes them parse rather than the structural key's
// own body.
#[test]
fn props_and_optional_are_accepted_as_step_keys() {
    let dir = tempfile::tempdir().unwrap();

    let component = dir.path().join("c.yml");
    std::fs::write(
        &component,
        "props:\n  variant:\n    type: string\nsteps:\n  - name: noop\n    shell: \"true\"\n    changed_when: \"false\"\n",
    )
    .unwrap();

    let plan = dir.path().join("p.yml");
    std::fs::write(
        &plan,
        "- name: call\n  use: ./c.yml\n  props: { variant: dark }\n- name: load\n  vars_file: ./absent.yml\n  optional: true\n",
    )
    .unwrap();

    let (code, out) = run(&["validate", &plan.display().to_string()]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("unknown key"), "{out}");
}
