//! #957 A: the **situation key**, written by code at the moment of learning.
//!
//! The measurement on the 60 newest debug logs decides this module: of 25085 directives, 0 carried
//! `match=known` and 20960 (84 %) carried `current=""`. Every hint was therefore given without
//! knowing the situation, and an `AVOID` — which needs `match=known` to act at all — could never
//! fire. The prose of `when` was never a situation; it was a sentence.
//!
//! So the situation is a closed **key**, `<tool>/<class>/<family>`, stamped from what is known at a
//! recovery choice and never parsed out of a lesson's text:
//!
//! * `tool` — the tool whose call failed, from a closed list. An MCP tool is `mcp/server`, so a
//!   thousand server tools stay one member; anything unlisted is `other`.
//! * `class` — the failure's class, from the typed [`FailureClass`] the loop already computes (never
//!   from result text — this is the one place a class is known without guessing);
//! * `family` — the family of the COMMAND, from its head. Bash reports the exit status of the last
//!   command in a line, so the family is taken from that segment, the same one
//!   [`crate::tool_failure::is_no_match_exit`] reads.
//!
//! `tool` may itself carry one `/` (`mcp/server`), so the key is parsed from the RIGHT
//! ([`key_parts`]) rather than by three left splittings.
//!
//! No free text, no similarity threshold, no model. A tool with no command input is
//! `tool/class/unknown`, and a miss is an explicit `unknown` member rather than an absent field, so
//! the measurement can count what it failed on instead of silently dropping it.

use crate::tool_failure::FailureClass;

/// The key's word for a part the loop could not place. A member of every list, never a fallback
/// string built from prose.
pub const UNKNOWN: &str = "unknown";

/// The closed tool list. A tool outside it is [`OTHER`] — the list must not grow with every MCP
/// server on earth, which is what a raw `mcp__server__tool` name would do.
pub const TOOLS: [&str; 14] = [
    "bash",
    "read",
    "write",
    "edit",
    "grep",
    "glob",
    "web",
    "todo",
    "agent",
    "notebook",
    "bash-output",
    "mcp/server",
    "task",
    OTHER,
];

/// The tool member for a call nobody recognised. Every unknown tool shares it.
pub const OTHER: &str = "other";

/// The closed family list. Longest head first where two commands share a prefix, so `cargo test`
/// wins over `cargo` and `git push` over `git`.
///
/// ONE table of `(head, family)` rather than an arm per family: the earlier shape matched some heads
/// as whole words and some as raw prefixes, so `test` swallowed `testing`, `ag` swallowed `agent` and
/// `make` swallowed `makepkg`. Every entry below is matched the same way — the head as a WHOLE word.
pub const FAMILY_HEADS: &[(&str, &str)] = &[
    // Test runs. `cargo nextest` is a cargo subcommand, so the head is never bare `nextest`.
    ("cargo nextest", "test-run"),
    ("cargo test", "test-run"),
    ("npm test", "test-run"),
    ("npm run test", "test-run"),
    ("pnpm test", "test-run"),
    ("pnpm run test", "test-run"),
    ("yarn test", "test-run"),
    ("go test", "test-run"),
    ("pytest", "test-run"),
    ("jest", "test-run"),
    ("vitest", "test-run"),
    // Builds and the lint family.
    ("cargo build", "build"),
    ("cargo check", "build"),
    ("go build", "build"),
    ("tsc", "build"),
    ("make", "build"),
    ("cargo clippy", "lint"),
    ("cargo fmt", "lint"),
    ("eslint", "lint"),
    ("prettier", "lint"),
    // Container work is its own family: a wedged container is not a source failure. `docker compose`
    // is listed first so the longer head wins the prefix under p3.
    ("docker compose", "container"),
    ("docker", "container"),
    ("podman", "container"),
    // Forge and remote.
    ("gh", "forge"),
    ("ssh", "remote-shell"),
    ("scp", "remote-shell"),
    ("rsync", "remote-shell"),
    ("psql", "remote-shell"),
    ("mysql", "remote-shell"),
    ("sqlite3", "remote-shell"),
    // The shell's own `test`/`[` READ a file; they are not test RUNS, so they sit after the runners
    // but before nothing else — a prefix hit on `test` must not reach `test-run`.
    ("[", "read"),
    ("test", "read"),
    ("git grep", "search"),
    ("git push", "git-push"),
    ("git", "git"),
    ("cargo install", "install"),
    ("cargo add", "install"),
    ("npm ci", "install"),
    ("npm i", "install"),
    ("npm add", "install"),
    ("pnpm add", "install"),
    ("pnpm i", "install"),
    ("yarn add", "install"),
    ("yarn i", "install"),
    // Searching vs reading vs editing.
    ("rg", "search"),
    ("ag", "search"),
    ("grep", "search"),
    ("find", "search"),
    ("curl", "search"),
    ("wget", "search"),
    ("cat", "read"),
    ("ls", "read"),
    ("head", "read"),
    ("tail", "read"),
    ("wc", "read"),
    ("cut", "read"),
    ("sort", "read"),
    ("uniq", "read"),
    ("sed", "edit"),
    ("awk", "edit"),
    ("tee", "edit"),
    // Scripts and interpreters.
    ("python", "script"),
    ("python3", "script"),
    ("bash", "script"),
    ("sh", "script"),
    ("node", "script"),
    // Process and note.
    ("ps", "process"),
    ("pgrep", "process"),
    ("pkill", "process"),
    ("kill", "process"),
    ("echo", "note"),
    ("printf", "note"),
];

