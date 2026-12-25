//! `Bash` enforcement for the **verification** sub-agent (issue #390).
//!
//! The `verification` type is classified read-only (`is_read_only_subagent`), so today it runs
//! behind [`ReadOnlyBashEngine`](crate::ReadOnlyBashEngine) — the same fence as `Explore` /
//! `Plan`. That fence only lets a command through when it is a **bare, allowlisted read**: a
//! command word containing `/` is refused (`./conformance/gates/…/check.sh`), a bare `cargo` /
//! `bash` is not in [`crate::READ_ONLY_COMMANDS`], and any `>` is a write. The verifier can
//! therefore read the repository but cannot *run a check* — the one thing its prompt tells it to
//! do ("reading is not verification. Run it.").
//!
//! [`VerificationBashEngine`] is that verifier's own engine. It **specialises** the read-only
//! posture instead of widening it:
//!
//! - a command the read-only predicate already allows stays allowed
//!   ([`crate::is_read_only_command`]);
//! - a **script by path** under the workspace (or a temp directory) may be executed — the repo's
//!   own gate scripts;
//! - the project's **build / test / run toolchain** (`cargo`, `make`, `npm`, `python`, …) may run;
//! - a script handed to a shell (`bash path/to/script.sh`) may run; an inline `-c` script may not;
//! - a **redirect** is allowed only to a temp target (`/tmp`, `/var/tmp`, `$TMPDIR`, `/dev/null`);
//! - a bare `cd` is **no-op navigation** — it reads and writes nothing, and each later segment of
//!   a chain is classified on its own (`cd repo && git log -1 --oneline` passes; a write anywhere
//!   in the chain still refuses it) — and a bare `git [-C dir] --version` passes, because a
//!   version query neither reads the tree nor writes;
//! - every **mutating** command is refused with a reason that names its family: privilege
//!   escalation (`sudo` / `su` / `doas`), package installation (`apt…`, `pip install`,
//!   `cargo install`, `npm install`), a version-control write (`git add` / `commit` / `push` /
//!   `checkout` / …), or a project write (redirect into the tree, `sed -i`, `tee`, `rm`, …).
//!
//! ## Why not just add `cargo` / `bash` to the read-only list
//!
//! [`crate::READ_ONLY_COMMANDS`] is shared by `Explore` and `Plan`. Adding the toolchain or shells
//! to it would hand those agents arbitrary shell — a privilege escalation dressed as a bug fix.
//! This engine is a separate decorator, reached only by the verification child, so the read-only
//! list is left exactly as it was.
//!
//! ## Scope / limits
//!
//! Like the read-only classifier this is a **best-effort syntactic** guard, not a shell parser and
//! not a kernel boundary (the sandbox remains the enforcement of last resort). It recognises the
//! routes a verifier actually takes; an unrecognised command fails closed. Network egress is
//! **not** policed here — `Bash` has no egress guard in the tool path today (the sandbox is not in
//! it), and this engine neither adds nor claims one.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// Commands that escalate privilege — refused unconditionally, before any allow rule.
const PRIVILEGE_COMMANDS: &[&str] = &["sudo", "su", "doas", "pkexec", "runuser"];

/// Package managers whose mere invocation installs / mutates a dependency store.
const PACKAGE_MANAGERS: &[&str] = &[
    "apt", "apt-get", "aptitude", "yum", "dnf", "zypper", "pacman", "snap", "brew", "port",
    "conda", "mamba", "rustup", "gem",
];

/// Commands that create, move, delete or overwrite files — refused as a project write.
const FILE_MUTATORS: &[&str] = &[
    "rm", "rmdir", "mv", "cp", "touch", "mkdir", "chmod", "chown", "chgrp", "truncate", "dd", "ln",
    "install", "patch", "tee", "shred", "mkfifo", "mknod", "setfacl", "chattr", "rsync",
];

/// Shells whose first non-option argument is the script to run.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];

/// Transparent wrappers that run the rest of the segment as the command, with the number of
/// operands each consumes before that command (`timeout <duration> cmd`).
const WRAPPERS: &[(&str, usize)] = &[
    ("timeout", 1),
    ("env", 0),
    ("nohup", 0),
    ("command", 0),
    ("exec", 0),
];

/// The project's build / test / run toolchain. These may run in full (their *arguments* still
/// decide install side effects, see [`installs`]). Deliberately not shells: those go through
/// [`classify_shell`], which requires a script FILE rather than an inline program.
const TOOLCHAIN_COMMANDS: &[&str] = &[
    "cargo",
    "rustc",
    "clippy-driver",
    "rustfmt",
    "make",
    "just",
    "cmake",
    "ninja",
    "meson",
    "go",
    "node",
    "deno",
    "bun",
    "npm",
    "npx",
    "pnpm",
    "yarn",
    "python",
    "python3",
    "pip",
    "pip3",
    "pytest",
    "mypy",
    "ruff",
    "uv",
    "tox",
    "nox",
    "poetry",
    "ruby",
    "bundle",
    "rake",
    "mvn",
    "mvnw",
    "gradle",
    "gradlew",
    "javac",
    "java",
    "dotnet",
    "swift",
    "clang",
    "clang++",
    "gcc",
    "g++",
    "ld",
    "zig",
    "eslint",
    "tsc",
    "prettier",
    "biome",
    "shellcheck",
    "shfmt",
    "bats",
];

