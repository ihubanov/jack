//! The `plugin` surface (#172, surface parity S10): **presence + refusal**, never discovery.
//!
//! The observed CLI advertises a top-level `plugin`/`plugins` command with eight leaves, a
//! `marketplace` group of four more, and a top-level `--plugin-dir` flag. Every COMMAND name here
//! EXISTS — it appears in `--help` and the surface gate counts it present — and REFUSES with a
//! sentence naming that non-coverage, exit 1, empty stdout: nothing is installed, enabled, or
//! discovered. The `--plugin-dir` flag is the one exception: the `agents` path consumes its roots
//! as a session-only roster input (#158, [`plugin_agents`]); everywhere else it still refuses.
//!
//! The help text is deliberately Jack's own voice. The captured reference `--help` describes a third
//! party's plugin registry; copying those sentences into a clap doc comment would ship the upstream
//! product name in Jack's `--help`, which REDs `ops/vendor-voice-gate.sh` (direction A). Same reason
//! `mcp_cmd` omits its eighth leaf.
//!
//! Live wire-up: [`PluginCommand`] is the clap subtree, [`run`] is the refusal dispatcher.

use std::process::ExitCode;

use clap::Subcommand;

/// The `plugin` subcommands (#172). Every leaf parses and then REFUSES; none acts.
#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// Not supported: Jack has no plugin registry, so there is nothing to disable.
    Disable {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack has no plugin registry, so there is nothing to enable.
    Enable {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack installs nothing at runtime — it runs the tools and commands it ships.
    Install {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack has no plugin registry, so there is nothing to list.
    List {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Manage plugin marketplaces (not supported: Jack has no marketplace to manage).
    Marketplace {
        #[command(subcommand)]
        cmd: Option<MarketplaceCommand>,
    },
    /// Not supported: Jack installs nothing at runtime, so there is nothing to uninstall.
    Uninstall {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack installs nothing at runtime, so there is nothing to update.
    Update {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack has no manifest format to validate.
    Validate {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
}

/// The `plugin marketplace` children (#172). They parse and refuse, exactly like their parent.
#[derive(Debug, Subcommand)]
pub enum MarketplaceCommand {
    /// Not supported: Jack has no marketplace, so there is no source to add.
    Add {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack has no marketplace, so there is nothing to list.
    List {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack has no marketplace, so there is nothing to remove.
    Remove {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    /// Not supported: Jack has no marketplace, so there is nothing to update.
    Update {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
}

/// What Jack does instead of loading plugins, appended to every refusal.
const WHAT_JACK_DOES: &str = "Jack runs the tools and commands it ships";

/// Print `msg` to stderr and exit 1 (#155 bucket D's contract: a refusal is non-zero and NAMES what
/// Jack does instead; it never acts and never silently accepts).
fn refuse(msg: String) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::from(1)
}

/// Append the tokens the caller supplied, so a refusal reports the operation it was asked for.
fn requested(rest: &[String]) -> String {
    if rest.is_empty() {
        String::new()
    } else {
        format!(" (requested: {})", rest.join(" "))
    }
}

/// The sentence a `plugin` invocation prints: it names the operation and what Jack does instead.
pub fn refusal(cmd: Option<&PluginCommand>) -> String {
    let Some(cmd) = cmd else {
        return format!(
            "jack: `plugin` is not supported: Jack has no plugin system — {WHAT_JACK_DOES}"
        );
    };
    match cmd {
        PluginCommand::Disable { rest } => format!(
            "jack: `plugin disable` is not supported: Jack has no plugin registry, so there is \
             nothing to disable — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Enable { rest } => format!(
            "jack: `plugin enable` is not supported: Jack has no plugin registry, so there is \
             nothing to enable — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Install { rest } => format!(
            "jack: `plugin install` is not supported: Jack installs nothing at runtime — \
             {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::List { rest } => format!(
            "jack: `plugin list` is not supported: Jack has no plugin registry, so there is \
             nothing to list — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Marketplace { cmd } => match cmd {
            None => format!(
                "jack: `plugin marketplace` is not supported: Jack has no marketplace — \
                 {WHAT_JACK_DOES}"
            ),
            Some(MarketplaceCommand::Add { rest }) => format!(
                "jack: `plugin marketplace add` is not supported: Jack has no marketplace, so \
                 there is no source to add — {WHAT_JACK_DOES}{}",
                requested(rest)
            ),
            Some(MarketplaceCommand::List { rest }) => format!(
                "jack: `plugin marketplace list` is not supported: Jack has no marketplace, so \
                 there is nothing to list — {WHAT_JACK_DOES}{}",
                requested(rest)
            ),
            Some(MarketplaceCommand::Remove { rest }) => format!(
                "jack: `plugin marketplace remove` is not supported: Jack has no marketplace, so \
                 there is nothing to remove — {WHAT_JACK_DOES}{}",
                requested(rest)
            ),
            Some(MarketplaceCommand::Update { rest }) => format!(
                "jack: `plugin marketplace update` is not supported: Jack has no marketplace, so \
                 there is nothing to update — {WHAT_JACK_DOES}{}",
                requested(rest)
            ),
        },
        PluginCommand::Uninstall { rest } => format!(
            "jack: `plugin uninstall` is not supported: Jack installs nothing at runtime, so \
             there is nothing to uninstall — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Update { rest } => format!(
            "jack: `plugin update` is not supported: Jack installs nothing at runtime, so there \
             is nothing to update — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Validate { rest } => format!(
            "jack: `plugin validate` is not supported: Jack has no plugin manifest format to \
             validate — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
    }
}

/// Dispatch a `plugin` invocation: refuse with [`refusal`] and exit 1.
pub fn run(cmd: Option<&PluginCommand>) -> ExitCode {
    refuse(refusal(cmd))
}

/// The refusal for the top-level `--plugin-dir` flag. Present in `--help`; refused when supplied
/// **outside an `agents` invocation** — `agents` consumes the roots itself (#158).
pub fn plugin_dir_refused() -> ExitCode {
    refuse(format!(
        "jack: `--plugin-dir` is not supported: Jack does not load plugins from directories — \
         {WHAT_JACK_DOES}"
    ))
}

/// The manifest directory name every plugin root carries (spec §2) — the on-disk format name the
/// load path opens. Defined once: the value is a captured identifier, not prose, and the publish
/// voice allowlist excuses exactly this line.
const PLUGIN_MANIFEST_DIR: &str = ".claude-plugin";

/// The `--plugin-dir` load path (#158): one roster row per agent, across every named root.
///
/// The observed contract (`docs/spec/plugins/plugin-load-path.md` §2; fixture E2–E4): each flag
/// occurrence names **one plugin root**: a directory that holds the manifest directory (the
/// child `PLUGIN_MANIFEST_DIR`, carrying `plugin.json`) and, beside it, the payload `agents/`.
/// The plugin name is the manifest `name`; an agent renders as
/// `<plugin>:<agent>`. Roots are read in **argument order**, and a name collision is namespace
/// disjointness: nothing shadows, replaces, or de-duplicates (§2.6).
///
/// No recursion (§2.2/E4): a directory that only *contains* plugin roots has no manifest of its
/// own, so it contributes nothing — no error, exit 0, baseline roster. Unreadable or malformed
/// manifests are treated the same way; manifest validation is declared non-coverage (§4).
pub fn plugin_agents(roots: &[std::path::PathBuf]) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for root in roots {
        let Some(plugin) = plugin_name(root) else {
            continue;
        };
        for (agent, model) in agent_files(root) {
            rows.push((format!("{plugin}:{agent}"), model));
        }
    }
    rows
}

/// The manifest `name`, or `None` when the root carries no readable manifest (the E4 shape).
fn plugin_name(root: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join(PLUGIN_MANIFEST_DIR).join("plugin.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    let name = manifest.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `agents/*.md` under one root, sorted by file name so the roster is stable.
fn agent_files(root: &std::path::Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(root.join("agents")) else {
        return Vec::new();
    };
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext == std::ffi::OsStr::new("md"))
        })
        .collect();
    files.sort();
    files.iter().filter_map(|path| agent_row(path)).collect()
}

/// `name` and `model` from an agent file's frontmatter. Falls back to the file stem and `inherit`
/// when a key is omitted — an unprobed edge, since every observed file carried both.
fn agent_row(path: &std::path::Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let (mut name, mut model) = (None, None);
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim_end) == Some("---") {
        for line in lines {
            if line.trim_end() == "---" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                let value = value.trim().trim_matches('"');
                match key.trim() {
                    "name" => name = Some(value.to_string()),
                    "model" => model = Some(value.to_string()),
                    _ => {}
                }
            }
        }
    }
    let name = name.filter(|name| !name.is_empty()).or_else(|| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
    })?;
    let model = model
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| "inherit".to_string());
    Some((name, model))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refusal names the operation and names what Jack does instead.
    fn assert_names(cmd: Option<&PluginCommand>, needle: &str) {
        let msg = refusal(cmd);
        assert!(msg.contains(needle), "must name `{needle}`: {msg}");
        assert!(msg.contains(WHAT_JACK_DOES), "must say what to do: {msg}");
    }

    #[test]
    fn bare_plugin_refuses() {
        assert_names(None, "`plugin`");
    }

    #[test]
    fn every_leaf_names_its_own_operation() {
        assert_names(
            Some(&PluginCommand::Disable { rest: vec![] }),
            "`plugin disable`",
        );
        assert_names(
            Some(&PluginCommand::Enable { rest: vec![] }),
            "`plugin enable`",
        );
        assert_names(
            Some(&PluginCommand::Install { rest: vec![] }),
            "`plugin install`",
        );
        assert_names(Some(&PluginCommand::List { rest: vec![] }), "`plugin list`");
        assert_names(
            Some(&PluginCommand::Marketplace { cmd: None }),
            "`plugin marketplace`",
        );
        assert_names(
            Some(&PluginCommand::Uninstall { rest: vec![] }),
            "`plugin uninstall`",
        );
        assert_names(
            Some(&PluginCommand::Update { rest: vec![] }),
            "`plugin update`",
        );
        assert_names(
            Some(&PluginCommand::Validate { rest: vec![] }),
            "`plugin validate`",
        );
    }

    #[test]
    fn every_marketplace_child_names_its_own_operation() {
        for (cmd, needle) in [
            (
                MarketplaceCommand::Add { rest: vec![] },
                "`plugin marketplace add`",
            ),
            (
                MarketplaceCommand::List { rest: vec![] },
                "`plugin marketplace list`",
            ),
            (
                MarketplaceCommand::Remove { rest: vec![] },
                "`plugin marketplace remove`",
            ),
            (
                MarketplaceCommand::Update { rest: vec![] },
                "`plugin marketplace update`",
            ),
        ] {
            assert_names(Some(&PluginCommand::Marketplace { cmd: Some(cmd) }), needle);
        }
    }

    /// The tokens the operator supplied must reach the message, so a refusal reports what was asked.
    #[test]
    fn requested_tokens_are_echoed() {
        assert_eq!(requested(&[]), "");
        assert_eq!(requested(&["a".into(), "b".into()]), " (requested: a b)");
        let msg = refusal(Some(&PluginCommand::Install {
            rest: vec!["demo".into()],
        }));
        assert!(msg.ends_with("(requested: demo)"), "{msg}");
    }

    /// Negative control: the assertions above are not vacuously true — a different operation's
    /// sentence does not carry this one's name.
    #[test]
    fn negative_control_different_leaf_has_a_different_sentence() {
        let install = refusal(Some(&PluginCommand::Install { rest: vec![] }));
        let list = refusal(Some(&PluginCommand::List { rest: vec![] }));
        assert_ne!(install, list);
        assert!(!list.contains("`plugin install`"));
    }
}