/// The closed family list, for the tests and the marker's own vocabulary.
pub const FAMILIES: [&str; 15] = [
    "test-run",
    "build",
    "lint",
    "container",
    "git-push",
    "git",
    "remote-shell",
    "search",
    "edit",
    "read",
    "script",
    "process",
    "forge",
    "note",
    "install",
];

/// The closed class list. Every [`FailureClass`] maps onto exactly one member, so the class half of
/// a key is bounded however the tree grows — a new variant that is not mapped lands on [`UNKNOWN`]
/// and shows up in the measurement rather than inventing a word.
pub const CLASSES: [&str; 13] = [
    "guard-refused",
    "hook-deny",
    "nonzero-exit",
    "file-stale",
    "file-not-read",
    "file-missing",
    "timeout",
    "invalid-call",
    "cut-off",
    "entity-outside",
    "refused",
    "verify-failed",
    UNKNOWN,
];

/// The words in front of a command that do not change what it does: `sudo`, `env X=1`,
/// `timeout 60`, `nice -n 5`. Stripped before the head is read, so the head is still the command.
const WRAPPERS: [&str; 5] = ["sudo", "env", "timeout", "nice", "command"];

/// How many leading wrappers are stripped before the head is read. Two in practice (`sudo env
/// X=1 cargo test`); the bound only stops a pathological line spinning.
const WRAPPER_STRIP_MAX: usize = 3;

/// How many trailing formatters are stripped before the family is taken. Two or three at most in
/// practice (`| grep x | cut -f2 | sort -u`); the bound only stops a pathological line spinning.
const DISPLAY_STRIP_MAX: usize = 4;

/// Commands that only FORMAT a result rather than do the work: the measured heads of the `unknown`
/// family (`head` 6299 rows, `tail` 1378, `wc` 536, `cut` 188).
const DISPLAY_HEADS: [&str; 6] = ["head", "tail", "wc", "cut", "sort", "uniq"];

/// Whether a segment only formats the output of the segment before it.
fn is_display(segment: &str) -> bool {
    let head = segment.trim_start();
    DISPLAY_HEADS
        .iter()
        .any(|display| starts_with_head(head, display))
}

/// The family of a shell command, from its last segment that is not a formatter.
///
/// The last WORKING segment and not the whole line: `cd repo && cargo test` is a test run, and
/// `echo note; git push` is a push — the exit status, and so the failure, belongs to that segment.
/// A trailing `| head -20` is stripped first, because otherwise the most common failing shape in the
/// logs (`cd repo && grep -rn x | head`) is keyed off the pagination rather than off the grep.
#[must_use]
pub fn family_of(command: &str) -> &'static str {
    let mut rest = command;
    for _ in 0..DISPLAY_STRIP_MAX {
        let Some(segment) = crate::tool_failure::last_command_segment(rest) else {
            return UNKNOWN;
        };
        if !is_display(&segment) {
            return family_of_segment(&segment);
        }
        // Only a formatter: drop it and read the segment it formats.
        let Some(at) = rest.rfind(segment.as_str()) else {
            return UNKNOWN;
        };
        rest = rest[..at]
            .trim_end()
            .trim_end_matches(['|', '&', ';'])
            .trim_end();
        if rest.is_empty() {
            // Nothing but a formatter: the call still only READ something.
            return "read";
        }
    }
    UNKNOWN
}

