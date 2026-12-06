//! Policy floor: refuse a **local build** on a machine that must not compile (issue #823).
//!
//! The operator's laptop is deliberately power-capped and is the machine they are working on, so
//! a compile pins it and a `cargo test` run "just to be sure" costs minutes of their session. The
//! rule already lived in three places and all three failed: the supervisor's `no-local-build.sh`
//! hook (sees only the tools that pass through it), the lane briefs (prose), and the lead's own
//! prompt (prose a model can be talked past). On 2026-12-06 a lead that *stated* the rule spawned
//! a background sub-agent which ran `cargo test` on the laptop twice; the correction reached the
//! lead's queue and never the running child.
//!
//! Prompt-level rules get talked past, so this is a refusal at the **permission seam** — the one
//! door every `Bash` call comes through, the lead's and every sub-agent's alike, and the same door
//! the sibling floors ([`crate::CredentialStoreEngine`], [`crate::ReadOnlyBashEngine`]) already
//! stand in. Model judges, code enforces.
//!
//! ## Position: outermost
//!
//! A build is refused because of the **machine**, not because of the session's policy, so this
//! decorator is wired ABOVE the mode engine and above the other floors: no mode — least of all
//! `bypassPermissions` — may wave a build through. There is also no posture in which a build is
//! free, which is why it sits inside nothing, unlike the read-only fence.
//!
//! ## When it is armed
//!
//! Only when the session says so ([`LOCAL_BUILD_ENV`] = `remote`, or the settings key
//! `policy.local_build`). An untuned machine constructs the decorator and changes nothing, byte
//! for byte: a machine that never opted in must not start refusing builds.
//!
//! ## What is refused
//!
//! Every invocation that compiles, formats or runs a test binary:
//!
//! - `cargo <anything>` **except** the read-only subcommands in [`READ_ONLY_CARGO`] — inverted, so
//!   `cargo nextest` is closed before anyone remembers it (#412's lesson, in code);
//! - `rustc`, `rustfmt`, `rustdoc`, the C/C++ compilers and linkers, `cmake`, `tsc`, `pytest`,
//!   `make` (but not `make -n` / `-q`, which only walk the graph);
//! - `docker`/`podman` `build` / `buildx` / `image` and `compose build`;
//! - `go build|test|vet|run|install|generate`;
//! - `npm`/`pnpm`/`yarn`/`bun` `test`, and `run <build-ish script>`.
//!
//! The command is split on `&&`, `||`, `;`, `|`, `&`, parentheses and newlines and judged per
//! command; a build anywhere in the line refuses the WHOLE call, because letting
//! `cargo tree && cargo test` through would run the compile anyway. Wrappers (`sudo`, `env`,
//! `time`, …), their own operands (`timeout 60 make`) and `NAME=value` prefixes are skipped, a
//! loop body is judged by the command under its keyword (`do gcc -c $f`), a heredoc **body** is
//! data rather than commands (the #481 lesson: a commit message that merely says `cargo test` must
//! not be refused), a path-qualified program names the same tool, and a shell wrapper
//! (`sh -c '…'`) is unwrapped and judged recursively.
//!
//! ## What is named instead (the point of the floor)
//!
//! A refusal that only says "no" teaches the model to retry; a refusal that names the route
//! changes the route. Every refusal names the fleet's remote path for this repository — the
//! `jetson-check.sh` / `jetson-fmt.sh` wrappers, which sync the worktree to the Jetson and run
//! there — plus the runner that tests the branch, and the escape marker.
//!
//! ## Declared limits
//!
//! Like the sibling floors this is a **best-effort syntactic** guard, not a shell parser: a build
//! hidden behind a script of its own (`./ops/build.sh`), an alias, or a variable-assembled command
//! word is not seen. A heredoc terminator is matched on the whole command segment, so a `<<EOF`
//! whose body itself splits on `;` can over-skip — which errs permissive, and permissive is the
//! direction that costs a compile rather than blocking a legitimate call. It is a floor over the
//! common mistake, not a kernel boundary.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// The switch that forbids local builds. Only the exact value `remote` arms the floor; absent,
/// empty or malformed keeps the pre-#823 behaviour.
pub const LOCAL_BUILD_ENV: &str = "JACK_LOCAL_BUILD";

