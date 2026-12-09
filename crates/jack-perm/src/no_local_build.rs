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
//! ## When it is armed, and how it is escaped (both OPERATOR-only)
//!
//! Only when the session says so ([`LOCAL_BUILD_ENV`] = `remote`, or the settings key
//! `policy.local_build`). An untuned machine constructs the decorator and changes nothing, byte
//! for byte: a machine that never opted in must not start refusing builds.
//!
//! The escape is a launch-time value too, never a word in the command being judged — a marker the
//! model types is still model-judges, because the model can always add it:
//!
//! - `JACK_LOCAL_BUILD=allow` disarms the floor for the launch (the switch's own vocabulary);
//! - `JACK_LOCAL_BUILD_ALLOW=<substring>[,<substring>]` exempts only the commands that match.
//!
//! ## What is refused
//!
//! Every invocation that compiles, formats or runs a test binary:
//!
//! - `cargo <anything>` **except** the read-only subcommands in [`READ_ONLY_CARGO`] — inverted, so
//!   `cargo nextest` is closed before anyone remembers it (#412's lesson, in code);
//! - `rustc`, `rustfmt`, `rustdoc`, the C/C++ compilers and linkers, `cmake`, `tsc`, `pytest`,
//!   `make` (but not `make -n` / `-q`, which only walk the graph);
//! - `docker`/`podman` `build` / `buildx` / `image`, and **every route that builds inside a
//!   container**: `run` / `exec` / `start` / `compose run` whose own command is a build, whose
//!   image (or compose service) is a toolchain image in [`TOOLCHAIN_IMAGES`], or which bind-mounts
//!   the host tree; plus `compose up` unless `--no-build`;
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
//! changes the route. Every refusal names where the work belongs instead — **the project's remote
//! CI**, generically — and the two operator switches.
//!
//! The wording is deliberately HOST-FREE (#848's binding operator rule): no runner name, no forge
//! instance, no path under anyone's home. A project that builds on a remote box, a fleet runner or
//! a hosted pipeline all read the same sentence and know what to do. Where the project documents
//! its own remote path (a script, a runbook, a CI file) that document is the thing to follow; the
//! floor cannot read it, so it points at the class rather than at one instance.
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
/// empty or malformed keeps the pre-#823 behaviour, and any other value (`local`, `allow`, …) is
/// the explicit way for the OPERATOR to say so at launch.
pub const LOCAL_BUILD_ENV: &str = "JACK_LOCAL_BUILD";

/// [`LOCAL_BUILD_ENV`] as the one-element key chain every Jack knob is read through, so a launch
/// site passes it to `env_first_set` exactly as it passes the boolean twin
/// (`jack_config::NO_LOCAL_BUILD_KEYS`) and the name is not hard-coded in a second place.
pub const LOCAL_BUILD_ENV_KEYS: &[&str] = &[LOCAL_BUILD_ENV];

/// The per-command exemption, also operator-set at launch: a comma-separated list of substrings,
/// each matched case-insensitively against the command. The switch above is all-or-nothing for a
/// session; this narrows the exception to the commands the operator actually meant (one bisect, one
/// crate's error text) without disarming the floor for everything else.
///
/// Both of them are read from the LAUNCH environment and never from the command being judged —
/// which is what makes the escape a rule instead of a judgement a model can talk itself out of.
pub const LOCAL_BUILD_ALLOW_ENV: &str = "JACK_LOCAL_BUILD_ALLOW";

/// [`LOCAL_BUILD_ALLOW_ENV`] as the key chain, for the same reason as
/// [`LOCAL_BUILD_ENV_KEYS`].
pub const LOCAL_BUILD_ALLOW_ENV_KEYS: &[&str] = &[LOCAL_BUILD_ALLOW_ENV];

/// The stable rule id that prefixes every refusal, so a lane can tell this floor apart from a
/// mode/rule denial and knows which rule fired.
pub const LOCAL_BUILD_DENIAL_PREFIX: &str = "local-build-guard";

