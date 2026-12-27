//! A one-time, bounded inventory of the tools this environment actually has (#680 fix 2).
//!
//! The benchmark case (#680 note 35792) is a model calling `curl`, `python3` or `xxd` that this
//! image does not carry — 21 `exit 127` calls in 48 trials — and then retrying, because a bare
//! `Exit code 127` says *something failed* but not *what is absent*. Two halves answer that, behind
//! one switch (`jack_config::MISSING_TOOL_HINT_KEYS`, **off by default**):
//!
//! 1. `jack-tools::bash` names the missing tool on the call that failed, and
//! 2. this module tells the session **once**, at task start, which of a fixed list of commonly
//!    reached-for tools are present — so the model can pick a tool it has instead of discovering
//!    the absence one failed call at a time.
//!
//! ## Why a fixed list, and why one spawn
//!
//! The bound is the point. Enumerating `$PATH` would be a directory walk whose size the machine,
//! not Jack, decides — a container with a fat `PATH` would pay for it on every session start. A
//! fixed list makes the cost a constant: one shell, one pass, a capped number of `command -v`
//! probes, and a capped result. Nothing is probed that is not on the list.
//!
//! ## What this must never do
//!
//! - **Never fail the session.** A shell that is absent, a spawn that errors, or a probe that
//!   hangs to its timeout yields no line at all: the session starts exactly as it would have. This
//!   is an aid, so it is fail-soft in every direction.
//! - **Never run when the switch is off.** With the switch off this module is not called at all
//!   (`ensure_tool_inventory` returns immediately), so a default launch is byte-identical to the
//!   pre-#680 path: no spawn, no turn.
//! - **Never leak the environment.** Only the fixed list's own names and their presence are
//!   reported — never a path, never an env value, never a command's output.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use jack_provider::{ContentBlock, Message, Origin, Role};

/// The header line of the one-time tool inventory.
///
/// Also the resume guard: a transcript that already carries this line is never given a second
/// inventory, so `--continue` does not add another.
pub const TOOL_INVENTORY_HEADER: &str = "Tools available in this environment:";

/// The tools the inventory probes, in one fixed order.
///
/// Drawn from the #680 evidence (the calls that actually failed: `curl`, `python3`, `xxd`) plus
/// the ordinary POSIX/file utilities a task reaches for first. A tool not on this list is simply
/// not reported — the list is a bound, not a catalogue, and the per-call `exit 127` rendering is
/// what covers anything outside it.
pub const COMMON_TOOLS: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "env",
    "timeout",
    "xargs",
    "which",
    "command",
    // file / text
    "ls",
    "find",
    "grep",
    "sed",
    "awk",
    "head",
    "tail",
    "sort",
    "uniq",
    "tr",
    "cut",
    "wc",
    "tee",
    "cat",
    "cp",
    "mv",
    "rm",
    "mkdir",
    "chmod",
    "xxd",
    "od",
    "file",
    "tar",
    "gzip",
    "unzip",
    "diff",
    "patch",
    // network / transfer
    "curl",
    "wget",
    "ssh",
    "scp",
    "rsync",
    // languages / runtimes
    "python3",
    "python",
    "node",
    "deno",
    "bun",
    "go",
    "rustc",
    "cargo",
    "java",
    "ruby",
    "perl",
    "jq",
    "make",
    "gcc",
    "cc",
    "pkg-config",
    // version control / build
    "git",
    "gh",
    "docker",
    "podman",
    "kubectl",
];

/// The wall-clock bound on the whole probe. A single shell pass over a fixed list is milliseconds;
/// this only stops a wedged shell from delaying a session start.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether `message` already carries the tool inventory.
///
/// Used at session start so a resumed transcript is never given a second copy — the same guard
/// shape `is_agent_types_reminder` uses.
#[must_use]
pub fn is_tool_inventory(message: &Message) -> bool {
    message.is_meta
        && message.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.contains(TOOL_INVENTORY_HEADER),
            _ => false,
        })
}