/// [`LOCAL_BUILD_ENV`] as the one-element key chain every Jack knob is read through, so a launch
/// site passes it to `env_first_set` exactly as it passes the boolean twin
/// (`jack_config::NO_LOCAL_BUILD_KEYS`) and the name is not hard-coded in a second place.
pub const LOCAL_BUILD_ENV_KEYS: &[&str] = &[LOCAL_BUILD_ENV];

/// The escape marker that runs a refused command anyway — the same idiom, and the same
/// greppability in the transcript, as [`crate::ALLOW_SHELL_MARKER`]. One genuine need (a bisect, a
/// single crate's error text) gets through without disarming the floor for the session.
pub const ALLOW_LOCAL_BUILD_MARKER: &str = "# jack:allow-local-build";

/// The stable rule id that prefixes every refusal, so a lane can tell this floor apart from a
/// mode/rule denial and knows which rule fired.
pub const LOCAL_BUILD_DENIAL_PREFIX: &str = "local-build-guard";

/// Where the work belongs instead — named in every refusal.
///
/// These are the fleet's own remote path for this repository: the wrappers under `/tmp/jack-fleet`
/// used throughout `docs/provenance/`. Each copies the worktree to `jetson-agx-orin` over SSH and
/// builds there on an NVMe target directory, so nothing compiles on the laptop. A test run has no
/// wrapper — it goes through CI.
pub const LOCAL_BUILD_REMOTE_PATH: &str =
    "`bash /tmp/jack-fleet/jetson-check.sh` from the worktree (syncs the tree to jetson-agx-orin \
     and runs clippy `-D warnings` plus an `--all-features` check there, on an NVMe target), and \
     `bash /tmp/jack-fleet/jetson-fmt.sh` for formatting. For a test run, push the branch and let \
     the runner run `cargo test` in the pipeline — the artifact downloads from the job. Read-only \
     cargo (metadata / tree / locate-project / pkgid / search / --version) still runs here; it \
     never invokes rustc. For one genuine need, append `# jack:allow-local-build` to the command.";

/// The refusal text for a refused `hit` (the program and, when it has one, its subcommand).
#[must_use]
pub fn local_build_denial_reason(hit: &str) -> String {
    format!(
        "{LOCAL_BUILD_DENIAL_PREFIX}: `{hit}` is a LOCAL build, and local builds are forbidden \
         here (#823) — the operator's laptop is power-capped and they are working on it. Run it on \
         the remote instead: {LOCAL_BUILD_REMOTE_PATH}"
    )
}

/// Whether `JACK_LOCAL_BUILD` / `policy.local_build` says local builds are forbidden here.
///
/// Pure so the rule is testable without racing on process env. **Only `remote` forbids** — an
/// absent, empty or malformed value keeps the pre-#823 behaviour, and `local` is the explicit way
/// to say so.
#[must_use]
pub fn local_build_forbidden(value: Option<&str>) -> bool {
    value
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| v == "remote")
}

/// The programs that only PREFIX the real command: a wrapper is skipped and the word after it is
/// what decides (`sudo -u dev cargo build` is a `cargo build`).
const BUILD_WRAPPERS: &[&str] = &[
    "sudo", "env", "command", "time", "timeout", "nice", "nohup", "exec", "stdbuf", "builtin",
    "doas",
];

/// Wrappers that take an OPERAND of their own before the command (`timeout 60 cargo test`,
/// `nice 19 make`). The operand is a duration / a niceness, not the command; it is skipped by
/// [`is_duration`] rather than by position, so `nice cargo test` still sees `cargo`.
const WRAPPER_TAKES_OPERAND: &[&str] = &["timeout", "chrt", "ionice", "nice"];

/// Shell keywords that are not commands: a loop body arrives as its own segment
/// (`for f in src/*.c; do gcc -c $f; done` splits at the `;` into `for f in src/*.c`,
/// `do gcc -c $f`, `done`), so the keyword is dropped to put the command underneath into
/// command position. `time` is deliberately NOT here — it is a wrapper, so its own `-p` flag is
/// skipped with it.
const SHELL_KEYWORDS: &[&str] = &[
    "do", "then", "else", "elif", "if", "fi", "while", "until", "for", "case", "select", "done",
    "esac", "in", "{", "}", "!", "not",
];