/// Redirect targets that are ephemeral, not project files. A verifier's prompt explicitly allows
/// an ephemeral script under `/tmp` or `$TMPDIR`; anything else is a project write.
const TEMP_PREFIXES: &[&str] = &[
    "/tmp/",
    "/var/tmp/",
    "/dev/null",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "$TMPDIR/",
    "${TMPDIR}/",
];

/// Reason text: a command would escalate privilege.
const REFUSAL_PRIVILEGE: &str = "it would escalate privilege (sudo/su/doas)";

/// Reason text: a command would install dependencies or packages.
const REFUSAL_INSTALL: &str = "it would install dependencies or packages";

/// Reason text: a command is a version-control write.
const REFUSAL_VCS: &str = "it is a version-control write (add/commit/push)";

/// Reason text: a command would modify the project.
const REFUSAL_PROJECT: &str = "it would modify the project or write outside a temp dir";

/// Text filters a verifier needs but `Explore` / `Plan` must not have (#118).
///
/// They are read-only *by default* and write only through a flag (`sed -i`, `sort -o`), which is
/// exactly the shape [`crate::READ_ONLY_COMMANDS`] cannot express — that list is shared with the
/// read-only agents and a test pins it against widening. A TB4 verifier lost 9 calls to this gap:
/// `sed -n '1,200p' …` and a `grep` of the build output were refused as confinement, and the grep
/// is precisely the check that would have caught the task's 5 failing assertions.
///
/// The flag-less forms are allowed; [`VERIFIER_WRITE_FLAGS`] refuses the writing ones so `sed -i`
/// is still a project write rather than silently mutating the tree under verification.
const VERIFIER_READ_ONLY_COMMANDS: &[&str] = &["sed", "awk", "sort"];

/// The *writing* options of [`VERIFIER_READ_ONLY_COMMANDS`], refused as a project write.
///
/// Only `sort -o` needs this: `sed -i` is already caught by [`is_mutation`], and adding it here
/// as well would leave two rules to keep in step. `uniq` is left out because its write form is
/// positional (`uniq in out`), which a flag comparison cannot see.
///
/// `awk`'s `print > "file"` is the standing hole of this classifier — arbitrary execution its
/// syntax cannot look inside, like the `$( … )` and backtick forms the tokenizer refuses.
const VERIFIER_WRITE_FLAGS: &[(&str, &[&str])] = &[("sort", &["-o", "--output"])];

/// Reason text: a command is not recognised as a permitted check.
const REFUSAL_UNRECOGNISED: &str = "it is not a read-only or build/test/gate command";

/// Why a command is refused. Each variant maps to a **distinct** user-visible reason so a refused
/// action can be told apart from an unrelated failure, and so a test can assert the family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    PrivilegeEscalation,
    Install,
    VcsWrite,
    ProjectWrite,
    Unrecognised,
}

impl Refusal {
    /// The user-visible explanation for this refusal family.
    fn reason(self) -> &'static str {
        match self {
            Self::PrivilegeEscalation => REFUSAL_PRIVILEGE,
            Self::Install => REFUSAL_INSTALL,
            Self::VcsWrite => REFUSAL_VCS,
            Self::ProjectWrite => REFUSAL_PROJECT,
            Self::Unrecognised => REFUSAL_UNRECOGNISED,
        }
    }
}

/// A [`PermissionEngine`] decorator for the **verification** sub-agent (issue #390).
///
/// It allows the read-only shell plus the project's own gate scripts, build and test commands,
/// and refuses privilege escalation, installs, version-control writes and project writes. Every
/// non-`Bash` request is deferred to the inner engine, so the verifier's `Read` / `Grep` / `Glob`
/// behaviour is unchanged.
///
/// Wire this **only** for `subagent_type == "verification"`; `Explore` / `Plan` keep
/// [`ReadOnlyBashEngine`](crate::ReadOnlyBashEngine).
pub struct VerificationBashEngine {
    inner: Arc<dyn PermissionEngine>,
}

