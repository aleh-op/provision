//! `defaults` — ensure a macOS preference key holds a value. Spec §6.10.
//!
//! `defaults` stores values by type, and a `true` written as a string is a
//! different key from one written as a bool. That is why `type` is required
//! and why the comparison is typed: `defaults read` prints a bool as `1`, so
//! comparing its output to the word `true` would report `changed` forever.
//!
//! The compare is a pure function over the text `defaults read` prints, which
//! is what lets it be tested on a machine that has no `defaults` at all.

use super::{Ctx, Effect};
use crate::config::model::Step;
use crate::error::Result;
use crate::template::Engine;
use crate::yaml::N;
use minijinja::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Type {
    Bool,
    Int,
    Float,
    Str,
}

impl Type {
    fn parse(name: &str, at: N<'_>) -> Result<Type> {
        Ok(match name {
            "bool" => Type::Bool,
            "int" => Type::Int,
            "float" => Type::Float,
            "string" => Type::Str,
            other => {
                return Err(at
                    .err(format!("unknown defaults type `{other}`"))
                    .with_note(
                        "one of: bool, int, float, string — `array` and `dict` \
                         are deferred, keep those in shell",
                    ));
            }
        })
    }

    /// The flag `defaults write` takes.
    fn flag(self) -> &'static str {
        match self {
            Type::Bool => "-bool",
            Type::Int => "-int",
            Type::Float => "-float",
            Type::Str => "-string",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Spec {
    pub domain: String,
    pub key: String,
    pub kind: Type,
    pub value: String,
    /// One entry of the dict `key` names (§6.10, #131). `kind` and `value`
    /// are then the entry's.
    pub entry: Option<String>,
    pub current_host: bool,
    /// Taken from the `os` fact at parse time. §6.10 wants a verdict, not a
    /// parse error: apply fails and plan says `unknown`.
    pub macos: bool,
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

    let field = |name: &str| -> Result<Option<String>> {
        let Some(n) = body.get(name) else {
            return Err(body.err(format!("`defaults` requires `{name}`")));
        };
        Ok(render(&n.as_scalar_string()?))
    };
    let (Some(domain), Some(key)) = (field("domain")?, field("key")?) else {
        return Ok(None);
    };

    let Some(type_at) = body.get("type") else {
        return Err(body.err("`defaults` requires `type`").with_note(
            "`defaults` stores values by type: a `true` written as a string \
             is a different key from one written as a bool",
        ));
    };
    let Some(type_name) = render(type_at.as_str()?) else {
        return Ok(None);
    };
    let kind = Type::parse(&type_name, type_at)?;

    let Some(value_at) = body.get("value") else {
        return Err(body.err("`defaults` requires `value`"));
    };
    let Some(value) = render(&value_at.as_scalar_string()?) else {
        return Ok(None);
    };
    // A string is compared byte-for-byte (§6.10); the other types are read
    // as numbers or words, where surrounding whitespace is never meant.
    let text = if kind == Type::Str {
        value.as_str()
    } else {
        value.trim()
    };
    let value = normalize(kind, text, value_at)?;

    // Not trimmed: an entry is a menu title or similar, matched exactly.
    let entry = match body.get("entry") {
        Some(n) => {
            let Some(e) = render(&n.as_scalar_string()?) else {
                return Ok(None);
            };
            if e.is_empty() {
                return Err(n.err("`entry` is empty"));
            }
            Some(e)
        }
        None => None,
    };

    let current_host = match body.get("current_host") {
        Some(n) => n.as_bool()?,
        None => false,
    };

    // Spec §6.10: a root write lands in root's preferences, which is a
    // different user's settings and never what the step meant.
    if step
        .mods
        .sudo
        .is_some_and(|n| crate::config::model::mod_bool(n, engine, ctx).unwrap_or(false))
    {
        return Err(step
            .at
            .err("`defaults` must not run under `sudo`")
            .with_note("a root write lands in /var/root's preferences, not yours"));
    }

    let macos = ctx.get_attr("os").is_ok_and(|v| v.to_string() == "darwin");

    Ok(Some(Spec {
        domain,
        key,
        kind,
        value,
        entry,
        current_host,
        macos,
    }))
}

/// The value as `defaults write` should receive it, rejecting what the type
/// cannot mean. YAML's own typing is not enough: `value: yes` is a bool to
/// YAML and a string to anyone reading the plan, so the declared `type` is
/// what decides and a mismatch is said at parse time rather than becoming a
/// key that never converges.
// The parse errors say "invalid digit"; `bad` says what the type meant.
#[expect(
    clippy::map_err_ignore,
    reason = "the replacement diagnostic restates the cause"
)]
fn normalize(kind: Type, text: &str, at: N<'_>) -> Result<String> {
    let bad = |want: &str| {
        at.err(format!("`{text}` is not {want}"))
            .with_note("the step's `type` decides how the value is read")
    };
    Ok(match kind {
        Type::Bool => match text {
            "true" | "yes" | "1" => "true".to_string(),
            "false" | "no" | "0" => "false".to_string(),
            _ => return Err(bad("a bool")),
        },
        Type::Int => {
            text.parse::<i64>().map_err(|_| bad("an integer"))?;
            text.to_string()
        }
        Type::Float => {
            let n: f64 = text.parse().map_err(|_| bad("a number"))?;
            if !n.is_finite() {
                return Err(bad("a finite number"));
            }
            text.to_string()
        }
        Type::Str => text.to_string(),
    })
}