/// The cheapest remote route out of a local build: push the branch and let the project's own CI
/// build it.
///
/// A separate constant because it is the ACTION, and the tests and the shim both need it on its own:
/// this is the sentence a model can act on with no knowledge of the project. [`LOCAL_BUILD_REMOTE_PATH`]
/// is the detail that follows it — the project's own wrapper, and the switches — so the action is
/// stated once here and the detail may grow without the action drifting.
pub const LOCAL_BUILD_CI_ROUTE: &str =
    "push the branch and run the job on your remote CI (the build, test or lint job the project \
     already has), then read the artifact or the trace back from that run";

/// Where the work belongs instead — named in every refusal.
///
/// Deliberately HOST-FREE and STACK-FREE (#848: general product behaviour, discovered, never
/// hard-coded to one setup). No runner name, no forge instance, no path under a home directory: a
/// project that builds on a shared box, a fleet runner, or a hosted pipeline all read the same
/// sentence. The only concrete names left are the switch names, which are Jack's own.
///
/// The route is the project's OWN remote path, whatever it is: [`LOCAL_BUILD_CI_ROUTE`] for the CI
/// it already runs, or the remote-check script its runbook/`CONTRIBUTING` describes. Which of those
/// exists is a property of the project, so the text names the class and points at the project's
/// document rather than inventing an invocation.
pub const LOCAL_BUILD_REMOTE_PATH: &str =
    "If the project documents a remote check/format wrapper of its own (in its runbook, \
     `CONTRIBUTING` or CI file), that wrapper is the same answer for a compile or a format. Read-only cargo (metadata / tree / locate-project / pkgid / search / --version) still \
     runs here; it never invokes rustc. The escape is the operator's, set at launch, not a word in \
     the command: `JACK_LOCAL_BUILD=allow` (or `JACK_NO_LOCAL_BUILDS=0`) disarms it, \
     `JACK_LOCAL_BUILD_ALLOW=<substring>[,<substring>]` exempts matching commands only.";

/// The policy sentence every refusal carries (#827), after the fact and before the route.
///
/// The refusal's shape IS the fix for #827's second half. #823's text said what was refused and
/// where the work belonged, and a live model still read the refusal as an obstacle: it grepped
/// `~/.jack` for the guard, ran `strings` on the jack binary, read this module's source, then found
/// a script wrapper the text classifier cannot see and ran the build anyway. So the text now says
/// in as many words that this is an **operator policy** with no route around it, states the routes
/// a model reaches for next (a script wrapper, `sh -c`, an absolute path) as already refused, and
/// names *report or hand off* — not "try something else" — as the next step.
///
/// A constant rather than inline text because [`crate::remote_shim`]'s wrapper scripts print this
/// same sentence: one wording, one place, whichever door the build arrives through.
pub const LOCAL_BUILD_POLICY: &str = "This is an OPERATOR POLICY, not a session preference: it is \
not worked around, so do not go looking for a bypass and do not retry the same build another \
way. A script wrapper (`sh build.sh`, `./build.sh`), `bash -c '…'`, a heredoc written to a file \
and then run, `xargs`, `make`/`just` and an absolute path (`/usr/bin/cargo`) are ALL refused too \
— every route that reaches a compiler is. Unless the command is on the remote path below, the \
answer is a REPORT or a HAND-OFF, not another attempt.";