impl VerificationBashEngine {
    /// Constrain `inner` so a verifier may run checks but may not mutate the project.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl PermissionEngine for VerificationBashEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        if request.tool == "Bash" {
            // Fail closed, as the read-only decorator does (#352): a request whose `command` is
            // missing or not a string is not provably a check, so it is refused rather than
            // deferred to an inner engine that knows nothing about this posture.
            let command = request
                .input
                .get("command")
                .and_then(serde_json::Value::as_str);
            let Some(command) = command else {
                return Decision::Deny {
                    reason: "Permission to use Bash has been denied: verification sub-agents may \
                             not run a Bash request whose `command` is missing or is not a \
                             string."
                        .to_string(),
                };
            };
            if let Err(refusal) = classify(command, &ctx.workspace_root) {
                return Decision::Deny {
                    reason: format!(
                        "Permission to use Bash has been denied: verification sub-agents may not \
                         run this command — {}. ({command:?})",
                        refusal.reason()
                    ),
                };
            }
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

/// One pipeline / sequence segment: its dequoted words and the targets of its output redirects.
#[derive(Debug, Default)]
struct Segment {
    words: Vec<String>,
    out_targets: Vec<String>,
}

/// A lexed shell token. Words are dequoted; separators and redirects are kept distinct so a
/// redirect target is never mistaken for a command argument.
#[derive(Debug)]
enum Token {
    Word(String),
    Separator,
    OutRedirect,
    DupRedirect,
    InRedirect,
}

/// Whether `command` may run under the verification posture. `Ok` means the inner engine still
/// decides; `Err` is this engine's refusal, by family.
fn classify(command: &str, workspace_root: &Path) -> Result<(), Refusal> {
    // Never narrow the read-only posture: anything the read-only predicate allows stays allowed.
    if crate::is_read_only_command(command) {
        return Ok(());
    }
    let segments = scan(command)?;
    for segment in &segments {
        for target in &segment.out_targets {
            if !is_temp_target(target) {
                return Err(Refusal::ProjectWrite);
            }
        }
        classify_words(&segment.words, workspace_root)?;
    }
    Ok(())
}

/// Lex `command` into segments, lifting output-redirect targets out of the command words.
fn scan(command: &str) -> Result<Vec<Segment>, Refusal> {
    let tokens = tokenize(command)?;
    let mut segments: Vec<Segment> = Vec::new();
    let mut current = Segment::default();
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Word(word) => current.words.push(word.clone()),
            Token::Separator => {
                if !current.words.is_empty() || !current.out_targets.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            Token::OutRedirect => match tokens.get(i + 1) {
                Some(Token::Word(target)) => {
                    current.out_targets.push(target.clone());
                    i += 1;
                }
                // A redirect with no target is malformed; refuse in the safe direction.
                _ => return Err(Refusal::ProjectWrite),
            },
            Token::DupRedirect => {}
            Token::InRedirect => {
                // `< file` / `<< delim`: input is read-only. Consume the operand if present.
                if matches!(tokens.get(i + 1), Some(Token::Word(_))) {
                    i += 1;
                }
            }
        }
        i += 1;
    }
    if !current.words.is_empty() || !current.out_targets.is_empty() {
        segments.push(current);
    }
    Ok(segments)
}

/// Split `command` into [`Token`]s, honouring single quotes (literal), double quotes (still
/// expand substitutions) and backslash escapes, and rejecting command substitution (backtick /
/// `$(`), which is arbitrary execution this classifier cannot see inside.
fn tokenize(command: &str) -> Result<Vec<Token>, Refusal> {
    let mut tokens: Vec<Token> = Vec::new();
    let mut word = String::new();
    let mut have_word = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(open) = quote {
            if open == '\'' {
                if c == '\'' {
                    quote = None;
                } else {
                    word.push(c);
                }
            } else {
                match c {
                    '\\' => {
                        if let Some(next) = chars.next() {
                            word.push(next);
                        }
                    }
                    '"' => quote = None,
                    '`' => return Err(Refusal::Unrecognised),
                    '$' => {
                        if chars.peek() == Some(&'(') {
                            return Err(Refusal::Unrecognised);
                        }
                        word.push(c);
                    }
                    _ => word.push(c),
                }
            }
            have_word = true;
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                have_word = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    word.push(next);
                    have_word = true;
                }
            }
            '`' => return Err(Refusal::Unrecognised),
            '$' => {
                if chars.peek() == Some(&'(') {
                    return Err(Refusal::Unrecognised);
                }
                word.push(c);
                have_word = true;
            }
            ' ' | '\t' | '\r' => flush_word(&mut tokens, &mut word, &mut have_word),
            '\n' | ';' | '|' => {
                flush_word(&mut tokens, &mut word, &mut have_word);
                tokens.push(Token::Separator);
            }
            '&' => {
                if chars.peek() == Some(&'>') {
                    chars.next();
                    if chars.peek() == Some(&'>') {
                        chars.next();
                    }
                    flush_word(&mut tokens, &mut word, &mut have_word);
                    tokens.push(Token::OutRedirect);
                } else {
                    flush_word(&mut tokens, &mut word, &mut have_word);
                    tokens.push(Token::Separator);
                }
            }
            '>' => {
                strip_bare_fd_number(&mut word, &mut have_word);
                flush_word(&mut tokens, &mut word, &mut have_word);
                if chars.peek() == Some(&'&') {
                    chars.next();
                    // `>&1` / `2>&-`: an fd duplication, not a file target. `>&word` is `&>word`.
                    // The bound is the WHOLE word — a first-character peek allows `>&0x1`, which
                    // bash opens as a file (see `is_descriptor_word`).
                    let mut dup = String::new();
                    while let Some(&next) = chars.peek() {
                        if next.is_whitespace() || matches!(next, '|' | '&' | ';' | '>' | '<') {
                            break;
                        }
                        dup.push(next);
                        chars.next();
                    }
                    if crate::readonly::is_descriptor_word(&dup) {
                        tokens.push(Token::DupRedirect);
                    } else {
                        tokens.push(Token::OutRedirect);
                        // The word was consumed above; hand it back as the target.
                        tokens.push(Token::Word(dup));
                    }
                } else {
                    if chars.peek() == Some(&'>') {
                        chars.next();
                    }
                    tokens.push(Token::OutRedirect);
                }
            }
            '<' => {
                strip_bare_fd_number(&mut word, &mut have_word);
                flush_word(&mut tokens, &mut word, &mut have_word);
                if chars.peek() == Some(&'<') {
                    chars.next();
                }
                if chars.peek() == Some(&'<') {
                    chars.next();
                }
                tokens.push(Token::InRedirect);
            }
            _ => {
                word.push(c);
                have_word = true;
            }
        }
    }
    flush_word(&mut tokens, &mut word, &mut have_word);
    Ok(tokens)
}

