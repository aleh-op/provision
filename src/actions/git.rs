//! `git` — ensure a checkout of a repository at a ref. Spec §6.8.
//!
//! One idea runs through the whole module: a ref's **kind** decides
//! everything, and the name alone never tells you the kind. `v0.3.0` may be a
//! tag today and a branch tomorrow, and an annotated tag's ref does not
//! resolve to the commit HEAD sits on — it resolves to the tag object. So the
//! kind is asked of the repository (`refs/tags/…`, then `refs/remotes/origin/…`)
//! and every comparison goes through `^{commit}`. That peel is not a detail:
//! without it an annotated tag compares unequal forever, which looks exactly
//! like working, just always converging.

use super::{Ctx, Effect};
use crate::config::model::Step;
use crate::error::Result;
use crate::template::{Engine, expanduser_in};
use minijinja::Value;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spec {
    pub repo: String,
    pub dest: String,
    /// `None` is the remote's default branch, and is treated as a branch.
    pub reference: Option<String>,
    /// `depth: N` — a shallow checkout of a pinned ref (spec §6.8). `None`
    /// is a full clone, which is still what a plan gets by saying nothing.
    pub depth: Option<u32>,
    /// URLs this repository was known by before (spec §6.8, #129). An origin
    /// matching one is repointed to `repo` instead of refused.
    pub previous_repos: Vec<String>,
}

/// What a ref turned out to be, once the repository was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A tag or a sha: immutable, so the answer needs no network once it is
    /// on disk.
    Pinned,
    /// A branch: mutable, so only a fetch can say whether it moved.
    Branch,
    /// Names nothing this checkout has heard of. Only a fetch can resolve it.
    Unresolved,
}

// ── parsing ───────────────────────────────────────────────────────────────

pub(crate) fn parse(
    step: &Step<'_>,
    engine: &Engine,
    ctx: &Value,
    raw: bool,
) -> Result<Option<Spec>> {
    let body = step.body;
    let render = |src: &str| super::rendered(engine, ctx, raw, src);

    let Some(repo_at) = body.get("repo") else {
        return Err(body
            .err("`git` requires `repo`")
            .with_note("the URL to clone from"));
    };
    let Some(repo) = render(repo_at.as_str()?) else {
        return Ok(None);
    };

    let Some(dest_at) = body.get("dest") else {
        return Err(body
            .err("`git` requires `dest`")
            .with_note("the directory the checkout lives in"));
    };
    let Some(dest) = render(dest_at.as_str()?) else {
        return Ok(None);
    };

    let reference = match body.get("ref") {
        Some(n) => {
            let Some(text) = render(n.as_str()?) else {
                return Ok(None);
            };
            let text = text.trim().to_string();
            if text.is_empty() {
                return Err(n
                    .err("`ref` is empty")
                    .with_note("omit it for the remote's default branch"));
            }
            Some(text)
        }
        None => None,
    };

    // Spec §6.8: a shallow checkout is of a pinned ref. Whether a name is a
    // tag or a branch is a question only the repository answers (see `kind`),
    // so that half is checked against the remote in `reach`. What parse does
    // know is that *no* ref means the default branch, which is a branch.
    let depth = match body.get("depth") {
        Some(n) => {
            let Some(text) = render(&n.as_scalar_string()?) else {
                return Ok(None);
            };
            let depth: u32 = text
                .trim()
                .parse()
                .map_err(|e| n.err(format!("`depth` must be a whole number: {e}")))?;
            if depth < 1 {
                return Err(n
                    .err("`depth` must be at least 1")
                    .with_note("omit it for a full clone"));
            }
            if reference.is_none() {
                return Err(n.err("`depth` requires a `ref`").with_note(
                    "no ref is the remote's default branch, and a shallow \
                         checkout is of a tag or a commit",
                ));
            }
            Some(depth)
        }
        None => None,
    };

    let mut previous_repos = Vec::new();
    if let Some(list) = body.get("previous_repos") {
        for n in list.as_seq()? {
            let Some(url) = render(n.as_str()?) else {
                return Ok(None);
            };
            previous_repos.push(url.trim().to_string());
        }
    }

    Ok(Some(Spec {
        repo: repo.trim().to_string(),
        dest: expanduser_in(ctx, dest.trim()),
        reference,
        depth,
        previous_repos,
    }))
}

// ── asking the repository ─────────────────────────────────────────────────

impl Spec {
    /// `git -C <dest> …`, captured. `None` means git could not be run at all.
    fn git(&self, ctx: &Ctx<'_>, args: &[&str]) -> Option<crate::exec::process::Raw> {
        let mut argv = vec!["git", "-C", self.dest.as_str()];
        argv.extend_from_slice(args);
        ctx.exec(&argv, ctx.sudo).ok()
    }