// ── the compare, which never runs a command ───────────────────────────────

/// What `defaults read` prints, against what the step declared.
///
/// `have` is the raw stdout. `None` is a key that does not exist, which is
/// always a change.
#[expect(
    clippy::float_cmp,
    reason = "the question is whether the stored preference is this value, not whether it is near it: a tolerance would call a drifted key converged and stop the step correcting it"
)]
pub(crate) fn matches(kind: Type, have: Option<&str>, want: &str) -> bool {
    let Some(raw) = have else {
        return false;
    };
    // `defaults read` ends every value with one newline. A string keeps
    // everything else it printed.
    let have = match kind {
        Type::Str => raw.strip_suffix('\n').unwrap_or(raw),
        _ => raw.trim(),
    };
    match kind {
        // `defaults read` prints a bool as 1 or 0, never as true or false.
        Type::Bool => have == if want == "true" { "1" } else { "0" },
        Type::Int => match (have.parse::<i64>(), want.parse::<i64>()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        // Numerically, so `0.001` and `1e-3` are the same value and the step
        // does not converge forever on how it was written.
        Type::Float => match (have.parse::<f64>(), want.parse::<f64>()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        Type::Str => have == want,
    }
}

/// A dict entry, as JSON, against what the step declared (§6.10, #131).
/// `None` is an entry, or a whole key, that is not there.
#[expect(
    clippy::float_cmp,
    reason = "as in `matches`: the stored value is this one or it is not"
)]
pub(crate) fn entry_matches(kind: Type, have: Option<&serde_json::Value>, want: &str) -> bool {
    let Some(have) = have else {
        return false;
    };
    match kind {
        Type::Bool => have.as_bool() == Some(want == "true"),
        Type::Int => have.as_i64().is_some() && have.as_i64() == want.parse().ok(),
        Type::Float => match (have.as_f64(), want.parse::<f64>()) {
            (Some(a), Ok(b)) => a == b,
            _ => false,
        },
        Type::Str => have.as_str() == Some(want),
    }
}

/// The entry named `entry` in `json`, the dict `plutil -convert json`
/// printed. `Err` says what the key holds when it is not a dict.
pub(crate) fn entry_in(
    json: &str,
    entry: &str,
) -> std::result::Result<Option<serde_json::Value>, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("cannot read the dict back: {e}"))?;
    let serde_json::Value::Object(mut m) = v else {
        let what = match v {
            serde_json::Value::Array(_) => "an array",
            serde_json::Value::String(_) => "a string",
            serde_json::Value::Number(_) => "a number",
            serde_json::Value::Bool(_) => "a bool",
            _ => "a value",
        };
        return Err(format!("holds {what}, not a dict"));
    };
    Ok(m.remove(entry))
}