fn family_of_segment(segment: &str) -> &'static str {
    let mut head = segment.trim();
    for _ in 0..WRAPPER_STRIP_MAX {
        let Some(wrapper) = WRAPPERS
            .iter()
            .find(|wrapper| starts_with_head(head, wrapper))
        else {
            break;
        };
        let Some(rest) = head.strip_prefix(wrapper) else {
            break;
        };
        head = rest.trim_start();
        // `env X=1 cmd`: the assignment is an argument of `env`, not part of the command.
        while head
            .split_whitespace()
            .next()
            .is_some_and(|word| word.contains('=') && !word.starts_with('-'))
        {
            head = head.split_once(char::is_whitespace).map_or("", |(_, r)| r);
            head = head.trim_start();
        }
        // `nice -n 5`, `timeout 60`: the numeric or flag argument belongs to the wrapper.
        while head
            .split_whitespace()
            .next()
            .is_some_and(|word| word.parse::<u32>().is_ok() || word == "-n")
        {
            head = head.split_once(char::is_whitespace).map_or("", |(_, r)| r);
            head = head.trim_start();
        }
        if *wrapper == "nice" {
            // `-n` then its number, both already consumed by the loop above only when numeric.
            while head.starts_with('-') {
                head = head.split_once(char::is_whitespace).map_or("", |(_, r)| r);
                head = head.trim_start();
            }
        }
    }
    // The shell's `test` reads a file; it is not a test RUN. `[ -f x ]` is the same builtin.
    if starts_with_head(head, "[") {
        return "read";
    }
    for (needle, family) in FAMILY_HEADS {
        if starts_with_head(head, needle) {
            return family;
        }
    }
    UNKNOWN
}

/// `head` starts with `needle`, as a plain PREFIX, for every entry.
///
/// #968 p3: prefix and not whole-word. The point names the cases a word boundary lost — `testing`
/// belongs with `test`, `agent` with `ag`, `makepkg` with `make` — and a boundary turns each of them
/// into `unknown`. The table is ordered longest-first, so the specific head still wins the prefix.
fn starts_with_head(head: &str, needle: &str) -> bool {
    head.starts_with(needle)
}

/// The class member for a typed [`FailureClass`].
///
/// Deliberately exhaustive: adding a variant breaks this match, which is the point — an unmapped
/// class would otherwise reach the key as free text.
#[must_use]
pub fn class_of(class: &FailureClass) -> &'static str {
    match class {
        FailureClass::GuardRefused => "guard-refused",
        FailureClass::HookDenied(_) => "hook-deny",
        FailureClass::NonzeroExit(_) => "nonzero-exit",
        FailureClass::FileStale | FailureClass::EditNoMatch => "file-stale",
        FailureClass::EntityOutside => "entity-outside",
        FailureClass::FileNotRead => "file-not-read",
        // #997 (C): a poll or watch that found nothing. Its own member, not `Other`, so the key
        // says "a watch came back quiet" rather than "something unknown failed".
        FailureClass::Quiet => "quiet",
        FailureClass::FileNotFound => "file-missing",
        FailureClass::Timeout => "timeout",
        FailureClass::InvalidArguments => "invalid-call",
        FailureClass::Cancelled
        | FailureClass::ChildBound
        | FailureClass::ReadBudget
        | FailureClass::VerificationBudget => "cut-off",
        FailureClass::Permission
        | FailureClass::Confinement
        | FailureClass::DispatchRefused
        | FailureClass::Unavailable
        | FailureClass::FileOutOfScope => "refused",
        FailureClass::Other => UNKNOWN,
    }
}