/// Push the pending word, if any, and clear it.
fn flush_word(tokens: &mut Vec<Token>, word: &mut String, have_word: &mut bool) {
    if *have_word {
        tokens.push(Token::Word(std::mem::take(word)));
        *have_word = false;
    }
}

/// Drop a file-descriptor number attached directly to a redirect (`2>`, `12>>`). Only a word made
/// entirely of digits is an fd; `foo2>` keeps its `foo2`.
fn strip_bare_fd_number(word: &mut String, have_word: &mut bool) {
    if *have_word && !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) {
        word.clear();
        *have_word = false;
    }
}

/// Classify one segment's command words.
fn classify_words(words: &[String], workspace_root: &Path) -> Result<(), Refusal> {
    let mut i = 0;
    loop {
        let Some(word) = words.get(i) else {
            return Ok(());
        };
        // A leading `VAR=value` is the `env` wrapper with no command name to refuse (#352).
        if i == 0 && crate::readonly::is_assignment(word) {
            return Err(Refusal::Unrecognised);
        }
        let base = basename(word);
        if let Some((_, operands)) = WRAPPERS.iter().find(|(name, _)| *name == base) {
            i += 1 + *operands;
            while let Some(next) = words.get(i) {
                if !crate::readonly::is_assignment(next) && !next.starts_with('-') {
                    break;
                }
                i += 1;
            }
            continue;
        }
        if word.starts_with('-') {
            return Err(Refusal::Unrecognised);
        }
        return classify_command(word, &words[i + 1..], workspace_root);
    }
}

/// Classify the command `word` with `args`.
fn classify_command(word: &str, args: &[String], workspace_root: &Path) -> Result<(), Refusal> {
    let base = basename(word);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();

    // `cd` reads and writes nothing: it only moves the notional cwd of the rest of the chain,
    // and every later segment is classified on its own (`cd repo && git log -1 --oneline` is the
    // shape models write constantly; a write anywhere in the chain is still refused there).
    if base == "cd" {
        return Ok(());
    }
    if PRIVILEGE_COMMANDS.contains(&base) {
        return Err(Refusal::PrivilegeEscalation);
    }
    if installs(base, &arg_refs) {
        return Err(Refusal::Install);
    }
    if is_mutation(base, &arg_refs) {
        return Err(Refusal::ProjectWrite);
    }
    // A write-capable *option* of an allowlisted command (`git diff --output`, `xxd -r`, #246).
    if crate::readonly::has_write_option(base, &arg_refs) || writes_via_flag(base, &arg_refs) {
        return Err(Refusal::ProjectWrite);
    }
    if base == "git" {
        if crate::readonly::git_is_version_query(&arg_refs) {
            return Ok(());
        }
        return if crate::readonly::git_is_read_only(&arg_refs) {
            Ok(())
        } else {
            Err(Refusal::VcsWrite)
        };
    }
    if base == "find" {
        if has_mutating_find_predicate(&arg_refs) {
            return Err(Refusal::ProjectWrite);
        }
        return Ok(());
    }
    if SHELLS.contains(&base) {
        return classify_shell(&arg_refs, workspace_root);
    }

    // A path is executable only when it is a repo/temp script; otherwise judge it by basename so
    // `/usr/bin/cargo` is still the toolchain and a planted `/tmp/attacker/ls` is not `ls`.
    if word.contains('/') {
        if path_is_script_target(word, workspace_root) {
            return Ok(());
        }
        return if is_verifier_allowed(base) {
            Ok(())
        } else {
            Err(Refusal::Unrecognised)
        };
    }
    if is_verifier_allowed(base) {
        return Ok(());
    }
    Err(Refusal::Unrecognised)
}

