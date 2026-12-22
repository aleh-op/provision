//! How a typed action fails under `sudo` (spec §6.3, §9.3). A stand-in `sudo`
//! on PATH runs the command as the current user, so none of this needs root.

#![cfg(unix)]
#![expect(
    clippy::unwrap_used,
    reason = "a panic in a test is the assertion failing"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Drops sudo's own flags, then runs `hook` with the command in `"$@"`.
fn stub_sudo(dir: &Path, hook: &str) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let path = bin.join("sudo");
    let script = format!(
        "#!/bin/bash\nD='{}'\nwhile [ \"$1\" != -- ]; do shift; done; shift\n\
         echo \"$1\" >> \"$D/log\"\n{hook}\nexec \"$@\"\n",
        dir.display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn provision(dir: &Path, args: &[&str], plan: &str) -> Command {
    let file = dir.join("plan.yml");
    std::fs::write(&file, plan.replace("$D", dir.to_str().unwrap())).unwrap();
    let path = std::env::var("PATH").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_provision"));
    cmd.args(args)
        .arg(file)
        .env("PATH", format!("{}:{path}", dir.join("bin").display()))
        .env("NO_COLOR", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn events(out: &Output) -> Vec<serde_json::Value> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn event(out: &Output, kind: &str) -> serde_json::Value {
    events(out)
        .into_iter()
        .find(|e| e["event"] == kind)
        .unwrap()
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

#[test]
fn no_action_re_modes_an_existing_parent() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    stub_sudo(d, "");
    std::fs::write(d.join("src"), "x").unwrap();
    let repo = d.join("repo");
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        std::fs::create_dir_all(&repo).unwrap();
        let ok = Command::new("git").current_dir(&repo).args(args).status();
        assert!(ok.unwrap().success());
    }

    for (name, body) in [
        ("file", "file: {path: $D/file/x, content: x}"),
        (
            "download",
            "download: {url: \"file://$D/src\", dest: $D/download/x}",
        ),
        ("git", "git: {repo: $D/repo, dest: $D/git/x}"),
    ] {
        let parent = d.join(name);
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o1700)).unwrap();
        let plan = format!("- {body}\n  sudo: true\n");
        let out = provision(d, &["apply"], &plan).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {out:?}");
        assert!(parent.join("x").exists(), "{name}");
        assert_eq!(mode(&parent), 0o1700, "{name} re-moded its parent");
    }
}

// The preflight's `true` passes and everything after it is refused, which is
// what a credential expiring mid-run looks like.
#[test]
fn a_probe_sudo_refuses_is_not_a_missing_file() {
    let refuse = "[ \"$(wc -l < \"$D/log\")\" -gt 1 ] && { echo 'sudo: a password is required' >&2; exit 1; }";
    for body in [
        "file: {path: $D/kept, state: absent}",
        "download: {url: \"file://$D/kept\", dest: $D/kept}",
        "git: {repo: $D/repo, dest: $D/kept}",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        stub_sudo(d, refuse);
        std::fs::write(d.join("kept"), "x").unwrap();
        let plan = format!("- {body}\n  sudo: true\n");
        let out = provision(d, &["apply", "--json"], &plan).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{body}: {out:?}");
        let step = event(&out, "step");
        assert!(
            step["message"].as_str().unwrap().contains("sudo refused"),
            "{step}"
        );
        assert_eq!(step["stderr"], "sudo: a password is required");
        assert!(d.join("kept").exists());
    }
}

#[test]
fn a_stop_inside_a_typed_action_is_reported_as_one() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    stub_sudo(
        d,
        "[ \"$1\" = install ] && { touch \"$D/started\"; exec sleep 30; }",
    );
    let child = provision(
        d,
        &["apply", "--json"],
        "- file: {path: $D/x, content: x}\n  sudo: true\n",
    )
    .spawn()
    .unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while !d.join("started").exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    assert!(killed.unwrap().success());

    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(143), "{out:?}");
    assert_eq!(event(&out, "step")["interrupted"], true);
    assert_eq!(event(&out, "summary")["interrupted"], true);
}

#[test]
fn a_typed_action_the_clock_killed_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    stub_sudo(d, "[ \"$1\" = install ] && exec sleep 30");
    let out = provision(
        d,
        &["apply", "--json"],
        "- file: {path: $D/x, content: x}\n  sudo: true\n  timeout: 1s\n",
    )
    .output()
    .unwrap();
    let step = event(&out, "step");
    assert_eq!(step["timed_out"], true, "{step}");
    assert_eq!(step["message"], "timed out after 1.0s");
    assert_eq!(step["rc"], serde_json::Value::Null);
}

#[test]
fn a_failed_tool_shows_what_it_said() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    stub_sudo(
        d,
        "[ \"$1\" = install ] && { printf 'install: no space\\nsecond line\\n' >&2; exit 1; }",
    );
    let out = provision(
        d,
        &["apply", "--json"],
        "- file: {path: $D/x, content: x}\n  sudo: true\n",
    )
    .output()
    .unwrap();
    let step = event(&out, "step");
    assert_eq!(step["message"], "install failed: install: no space");
    assert_eq!(step["stderr"], "install: no space\nsecond line");
}

// `chown` clears setuid on Linux, so it has to come first (#151).
#[test]
fn ownership_is_set_before_the_mode() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // A `chown` that does nothing, so the owner never needs to be real.
    stub_sudo(d, "[ \"$1\" = chown ] && exit 0");
    std::fs::write(d.join("x"), "same").unwrap();
    let out = provision(
        d,
        &["apply"],
        "- file: {path: $D/x, content: same, mode: \"4755\", owner: nobody-here}\n  sudo: true\n",
    )
    .output()
    .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let log = std::fs::read_to_string(d.join("log")).unwrap();
    let ran: Vec<&str> = log.lines().filter(|l| l.starts_with("ch")).collect();
    assert_eq!(ran, ["chown", "chmod"]);
}
