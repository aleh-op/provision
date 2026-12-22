//! `download` — a file fetched from a URL, and proof it is the right file.
//! Spec §6.9.
//!
//! The fleet had twelve `curl -o` steps, every one gated by `creates` and
//! none by content: the shell reads "the file exists" well and "the file is
//! the right one" never. What this action adds is the hash and the verdict,
//! not the transport — curl still does the fetching, because every fleet OS
//! ships it and a static binary carrying its own TLS stack is the wrong trade
//! for something the shell already does well.
//!
//! Placement is `file`'s own (`place`). The verdict is not: `file` reports a
//! change as a text diff of the content, which on a tarball is noise, and it
//! takes the bytes in memory.

use super::{Acted, Ctx, Effect, file, place};
use crate::config::model::Step;
use crate::error::Result;
use crate::report::Failure;
use crate::template::{Engine, expanduser_in};
use minijinja::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spec {
    pub url: String,
    pub dest: String,
    /// Lower-case hex. `None` means the plan does not say the content
    /// matters, and §6.9 takes that literally: an existing `dest` is `ok`.
    pub sha256: Option<String>,
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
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

    let Some(url_at) = body.get("url") else {
        return Err(body.err("`download` requires `url`"));
    };
    let Some(url) = render(url_at.as_str()?) else {
        return Ok(None);
    };
    let Some(dest_at) = body.get("dest") else {
        return Err(body
            .err("`download` requires `dest`")
            .with_note("the path the file ends up at, not a directory"));
    };
    let Some(dest) = render(dest_at.as_str()?) else {
        return Ok(None);
    };

    let sha256 = match body.get("sha256") {
        Some(n) => {
            let Some(text) = render(&n.as_scalar_string()?) else {
                return Ok(None);
            };
            let text = text.trim().to_ascii_lowercase();
            // A truncated or mistyped digest would fail every fetch with a
            // mismatch, which reads as a bad download rather than a bad plan.
            if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(n
                    .err("`sha256` is not a sha256 digest")
                    .with_note("64 hex characters"));
            }
            Some(text)
        }
        None => None,
    };

    let Some(meta) = file::parse_metadata(step, engine, ctx, raw)? else {
        return Ok(None);
    };

    Ok(Some(Spec {
        url: url.trim().to_string(),
        dest: expanduser_in(ctx, dest.trim()),
        sha256,
        mode: meta.mode,
        owner: meta.owner,
        group: meta.group,
    }))
}

// ── the verdict ───────────────────────────────────────────────────────────

impl Spec {
    pub(crate) fn plan(&self, ctx: &Ctx<'_>) -> Acted<Effect> {
        self.reach(ctx, false)
    }

    pub(crate) fn apply(&self, ctx: &Ctx<'_>) -> Acted<Effect> {
        self.reach(ctx, true)
    }

    fn reach(&self, ctx: &Ctx<'_>, act: bool) -> Acted<Effect> {
        if ctx.sudo && !ctx.root_available {
            return Ok(Effect::Unprobed);
        }
        let there = self.exists(ctx)?;

        // Spec §6.9: without `sha256` a present `dest` is `ok` and is never
        // fetched again. A URL is not state.
        let why = match self.sha256.as_deref() {
            None if there => return Ok(Effect::Ok),
            None => "no sha256 declared".to_string(),
            Some(want) if there => {
                let have = self.digest(ctx)?;
                if have == want {
                    return Ok(Effect::Ok);
                }
                format!("sha256 {} → {}", short(&have), short(want))
            }
            Some(want) => format!("sha256 {}", short(want)),
        };

        // Plan never fetches (§6.9).
        if act {
            self.fetch(ctx)?;
        }
        Ok(Effect::Changed(Some(format!(
            "{} → {} ({why})",
            self.url, self.dest
        ))))
    }

    fn fetch(&self, ctx: &Ctx<'_>) -> Acted<()> {
        // `curl` is executed from PATH, and its absence is said plainly
        // rather than arriving as a spawn error nobody can act on.
        if ctx.exec(&["curl", "--version"], false).is_err() {
            return Err(Failure::new("`curl` is not on PATH"));
        }
        let staged = place::stage(ctx, &self.dest)?;
        let tmp = staged.path().display().to_string();

        // `--retry 3`: the step cannot take `retry` (§4, §6.9), so curl's
        // retry on transient errors is the only one there is (#122).
        // `-f` makes a non-2xx an error instead of a saved error page, `-L`
        // follows redirects, `-sS` is quiet but keeps the reason on stderr.
        ctx.perform(
            &["curl", "-fsSL", "--retry", "3", "-o", &tmp, &self.url],
            false,
        )?;

        // Spec §6.9: name both, and leave `dest` as it was.
        if let Some(want) = self.sha256.as_deref() {
            let have = hash_file(staged.path())?;
            if have != want {
                return Err(
                    Failure::new(format!("{} is not the declared file", self.url))
                        .with_stderr(format!("declared sha256 {want}\nreceived sha256 {have}")),
                );
            }
        }

        // Spec §6.3 keeps an existing target's mode unless `mode` says
        // otherwise.
        let mode = match self.mode {
            Some(m) => m,
            None => file::existing_mode(&self.dest, ctx)?.unwrap_or(0o644),
        };
        let (owner, group) = (self.owner.as_deref(), self.group.as_deref());
        place::install(ctx, staged, &self.dest, mode, owner, group)
    }

    fn exists(&self, ctx: &Ctx<'_>) -> Acted<bool> {
        if ctx.reads_as_root() {
            return ctx.root_test("-f", &self.dest);
        }
        Ok(Path::new(&self.dest).is_file())
    }

    /// The hash of what is already at `dest`. Reading obeys `sudo` the way
    /// `file`'s does (§6.3).
    fn digest(&self, ctx: &Ctx<'_>) -> Acted<String> {
        if ctx.reads_as_root() {
            let got = ctx.as_root(&["cat", &self.dest])?;
            if got.rc != 0 {
                return Err(Failure::new(format!(
                    "cannot read {} as root: {}",
                    self.dest,
                    got.stderr_text().trim()
                )));
            }
            return Ok(hex(&Sha256::digest(&got.stdout)));
        }
        hash_file(Path::new(&self.dest))
    }
}

/// Streamed, so a large artifact is not held in memory to be hashed.
fn hash_file(path: &Path) -> Acted<String> {
    let unreadable =
        |e: std::io::Error| Failure::new(format!("cannot read {}: {e}", path.display()));
    let mut file = std::fs::File::open(path).map_err(unreadable)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(unreadable)?;
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        // Writing to a String cannot fail; the Result is `fmt`'s signature.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "writing to a String is infallible"
        )]
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Enough of a digest to tell two apart in one line of output.
fn short(digest: &str) -> &str {
    digest.get(..12).unwrap_or(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hex_is_lower_case_and_padded() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
    }

    /// The empty-string vector, so a wrong digest encoding is caught here
    /// rather than as a mismatch on a real download.
    #[test]
    fn the_digest_matches_the_published_vector() {
        assert_eq!(
            hex(&Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