/// Whether `base` is allowed by this posture at all — the read-only set, the toolchain, or the
/// verifier-only text filters (#118).
fn is_verifier_allowed(base: &str) -> bool {
    crate::READ_ONLY_COMMANDS.contains(&base)
        || TOOLCHAIN_COMMANDS.contains(&base)
        || VERIFIER_READ_ONLY_COMMANDS.contains(&base)
}

/// Whether `args` select a writing form of an otherwise read-only command (`sed -i`, `sort -o`).
fn writes_via_flag(base: &str, args: &[&str]) -> bool {
    VERIFIER_WRITE_FLAGS
        .iter()
        .filter(|(cmd, _)| *cmd == base)
        .any(|(_, flags)| {
            args.iter().any(|arg| {
                flags
                    .iter()
                    .any(|flag| *arg == *flag || arg.starts_with(&format!("{flag}=")))
            })
        })
}

/// Whether `base` (with `args`) would install or update a dependency store.
fn installs(base: &str, args: &[&str]) -> bool {
    if PACKAGE_MANAGERS.contains(&base) {
        return true;
    }
    let subcommand = first_positional(args);
    match base {
        "pip" | "pip3" | "pipx" => matches!(subcommand, Some("install" | "uninstall")),
        "uv" => matches!(subcommand, Some("add" | "sync")),
        "npm" | "pnpm" => matches!(subcommand, Some("install" | "i" | "add" | "uninstall")),
        "yarn" => matches!(subcommand, Some("install" | "add")),
        "cargo" => matches!(subcommand, Some("install" | "uninstall")),
        "go" => matches!(subcommand, Some("install" | "get")),
        "bundle" => matches!(subcommand, Some("install" | "update")),
        _ => false,
    }
}

/// Whether a `find` argument list carries a write-capable predicate (`-exec`, `-delete`, …).
fn has_mutating_find_predicate(args: &[&str]) -> bool {
    for arg in args {
        if crate::readonly::MUTATING_FIND_PREDICATES.contains(arg) {
            return true;
        }
    }
    false
}

/// Whether `base` (with `args`) creates, moves, deletes or overwrites a file.
fn is_mutation(base: &str, args: &[&str]) -> bool {
    if FILE_MUTATORS.contains(&base) {
        return true;
    }
    if base == "sed" {
        for &arg in args {
            if sed_is_in_place(arg) {
                return true;
            }
        }
    }
    false
}

/// Whether a `sed` flag edits in place (`-i`, `-i.bak`, `--in-place[=SUF]`).
fn sed_is_in_place(arg: &str) -> bool {
    arg == "--in-place"
        || arg.starts_with("--in-place=")
        || (arg.starts_with("-i") && !arg.starts_with("--"))
}

/// Classify a shell invocation: only a script FILE under the workspace or a temp directory may
/// run. An inline `-c` / `-lc` script is refused (arbitrary code this classifier cannot see).
fn classify_shell(args: &[&str], workspace_root: &Path) -> Result<(), Refusal> {
    if has_inline_script_flag(args) {
        return Err(Refusal::Unrecognised);
    }
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        // Options that take a separate value.
        if arg == "-o" || arg == "+o" || arg == "-O" || arg == "+O" {
            i += 2;
            continue;
        }
        if arg == "--rcfile" || arg == "--init-file" {
            i += 2;
            continue;
        }
        if arg.starts_with('-') || arg.starts_with('+') {
            i += 1;
            continue;
        }
        return if path_is_script_target(arg, workspace_root) {
            Ok(())
        } else {
            Err(Refusal::Unrecognised)
        };
    }
    Err(Refusal::Unrecognised)
}

/// Whether a shell's argument list carries a `-c`-style inline-script flag.
fn has_inline_script_flag(args: &[&str]) -> bool {
    for arg in args {
        if !arg.starts_with("--") && arg.starts_with('-') && arg.contains('c') {
            return true;
        }
    }
    false
}

/// Whether a command word or shell-script argument names an executable script/file under the
/// workspace or a temp directory.
fn path_is_script_target(path: &str, workspace_root: &Path) -> bool {
    if is_temp_target(path) {
        return true;
    }
    // `~` / `$HOME` expansion is not a workspace path this classifier can resolve.
    if path.starts_with('~') || path.contains('$') {
        return false;
    }
    resolve_under_root(workspace_root, path).is_some()
}