/// Cargo subcommands that only READ: index metadata, the dependency graph, the manifest location,
/// the version. None of them invokes rustc, so none of them is a build. The list is INVERTED at
/// the call site — every other subcommand is refused — so `cargo nextest` is closed by default
/// instead of by having been remembered (#412's lesson, in code).
const READ_ONLY_CARGO: &[&str] = &[
    "metadata",
    "tree",
    "locate-project",
    "pkgid",
    "search",
    "version",
    "help",
    "info",
];

/// True when `word` is `NAME=value` — an environment assignment in front of the command.
fn is_env_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// The bare name of a program word — the last path component (`/usr/bin/cargo` is `cargo`, and
/// `./scripts/release.sh` is `release.sh`).
fn program_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether `word` is a wrapper's own operand — a `timeout` duration (`60`, `2m`, `1.5s`) or a
/// `nice` niceness (`19`, `-5`). Distinguishing it from the command is what keeps `nice 19 make`
/// a `make` while `nice cargo test` still sees `cargo`.
fn is_duration(word: &str) -> bool {
    let all_digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.');
    let body = word.strip_prefix('-').unwrap_or(word);
    all_digits(body)
        || body
            .strip_suffix(['s', 'm', 'h', 'd'])
            .is_some_and(all_digits)
}

/// Wrapper flags that consume the NEXT word as their value (`sudo -u dev …`, `env -u HOME …`).
/// Skipping only the flag would leave its value looking like the command, and `dev` is not a
/// program. Scoped to the wrappers that actually carry such flags — applying it to all of them
/// would eat the command after a valueless flag like `time -p cargo test`.
fn wrapper_flag_takes_value(flag: &str) -> bool {
    !flag.contains('=')
        && matches!(
            flag,
            "-u" | "-g" | "-C" | "-n" | "-p" | "-U" | "--user" | "--group" | "--chdir"
        )
}

/// The wrappers whose flags may carry a value word — see [`wrapper_flag_takes_value`].
const WRAPPER_HAS_VALUE_FLAGS: &[&str] = &["sudo", "doas", "env"];

/// Whether the invocation is a version/help query, which compiles nothing.
fn is_build_query(args: &[&str]) -> bool {
    args.iter().any(|a| {
        matches!(
            *a,
            "--version" | "-V" | "--help" | "-h" | "-dumpmachine" | "-print-search-dirs"
        )
    })
}

/// Global cargo flags that consume the NEXT word as their value. Skipping only the flag would
/// leave its value looking like the subcommand — `cargo --color always test` must still see
/// `test`, and must not see `always`.
fn cargo_flag_takes_value(flag: &str) -> bool {
    matches!(
        flag,
        "--manifest-path"
            | "--color"
            | "-Z"
            | "--config"
            | "-C"
            | "--target-dir"
            | "--message-format"
    )
}

/// The cargo subcommand a segment's arguments name, or `None` when the call is read-only.
///
/// The subcommand is returned by REFERENCE from `args`, so the lifetime named is the elements' —
/// `&[&str]` elides two (the slice's and the strings'), and the bare `&str` return would be
/// ambiguous between them.
fn cargo_subcommand<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut rest = args.iter().peekable();
    while let Some(word) = rest.peek() {
        let word = **word;
        if word.is_empty() || word.starts_with('+') {
            rest.next();
            continue;
        }
        if word.starts_with('-') {
            let takes_value = cargo_flag_takes_value(word);
            rest.next();
            if takes_value {
                rest.next();
            }
            continue;
        }
        return (!READ_ONLY_CARGO.contains(&word)).then_some(word);
    }
    None
}