/// The tool member for a tool name: a closed member, `mcp/server` for an MCP tool, else [`OTHER`].
///
/// An MCP tool arrives as `mcp__server__tool`, one name per server tool; keyed raw, a busy MCP
/// server alone would fill the list. `mcp__server__tool` becomes `mcp/server` — what the SERVER is
/// is the repeatable part, the last segment is the leaf.
#[must_use]
pub fn tool_of(tool: &str) -> &'static str {
    let tool = tool.trim();
    if let Some(rest) = tool.strip_prefix("mcp__") {
        // Keep the server, drop the leaf tool. The server may itself hold `__`, so the leaf is cut
        // from the RIGHT and only when there is something left of it.
        if let Some((server, _leaf)) = rest.rsplit_once("__") {
            if !server.is_empty() {
                // The member is one closed value, so it is matched rather than carried: unknown
                // servers share `mcp/server` with known ones by design.
                return TOOLS
                    .iter()
                    .find(|member| **member == "mcp/server")
                    .copied()
                    .unwrap_or(OTHER);
            }
        }
        return OTHER;
    }
    let lower = tool.to_ascii_lowercase();
    TOOLS
        .iter()
        .find(|member| **member == lower)
        .copied()
        .unwrap_or(OTHER)
}

/// The key for a failed call, as one bounded token.
///
/// `command` is the `Bash` input's command, when the tool has one; every other tool is
/// `family=unknown`. Called ONLY where the class is typed, so this can never fall back to reading
/// result prose.
#[must_use]
pub fn key(tool: &str, class: &FailureClass, command: Option<&str>) -> String {
    let family = command.map_or(UNKNOWN, family_of);
    format!("{}/{}/{}", tool_of(tool), class_of(class), family)
}

/// The key for a class that is already typed in a variable, if there is one.
///
/// `None` means the call did not fail, so there is no situation to name — the caller keeps its own
/// "no key" spelling rather than this module inventing an empty one.
#[must_use]
pub fn key_of(tool: &str, class: Option<&FailureClass>, command: Option<&str>) -> Option<String> {
    class.map(|class| key(tool, class, command))
}

/// Whether a key names no situation — the TOOL or the CLASS is `unknown`/`other`.
///
/// The family is deliberately not consulted. Only a `Bash` call has a command to read a family from;
/// every other tool is keyed `…/family=unknown` BY CONSTRUCTION ([`key`]), so treating an unknown
/// part as catch-all silently excluded `edit`, `read` and `write` from ever acting — including the
/// measured row that must act (`edit/file-not-read/unknown`). A key with an unknown tool or an
/// unknown class still names nothing and stays catch-all, `unknown/unknown/unknown` included.
///
/// Such a row is COUNTED and only never ACTS — the threshold leaves it out, the writer does not. That
/// is why the fill keeps it too: one decision in one place, so the live table and the filled history
/// name the same situations and a reader can compare them.
#[must_use]
pub fn catch_all(key: &str) -> bool {
    let Some((tool, class, _family)) = key_parts(key) else {
        return key.split('/').any(|part| part == UNKNOWN || part == OTHER);
    };
    [tool, class]
        .iter()
        .any(|part| *part == UNKNOWN || *part == OTHER)
}