/// The inventory as one meta message, or `None` when the probe produced nothing.
///
/// Meta, so the dynmem fold does not read it as the user's ask — it is harness context, exactly
/// like the agent-type reminder pushed beside it.
#[must_use]
pub fn inventory_message(tools: &Inventory) -> Option<Message> {
    let text = tools.render()?;
    Some(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
        origin: Origin::Harness,
    })
}

/// What the probe found: the present and the absent, each in the fixed list's own order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inventory {
    /// Tools on [`COMMON_TOOLS`] that resolved.
    pub present: Vec<String>,
    /// Tools on [`COMMON_TOOLS`] that did not.
    pub absent: Vec<String>,
}

impl Inventory {
    /// Parse one probe's stdout into an [`Inventory`].
    ///
    /// The probe prints one line per tool, `<name>\t<present|absent>`, in list order. A line that
    /// does not match that shape is ignored rather than guessed at, so a shell that printed
    /// something unexpected cannot turn into a false "available".
    #[must_use]
    pub fn parse(stdout: &str) -> Self {
        let mut out = Inventory::default();
        for line in stdout.lines() {
            let Some((name, verdict)) = line.split_once('\t') else {
                continue;
            };
            let name = name.trim();
            if !COMMON_TOOLS.contains(&name) {
                continue;
            }
            match verdict.trim() {
                "present" => out.present.push(name.to_string()),
                "absent" => out.absent.push(name.to_string()),
                _ => {}
            }
        }
        out
    }

    /// Whether the probe learned anything at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.present.is_empty() && self.absent.is_empty()
    }

    /// Render the inventory for the model, or `None` when nothing was learned.
    ///
    /// Two lines and a bound: what is here, and what is not. The absent list is the half that
    /// saves the retry — it is what the model cannot discover without spending a failed call.
    #[must_use]
    pub fn render(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut text = String::from(TOOL_INVENTORY_HEADER);
        if !self.present.is_empty() {
            text.push_str("\n- available: ");
            text.push_str(&self.present.join(", "));
        }
        if !self.absent.is_empty() {
            text.push_str("\n- not installed: ");
            text.push_str(&self.absent.join(", "));
            text.push_str(
                "\nCalling one of these will fail with \"<tool> is not installed in this \
                 environment\"; prefer an available tool.",
            );
        }
        Some(text)
    }
}

/// Probe this environment for the tools on [`COMMON_TOOLS`].
///
/// One shell, one pass, bounded by [`PROBE_TIMEOUT`]. **Fail-soft**: any error — no shell, a spawn
/// failure, a timeout, non-UTF-8 output — returns an empty [`Inventory`], and the caller then adds
/// no message at all.
#[must_use]
pub fn probe(cwd: &Path) -> Inventory {
    let script = probe_script();
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(&script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Inventory::default(),
    };

    // Bounded wait without a second dependency: poll, then kill and give up. The probe is a fixed
    // list of `command -v` calls, so reaching the bound at all means the machine is in trouble —
    // and an inventory that is late is worth less than a session that starts.
    let deadline = std::time::Instant::now() + PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Inventory::default();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return Inventory::default(),
        }
    };
    if !status.success() {
        return Inventory::default();
    }

    // The probe's output is bounded by the fixed list — two short lines per tool, far below the
    // pipe buffer — so reading after the exit cannot deadlock on a full pipe.
    let mut stdout = String::new();
    let Some(mut pipe) = child.stdout.take() else {
        return Inventory::default();
    };
    if std::io::Read::read_to_string(&mut pipe, &mut stdout).is_err() {
        return Inventory::default();
    }
    Inventory::parse(&stdout)
}

/// The probe script: one `command -v` per listed tool, in order.
///
/// Built from [`COMMON_TOOLS`] so the list is stated once. Names are plain identifiers, so they
/// need no quoting — and none is added, since a shell-quoting slip here would be a real injection
/// bug in a place that runs on every session start.
fn probe_script() -> String {
    let mut script = String::from("for t in");
    for tool in COMMON_TOOLS {
        script.push(' ');
        script.push_str(tool);
    }
    script.push_str(
        "; do if command -v \"$t\" >/dev/null 2>&1; then printf '%s\\tpresent\\n' \"$t\"; \
         else printf '%s\\tabsent\\n' \"$t\"; fi; done",
    );
    script
}