    /// The first line of stdout, when the command succeeded.
    fn ask(&self, ctx: &Ctx<'_>, args: &[&str]) -> Option<String> {
        let got = self.git(ctx, args)?;
        if got.rc != 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&got.stdout);
        let line = text.lines().next()?.trim();
        (!line.is_empty()).then(|| line.to_string())
    }

    fn succeeds(&self, ctx: &Ctx<'_>, args: &[&str]) -> bool {
        self.git(ctx, args).is_some_and(|g| g.rc == 0)
    }

    /// Ask the repository what this ref is. Tags first: a name that is both a
    /// tag and a branch is a tag here, and §6.8 says the tag is what
    /// `rev-parse --verify refs/tags/<ref>` finds.
    fn kind(&self, ctx: &Ctx<'_>) -> Kind {
        let Some(want) = self.reference.as_deref() else {
            // No ref is the remote's default branch, which is a branch.
            return Kind::Branch;
        };
        if self.succeeds(ctx, &["rev-parse", "--verify", "--quiet", &tag_ref(want)]) {
            return Kind::Pinned;
        }
        if self.succeeds(
            ctx,
            &["rev-parse", "--verify", "--quiet", &remote_ref(want)],
        ) {
            return Kind::Branch;
        }
        // Not a tag and not a remote branch, but resolvable: a sha, or a
        // local branch someone made. `--verify <x>^{commit}` answers both and
        // rejects a name that means nothing.
        if self.succeeds(ctx, &["rev-parse", "--verify", "--quiet", &peel(want)]) {
            // A local branch by that name is still a branch: it tracks
            // something that can move under it.
            if self.succeeds(ctx, &["rev-parse", "--verify", "--quiet", &head_ref(want)]) {
                return Kind::Branch;
            }
            return Kind::Pinned;
        }
        Kind::Unresolved
    }

    /// The branch this step is about: the named one, or the remote's default.
    ///
    /// `origin/HEAD` is what a clone records as the remote's default branch.
    /// A checkout made before that symref existed has none, and the branch
    /// checked out now is the only offline answer left — asking the remote
    /// would be the network call plan promised not to make.
    fn branch(&self, ctx: &Ctx<'_>) -> Option<String> {
        if let Some(name) = self.reference.clone() {
            return Some(name);
        }
        if let Some(full) = self.ask(ctx, &["rev-parse", "--abbrev-ref", "origin/HEAD"]) {
            return Some(full.trim_start_matches("origin/").to_string());
        }
        self.ask(ctx, &["rev-parse", "--abbrev-ref", "HEAD"])
    }
}

/// Where a shallow fetch puts the commit it was pinned to. A fetch refspec
/// needs a destination ref, and a sha has no name of its own to land under.
const PIN: &str = "refs/provision/pin";

fn tag_ref(name: &str) -> String {
    format!("refs/tags/{name}")
}

fn head_ref(name: &str) -> String {
    format!("refs/heads/{name}")
}

fn remote_ref(name: &str) -> String {
    format!("refs/remotes/origin/{name}")
}