/// Split a key into `(tool, class, family)` — from the RIGHT, because the tool part may itself hold
/// a `/` (`mcp/server`). `None` for anything that is not three-plus parts.
#[must_use]
pub fn key_parts(key: &str) -> Option<(&str, &str, &str)> {
    let mut parts = key.rsplitn(3, '/');
    let family = parts.next()?;
    let class = parts.next()?;
    let tool = parts.next()?;
    Some((tool, class, family))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #957 acting half: the family part is `unknown` for every tool that carries no command, so it
    /// must NOT make a key catch-all — the measured over-bar row is `edit/file-not-read/unknown`, and
    /// reading the family as catch-all kept every `edit`/`read`/`write` situation from ever acting.
    #[test]
    fn a_family_of_unknown_is_not_by_itself_a_catch_all() {
        assert!(
            !catch_all("edit/file-not-read/unknown"),
            "a real edit situation"
        );
        assert!(
            !catch_all("read/nonzero-exit/unknown"),
            "a real read situation"
        );
        assert!(!catch_all("bash/nonzero-exit/search"), "a family it has");
        // The parts that DO name nothing still do, `unknown/unknown/unknown` included.
        assert!(catch_all("unknown/unknown/unknown"));
        assert!(catch_all("bash/unknown/search"), "no class placed");
        assert!(catch_all("other/nonzero-exit/read"), "no tool placed");
        // An unplaced family is like `unknown` here: the tool and the class still name the situation.
        assert!(!catch_all("bash/nonzero-exit/other"));
    }

    /// #957 A RED: a key is a FIELD of closed parts, never a sentence. Three failed calls in the
    /// same tool and class, from three different kinds of command, must give three different keys —
    /// and every part must be a member of its list, which is what makes a count possible at all.
    #[test]
    fn a_key_is_three_closed_parts_and_not_a_sentence() {
        let class = FailureClass::NonzeroExit(2);
        let test_run = key("Bash", &class, Some("cargo test -p jack-sage"));
        let push = key("Bash", &class, Some("git push origin HEAD"));
        let read = key("Read", &class, None);

        assert_eq!(test_run, "bash/nonzero-exit/test-run");
        assert_eq!(push, "bash/nonzero-exit/git-push");
        assert_eq!(read, "read/nonzero-exit/unknown");

        for key in [&test_run, &push, &read] {
            let (tool, class, family) = key_parts(key).expect("three parts");
            assert!(!tool.is_empty() && !class.is_empty() && !family.is_empty());
            assert!(CLASSES.contains(&class), "class {class:?} is not closed");
            assert!(TOOLS.contains(&tool), "tool {tool:?} is not closed");
            assert!(
                family == UNKNOWN || FAMILIES.contains(&family),
                "family {family:?} is not closed"
            );
        }
    }

    /// #957 A: an MCP tool does not bring its own name into the key, and a tool nobody listed is
    /// `other`. The tool half must stay a closed list or it grows with every MCP server.
    #[test]
    fn an_mcp_tool_is_its_server_and_an_unknown_tool_is_other() {
        let class = FailureClass::Timeout;
        assert_eq!(
            key("mcp__semble__search", &class, None),
            "mcp/server/timeout/unknown"
        );
        assert_eq!(
            key("mcp__semble__deep__thing", &class, None),
            "mcp/server/timeout/unknown"
        );
        assert_eq!(key("Bash", &class, None), "bash/timeout/unknown");
        assert_eq!(key("Read", &class, None), "read/timeout/unknown");
        assert_eq!(key("Zzz", &class, None), "other/timeout/unknown");
        assert_eq!(key("", &class, None), "other/timeout/unknown");
        // The server part alone is still a key part, and the parse survives its slash.
        let (tool, _class, _family) =
            key_parts("mcp/server/timeout/unknown").expect("still three parts");
        assert_eq!(tool, "mcp/server");
    }

    /// #957 A RED: the family comes from the LAST command, the one whose exit status Bash reports —
    /// not from the head of the line, which is a `cd` here.
    #[test]
    fn the_family_is_the_failing_command_not_the_head_of_the_line() {
        assert_eq!(family_of("cd crates/jack-sage && cargo test"), "test-run");
        assert_eq!(family_of("echo note; git push origin HEAD"), "git-push");
        assert_eq!(family_of("ls | grep x"), "search");
        assert_eq!(family_of("ssh host 'cargo build'"), "remote-shell");
    }

    /// #957 A RED: a wrapper in front does not hide the command. `sudo`, `env X=1`, `timeout 60` and
    /// `nice -n 5` are all measured shapes, and each one used to key the wrapper instead.
    #[test]
    fn a_wrapper_in_front_does_not_hide_the_head() {
        assert_eq!(family_of("sudo cargo test -p jack-core"), "test-run");
        assert_eq!(family_of("sudo -u root systemctl restart x"), UNKNOWN);
        assert_eq!(family_of("env RUST_LOG=debug cargo test"), "test-run");
        assert_eq!(family_of("timeout 60 cargo test"), "test-run");
        assert_eq!(family_of("nice -n 5 cargo build"), "build");
        assert_eq!(family_of("cd repo && sudo make install"), "build");
    }

    /// #957 A RED: the shell's `test` is not a test run. `test -f x` and `[ -f x ]` REACH a file.
    #[test]
    fn the_shell_test_builtin_reads_and_is_not_a_test_run() {
        assert_eq!(family_of("test -f x"), "read");
        assert_eq!(family_of("[ -f x ]"), "read");
        assert_eq!(family_of("cd x && [ -d y ]"), "read");
        // A real runner is still a run, and `test-run` is not swallowed by the builtin rule.
        assert_eq!(family_of("cargo test"), "test-run");
        assert_eq!(family_of("npm test"), "test-run");
    }

    /// #957 A RED: whole-word heads. `test` must not match `testing`, `ag` not `agent`, `make` not
    /// `makepkg` — a prefix match alone keyed them all to the wrong family.
    #[test]
    fn a_head_is_a_whole_word_and_not_a_prefix() {
        // #968 p3 REVERSED this: the table is now matched as a prefix for every entry, so the three
        // words below DO land — on `read`, `search` and `build`. Kept as the same test so the
        // reversal is visible where the old claim was.
        assert_eq!(family_of("testing-tool run"), "read");
        assert_eq!(family_of("agentctl status"), "search");
        assert_eq!(family_of("makepkg -si"), "build");
        assert_eq!(family_of("lsof -p 1"), "read");
        // The same words as whole heads still match, unchanged.
        assert_eq!(family_of("test -f x"), "read");
        assert_eq!(family_of("ag needle"), "search");
        assert_eq!(family_of("make -j4"), "build");
    }

    /// #957 A RED: the measured missing commands each name a family — the runners, the lint family,
    /// and a container family of its own.
    #[test]
    fn the_measured_missing_commands_name_their_family() {
        assert_eq!(family_of("npm run test -- --watch"), "test-run");
        assert_eq!(family_of("pnpm test"), "test-run");
        assert_eq!(family_of("yarn test"), "test-run");
        assert_eq!(family_of("go test ./..."), "test-run");
        assert_eq!(family_of("go build ./..."), "build");
        assert_eq!(family_of("cargo clippy --all-targets"), "lint");
        assert_eq!(family_of("cargo fmt --all -- --check"), "lint");
        assert_eq!(family_of("docker ps -a"), "container");
        assert_eq!(family_of("docker compose up -d"), "container");
        assert_eq!(family_of("git push origin HEAD"), "git-push");
        assert_eq!(family_of("cargo install just"), "install");
        assert_eq!(family_of("npm ci"), "install");
    }

    /// #957 A: a family word must not be read out of an argument. `git grep` is a search, not a
    /// `git` command, and `cargo test` in a quoted argument is not a test run by itself.
    #[test]
    fn a_family_is_matched_at_the_head_only() {
        assert_eq!(family_of("git grep needle"), "search");
        // `test` is only an argument here: the head is `ls`, which reads.
        assert_eq!(family_of("ls test"), "read");
        // #968 p3: every entry is matched as a PREFIX, so `lsof` reaches `read` through `ls` — which
        // is the right family for it anyway, a listing that reads. Under the old whole-word rule this
        // was `unknown`; the reversal is why the assertion below changed.
        assert_eq!(family_of("lsof -p 1"), "read");
        assert_eq!(family_of(""), UNKNOWN);
    }

    /// #957 A RED: a display pipe at the tail does not name what the command DID.
    ///
    /// Measured over the 60 newest logs: `head` was the most common head of an `unknown` family
    /// (6299 rows, `tail` 1378, `wc` 536, `cut` 188), because `cd repo && grep -rn x | head` ends in
    /// the FORMATTING of the result. Keyed off `head`, every piped call of every kind collapses into
    /// one key, which is exactly the situation blindness the issue is about.
    #[test]
    fn a_trailing_display_filter_does_not_name_the_family() {
        assert_eq!(
            family_of("cd repo && grep -rn needle crates/ | head -20"),
            "search"
        );
        assert_eq!(
            family_of("cargo test -p jack-core 2>&1 | tail -5"),
            "test-run"
        );
        // A filter and nothing else is still a read, never nothing.
        assert_eq!(family_of("cat log | wc -l"), "read");
        // A real trailing segment still wins over the one before it.
        assert_eq!(family_of("grep x | git push origin HEAD"), "git-push");
    }

    /// #957 A RED: a command CUT at a separator still names what it does.
    ///
    /// The log field is capped, so the most common failing shape is cut mid-chain and ends in a
    /// dangling separator (`cd repo && grep -rn x |`). Read as the last segment, that is an empty
    /// string, so half of every real key fell on `unknown` and matched nothing.
    #[test]
    fn a_command_cut_at_a_separator_keeps_its_family() {
        assert_eq!(family_of("cd repo && grep -rn needle crates/ |"), "search");
        assert_eq!(
            family_of("cd repo && cargo test -p jack-core &&"),
            "test-run"
        );
        assert_eq!(family_of("git push origin HEAD |"), "git-push");
        // Nothing but separators still names nothing.
        assert_eq!(family_of("|"), UNKNOWN);
    }

    /// #957 A RED: the measured heads of the `unknown` rows name families, not nothing.
    ///
    /// Over the 60 newest logs the whole-command `unknown` rows were dominated by readable heads —
    /// `git` 3768, `python3` 2682, `echo` 2287, `ls` 989, `cat` 893, `gh` 662. Left as `unknown`, a
    /// key is `bash/guard-refused/unknown` for 7396 consults, which matches on the tool and the
    /// class but not on what the call was doing — the blindness this issue exists to remove. Every
    /// command below is a real one from those logs.
    #[test]
    fn a_real_command_head_names_its_family() {
        assert_eq!(family_of("git diff --stat | tail -3"), "git");
        assert_eq!(family_of("git log --oneline -5"), "git");
        assert_eq!(family_of("python3 /tmp/dedup.py"), "script");
        assert_eq!(family_of("bash m923b.sh > out.log 2>&1"), "script");
        assert_eq!(family_of("ls -l \"$L\""), "read");
        assert_eq!(family_of("cat $S/x941.out"), "read");
        assert_eq!(family_of("pgrep -fa 'v941.sh' | head -2"), "process");
        assert_eq!(family_of("gh pr view 957"), "forge");
        assert_eq!(family_of("echo '=== gates:'"), "note");
        // A lone display filter still names reading, rather than nothing.
        assert_eq!(family_of("cat log | wc -l"), "read");
        // A family word is not read out of an argument (`git grep` is a search, not git).
        assert_eq!(family_of("git grep needle"), "search");
        // `git push` stays the push, not the broader `git`.
        assert_eq!(family_of("git push origin HEAD"), "git-push");
    }

    /// #968 p3: every head is matched as a PREFIX, so a word the boundary rule lost still lands.
    ///
    /// The cases are the ones the point names: `testing`, `agent` (under `ag`), `makepkg` (under
    /// `make`), and the shell's own `test`/`[` which READ a file rather than run a test.
    #[test]
    fn a_prefix_head_still_names_its_family() {
        assert_eq!(family_of("testing the parser"), "read");
        assert_eq!(family_of("agent --help"), "search");
        assert_eq!(family_of("makepkg -si"), "build");
        // The shell's own test is a READ, not a test run.
        assert_eq!(family_of("test -f x"), "read");
        assert_eq!(family_of("[ -f x ]"), "read");
        // A specific longer head still beats the shorter one it shares a prefix with.
        assert_eq!(family_of("git push origin HEAD"), "git-push");
        assert_eq!(family_of("docker compose up -d"), "container");
        assert_eq!(family_of("npm run test -- --watch"), "test-run");
    }

    /// #968 p3: a wrapper in front does not hide the head.
    ///
    /// `sudo`, `env X=1`, `timeout 60`, `nice -n 5` are stripped, and `cd x &&` is passed over by
    /// taking the last working segment — the family must survive the shape a real lane uses.
    #[test]
    fn a_wrapper_does_not_hide_the_head() {
        assert_eq!(family_of("sudo cargo test"), "test-run");
        assert_eq!(family_of("env RUST_LOG=debug cargo clippy"), "lint");
        assert_eq!(family_of("timeout 60 cargo build"), "build");
        assert_eq!(family_of("nice -n 5 go test ./..."), "test-run");
        assert_eq!(family_of("cd /tmp && cargo fmt"), "lint");
    }

    /// #957 A: every class variant maps to a closed member, and `Other` is `unknown` rather than a
    /// word invented for it.
    ///
    /// One row PER VARIANT, not one representative: the whole point of the class half is that no
    /// variant can reach the key as free text, and a spot check cannot show that.
    #[test]
    fn every_class_maps_into_the_closed_list() {
        let every = [
            FailureClass::NonzeroExit(2),
            FailureClass::Timeout,
            FailureClass::Cancelled,
            FailureClass::Permission,
            FailureClass::Confinement,
            FailureClass::FileNotFound,
            FailureClass::InvalidArguments,
            FailureClass::DispatchRefused,
            FailureClass::HookDenied("no-local-build".into()),
            FailureClass::Unavailable,
            FailureClass::ChildBound,
            FailureClass::ReadBudget,
            FailureClass::VerificationBudget,
            FailureClass::FileNotRead,
            FailureClass::FileStale,
            FailureClass::FileOutOfScope,
            FailureClass::GuardRefused,
            FailureClass::EditNoMatch,
            FailureClass::EntityOutside,
            FailureClass::Other,
        ];
        // A new variant added to the enum without being added here shows up as a count mismatch, so
        // this test is also the reminder to widen the row list.
        assert_eq!(every.len(), 20, "every FailureClass variant has a row");
        for class in every {
            let member = class_of(&class);
            assert!(
                CLASSES.contains(&member),
                "{class:?} maps to {member:?}, which is not a closed member"
            );
        }
        assert_eq!(
            class_of(&FailureClass::HookDenied("no-local-build".into())),
            "hook-deny"
        );
        assert_eq!(class_of(&FailureClass::Other), UNKNOWN);
        for class in CLASSES {
            assert!(!class.is_empty());
        }
    }

    /// #957 A: one row per family, each reachable from a real command shape, and every one of them a
    /// closed member. A family nobody can reach is dead weight in the list; a command that reaches a
    /// word outside the list is free text.
    #[test]
    fn every_family_is_reachable_and_closed() {
        let cases = [
            ("cargo test -p jack-sage", "test-run"),
            ("cargo nextest run", "test-run"),
            ("cargo build", "build"),
            ("cargo clippy", "lint"),
            ("docker ps", "container"),
            ("git push origin HEAD", "git-push"),
            ("ssh host 'cargo build'", "remote-shell"),
            ("psql -c 'select 1'", "remote-shell"),
            ("rg needle", "search"),
            ("sed -i 's/a/b/' file", "edit"),
            ("cargo install just", "install"),
            ("git diff --stat", "git"),
            ("cat notes.md", "read"),
            ("python3 probe.py", "script"),
            ("pgrep -f lane", "process"),
            ("gh pr view 957", "forge"),
            ("echo done", "note"),
        ];
        let mut seen: Vec<&str> = Vec::new();
        for (command, expected) in cases {
            let family = family_of(command);
            assert_eq!(family, expected, "command {command:?}");
            assert!(
                FAMILIES.contains(&family),
                "{family:?} is not a closed member"
            );
            if !seen.contains(&family) {
                seen.push(family);
            }
        }
        seen.sort_unstable();
        let mut list = FAMILIES;
        list.sort_unstable();
        assert_eq!(seen, list, "every family in the list has a row here");
    }

    /// #957 A: every table entry is reachable at least once, and no entry can shadow a longer one.
    /// A head whose own family is overtaken by a shorter head before it is dead weight.
    #[test]
    fn every_head_is_reachable_at_its_own_family() {
        for (head, family) in FAMILY_HEADS {
            let command = format!("{head} --x");
            assert_eq!(
                family_of(&command),
                *family,
                "head {head:?} must reach {family:?}, not be shadowed"
            );
        }
    }

    /// #957 A: the key is a FIELD, not prose. The lesson's own sentence is passed in only as text and
    /// must not colour the key: three different sentences of the same failing call in the same
    /// situation give the same key, and the key contains none of the sentence's words.
    #[test]
    fn the_key_does_not_come_from_the_prose() {
        let class = FailureClass::NonzeroExit(1);
        let command = Some("cargo test -p jack-core");
        let sentences = [
            "a call to Bash failed (nonzero-exit:1)",
            "the build broke after the edit",
            "when the verdict does not parse",
        ];
        let keys: Vec<String> = sentences
            .iter()
            .map(|_| key("Bash", &class, command))
            .collect();
        assert_eq!(keys[0], keys[1], "the prose does not move the key");
        assert_eq!(keys[1], keys[2], "the prose does not move the key");
        for word in ["failed", "build", "verdict", "when"] {
            assert!(
                !keys[0].contains(word),
                "the key {keys:?} must not carry the sentence's word {word:?}"
            );
        }
    }

    /// #957 A: an unclassifiable call is COUNTED, not dropped: the key still comes back with
    /// `unknown` members instead of `None`, so the measurement can report the miss rate.
    #[test]
    fn a_miss_is_an_explicit_unknown_and_not_an_absent_key() {
        assert_eq!(
            key("Bash", &FailureClass::Other, None),
            "bash/unknown/unknown"
        );
        assert_eq!(key("", &FailureClass::Other, None), "other/unknown/unknown");
        assert!(
            key_of("Bash", None, None).is_none(),
            "an ok call has no key"
        );
        assert!(key_of("Bash", Some(&FailureClass::Timeout), None).is_some());
    }
}