/// Push the tool inventory onto `history` unless the switch is off or it is already there.
///
/// Called once at session start by each driver (`-p`, held `stream-json`, interactive), beside
/// `ensure_agent_types_reminder`. With `JACK_MISSING_TOOL_HINT` unset this returns immediately —
/// no probe, no spawn, no message — so the default launch is byte-identical to the pre-#680 path.
pub fn ensure_tool_inventory(history: &mut Vec<Message>, cwd: &Path) {
    if !jack_config::missing_tool_hint_from_env() {
        return;
    }
    if history.iter().any(is_tool_inventory) {
        return;
    }
    if let Some(message) = inventory_message(&probe(cwd)) {
        history.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_present_and_absent_in_list_order() {
        let inv = Inventory::parse("git\tpresent\ncurl\tabsent\nls\tpresent\n");
        assert_eq!(inv.present, vec!["git".to_string(), "ls".to_string()]);
        assert_eq!(inv.absent, vec!["curl".to_string()]);
    }

    #[test]
    fn parse_ignores_names_outside_the_fixed_list() {
        // A shell printing something unexpected must not become a false "available" entry.
        let inv = Inventory::parse("not-a-real-tool\tpresent\ngit\tmaybe\n");
        assert!(inv.is_empty());
    }

    #[test]
    fn parse_ignores_lines_without_the_verdict_shape() {
        let inv = Inventory::parse("noise\ngit\tpresent\n");
        assert_eq!(inv.present, vec!["git".to_string()]);
    }

    #[test]
    fn render_is_bounded_and_names_the_absent_half() {
        let inv = Inventory {
            present: vec!["git".to_string()],
            absent: vec!["curl".to_string()],
        };
        let text = inv.render().expect("non-empty inventory renders");
        assert!(text.starts_with(TOOL_INVENTORY_HEADER));
        assert!(text.contains("git"));
        assert!(text.contains("curl"));
        assert!(text.contains("is not installed"));
    }

    #[test]
    fn empty_inventory_renders_nothing() {
        assert!(Inventory::default().render().is_none());
        assert!(inventory_message(&Inventory::default()).is_none());
    }

    #[test]
    fn probe_script_covers_the_whole_list_and_quotes_the_variable() {
        let script = probe_script();
        for tool in COMMON_TOOLS {
            assert!(script.contains(tool), "probe script must cover {tool}");
        }
        // the tool name reaches the shell through a quoted variable, never interpolated
        assert!(script.contains("command -v \"$t\""));
    }

    #[test]
    fn probe_reports_at_least_one_present_tool() {
        // `sh` ran this probe, so it exists by construction.
        let inv = probe(std::env::temp_dir().as_path());
        assert!(
            inv.present.iter().any(|t| t == "sh"),
            "the shell that ran the probe must report itself present: {inv:?}"
        );
    }

    #[test]
    fn is_tool_inventory_matches_only_the_meta_inventory_turn() {
        let inv = Inventory {
            present: vec!["git".to_string()],
            absent: vec![],
        };
        let message = inventory_message(&inv).expect("renders");
        assert!(is_tool_inventory(&message));

        let mut plain = message.clone();
        plain.is_meta = false;
        assert!(
            !is_tool_inventory(&plain),
            "a user turn is not the inventory"
        );
    }

    #[test]
    fn switch_off_adds_no_message() {
        // The switch is read from the process env; a test must not race on it, so this asserts the
        // guard's contract through the pure resolver the helper uses. #824 flipped the default to
        // ON, so unset/empty/garbage are the ON arm and only an explicit falsy value opts out.
        assert!(jack_config::missing_tool_hint_enabled(None));
        assert!(jack_config::missing_tool_hint_enabled(Some("")));
        assert!(jack_config::missing_tool_hint_enabled(Some("nonsense")));
        assert!(jack_config::missing_tool_hint_enabled(Some("on")));
        assert!(!jack_config::missing_tool_hint_enabled(Some("0")));
        assert!(!jack_config::missing_tool_hint_enabled(Some("off")));
    }
}