/// The `^{commit}` peel, §6.8's one non-negotiable detail.
fn peel(name: &str) -> String {
    format!("{name}^{{commit}}")
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

// ── the verdict ───────────────────────────────────────────────────────────

impl Spec {
    pub(crate) fn plan(&self, ctx: &Ctx<'_>) -> Effect {
        self.reach(ctx, false)
    }

    pub(crate) fn apply(&self, ctx: &Ctx<'_>) -> Effect {
        self.reach(ctx, true)
    }

    fn reach(&self, ctx: &Ctx<'_>, act: bool) -> Effect {
        if ctx.sudo && !ctx.root_available {
            return Effect::Unprobed;
        }
        // Spec §6.8: git comes from PATH, and its absence is said plainly
        // rather than surfacing as a failed `rev-parse` nobody asked for.
        if ctx.exec(&["git", "--version"], false).is_err() {
            return Effect::fail("`git` is not on PATH");
        }

        if !self.exists(ctx) {
            return self.clone_fresh(ctx, act);
        }
        if !self.succeeds(ctx, &["rev-parse", "--git-dir"]) {
            return Effect::fail(format!("{} exists and is not a git repository", self.dest));
        }
        // Spec §6.8: fails, never resets. Both checks come before anything
        // that could move HEAD.
        let moved = match self.guard(ctx) {
            Ok(moved) => moved,
            Err(bad) => return bad,
        };
        let Some(old) = moved else {
            return self.converge(ctx, act);
        };
        if act
            && let Some(bad) = ctx.perform(
                &[
                    "git", "-C", &self.dest, "remote", "set-url", "origin", &self.repo,
                ],
                ctx.sudo,
            )
        {
            return bad;
        }
        repointed(self.converge(ctx, act), &old, &self.repo)
    }

    fn converge(&self, ctx: &Ctx<'_>, act: bool) -> Effect {
        match self.kind(ctx) {
            Kind::Pinned => self.converge_pinned(ctx, act),
            Kind::Branch => self.converge_branch(ctx, act),
            // Nothing on disk answers this, and resolving it is a network
            // call. Plan does not make one (§6.5's rule for `latest`); apply
            // fetches and asks again.
            Kind::Unresolved => {
                if !act {
                    return Effect::Unknown;
                }
                if let Some(bad) = self.fetch(ctx) {
                    return bad;
                }
                match self.kind(ctx) {
                    Kind::Pinned => self.converge_pinned(ctx, act),
                    Kind::Branch => self.converge_branch(ctx, act),
                    Kind::Unresolved => Effect::fail(format!(
                        "{} names no tag, branch or commit in {}",
                        self.reference.as_deref().unwrap_or("HEAD"),
                        self.repo
                    )),
                }
            }
        }
    }

    fn exists(&self, ctx: &Ctx<'_>) -> bool {
        if ctx.sudo {
            return ctx
                .as_root(&["test", "-e", &self.dest])
                .is_ok_and(|g| g.rc == 0);
        }
        Path::new(&self.dest).exists()
    }

    /// A `dest` whose `origin` is a different repository is not this step's
    /// checkout, and converging it would mean rewriting someone else's.
    fn origin_url(&self, ctx: &Ctx<'_>) -> Option<String> {
        self.ask(ctx, &["remote", "get-url", "origin"])
    }

    /// The two conditions §6.8 fails on, asked before anything moves.
    /// `Ok(Some(url))` is an origin listed in `previous_repos`, to repoint.
    fn guard(&self, ctx: &Ctx<'_>) -> std::result::Result<Option<String>, Effect> {
        let moved = match self.origin_url(ctx) {
            Some(url) if same_repo(&url, &self.repo) => None,
            Some(url) if self.previous_repos.iter().any(|p| same_repo(&url, p)) => Some(url),
            Some(url) => {
                return Err(Effect::fail(format!(
                    "{} has origin {url}, not {} — if the repository moved, list {url} \
                     in `previous_repos`; otherwise point `dest` elsewhere",
                    self.dest, self.repo
                )));
            }
            None => {
                return Err(Effect::fail(format!("{} has no `origin`", self.dest)));
            }
        };
        // Tracked modifications only. The guard exists so provision does not
        // throw away work it did not do, and a checkout cannot destroy an
        // untracked file — if one genuinely collides with the target ref, git
        // refuses the checkout itself and says so better than this could.
        let dirty = self
            .git(ctx, &["status", "--porcelain", "--untracked-files=no"])
            .is_some_and(|g| g.rc == 0 && !g.stdout.iter().all(u8::is_ascii_whitespace));
        if dirty {
            return Err(Effect::fail(format!(
                "{} has uncommitted changes; provision will not discard them",
                self.dest
            )));
        }
        Ok(moved)
    }

    fn head(&self, ctx: &Ctx<'_>) -> Option<String> {
        self.ask(ctx, &["rev-parse", "HEAD"])
    }

    // ── the three convergences ───────────────────────────────────────────

    fn clone_fresh(&self, ctx: &Ctx<'_>, act: bool) -> Effect {
        let at = self.reference.as_deref().unwrap_or("the default branch");
        let line = match self.depth {
            Some(n) => format!("clone {} at {at} (depth {n})", self.repo),
            None => format!("clone {} at {at}", self.repo),
        };
        if !act {
            return Effect::Changed(Some(line));
        }
        if self.depth.is_some()
            && let Some(bad) = self.refuse_branch(ctx)
        {
            return bad;
        }
        if let Some(bad) = self.make_parents(ctx) {
            return bad;
        }
        if self.depth.is_some() {
            if let Some(bad) = self.shallow_fresh(ctx) {
                return bad;
            }
            return Effect::Changed(Some(line));
        }
        // Spec §6.8: a full clone is what a plan that says nothing gets.
        if let Some(bad) = ctx.perform(
            &["git", "clone", "--quiet", &self.repo, &self.dest],
            ctx.sudo,
        ) {
            return bad;
        }
        if self.reference.is_some()
            && let Some(bad) = self.checkout(ctx)
        {
            return bad;
        }
        Effect::Changed(Some(line))
    }

    /// A shallow checkout of a pinned ref (spec §6.8).
    ///
    /// Not `clone --depth`: that takes a branch or a tag and refuses a bare
    /// commit sha, which is the case this exists for. `init` + `remote add` +
    /// a one-refspec fetch is the only form that takes all three, and it
    /// leaves `refs/tags/<ref>` behind when the ref was a tag, so the next
    /// run answers offline the way a full clone does.
    fn shallow_fresh(&self, ctx: &Ctx<'_>) -> Option<Effect> {
        if let Some(bad) = ctx.perform(&["git", "init", "--quiet", &self.dest], ctx.sudo) {
            return Some(bad);
        }
        if let Some(bad) = ctx.perform(
            &[
                "git", "-C", &self.dest, "remote", "add", "origin", &self.repo,
            ],
            ctx.sudo,
        ) {
            return Some(bad);
        }
        if let Some(bad) = self.fetch(ctx) {
            return Some(bad);
        }
        ctx.perform(
            &[
                "git", "-C", &self.dest, "checkout", "--quiet", "--detach", PIN,
            ],
            ctx.sudo,
        )
    }

    /// Spec §6.8: `depth` is for a pinned ref, and the remote is the only
    /// thing that knows whether a name is a branch. Asked before anything is
    /// written, so a plan that names one leaves nothing half-made on disk.
    ///
    /// Only a clear "yes, that is a branch" fails the step. A `ls-remote`
    /// that cannot reach the remote at all is the fetch's failure to report,
    /// in the fetch's own words.
    fn refuse_branch(&self, ctx: &Ctx<'_>) -> Option<Effect> {
        let want = self.reference.as_deref()?;
        let got = ctx
            .exec(&["git", "ls-remote", "--heads", &self.repo, want], ctx.sudo)
            .ok()?;
        if got.rc != 0 || got.stdout.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        Some(Effect::fail(format!(
            "{want} is a branch in {}, and `depth` is for a tag or a commit",
            self.repo
        )))
    }

    /// A tag or a sha. Immutable, so the comparison is offline and exact.
    fn converge_pinned(&self, ctx: &Ctx<'_>, act: bool) -> Effect {
        let Some(want) = self
            .reference
            .as_deref()
            .and_then(|r| self.ask(ctx, &["rev-parse", "--verify", "--quiet", &peel(r)]))
        else {
            return Effect::fail(format!(
                "cannot resolve {} in {}",
                self.reference.as_deref().unwrap_or("HEAD"),
                self.dest
            ));
        };
        let Some(have) = self.head(ctx) else {
            return Effect::fail(format!("cannot read HEAD of {}", self.dest));
        };
        if have == want {
            return Effect::Ok;
        }
        if act && let Some(bad) = self.checkout(ctx) {
            return bad;
        }
        Effect::Changed(Some(format!("{} → {}", short(&have), short(&want))))
    }

    /// A branch. Whether the remote moved is not a question the local clone
    /// answers, so plan says so and apply goes and asks.
    fn converge_branch(&self, ctx: &Ctx<'_>, act: bool) -> Effect {
        if !act {
            return Effect::Unknown;
        }
        let Some(name) = self.branch(ctx) else {
            return Effect::fail(format!("cannot tell which branch {} is on", self.dest));
        };
        if let Some(bad) = self.fetch(ctx) {
            return bad;
        }
        let upstream = format!("origin/{name}");
        let Some(want) = self.ask(ctx, &["rev-parse", "--verify", "--quiet", &peel(&upstream)])
        else {
            return Effect::fail(format!("{} has no branch {name}", self.repo));
        };
        let Some(have) = self.head(ctx) else {
            return Effect::fail(format!("cannot read HEAD of {}", self.dest));
        };
        if have == want {
            return Effect::Ok;
        }
        // On the branch first, or `merge --ff-only` would move whatever HEAD
        // happens to be. A checkout of a branch that already exists locally
        // keeps its commits; it does not reset it.
        if self
            .ask(ctx, &["rev-parse", "--abbrev-ref", "HEAD"])
            .as_deref()
            != Some(name.as_str())
            // `--`: the branch is a revision, even when a tracked path shares
            // its name (see `checkout`).
            && let Some(bad) = ctx.perform(
                &["git", "-C", &self.dest, "checkout", "--quiet", &name, "--"],
                ctx.sudo,
            )
        {
            return bad;
        }
        // `--ff-only`, so a branch that has diverged fails instead of being
        // rewritten. Spec §6.8: fails, never resets.
        if let Some(bad) = ctx.perform(
            &[
                "git",
                "-C",
                &self.dest,
                "merge",
                "--ff-only",
                "--quiet",
                &upstream,
            ],
            ctx.sudo,
        ) {
            return bad;
        }
        Effect::Changed(Some(format!("{} → {}", short(&have), short(&want))))
    }

    // ── the operations ───────────────────────────────────────────────────

    fn make_parents(&self, ctx: &Ctx<'_>) -> Option<Effect> {
        let parent = Path::new(&self.dest).parent()?;
        if parent.as_os_str().is_empty() {
            return None;
        }
        let dir = parent.display().to_string();
        if ctx.sudo {
            return ctx.perform(&["install", "-d", "-m", "0755", &dir], true);
        }
        // `file`'s own rule (spec §6.3, §6.8): 0755 whatever the umask, as
        // the sudo path's `install -d -m 0755` already was.
        super::file::create_dirs(parent, 0o755)
            .err()
            .map(|e| Effect::fail(format!("cannot create {dir}: {e}")))
    }

    /// `--force` because the remote owns its tags. Without it git refuses to
    /// update a tag that moved upstream ("would clobber existing tag") and
    /// exits 1, and a branch step fetches on every apply — so one rolling
    /// `nightly` tag broke every branch checkout of that repository for good.
    /// A tag this checkout sits on is compared by commit (§6.8), so a moved
    /// one is reported like any other difference, never silently followed.
    fn fetch(&self, ctx: &Ctx<'_>) -> Option<Effect> {
        // A shallow checkout fetches the one ref it is pinned to, at the same
        // depth (spec §6.8). The full form below would deepen the repository
        // the step asked to keep small, and `--tags` would fetch every tag in
        // it to answer a question about one commit.
        if let Some(n) = self.depth {
            let want = self.reference.as_deref()?;
            if let Some(bad) = self.refuse_branch(ctx) {
                return Some(bad);
            }
            let depth = n.to_string();
            let refspec = format!("+{want}:{PIN}");
            return ctx.perform(
                &[
                    "git", "-C", &self.dest, "fetch", "--quiet", "--force", "--depth", &depth,
                    "origin", &refspec,
                ],
                ctx.sudo,
            );
        }
        ctx.perform(
            &[
                "git", "-C", &self.dest, "fetch", "--quiet", "--force", "--tags", "origin",
            ],
            ctx.sudo,
        )
    }

    /// Move HEAD onto the ref. A tag or sha lands detached, which §6.8 says
    /// is fine and is what a tag checkout leaves behind.
    ///
    /// The trailing `--` says the ref is a revision. Without it a ref with the
    /// same name as a tracked path is ambiguous and git refuses the checkout.
    fn checkout(&self, ctx: &Ctx<'_>) -> Option<Effect> {
        let name = self.reference.as_deref()?;
        ctx.perform(
            &["git", "-C", &self.dest, "checkout", "--quiet", name, "--"],
            ctx.sudo,
        )
    }
}

/// The ref's verdict with the repoint in front (spec §6.8). The repoint is a
/// change whatever the ref says, so `ok` and `unknown` become `changed`.
fn repointed(effect: Effect, old: &str, new: &str) -> Effect {
    let line = format!("origin {old} → {new}");
    match effect {
        Effect::Ok | Effect::Unknown | Effect::Changed(None) => Effect::Changed(Some(line)),
        Effect::Changed(Some(d)) => Effect::Changed(Some(format!("{line}\n{d}"))),
        other => other,
    }
}

/// Two URLs naming the same repository. Only the differences git itself
/// treats as cosmetic are ignored: a trailing slash, and the `.git` suffix
/// that half the fleet writes and half does not.
fn same_repo(a: &str, b: &str) -> bool {
    normalize(a) == normalize(b)
}

fn normalize(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    u.strip_suffix(".git").unwrap_or(u).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trailing_slash_or_dot_git_is_the_same_repository() {
        assert!(same_repo(
            "https://github.com/a/b.git",
            "https://github.com/a/b"
        ));
        assert!(same_repo(
            "https://github.com/a/b/",
            "https://github.com/a/b"
        ));
        assert!(!same_repo(
            "https://github.com/a/b",
            "https://github.com/a/c"
        ));
    }

    #[test]
    fn the_peel_is_on_every_comparison() {
        assert_eq!(peel("v1.0"), "v1.0^{commit}");
        assert_eq!(tag_ref("v1.0"), "refs/tags/v1.0");
        assert_eq!(remote_ref("main"), "refs/remotes/origin/main");
    }
}
