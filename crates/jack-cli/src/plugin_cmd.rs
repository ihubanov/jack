//! The `plugin` surface (#172, surface parity S10): **presence + refusal**, never discovery.
//!
//! The reference CLI advertises a top-level `plugin`/`plugins` command with eight leaves, a
//! `marketplace` group of four more, and a top-level `--plugin-dir` flag. Jack loads no plugins: it
//! runs the tools and commands it ships. So every name here EXISTS — it appears in `--help` and the
//! surface gate counts it present — and every name REFUSES with a sentence naming that
//! non-coverage, exit 1, empty stdout. Nothing is accepted and silently ignored, and nothing here
//! discovers, installs, or enables a plugin.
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

/// The refusal for the top-level `--plugin-dir` flag. Present in `--help`; refused when supplied.
pub fn plugin_dir_refused() -> ExitCode {
    refuse(format!(
        "jack: `--plugin-dir` is not supported: Jack does not load plugins from directories — \
         {WHAT_JACK_DOES}"
    ))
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