/// The hit for one program, or `None` when that program does not build.
///
/// `Some(None)` means "this program builds, and it has no subcommand worth naming" (a compiler);
/// `Some(Some(sub))` names it (`cargo test`). The returned subcommand is borrowed from `args`
/// (only `cargo` has one worth naming), so `'a` is the ELEMENTS' lifetime, not the slice's.
fn local_build_in<'a>(program: &str, args: &[&'a str]) -> Option<Option<&'a str>> {
    if is_build_query(args) {
        return None;
    }
    let first = args.first().copied().unwrap_or_default();
    let bare = |sub: &'a str| Some(Some(sub));
    match program {
        "cargo" => cargo_subcommand(args).map(Some),
        // Compilers, formatters and doc drivers: any non-query invocation builds.
        "rustc" | "rustfmt" | "rustdoc" | "gcc" | "g++" | "cc" | "c++" | "clang" | "clang++"
        | "clang-cl" | "nasm" | "ld" | "ld.lld" | "ld.gold" | "lld" | "cmake" | "tsc"
        | "pytest" | "release.sh" => Some(None),
        // A bare `make` builds its default goal; any rehearsal flag only walks the graph.
        "make" | "gmake" => {
            let rehearsed = args.iter().any(|a| {
                matches!(
                    *a,
                    "-n" | "-q"
                        | "--dry-run"
                        | "--just-print"
                        | "--recon"
                        | "--question"
                        | "--version"
                )
            });
            (!rehearsed).then_some(None)
        }
        // `docker build`, `docker buildx build`, `docker compose build`.
        "docker" | "podman" => match (first, args.get(1).copied()) {
            ("build" | "buildx" | "image", _) => bare("build"),
            ("compose", Some("build")) => bare("compose build"),
            _ => None,
        },
        // Go: the six that compile, assemble or run a binary.
        "go" => match first {
            "build" | "test" | "vet" | "run" | "install" | "generate" => bare("build"),
            _ => None,
        },
        // Node package managers: a bare build-ish word (`pnpm build`, `yarn test`) and
        // `run <script>` naming one.
        "npm" | "pnpm" | "yarn" | "bun" => match first {
            "build" | "test" | "check" | "lint" | "typecheck" | "compile" | "t" => bare(first),
            "run" | "run-script" => args
                .get(1)
                .filter(|s| {
                    matches!(
                        **s,
                        "build" | "test" | "check" | "lint" | "typecheck" | "compile"
                    )
                })
                .map(|_| Some("run")),
            _ => None,
        },
        "python" | "python3" => {
            (first == "-m" && args.get(1) == Some(&"pytest")).then_some(Some("pytest"))
        }
        _ => None,
    }
}

/// The hit for one command segment (already split on separators), or `None`.
fn local_build_segment_hit(words: &[String]) -> Option<String> {
    let mut rest: &[String] = words;
    // Skip wrappers, their leading options, `NAME=value` assignments and shell keywords to reach
    // the program. A keyword is dropped one word at a time, so a loop header (`for f in src/*.c`)
    // resolves to its own leftover rather than to the keyword.
    loop {
        let first = rest.first()?;
        if is_env_assignment(first) {
            rest = &rest[1..];
            continue;
        }
        if SHELL_KEYWORDS.contains(&program_name(first)) {
            rest = &rest[1..];
            continue;
        }
        if BUILD_WRAPPERS.contains(&program_name(first)) {
            let name = program_name(first);
            let values = WRAPPER_HAS_VALUE_FLAGS.contains(&name);
            // Walk the wrapper's own flags, and the value of any flag that takes one
            // (`sudo -u dev cargo build` must reach `cargo`, not `dev`).
            let mut skip = 1;
            while let Some(word) = rest.get(skip) {
                if !word.starts_with('-') || is_duration(word) {
                    break;
                }
                let takes_value = values && wrapper_flag_takes_value(word);
                skip += 1;
                if takes_value {
                    skip += 1;
                }
            }
            // `timeout 60 make` / `nice 19 make`: the wrapper's own operand is a duration, not the
            // command. It is recognised by SHAPE rather than by position, because `nice make` and
            // `sudo make` carry no operand at all.
            if WRAPPER_TAKES_OPERAND.contains(&name)
                && rest.get(skip).is_some_and(|w| is_duration(w))
            {
                skip += 1;
            }
            rest = rest.get(skip..).unwrap_or_default();
            continue;
        }
        break;
    }
    let program = program_name(rest.first()?).to_string();
    let args: Vec<&str> = rest.iter().skip(1).map(String::as_str).collect();
    // A shell wrapper carries the real command as an argument; recurse into the inner line.
    if matches!(program.as_str(), "bash" | "sh" | "zsh" | "dash" | "ash") {
        // Everything AFTER the `-c` word is the command string, and it is re-parsed as its own
        // line. The splitter has already dropped the quoting, so a `desc`&&`desc` inner line
        // arrives whole here and its separators are still literal — re-splitting is correct,
        // because both halves really do run.
        let mut saw_c = false;
        let mut inner: Vec<String> = Vec::new();
        for arg in args {
            if !saw_c {
                // `-c`, `-lc`, `-ic`: the flag carrying the command string, and anything before it.
                if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c') {
                    saw_c = true;
                }
                continue;
            }
            inner.push((*arg).to_string());
        }
        if inner.is_empty() {
            return None;
        }
        return local_build_hit(&inner.join(" "));
    }
    local_build_in(&program, &args).map(|sub| match sub {
        Some(sub) => format!("{program} {sub}"),
        None => program,
    })
}