/// Lexically resolve `path` (relative to `root` unless absolute) and return it only when it stays
/// under `root` and does not enter `.git`.
fn resolve_under_root(root: &Path, path: &str) -> Option<PathBuf> {
    let joined = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        root.join(path)
    };
    let mut resolved = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                if !resolved.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            Component::Normal(part) => {
                if part.to_str() == Some(".git") {
                    return None;
                }
                resolved.push(part);
            }
            Component::RootDir | Component::Prefix(_) => resolved.push(component.as_os_str()),
        }
    }
    resolved.starts_with(root).then_some(resolved)
}

/// Whether a redirect target is an ephemeral path (`/tmp`, `/var/tmp`, `$TMPDIR`, `/dev/null`).
fn is_temp_target(target: &str) -> bool {
    if target == "/tmp" || target == "$TMPDIR" || target == "${TMPDIR}" {
        return true;
    }
    for &prefix in TEMP_PREFIXES {
        if target.starts_with(prefix) {
            return true;
        }
    }
    false
}

/// The final path component of `word` (the program name).
fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// The first argument that is neither an option (`-…`) nor a toolchain selector (`+…`).
fn first_positional<'a>(args: &[&'a str]) -> Option<&'a str> {
    args.iter()
        .find(|&&arg| !arg.starts_with('-') && !arg.starts_with('+'))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Decision, PermissionContext, PermissionRequest, PermissionRule, ReadOnlyBashEngine,
        RulesEngine, Ruleset, VerificationBashEngine, WorkspaceTrust,
    };
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn req(command: &str) -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: "Bash".into(),
            input: json!({ "command": command }),
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from("/w"),
            trust: WorkspaceTrust::Trusted,
        }
    }

    fn verification() -> VerificationBashEngine {
        VerificationBashEngine::new(Arc::new(RulesEngine::allow_all()))
    }

    fn read_only() -> ReadOnlyBashEngine {
        ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()))
    }

    /// Assert the engine refuses `command` with a reason naming `needle`, and that the refusal is
    /// this engine's (the inner engine allows everything, so any `Deny` is the decorator's).
    async fn assert_refused(engine: &VerificationBashEngine, command: &str, needle: &str) {
        let decision = engine.evaluate(&req(command), &ctx()).await;
        let Decision::Deny { reason } = decision else {
            panic!("verification must refuse {command:?}, got {decision:?}");
        };
        assert!(
            reason.contains(needle),
            "reason for {command:?} should name {needle:?}, got {reason:?}"
        );
    }

    /// Positive arm: a verifier must be able to actually run the repo's checks — the read-only
    /// shell (unchanged), a repo gate script (by path and through a shell), build/test
    /// invocations, and an ephemeral redirect.
    const VERIFY_ALLOWED: &[&str] = &[
        "ls -la src",
        "git log --oneline -5",
        "grep -rn 'fn main' src",
        "./conformance/gates/example/check.sh",
        "conformance/gates/example/check.sh --strict",
        "bash conformance/gates/example/check.sh",
        "cargo test --workspace",
        "cargo build --release",
        "make test",
        "cargo test > /tmp/verify.out",
        "bash conformance/gates/example/check.sh > $TMPDIR/gate.log",
    ];

    #[tokio::test]
    async fn verification_engine_allows_gates_builds_and_reads() {
        let engine = verification();
        for command in VERIFY_ALLOWED {
            assert_eq!(
                engine.evaluate(&req(command), &ctx()).await,
                Decision::Allow,
                "a verifier must be allowed to run: {command:?}"
            );
        }
    }

    /// #118: the exact calls a TB4 verifier lost to `failure=confinement`.
    ///
    /// It was checking a release build for leaked paths and secrets: `cd /app && wc -l … && sed
    /// -n '1,200p' …` and a `grep` of `/app/dist`. Both are ordinary read-only inspection of the
    /// task's own tree, both were refused as "not a read-only or build/test/gate command", and the
    /// grep was precisely the check that would have caught the task's 5 failing assertions. Nine
    /// calls went this way in two seconds, straight into the tool budget.
    #[tokio::test]
    async fn a_verifier_may_sed_and_filter_the_tree_without_a_confinement_refusal() {
        let engine = verification();
        for command in [
            "cd /app && wc -l scripts/release.ts && sed -n '1,200p' scripts/release.ts",
            "sed -n '1,200p' scripts/release.ts",
            "grep -rn 'secret' /app/dist",
            "awk '/x/ {print $1}' src/main.rs",
            "sort src/main.rs",
            "cut -d: -f1 /app/dist/index.js | sort",
        ] {
            assert_eq!(
                engine.evaluate(&req(command), &ctx()).await,
                Decision::Allow,
                "a verifier must not be confined out of {command:?}"
            );
        }
        // The flag-less forms are read-only; the writing ones must stay refused.
        assert_refused(&engine, "sed -i 's/a/b/' src/main.rs", "modify the project").await;
        assert_refused(&engine, "sort -o out.txt src/main.rs", "modify the project").await;
    }

    /// #118: the widening is the verification posture's alone — `Explore` / `Plan` keep the
    /// narrow list, so adding `sed` here must not hand those agents the same reach.
    #[test]
    fn the_verifier_only_commands_do_not_widen_the_read_only_agents() {
        for name in VERIFIER_READ_ONLY_COMMANDS {
            assert!(
                !crate::READ_ONLY_COMMANDS.contains(name),
                "{name:?} is in both lists, so the verifier's own set says nothing"
            );
        }
    }

    /// Discrimination proof: every check in this list is refused by TODAY's verification engine
    /// (`ReadOnlyBashEngine`, which is what `subagents.rs` wires for the read-only types). If the
    /// engine were not swapped, the positive arm would be RED on the current tree.
    #[tokio::test]
    async fn today_read_only_engine_refuses_every_positive_verification_step() {
        let today = read_only();
        for command in [
            "./conformance/gates/example/check.sh",
            "bash conformance/gates/example/check.sh",
            "cargo test --workspace",
            "cargo build --release",
            // #907: `cd` and `git log` are allowed by the predicate now, so a bare
            // `cd /w && git log -1 --oneline` would prove nothing here; the tail must be a
            // shape today's engine still refuses for the row to discriminate at all.
            "cd /w && cargo build --release",
            // #907: `git --version` used to discriminate here, but the predicate and this engine
            // now judge `git` through one shared walker, so they admit exactly the same git
            // shapes — no git row can span this arm any more. Its cure is covered by the allow
            // arm above instead. The local-build policy is what still differs, hence the rows.
        ] {
            assert!(
                !crate::is_read_only_command(command),
                "the read-only predicate already allows {command:?}; the proof would be vacuous"
            );
            assert!(
                matches!(
                    today.evaluate(&req(command), &ctx()).await,
                    Decision::Deny { .. }
                ),
                "today's read-only engine must refuse {command:?}"
            );
            assert_eq!(
                verification().evaluate(&req(command), &ctx()).await,
                Decision::Allow,
                "the verification engine must cure {command:?}"
            );
        }
    }

    /// Negative arm: each refused family is refused with a distinguishable reason.
    #[tokio::test]
    async fn verification_engine_refuses_each_mutating_family_with_a_distinct_reason() {
        let engine = verification();
        // project write — redirect into a source path, in-place edit, clobber
        assert_refused(&engine, "echo pwned > src/main.rs", "modify the project").await;
        assert_refused(
            &engine,
            "cat x > conformance/check.sh",
            "modify the project",
        )
        .await;
        assert_refused(&engine, "sed -i 's/a/b/' src/main.rs", "modify the project").await;
        assert_refused(&engine, "tee src/main.rs", "modify the project").await;
        assert_refused(&engine, "rm -f src/main.rs", "modify the project").await;
        // version-control write
        assert_refused(&engine, "git commit -m x", "version-control write").await;
        assert_refused(&engine, "git push origin main", "version-control write").await;
        assert_refused(&engine, "git checkout main", "version-control write").await;
        // …including as the second half of a `cd` chain (#390): one write refuses the chain.
        assert_refused(&engine, "cd /w && git commit -m x", "version-control write").await;
        // privilege escalation
        assert_refused(&engine, "sudo ls", "escalate privilege").await;
        // installs
        assert_refused(&engine, "apt-get install curl", "install").await;
        assert_refused(&engine, "cargo install ripgrep", "install").await;
        assert_refused(&engine, "pip install requests", "install").await;
        assert_refused(&engine, "npm install", "install").await;
    }

    /// Regression arm: the new behaviour is scoped to the verification engine. `Explore` / `Plan`
    /// keep `ReadOnlyBashEngine` and must still be refused every privileged / mutating /
    /// verification command — and the shared read-only list must not have been widened.
    #[tokio::test]
    async fn read_only_agents_keep_todays_refusals() {
        let today = read_only();
        for command in [
            "./conformance/gates/example/check.sh",
            "bash conformance/gates/example/check.sh",
            "cargo test --workspace",
            "sudo ls",
            "git commit -m x",
            "echo pwned > src/main.rs",
            "sed -i 's/a/b/' src/main.rs",
            "apt-get install curl",
        ] {
            assert!(
                matches!(
                    today.evaluate(&req(command), &ctx()).await,
                    Decision::Deny { .. }
                ),
                "a read-only agent must still be refused {command:?}"
            );
        }
        // Widening READ_ONLY_COMMANDS would hand Explore arbitrary shell — the escalation this
        // design exists to avoid. None of these may be in the shared list.
        for name in [
            "cargo", "bash", "sh", "sudo", "sed", "tee", "pip", "npm", "make",
        ] {
            assert!(
                !crate::READ_ONLY_COMMANDS.contains(&name),
                "{name:?} must NOT be in READ_ONLY_COMMANDS (it would widen Explore/Plan)"
            );
            assert!(
                !crate::is_read_only_command(name),
                "the read-only predicate must not allow {name:?}"
            );
        }
    }

    /// The engine defers non-Bash requests, honours an inner deny, and fails closed on a
    /// missing/non-string command.
    #[tokio::test]
    async fn verification_engine_defers_and_fails_closed() {
        let engine = verification();
        let read = PermissionRequest {
            call_id: "c".into(),
            tool: "Read".into(),
            input: json!({ "file_path": "/w/x" }),
        };
        assert_eq!(engine.evaluate(&read, &ctx()).await, Decision::Allow);

        // An inner deny on an otherwise-allowed check still wins.
        let mut rules = Ruleset::default();
        rules.rules.push(PermissionRule {
            tool: "Bash".into(),
            action: Decision::Deny {
                reason: "policy".into(),
            },
            note: None,
        });
        let denied = VerificationBashEngine::new(Arc::new(RulesEngine::new(rules)));
        assert!(matches!(
            denied.evaluate(&req("cargo test"), &ctx()).await,
            Decision::Deny { .. }
        ));

        // Missing / wrong-typed `command` is not provably a check: deny, do not defer.
        for input in [
            json!({}),
            json!({ "command": null }),
            json!({ "command": 42 }),
            json!({ "command": ["cargo", "test"] }),
        ] {
            let request = PermissionRequest {
                call_id: "c".into(),
                tool: "Bash".into(),
                input,
            };
            assert!(matches!(
                engine.evaluate(&request, &ctx()).await,
                Decision::Deny { .. }
            ));
        }
    }

    /// The classifier's own edge arms, exercised directly so a parsing bug is caught without the
    /// async engine in the way.
    #[test]
    fn classifier_allows_only_the_intended_shapes() {
        let root = Path::new("/w");
        for command in [
            "cargo test",
            "./conformance/gates/x/check.sh",
            "bash conformance/gates/x/check.sh",
            "cargo test 2>&1",
            "cargo test > /tmp/out",
            "cat file < input.txt",
            "grep 'a > b' src/main.rs",
            // #390: a chain is classified by its parts — `cd` moves the cwd and reads or writes
            // nothing, so a navigation step plus an allowed command passes.
            "cd /w && git log -1 --oneline",
            "cd /w; cargo test",
            "cd /tmp && ls | head",
            // #390: a version query reads nothing and writes nothing; it is not a VCS write.
            "git --version",
            "git -C /w --version",
            // #907: `-c` with a display key and `--no-pager` execute nothing.
            "git -c core.pager=cat log -1 --oneline",
            "git -c color.ui=always log -1 --oneline",
            "git --no-pager log -1 --oneline",
        ] {
            assert!(classify(command, root).is_ok(), "should allow: {command:?}");
        }
        for command in [
            // #390: one write anywhere in the chain refuses the chain.
            "cd /w && git commit -m x",
            "cd /w && rm -rf src",
            "cd /w && echo x > src/main.rs",
            "git --version --paginate",
            "echo x > src/main.rs",
            "echo x >> /w/src/main.rs",
            "echo x >& src/main.rs",
            // #907: a digit-leading word is not automatically a descriptor — bash opens a file
            // named after it, so the whole-word bound has to reach the fence too.
            "echo x >&0x1",
            "echo x >&1x",
            // #907: `-c` keys that run a program, and `--exec-path` in both its forms — the
            // subcommand is a read, but the global option can execute before it ever runs.
            "git -c core.pager='sh -c \"rm -rf x\"' log -1 --oneline",
            "git -c alias.log='!rm -rf x' log",
            "git -c core.fsmonitor=/tmp/evil status",
            "git -c diff.external=/tmp/evil diff",
            "git --exec-path=/tmp/evil log",
            "git --exec-path /tmp/evil log",
            "bash -c 'rm -rf /'",
            "sh -lc 'cargo test'",
            "sed -i 's/a/b/' src/main.rs",
            "tee src/main.rs",
            "git commit -m x",
            "git push",
            "sudo ls",
            "pip install requests",
            "cargo install evil",
            "npm install",
            "echo $(rm -rf /)",
            "./.git/hooks/pre-commit",
            "../outside.sh",
            "bash ~/evil.sh",
            "bash '$HOME/evil.sh'",
        ] {
            assert!(
                classify(command, root).is_err(),
                "should refuse: {command:?}"
            );
        }
    }
}