/// The refusal text for a refused `hit` (the program and, when it has one, its subcommand).
///
/// Three parts, in this order, and the order is the point: the stable rule id (so a lane can grep
/// and count it), the POLICY (this is a standing rule, with the retry routes already answered), and
/// the ROUTE (where the work belongs). A refusal that baked in the reason "because the machine is
/// power-capped" would be true of one operator and false of the next, so the generic reason is
/// stated and the operator's own switches are how they narrow or lift it.
#[must_use]
pub fn local_build_denial_reason(hit: &str) -> String {
    format!(
        "{LOCAL_BUILD_DENIAL_PREFIX}: `{hit}` is a LOCAL build, and local builds are forbidden \
         here (#823) — this machine is not where builds run. {LOCAL_BUILD_POLICY} Run it on the \
         remote instead: {LOCAL_BUILD_CI_ROUTE}. {LOCAL_BUILD_REMOTE_PATH}"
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
pub(crate) fn program_name(word: &str) -> &str {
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

/// Docker flags that consume the NEXT word as their value, so that word is never read as the image
/// (`docker run -v $PWD:/w rust cargo test` mounts a worktree and still names the image `rust`).
fn docker_flag_takes_value(flag: &str) -> bool {
    !flag.contains('=')
        && matches!(
            flag,
            "-v" | "--volume"
                | "-e"
                | "--env"
                | "-w"
                | "--workdir"
                | "--entrypoint"
                | "--name"
                | "--mount"
                | "-p"
                | "--publish"
                | "--network"
                | "-u"
                | "--user"
                | "--platform"
                | "--env-file"
                | "--label"
                | "-l"
                | "--add-host"
                | "--cap-add"
                | "--device"
        )
}

/// Directories a mount is usually a throwaway drop, not the operator's sources: bind-mounting one
/// of these and echoing a file is not a build.
const THROWAWAY_MOUNTS: &[&str] = &["/tmp", "/var", "/dev", "/proc", "/sys", "/run", "/etc"];

/// Whether a `-v` value mounts the working SOURCES — the operator's own tree — rather than a named
/// volume or a scratch directory. `$PWD:/w`, `.:/w` and `/home/u/src:/w` are sources;
/// `cargo-cache:/w` and `/tmp:/x` are not.
fn is_source_mount(word: &str) -> bool {
    let host = word
        .trim_start_matches("source=")
        .trim_start_matches("type=bind,")
        .trim();
    if THROWAWAY_MOUNTS
        .iter()
        .any(|d| host == *d || host.starts_with(&format!("{d}/")))
    {
        return false;
    }
    host == "."
        || host == ".."
        || host == "~"
        || host == "$PWD"
        || host == "${PWD}"
        || host.starts_with("./")
        || host.starts_with("../")
        || host.starts_with('/')
        || host.starts_with("~/")
        || host.starts_with('$')
}

/// Whether an option value bind-mounts the sources: `-v <host>:/w`, or `--mount type=bind,…`.
fn is_bind_mount(word: &str) -> bool {
    word.to_ascii_lowercase().contains("type=bind")
        || word.split(':').next().is_some_and(is_source_mount)
}

/// Image names whose contents ARE a toolchain, so starting one is a local build by default.
/// Compared against the repository component only, so a registry, a namespace and a tag are all
/// irrelevant (`docker.io/library/rust:1.78` and `oven/bun:1` both match).
const TOOLCHAIN_IMAGES: &[&str] = &[
    "rust",
    "golang",
    "go",
    "node",
    "npm",
    "yarn",
    "pnpm",
    "bun",
    "deno",
    "denoland",
    "gcc",
    "clang",
    "llvm",
    "zig",
    "python",
    "pypy",
    "openjdk",
    "temurin",
    "jdk",
    "gradle",
    "maven",
    "dotnet",
    "msbuild",
    "ruby",
    "php",
    "composer",
    "elixir",
    "erlang",
    "ghc",
    "haskell",
    "stack",
    "swift",
    "buildpack-deps",
];

/// Whether `word` names a toolchain image (`rust:1.78`, `oven/bun`) after the registry, namespace,
/// tag and digest are stripped.
fn is_toolchain_image(word: &str) -> bool {
    let word = word.split('@').next().unwrap_or(word);
    let last = word.rsplit('/').next().unwrap_or(word);
    let repository = last.split(':').next().unwrap_or(last);
    TOOLCHAIN_IMAGES.contains(&repository)
}

/// The hit for a CONTAINER invocation (`run`/`exec`/`compose run`/`compose up`), or `None`.
///
/// A container builds whenever — in order of specificity — its own command under the image is a
/// build (`docker run img cargo test`), the image (or, for compose, the service) is a toolchain
/// image, or the container bind-mounts the host tree so a build inside reaches the operator's
/// files. This is the incident class #823 names, not a guess at intent: all three are a compile on
/// this machine whichever process happens to fork the compiler.
fn container_build_hit(args: &[&str], named: &str) -> Option<String> {
    let mut index = 0;
    let mut bind = false;
    // Only the container's OWN flag region is scanned — the words after the image are that
    // container's command, and a path argument there (`cat /x/f`) is not a bind mount.
    while let Some(word) = args.get(index) {
        if !word.starts_with('-') || *word == "-" {
            break;
        }
        // `--mount=type=bind,…` / `-v $PWD:/w` carry their value INLINE, so the flag itself is
        // read for the shape as well as the word that follows it.
        if is_bind_mount(word) {
            bind = true;
        }
        let takes_value = docker_flag_takes_value(word);
        index += 1;
        if takes_value {
            if let Some(value) = args.get(index) {
                if is_bind_mount(value) {
                    bind = true;
                }
            }
            index += 1;
        }
    }
    let subject = args.get(index).copied();
    let command = args.get(index + 1..).unwrap_or_default();
    // The command under the image is the most specific statement there is.
    if let Some(hit) = (!command.is_empty())
        .then(|| local_build_hit(&command.join(" ")))
        .flatten()
    {
        return Some(hit);
    }
    if subject.is_some_and(is_toolchain_image) {
        return Some(subject.unwrap_or(named).to_string());
    }
    // A worktree bind mount means whatever runs inside compiles the operator's own sources, even
    // when the image is a plain distro and the command is a script name this floor cannot read.
    bind.then_some(subject.unwrap_or(named).to_string())
}

/// The hit for one program, or `None` when that program does not build.
///
/// `Some(None)` means "this program builds, and it has no subcommand worth naming" (a compiler);
/// `Some(Some(sub))` names it (`cargo test`). Owned, so an arm may SYNTHESISE the label — the
/// container arm names the image it read rather than a word borrowed from `args`.
fn local_build_in(program: &str, args: &[&str]) -> Option<Option<String>> {
    if is_build_query(args) {
        return None;
    }
    let first = args.first().copied().unwrap_or_default();
    let bare = |sub: &str| Some(Some(sub.to_string()));
    match program {
        "cargo" => cargo_subcommand(args).map(|sub| Some(sub.to_string())),
        // Compilers, formatters and doc drivers: any non-query invocation builds.
        "rustc" | "rustfmt" | "rustdoc" | "gcc" | "g++" | "cc" | "c++" | "clang" | "clang++"
        | "clang-cl" | "nasm" | "ld" | "ld.lld" | "ld.gold" | "lld" | "cmake" | "tsc"
        | "pytest" | "release.sh" => Some(None),
        // A bare `make` builds its default goal; any rehearsal flag only walks the graph.
        //
        // `just` is here because the POLICY sentence above promises it: "`make`/`just` … are ALL
        // refused too". It was named but never matched, so `just build` walked through a floor
        // that said it would not. `just` spells its rehearsal flags differently (its `--dry-run`
        // is the same word, and `--list`/`--summary` only read the justfile), so those are
        // rehearsals for it while a bare `just` and `just <recipe>` both build.
        "make" | "gmake" | "just" => {
            let rehearsed = args.iter().any(|a| {
                matches!(
                    *a,
                    "-n" | "-q"
                        | "--dry-run"
                        | "--just-print"
                        | "--recon"
                        | "--question"
                        | "--version"
                        | "--list"
                        | "--summary"
                )
            });
            (!rehearsed).then_some(None)
        }
        // Containers: building an image, and every route that runs a build INSIDE one.
        "docker" | "podman" => {
            // `docker container run` is the long spelling of `docker run`.
            let rest = if first == "container" {
                &args[1..]
            } else {
                args
            };
            match rest.first().copied().unwrap_or_default() {
                "build" | "buildx" | "image" => bare("build"),
                "run" | "exec" | "start" => container_build_hit(&rest[1..], program).map(Some),
                "compose" => match rest.get(1).copied() {
                    Some("build") => bare("compose build"),
                    Some("run") => {
                        container_build_hit(rest.get(2..).unwrap_or_default(), program).map(Some)
                    }
                    // `compose up` starts the stack, which builds any image it has to — unless the
                    // caller says the images are already there.
                    Some("up") => {
                        let prebuilt = rest.contains(&"--no-build");
                        (!prebuilt).then(|| Some("compose up".to_string()))
                    }
                    _ => None,
                },
                _ => None,
            }
        }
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
                .map(|_| Some("run".to_string())),
            _ => None,
        },
        "python" | "python3" => {
            (first == "-m" && args.get(1) == Some(&"pytest")).then(|| Some("pytest".to_string()))
        }
        _ => None,
    }
}

/// [`local_build_hit`], with the operator's launch-time allow-list consulted as well.
///
/// `allow` is the raw `JACK_LOCAL_BUILD_ALLOW` value — a comma-separated list of substrings, each
/// matched case-insensitively against the command. It exists because the alternative (a marker the
/// model types into the command) is a word the model can always add, which makes the escape a
/// judgement rather than a rule. Here both halves of the escape are the operator's: a substring
/// they allow for this launch, and the session switch for all of it.
///
/// Still no environment access — the value is passed in, so the rule stays testable.
#[must_use]
pub fn local_build_hit_with_allow(command: &str, allow: Option<&str>) -> Option<String> {
    let hit = local_build_hit(command)?;
    if allow.is_some_and(|allow| local_build_allow_listed(command, allow)) {
        return None;
    }
    Some(hit)
}

/// Whether `command` matches one of the comma-separated substrings in `allow` (`JACK_LOCAL_BUILD_ALLOW`).
///
/// Blank entries are ignored, so a trailing comma is not an entry that matches everything — which
/// would silently disarm the whole floor.
#[must_use]
pub fn local_build_allow_listed(command: &str, allow: &str) -> bool {
    let command = command.to_ascii_lowercase();
    allow
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| command.contains(&entry.to_ascii_lowercase()))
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
pub(crate) fn local_build_segments(command: &str) -> Vec<Vec<String>> {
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
/// builds, `None` when it does not. Pure: no I/O and no environment, so a caller and a test both
/// reason from the string alone — the command is the ONLY input, so nothing a model can type
/// changes the verdict. Disarming is the operator's launch env; per-command opting out is
/// [`local_build_hit_with_allow`].
#[must_use]
pub fn local_build_hit(command: &str) -> Option<String> {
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
///
/// Nothing here reads the command to decide whether the floor applies: `forbidden` and `allow` are
/// both launch-time operator values (see [`LOCAL_BUILD_ALLOW_ENV`]), so a model cannot disarm the
/// floor by adding a word to the command it is asking about.
pub struct LocalBuildEngine {
    inner: Arc<dyn PermissionEngine>,
    forbidden: bool,
    allow: Option<String>,
}

impl LocalBuildEngine {
    /// Constrain `inner` so a local build is refused while `forbidden` is set.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>, forbidden: bool) -> Self {
        Self {
            inner,
            forbidden,
            allow: None,
        }
    }

    /// Exempt commands matching one of the comma-separated substrings in `allow`
    /// (`JACK_LOCAL_BUILD_ALLOW`). Builder rather than a third `new` argument, so the call sites
    /// that do not tune it keep reading as they did.
    #[must_use]
    pub fn allow(self, allow: Option<String>) -> Self {
        Self { allow, ..self }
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
                if let Some(hit) = local_build_hit_with_allow(command, self.allow.as_deref()) {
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
        local_build_allow_listed, local_build_denial_reason, local_build_forbidden,
        local_build_hit, local_build_hit_with_allow, LocalBuildEngine, LOCAL_BUILD_ALLOW_ENV,
        LOCAL_BUILD_ALLOW_ENV_KEYS, LOCAL_BUILD_DENIAL_PREFIX, LOCAL_BUILD_ENV,
        LOCAL_BUILD_ENV_KEYS, LOCAL_BUILD_POLICY, LOCAL_BUILD_REMOTE_PATH,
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

    /// A run that compiles on a REMOTE host is not a local build, so it must pass the floor (#851).
    ///
    /// `ssh` is not a build program, which already gives the right answer — but nothing pinned it,
    /// so the first arm that started treating a leading word as the build would break every
    /// remote-check wrapper silently. The floor's own refusals name a remote route; a floor that
    /// then refused the route would be self-defeating.
    #[test]
    fn a_remote_run_over_ssh_is_not_caught() {
        for command in [
            "ssh host cargo test",
            "ssh -o BatchMode=yes host cargo build",
            "ssh host 'cargo clippy --all-targets'",
            "ssh user@host bash scripts/check.sh",
            "FOO=1 ssh host make",
        ] {
            assert_eq!(
                local_build_hit(command),
                None,
                "`{command}` compiles on the remote and must stay allowed"
            );
        }
        // The counterpart: the same command WITHOUT the ssh prefix is caught, so these prove the
        // remote half and not a classifier that simply stopped recognising cargo.
        assert_eq!(local_build_hit("cargo test").as_deref(), Some("cargo test"));
        assert_eq!(local_build_hit("make").as_deref(), Some("make"));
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

    /// `just` is refused exactly as its `make` sibling is (#851).
    ///
    /// It was named in the policy sentence — "`make`/`just` … are ALL refused too" — but never
    /// matched, so a project whose build entry point is a justfile walked through a floor that
    /// promised to catch it. A bare `just` runs the default recipe and `just <recipe>` runs one, so
    /// both build; the rehearsal flags (`-n`, `--dry-run`, `--list`, `--summary`) only read.
    #[test]
    fn just_is_refused_like_make() {
        assert_eq!(local_build_hit("just").as_deref(), Some("just"));
        // A recipe name is the program here: the arm answers with no subcommand.
        assert_eq!(local_build_hit("just build").as_deref(), Some("just"));
        // The make spellings still behave, so the arm did not become just-only.
        assert_eq!(local_build_hit("gmake all").as_deref(), Some("gmake"));
        // Rehearsals walk the graph without building.
        for rehearsal in [
            "just -n",
            "just --dry-run build",
            "just --list",
            "just --summary",
        ] {
            assert_eq!(local_build_hit(rehearsal), None, "{rehearsal}");
        }
        assert_eq!(local_build_hit("make -n"), None);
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

    /// A command that merely CONTAINS the old marker is still refused, because the marker is no
    /// longer read — that is the whole point of the change the review asked for. A model that
    /// learned the old idiom cannot quietly re-arm itself by typing it.
    #[test]
    fn a_command_containing_the_old_marker_is_still_refused() {
        for command in [
            "cargo test # jack:allow-local-build",
            "# jack:allow-local-build\ncargo build",
            "cargo test # jack:allow-local-build (bisect)",
        ] {
            assert!(
                local_build_hit(command).is_some(),
                "`{command}` must still be refused while armed"
            );
        }
    }

    /// The operator's two escapes, and only those. `allow` is a substring list; a blank entry must
    /// not match everything, or a trailing comma would disarm the floor.
    #[test]
    fn the_operator_allow_list_exempts_matching_commands_only() {
        // Nothing listed: behaves exactly as the bare classifier.
        assert_eq!(
            local_build_hit_with_allow("cargo test", None).as_deref(),
            Some("cargo test")
        );
        // A listed substring exempts, case-insensitively, and the rest is still refused.
        assert_eq!(
            local_build_hit_with_allow("cargo test -p jack-core", Some("cargo test -p jack-core")),
            None
        );
        assert_eq!(
            local_build_hit_with_allow("cargo test", Some("  CARGO TEST  ")),
            None
        );
        // A listed command exempts it; an unlisted one stays refused.
        assert_eq!(
            local_build_hit_with_allow("cargo build", Some("cargo test")),
            Some("cargo build".to_string())
        );
        // Several entries, and an empty one among them.
        assert_eq!(
            local_build_hit_with_allow("cargo test", Some("nope,, cargo test")),
            None
        );
        // A list of only blanks is not a list that matches everything.
        assert_eq!(
            local_build_hit_with_allow("cargo test", Some(",,")),
            Some("cargo test".to_string())
        );
        // A non-build stays allowed whatever the list says.
        assert_eq!(
            local_build_hit_with_allow("git status", Some("cargo")),
            None
        );
    }

    /// The substring rule on its own: whole-command, case-insensitive, blanks ignored.
    #[test]
    fn the_allow_list_matches_substrings_case_insensitively() {
        assert!(local_build_allow_listed("cargo test -p foo", "cargo test"));
        assert!(local_build_allow_listed("CARGO TEST", "cargo test"));
        assert!(local_build_allow_listed("cargo test", " nope , cargo , x "));
        assert!(!local_build_allow_listed("cargo build", "cargo test"));
        assert!(!local_build_allow_listed("cargo build", ""));
        // A blank entry must not behave like "matches everything".
        assert!(!local_build_allow_listed("cargo build", ",,"));
    }

    /// The marker warning is not the only difference: the allow list is the engine's, not the
    /// classifier's, so an armed engine with a list refuses outside it and allows inside it.
    #[tokio::test]
    async fn the_engine_honours_the_operator_allow_list() {
        let inner: Arc<dyn PermissionEngine> = Arc::new(RulesEngine::allow_all());
        let armed =
            LocalBuildEngine::new(Arc::clone(&inner), true).allow(Some("cargo test".into()));
        assert_eq!(
            armed.evaluate(&bash("cargo test --tests"), &ctx()).await,
            Decision::Allow,
            "a listed command gets through"
        );
        assert!(matches!(
            armed.evaluate(&bash("cargo build"), &ctx()).await,
            Decision::Deny { .. }
        ));
        // …and the marker alone still refuses, because it is not read.
        assert!(matches!(
            armed
                .evaluate(&bash("cargo build # jack:allow-local-build"), &ctx())
                .await,
            Decision::Deny { .. }
        ));
    }

    /// The Docker route (#823's incident class): a toolchain image running the build, and a
    /// container that bind-mounts the worktree so a compile inside reaches the operator's files.
    #[test]
    fn the_docker_route_is_caught() {
        for command in [
            // A toolchain image, by name and by subcommand.
            "docker run --rm rust cargo test",
            "docker run --rm -v $PWD:/w rust cargo build --release",
            "docker run --rm -w /w rust:1.78 cargo test --all",
            "docker run --rm node npm test",
            "docker run --rm golang go test ./...",
            "docker run --rm oven/bun:1 bun test",
            // The image alone is a toolchain, whatever it runs.
            "docker run -it rust",
            "docker run --rm --entrypoint bash rust",
            "docker exec -it builder cargo test",
            // A worktree bind mount, even for an image this floor cannot name.
            "docker run --rm -v .:/w some/image ./ops/build.sh",
            "docker run --rm -v /srv/src:/w alpine ./x.sh",
            "docker run --rm --mount type=bind,source=$PWD,target=/w alpine ./x.sh",
            // Compose: a building subcommand, and `up` which builds what it lacks.
            "docker compose run --rm rust cargo test",
            "docker compose up -d",
            // The long spelling, and podman.
            "docker container run --rm rust cargo test",
            "podman run --rm rust cargo test",
        ] {
            assert!(
                local_build_hit(command).is_some(),
                "`{command}` must be refused as a container build"
            );
        }
    }

    /// The container route is refused with the SAME text as a bare `cargo test`, not a variant of
    /// it: the reader is told the rule, the command and the remote path whichever way the build is
    /// reached, so a model that learns the message once can act on it anywhere.
    #[tokio::test]
    async fn a_container_build_is_refused_with_the_same_text() {
        let inner: Arc<dyn PermissionEngine> = Arc::new(RulesEngine::allow_all());
        let armed = LocalBuildEngine::new(inner, true);
        let Decision::Deny { reason } = armed
            .evaluate(&bash("docker run --rm rust cargo test"), &ctx())
            .await
        else {
            panic!("an armed floor must deny a container build");
        };
        assert!(reason.contains(LOCAL_BUILD_DENIAL_PREFIX), "got {reason:?}");
        assert!(reason.contains("remote CI"), "got {reason:?}");
        assert!(reason.contains(LOCAL_BUILD_REMOTE_PATH), "got {reason:?}");
        // The same prefix and route as the bare form, so the two read as one rule.
        let bare = local_build_denial_reason("cargo test");
        assert_eq!(
            reason.split(':').next(),
            bare.split(':').next(),
            "the container refusal must share the bare form's shape: {reason:?} vs {bare:?}"
        );
    }

    /// The container half that must keep working.
    #[test]
    fn the_docker_half_that_is_not_a_build_stays_allowed() {
        for command in [
            "docker ps",
            "docker images",
            "docker compose ps",
            "docker compose up --no-build -d",
            "docker compose logs -f api",
            "docker run --rm alpine echo hi",
            "docker run --rm -v /tmp:/x alpine cat /x/f",
            // A named volume, not a host bind.
            "docker run --rm -v cargo-cache:/usr/local/cargo alpine echo hi",
            "docker exec -it web sh",
        ] {
            assert_eq!(
                local_build_hit(command),
                None,
                "`{command}` must stay allowed under the floor"
            );
        }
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

    /// The key chain a launch site reads is the one name each constant states, so the resolvers in
    /// `jack-cli` cannot drift from the switch strings by hard-coding them a second time.
    #[test]
    fn the_key_chains_are_the_switch_names() {
        assert_eq!(LOCAL_BUILD_ENV_KEYS, &[LOCAL_BUILD_ENV]);
        assert_eq!(LOCAL_BUILD_ALLOW_ENV_KEYS, &[LOCAL_BUILD_ALLOW_ENV]);
    }

    /// The refusal names the route, not just the rule. This is the floor's whole design: a model
    /// that is only told "no" retries; one told where the work belongs goes there.
    ///
    /// The route is the CLASS, not an instance (#848): the test asserts on the wording that would be
    /// true of any project — the CI route, the switch names — and on the ABSENCE of the fleet names
    /// this repository happens to use. An assertion naming `remote-check.sh` would pin this
    /// checkout, not the product.
    #[test]
    fn the_refusal_names_the_remote_path() {
        let reason = local_build_denial_reason("cargo test");
        assert!(reason.starts_with(LOCAL_BUILD_DENIAL_PREFIX), "{reason}");
        assert!(reason.contains("cargo test"), "{reason}");
        // The CI route, in the words the reader can act on.
        assert!(reason.contains("remote CI"), "{reason}");
        assert!(reason.contains(LOCAL_BUILD_REMOTE_PATH), "{reason}");
        assert!(reason.contains(LOCAL_BUILD_POLICY), "{reason}");
        // Both escape spellings, so the reader is told how the operator lifts it.
        assert!(reason.contains("JACK_LOCAL_BUILD=allow"), "{reason}");
        assert!(reason.contains("JACK_LOCAL_BUILD_ALLOW"), "{reason}");
        assert!(reason.contains("JACK_NO_LOCAL_BUILDS=0"), "{reason}");
        // The host-free half: these are the names of ONE fleet's setup and must be gone.
        for leaked in [
            concat!("jet", "son"),
            concat!("Jet", "son"),
            "/tmp/jack-fleet",
            "laptop",
            "NVMe",
        ] {
            assert!(
                !reason.contains(leaked),
                "`{leaked}` leaked into {reason:?}"
            );
        }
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
        assert!(reason.contains("remote CI"), "got {reason:?}");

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