/// Split a command line into SEGMENTS (the parts that run as separate commands), each a list of
/// words: on `&&`, `||`, `;`, `|`, `&`, `(`, `)` and a real newline. Whitespace only ends a WORD,
/// never a segment — flushing on every space would deliver `cargo build` as two one-word segments
/// and no subcommand would ever be seen. Quoted text is carried through unsplit (and a newline
/// inside quotes is data, not a boundary), so `sh -c 'a && b'` keeps its inner line for
/// [`local_build_hit`] to recurse into.
fn local_build_segments(command: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                word.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            // A space ends the WORD only.
            ' ' | '\t' => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            // A separator ends the word AND the segment.
            ';' | '(' | ')' | '&' | '|' | '\n' | '\r' => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            _ => word.push(ch),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    if !words.is_empty() {
        out.push(words);
    }
    out
}

/// Judge a `Bash` command against the #823 deny set.
///
/// Returns the offending program (with its subcommand, e.g. `cargo test`) when the command
/// builds, `None` when it does not — or when it carries [`ALLOW_LOCAL_BUILD_MARKER`]. Pure: no
/// I/O and no environment, so a caller and a test both reason from the string alone.
#[must_use]
pub fn local_build_hit(command: &str) -> Option<String> {
    if command.contains(ALLOW_LOCAL_BUILD_MARKER) {
        return None;
    }
    let segments = local_build_segments(command);
    let mut index = 0;
    while index < segments.len() {
        if let Some(hit) = local_build_segment_hit(&segments[index]) {
            return Some(hit);
        }
        // A heredoc body is DATA, not commands (#481): without this, a multi-line commit message
        // that merely *describes* `cargo test` would be refused. Skip to the delimiter, and to the
        // end of the input when the delimiter never arrives (reading to an unterminated body is
        // the safe direction — the body runs nothing).
        if let Some(delimiter) = heredoc_delimiter(&segments[index]) {
            index += 1;
            while index < segments.len() {
                let is_end = segments[index].len() == 1 && segments[index][0] == delimiter;
                index += 1;
                if is_end {
                    break;
                }
            }
            continue;
        }
        index += 1;
    }
    None
}

/// The delimiter of a `<<` heredoc opened on this command segment, if it opens one.
fn heredoc_delimiter(segment: &[String]) -> Option<String> {
    segment.iter().find_map(|word| {
        let delimiter = word.strip_prefix("<<")?;
        // `<<<` is a here-STRING (the word itself is data): no body follows it.
        if delimiter.is_empty() || delimiter.starts_with('<') {
            return None;
        }
        // `<<-EOF` strips leading tabs in its terminator; either way the name is what ends it.
        Some(delimiter.strip_prefix('-').unwrap_or(delimiter).to_string())
    })
}

/// A [`PermissionEngine`] decorator that refuses a **local build** and defers every other
/// decision to the inner engine (issue #823).
///
/// Wrap the session's policy engine with this, outermost, so a `Bash` call that compiles is denied
/// before the tool runs — for the lead and, because a child inherits the lead's engine, for every
/// sub-agent too. `forbidden` false leaves the whole thing transparent.
pub struct LocalBuildEngine {
    inner: Arc<dyn PermissionEngine>,
    forbidden: bool,
}