/// `plutil`'s keypath splits on `.`, and `\.` is a literal one.
fn keypath(key: &str) -> String {
    key.replace('.', "\\.")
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
        // Spec §6.10: the action does not skip itself. A plan that runs
        // `defaults` on Linux is a plan with a mistake in it, and saying so
        // at apply is more useful than a green line that did nothing.
        if !self.macos {
            if !act {
                return Effect::Unknown;
            }
            return Effect::fail("`defaults` runs on macOS only");
        }

        if let Some(entry) = self.entry.as_deref() {
            return self.reach_entry(ctx, act, entry);
        }

        let have = self.read(ctx);
        if matches(self.kind, have.as_deref(), &self.value) {
            return Effect::Ok;
        }
        if act && let Some(bad) = ctx.perform(&self.write_argv(), false) {
            return bad;
        }
        Effect::Changed(Some(format!(
            "{} {} {} → {}",
            self.domain,
            self.key,
            have.as_deref().map_or("(unset)", str::trim),
            self.value
        )))
    }

    fn reach_entry(&self, ctx: &Ctx<'_>, act: bool, entry: &str) -> Effect {
        let have = match self.read_dict(ctx) {
            Ok(None) => None,
            Ok(Some(json)) => match entry_in(&json, entry) {
                Ok(v) => v,
                Err(what) => {
                    return Effect::fail(format!("{} {} {what}", self.domain, self.key));
                }
            },
            Err(bad) => return bad,
        };
        if entry_matches(self.kind, have.as_ref(), &self.value) {
            return Effect::Ok;
        }
        if act && let Some(bad) = ctx.perform(&self.write_entry_argv(entry), false) {
            return bad;
        }
        let old = match &have {
            None => "(unset)".to_string(),
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
        };
        Effect::Changed(Some(format!(
            "{} {}[{entry}] {old} → {}",
            self.domain, self.key, self.value
        )))
    }

    /// The dict `key` holds, as JSON; `Ok(None)` when the key is not there.
    /// Export, extract, convert — the domain as a whole is not converted,
    /// because `plutil` refuses it when any value in it is `data` or a date.
    fn read_dict(&self, ctx: &Ctx<'_>) -> std::result::Result<Option<String>, Effect> {
        let tmp = |what: &str| {
            tempfile::NamedTempFile::new()
                .map_err(|e| Effect::fail(format!("cannot make a temp file for the {what}: {e}")))
        };
        let (domain_file, key_file) = (tmp("domain")?, tmp("key")?);
        let domain_path = domain_file.path().display().to_string();
        let key_path = key_file.path().display().to_string();

        let mut export = vec!["defaults"];
        if self.current_host {
            export.push("-currentHost");
        }
        export.extend(["export", &self.domain, &domain_path]);
        match ctx.exec(&export, false) {
            Ok(g) if g.rc == 0 => {}
            _ => return Err(Effect::fail(format!("cannot export {}", self.domain))),
        }

        let path = keypath(&self.key);
        // Non-zero for a keypath with no value: the key is not there, and
        // `-dict-add` creates it. Asked first because a bare scalar does not
        // convert to JSON, and that failure would blame the wrong thing.
        let held = match ctx.exec(&["plutil", "-type", &path, &domain_path], false) {
            Ok(g) if g.rc == 0 => String::from_utf8_lossy(&g.stdout).trim().to_string(),
            _ => return Ok(None),
        };
        if held != "dictionary" {
            return Err(Effect::fail(format!(
                "{} {} holds a {held}, not a dict",
                self.domain, self.key
            )));
        }

        let extract = [
            "plutil",
            "-extract",
            &path,
            "xml1",
            "-o",
            &key_path,
            &domain_path,
        ];
        match ctx.exec(&extract, false) {
            Ok(g) if g.rc == 0 => {}
            _ => {
                return Err(Effect::fail(format!(
                    "cannot extract {} {}",
                    self.domain, self.key
                )));
            }
        }

        let convert = ["plutil", "-convert", "json", "-o", "-", &key_path];
        match ctx.exec(&convert, false) {
            Ok(g) if g.rc == 0 => Ok(Some(String::from_utf8_lossy(&g.stdout).into_owned())),
            _ => Err(Effect::fail(format!(
                "{} {} cannot be read as JSON: an entry in it is `data` or a date",
                self.domain, self.key
            ))),
        }
    }

    fn write_entry_argv<'a>(&'a self, entry: &'a str) -> Vec<&'a str> {
        let mut argv = vec!["defaults"];
        if self.current_host {
            argv.push("-currentHost");
        }
        argv.extend([
            "write",
            &self.domain,
            &self.key,
            "-dict-add",
            entry,
            self.kind.flag(),
            &self.value,
        ]);
        argv
    }

    /// `None` when the key does not exist, which is what `defaults read`
    /// says by exiting non-zero.
    fn read(&self, ctx: &Ctx<'_>) -> Option<String> {
        let mut argv = vec!["defaults"];
        if self.current_host {
            argv.push("-currentHost");
        }
        argv.extend(["read", &self.domain, &self.key]);
        let got = ctx.exec(&argv, false).ok()?;
        (got.rc == 0).then(|| String::from_utf8_lossy(&got.stdout).into_owned())
    }

    fn write_argv(&self) -> Vec<&str> {
        let mut argv = vec!["defaults"];
        if self.current_host {
            argv.push("-currentHost");
        }
        argv.extend([
            "write",
            &self.domain,
            &self.key,
            self.kind.flag(),
            &self.value,
        ]);
        argv
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The strings below are what `defaults read` actually printed on the
    /// mac plans, collected while gating the twenty writes this action
    /// replaces. A bool comes back as 1 or 0; a float comes back as it was
    /// written; a string comes back bare, with a trailing newline.
    #[test]
    fn a_bool_reads_back_as_one_or_zero_not_as_a_word() {
        assert!(matches(Type::Bool, Some("1\n"), "true"));
        assert!(matches(Type::Bool, Some("0\n"), "false"));
        assert!(!matches(Type::Bool, Some("0\n"), "true"));
        // The mistake this action exists to stop making.
        assert!(!matches(Type::Bool, Some("true\n"), "true"));
    }

    #[test]
    fn a_missing_key_is_always_a_change() {
        assert!(!matches(Type::Bool, None, "false"));
        assert!(!matches(Type::Int, None, "0"));
        assert!(!matches(Type::Str, None, ""));
    }

    #[test]
    fn numbers_compare_numerically_and_strings_do_not() {
        assert!(matches(Type::Float, Some("0.001\n"), "0.001"));
        assert!(matches(Type::Float, Some("0.001\n"), "1e-3"));
        assert!(!matches(Type::Float, Some("0.002\n"), "0.001"));
        assert!(matches(Type::Int, Some("2\n"), "2"));
        assert!(!matches(Type::Int, Some("2\n"), "1"));
        // `askForPasswordDelay` is an int; a string compare would be fooled
        // by the same value written differently.
        assert!(matches(Type::Int, Some("0\n"), "0"));
        assert!(!matches(Type::Str, Some("0.001\n"), "1e-3"));
    }

    #[test]
    fn a_string_compares_as_it_was_printed() {
        assert!(matches(
            Type::Str,
            Some("/Users/aleh/Desktop\n"),
            "/Users/aleh/Desktop"
        ));
        assert!(matches(Type::Str, Some("png\n"), "png"));
        assert!(!matches(Type::Str, Some("png\n"), "jpg"));
    }

    #[test]
    fn a_string_keeps_its_own_whitespace() {
        // Only the newline `defaults read` adds is stripped; the rest is the
        // value (§6.10, "string byte-for-byte").
        assert!(matches(Type::Str, Some("foo \n"), "foo "));
        assert!(!matches(Type::Str, Some("foo \n"), "foo"));
        assert!(!matches(Type::Str, Some("foo\n"), "foo "));
        assert!(matches(Type::Str, Some("  foo\n"), "  foo"));
        assert!(!matches(Type::Str, Some("  foo\n"), "foo"));
        assert!(matches(Type::Str, Some("foo\n\n"), "foo\n"));
    }

    // #131: what `plutil -convert json` printed for an NSUserKeyEquivalents
    // dict, entries compared as JSON values by the step's type.
    #[test]
    fn a_dict_entry_is_found_and_compared_by_type() {
        let json = r#"{"Quit Baldur's Gate 3":"@~^q","Other":"@w","Flag":true,"N":2,"F":0.5}"#;
        let quit = entry_in(json, "Quit Baldur's Gate 3").unwrap();
        assert!(entry_matches(Type::Str, quit.as_ref(), "@~^q"));
        assert!(!entry_matches(Type::Str, quit.as_ref(), "@q"));
        let flag = entry_in(json, "Flag").unwrap();
        assert!(entry_matches(Type::Bool, flag.as_ref(), "true"));
        assert!(!entry_matches(Type::Str, flag.as_ref(), "true"));
        let n = entry_in(json, "N").unwrap();
        assert!(entry_matches(Type::Int, n.as_ref(), "2"));
        assert!(!entry_matches(Type::Str, n.as_ref(), "2"));
        let f = entry_in(json, "F").unwrap();
        assert!(entry_matches(Type::Float, f.as_ref(), "5e-1"));
        assert!(!entry_matches(Type::Int, f.as_ref(), "0"));
    }

    #[test]
    fn a_missing_entry_is_a_change() {
        let missing = entry_in(r#"{"Other":"@w"}"#, "Quit").unwrap();
        assert_eq!(missing, None);
        assert!(!entry_matches(Type::Str, missing.as_ref(), ""));
    }

    #[test]
    fn a_key_that_is_not_a_dict_says_what_it_holds() {
        assert_eq!(
            entry_in(r#"["a"]"#, "x").unwrap_err(),
            "holds an array, not a dict"
        );
    }

    #[test]
    fn a_dot_in_the_key_is_literal_to_plutil() {
        assert_eq!(
            keypath("com.apple.sound.beep.flash"),
            r"com\.apple\.sound\.beep\.flash"
        );
        assert_eq!(keypath("NSUserKeyEquivalents"), "NSUserKeyEquivalents");
    }

    #[test]
    fn a_plist_block_never_matches_a_scalar() {
        // The one array key in the fleet stays in shell (§6.10). If it ever
        // reached here it must read as a change, not as a match.
        let array = "(\n    \"/System/Library/CoreServices/Menu Extras/Clock.menu\"\n)\n";
        assert!(!matches(Type::Str, Some(array), "Clock.menu"));
    }
}