impl LocalBuildEngine {
    /// Constrain `inner` so a local build is refused while `forbidden` is set.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>, forbidden: bool) -> Self {
        Self { inner, forbidden }
    }

    /// Whether the floor is armed — a diagnostic for tests and for the launch wiring.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.forbidden
    }
}

#[async_trait]
impl PermissionEngine for LocalBuildEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        if self.forbidden && request.tool == "Bash" {
            if let Some(command) = request.input.get("command").and_then(Value::as_str) {
                if let Some(hit) = local_build_hit(command) {
                    return Decision::Deny {
                        reason: local_build_denial_reason(&hit),
                    };
                }
            }
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        local_build_denial_reason, local_build_forbidden, local_build_hit, LocalBuildEngine,
        ALLOW_LOCAL_BUILD_MARKER, LOCAL_BUILD_DENIAL_PREFIX, LOCAL_BUILD_ENV, LOCAL_BUILD_ENV_KEYS,
        LOCAL_BUILD_REMOTE_PATH,
    };
    use crate::{
        Decision, PermissionContext, PermissionEngine, PermissionRequest, RulesEngine,
        WorkspaceTrust,
    };
    use serde_json::json;
    use std::sync::Arc;

    /// Every call the guard exists to catch (#823's deny set, verbatim).
    #[test]
    fn the_deny_set_is_caught() {
        for command in [
            "cargo build",
            "cargo test",
            "cargo test --tests",
            "cargo check -p jack-core",
            "cargo clippy -- -D warnings",
            "cargo nextest run",
            "docker build -t x .",
            "go build ./...",
            "go test ./crates/...",
            "npm test",
            "pnpm build",
            "yarn run build",
            "npm run typecheck",
            "tsc -p .",
            "make",
            "make -j4",
            "rustc --edition 2021 src/main.rs",
            "cmake -B build",
            "pytest -q",
        ] {
            assert!(
                local_build_hit(command).is_some(),
                "`{command}` must be refused as a local build"
            );
        }
    }

    /// The read-only half that must keep working — a guard that answered "no" to these would be
    /// routed around within a turn.
    #[test]
    fn the_read_only_half_is_not_caught() {
        for command in [
            "cargo metadata --format-version 1",
            "cargo tree -p jack-core",
            "cargo locate-project --message-format plain",
            "cargo pkgid jack-core",
            "cargo search serde",
            "cargo --version",
            "cargo +nightly tree",
            "cargo --color always tree",
            "make -n",
            "go env",
            "go fmt ./...",
            "rustc --version",
            "gcc --version",
            "git status",
            "grep -rn build src/",
            "ls crates",
        ] {
            assert_eq!(
                local_build_hit(command),
                None,
                "`{command}` must stay allowed under the floor"
            );
        }
    }

    /// The word boundary is load-bearing: a bare `build` substring or an unbounded match would
    /// make `threads`, `building` and a `chromium` wrapper read as builds.
    #[test]
    fn matching_is_by_bare_word_not_substring() {
        assert_eq!(local_build_hit("echo build"), None);
        assert_eq!(local_build_hit("git log --grep threads"), None);
        assert_eq!(local_build_hit("cargo tree"), None);
        // A path-qualified program still names the same tool.
        assert!(local_build_hit("/usr/bin/cargo test").is_some());
        assert!(local_build_hit("./scripts/release.sh all").is_some());
    }

    /// A compound line is judged per command, and a build anywhere in it refuses the WHOLE call:
    /// letting `cargo test && git status` through would run the compile anyway.
    #[test]
    fn compound_lines_are_judged_per_command() {
        assert_eq!(local_build_hit("git status && cargo tree"), None);
        assert_eq!(
            local_build_hit("cargo tree && cargo test").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("cd crates/jack-core; cargo test -q").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("cargo fmt | tee /tmp/x").as_deref(),
            Some("cargo fmt")
        );
        assert!(local_build_hit("cargo metadata > /tmp/x && cat /tmp/x").is_none());
    }

    /// A shell wrapper carries the real command as an argument, so it must be unwrapped rather
    /// than read as a bare `bash`. Quoted inner lines keep their separators.
    #[test]
    fn a_shell_wrapper_is_unwrapped() {
        assert_eq!(
            local_build_hit("sh -c 'cargo test --tests'").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("bash -lc \"cargo build --release\"").as_deref(),
            Some("cargo build")
        );
        assert_eq!(local_build_hit("bash -c 'git status'"), None);
    }

    /// `sudo cargo test`, `env FOO=1 cargo test` and a bare assignment are all the same build.
    #[test]
    fn wrappers_and_assignments_are_skipped() {
        assert_eq!(
            local_build_hit("sudo cargo test").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("RUST_BACKTRACE=1 cargo test").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("env CARGO_TERM_COLOR=never cargo check").as_deref(),
            Some("cargo check")
        );
        assert_eq!(local_build_hit("time git status"), None);
    }

    /// A wrapper's own operand is a duration, not the command: `timeout 60 make` is a `make`, and
    /// reading the `60` as the program would let the build through (#425 ran this exact shape).
    #[test]
    fn a_wrapper_operand_is_not_read_as_the_command() {
        assert_eq!(local_build_hit("timeout 60 make").as_deref(), Some("make"));
        assert_eq!(
            local_build_hit("timeout 300 cargo test").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("nice 19 cargo build").as_deref(),
            Some("cargo build")
        );
        assert_eq!(local_build_hit("timeout 5 git status"), None);
    }

    /// A loop body arrives as its own segment and starts with a shell keyword, which must be
    /// dropped to put the command underneath into command position.
    #[test]
    fn loop_bodies_are_judged_by_the_command_under_the_keyword() {
        assert_eq!(
            local_build_hit("for f in src/*.c; do gcc -c $f -o /tmp/x; done").as_deref(),
            Some("gcc")
        );
        assert_eq!(
            local_build_hit("while read -r d; do make -C $d; done < dirs").as_deref(),
            Some("make")
        );
        // The keyword alone must not become a hit, or every `if`/`then` would deny.
        assert_eq!(local_build_hit("for f in a b; do echo $f; done"), None);
    }

    /// A heredoc body is DATA, not commands (#481): a commit message that merely *describes*
    /// `cargo test` must not be refused, but a build after the terminator still is.
    #[test]
    fn a_heredoc_body_is_not_read_as_commands() {
        let message =
            "git commit -F - <<'EOF'\nRelates to #460\n\ncargo test was never run here\nEOF";
        assert_eq!(local_build_hit(message), None);
        let after = "cat <<'EOF'\ncargo build\nEOF\ncargo test";
        assert_eq!(local_build_hit(after).as_deref(), Some("cargo test"));
        // An unterminated body runs nothing, so it must not deny either.
        assert_eq!(local_build_hit("cat <<EOF\ncargo test"), None);
        // `<<<` is a here-STRING: the word is data and there is no body to skip.
        assert_eq!(
            local_build_hit("cargo metadata <<< '{}' && git status"),
            None
        );
    }

    /// Global cargo flags consume their value, so `--color always` must not be read as the
    /// subcommand (`always` would look like a build).
    #[test]
    fn a_global_flag_value_is_not_mistaken_for_a_subcommand() {
        assert_eq!(
            local_build_hit("cargo --color always test").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            local_build_hit("cargo --manifest-path crates/jack-core/Cargo.toml test").as_deref(),
            Some("cargo test")
        );
    }

    /// The escape hatch: the marker anywhere in the line disarms the guard for that call only.
    #[test]
    fn the_allow_marker_lets_a_build_through() {
        assert_eq!(
            local_build_hit(&format!("cargo test {ALLOW_LOCAL_BUILD_MARKER}")),
            None
        );
        assert_eq!(
            local_build_hit(&format!("{ALLOW_LOCAL_BUILD_MARKER} cargo build")),
            None
        );
    }

    /// The switch: ONLY `remote` forbids. Unset, empty and malformed all keep the old behaviour,
    /// because a machine that never opted in must not start refusing builds.
    #[test]
    fn only_remote_forbids() {
        assert!(local_build_forbidden(Some("remote")));
        assert!(local_build_forbidden(Some("  REMOTE  ")));
        assert!(!local_build_forbidden(Some("local")));
        assert!(!local_build_forbidden(Some("")));
        assert!(!local_build_forbidden(Some("maybe")));
        assert!(!local_build_forbidden(None));
    }

    /// The key chain a launch site reads is the one name the constant states, so the resolver in
    /// `jack-cli` cannot drift from the switch string by hard-coding it a second time.
    #[test]
    fn the_key_chain_is_the_one_switch_name() {
        assert_eq!(LOCAL_BUILD_ENV_KEYS, &[LOCAL_BUILD_ENV]);
    }

    /// The refusal names the route, not just the rule. This is the floor's whole design: a model
    /// that is only told "no" retries; one told where the work belongs goes there.
    #[test]
    fn the_refusal_names_the_remote_path() {
        let reason = local_build_denial_reason("cargo test");
        assert!(reason.starts_with(LOCAL_BUILD_DENIAL_PREFIX), "{reason}");
        assert!(reason.contains("cargo test"), "{reason}");
        // The fleet's actual wrappers, named so the reader can run one.
        assert!(reason.contains("jetson-check.sh"), "{reason}");
        assert!(reason.contains("jetson-fmt.sh"), "{reason}");
        // …and the test route, which has no wrapper.
        assert!(reason.contains("pipeline"), "{reason}");
        assert!(reason.contains(LOCAL_BUILD_REMOTE_PATH), "{reason}");
    }

    fn bash(command: &str) -> PermissionRequest {
        PermissionRequest {
            call_id: "c".into(),
            tool: "Bash".into(),
            input: json!({ "command": command }),
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: std::path::PathBuf::from("/work/project"),
            trust: WorkspaceTrust::Trusted,
        }
    }

    /// The decorator refuses with the rule NAMED, and stays transparent when disarmed.
    #[tokio::test]
    async fn the_engine_refuses_with_the_rule_and_the_remote_path() {
        let inner: Arc<dyn PermissionEngine> = Arc::new(RulesEngine::allow_all());
        let armed = LocalBuildEngine::new(Arc::clone(&inner), true);
        let Decision::Deny { reason } = armed.evaluate(&bash("cargo test --tests"), &ctx()).await
        else {
            panic!("an armed floor must deny a build");
        };
        assert!(reason.contains(LOCAL_BUILD_DENIAL_PREFIX), "got {reason:?}");
        assert!(reason.contains("cargo test"), "got {reason:?}");
        assert!(reason.contains("jetson-check.sh"), "got {reason:?}");

        assert_eq!(
            armed.evaluate(&bash("git status"), &ctx()).await,
            Decision::Allow,
            "a non-build still falls through to the inner engine"
        );

        let disarmed = LocalBuildEngine::new(Arc::clone(&inner), false);
        assert_eq!(
            disarmed.evaluate(&bash("cargo test"), &ctx()).await,
            Decision::Allow,
            "a disarmed floor changes nothing"
        );
    }

    /// The floor sits ABOVE the mode: `bypassPermissions` still refuses a build, because the
    /// machine is power-capped whatever the session's policy says.
    #[tokio::test]
    async fn bypass_permissions_does_not_wave_a_build_through() {
        let inner: Arc<dyn PermissionEngine> = Arc::new(RulesEngine::allow_all());
        let armed = LocalBuildEngine::new(inner, true);
        assert!(matches!(
            armed.evaluate(&bash("cargo build"), &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    /// A `Read` carrying no `command` must not be mistaken for a build: the guard is `Bash`-only,
    /// and a `Bash` request with a non-string `command` defers rather than panics.
    #[tokio::test]
    async fn non_bash_and_malformed_requests_fall_through() {
        let inner: Arc<dyn PermissionEngine> = Arc::new(RulesEngine::allow_all());
        let armed = LocalBuildEngine::new(inner, true);
        assert_eq!(
            armed
                .evaluate(
                    &PermissionRequest {
                        call_id: "c".into(),
                        tool: "Read".into(),
                        input: json!({ "file_path": "cargo test" }),
                    },
                    &ctx(),
                )
                .await,
            Decision::Allow
        );
        assert_eq!(
            armed
                .evaluate(
                    &PermissionRequest {
                        call_id: "c".into(),
                        tool: "Bash".into(),
                        input: json!({ "command": 7 }),
                    },
                    &ctx(),
                )
                .await,
            Decision::Allow
        );
    }
}
