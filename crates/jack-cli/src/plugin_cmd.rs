//! The `plugin` surface (#172, surface parity S10): **presence + refusal**, never discovery.
//!
//! The observed CLI advertises a top-level `plugin`/`plugins` command with eight leaves, a
//! `marketplace` group of four more, and a top-level `--plugin-dir` flag. Every COMMAND name here
//! EXISTS — it appears in `--help` and the surface gate counts it present — and REFUSES with a
//! sentence naming that non-coverage, exit 1, empty stdout: nothing is installed, enabled, or
//! discovered. The `--plugin-dir` flag is the one exception: its roots are session-scoped load
//! inputs. The `agents` path consumes them for the roster (#158, [`plugin_agents`]), and a turn
//! consumes the root's other payload kinds (#282, [`plugin_payloads`]); every `plugin`/`plugin
//! marketplace` LEAF still refuses, and a supplied flag on any other top-level command still
//! refuses by name before that command acts.
//!
//! The help text is deliberately Jack's own voice. The pinned `--help` capture describes a third
//! party's plugin registry; copying those sentences into a clap doc comment would ship that
//! product's name in Jack's `--help`, which REDs `ops/vendor-voice-gate.sh` (direction A). Same
//! reason `mcp_cmd` omits its eighth leaf.
//!
//! Live wire-up: [`PluginCommand`] is the clap subtree, [`run`] is the refusal dispatcher.

use std::process::ExitCode;

use clap::Subcommand;

// The `plugin` subcommands (#172). Every leaf parses and then REFUSES; none acts.
#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    // #282: acts on the store — flips `enabled` on the pin, never removing it.
    /// Disable a plugin: it stays installed, but no later session loads it.
    Disable {
        /// Which store the plugin is pinned in: the user-wide one, or this project's.
        #[arg(long, value_name = "user|project", default_value = "user")]
        scope: String,
        /// The plugin's `<name>[@<source-id>]`.
        #[arg(value_name = "plugin")]
        rest: Vec<String>,
    },
    // #282: acts on the store — the explicit consent, without which the pin is inert bytes.
    /// Enable a plugin, so later sessions load it.
    Enable {
        /// Which store the plugin is pinned in: the user-wide one, or this project's.
        #[arg(long, value_name = "user|project", default_value = "user")]
        scope: String,
        /// The plugin's `<name>[@<source-id>]`.
        #[arg(value_name = "plugin")]
        rest: Vec<String>,
    },
    // #159/#160: this leaf ACTS — it writes a resolved payload into the config home and pins it.
    /// Install a plugin.
    Install {
        /// Which store to pin the plugin in: the user-wide one, or this project's.
        #[arg(long, value_name = "user|project", default_value = "user")]
        scope: String,
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // #160: there IS a registry to list. #736: it lists BOTH scopes by default, each row labelled.
    /// List plugins, both scopes unless `--scope` names one.
    List {
        /// Which store(s) to list: `user`, `project`, or `both` (the default, #736).
        #[arg(long, value_name = "user|project|both", default_value = "both")]
        scope: String,
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // Manage plugin marketplaces (not supported: Jack has no marketplace to manage).
    /// Manage plugin marketplaces (not supported).
    Marketplace {
        #[command(subcommand)]
        cmd: Option<MarketplaceCommand>,
    },
    // #160 §5: acts — removes every cached version, then the pin.
    /// Uninstall a plugin.
    Uninstall {
        /// Which store the plugin is pinned in: the user-wide one, or this project's.
        #[arg(long, value_name = "user|project", default_value = "user")]
        scope: String,
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // #160 §4: acts — moves a pin forwards, never backwards, never implicitly.
    /// Update a plugin.
    Update {
        /// Which store the plugin is pinned in: the user-wide one, or this project's.
        #[arg(long, value_name = "user|project", default_value = "user")]
        scope: String,
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // #301: ACTS — the pre-flight a finished plugin root is checked against.
    // #502: validation EXECUTES the root's hook scripts, so `--no-run` is the consent for a root the
    // operator has not read: it keeps every static check and skips only the sample execution.
    /// Validate a plugin root.
    Validate {
        /// Skip the sample hook run; keep every static check.
        #[arg(long = "no-run")]
        no_run: bool,
        /// The plugin root to check.
        #[arg(value_name = "dir")]
        rest: Vec<String>,
    },
}

// The `plugin marketplace` children (#172). They parse and refuse, exactly like their parent.
#[derive(Debug, Subcommand)]
pub enum MarketplaceCommand {
    // #159: Jack now HAS a marketplace, so this leaf acts. The one exception is a remote source,
    // which the store refuses by name rather than subscribing and failing on first read.
    /// Add a marketplace source.
    Add {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // #159: there ARE sources to list.
    /// List marketplace sources.
    List {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // #159: a source CAN be removed (refusing while an install depends on it).
    /// Remove a marketplace source.
    Remove {
        /// Accepted so the advertised grammar parses; the command refuses before using it.
        #[arg(value_name = "arguments", num_args = 0.., hide = true)]
        rest: Vec<String>,
    },
    // #159: a source CAN be re-read. (No-op today beyond reporting; a directory is read live.)
    /// Update a marketplace source.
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
        // #741: both ACT now. These arms are unreachable from `run`, kept only so the match stays
        // exhaustive; the sentence says what the store does rather than claiming non-coverage.
        PluginCommand::Disable { rest, .. } => format!(
            "jack: `plugin disable` acts on the plugin store; there is no plugin to disable — \
             {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Enable { rest, .. } => format!(
            "jack: `plugin enable` acts on the plugin store; there is no plugin to enable — \
             {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Install { rest, .. } => format!(
            "jack: `plugin install` is not supported: Jack installs nothing at runtime — \
             {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::List { rest, .. } => format!(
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
        PluginCommand::Uninstall { rest, .. } => format!(
            "jack: `plugin uninstall` is not supported: Jack installs nothing at runtime, so \
             there is nothing to uninstall — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Update { rest, .. } => format!(
            "jack: `plugin update` is not supported: Jack installs nothing at runtime, so there \
             is nothing to update — {WHAT_JACK_DOES}{}",
            requested(rest)
        ),
        PluginCommand::Validate { rest, .. } => format!(
            "jack: `plugin validate` names no root: expected `jack plugin validate <dir>` where \
             <dir> is a plugin root carrying `{dir}/{file}` — {WHAT_JACK_DOES}{}",
            requested(rest),
            dir = crate::plugin_ident::MANIFEST_DIR,
            file = crate::plugin_ident::PLUGIN_FILE,
        ),
    }
}

/// Dispatch a `plugin` invocation.
///
/// The store verbs ACT (#159/#160): `install`, `update`, `uninstall` and `list`, plus the four
/// `marketplace` children. #741 added `enable` and `disable`, which are the persisted consent that
/// gates whether a pin is a session root (`plugin-format-interop.md` §7: install is inert, enabling
/// is the explicit act). `validate` still **refuses by name** — there is no manifest-format
/// validator, and a refusal that says so is what keeps "this did something" distinguishable from
/// The store a `--scope` names (#282). `user` is the config home's plugin store — where `install`
/// writes and the default, so existing invocations keep meaning what they did. `project` is the
/// current tree's own `.jack/plugin` pin set, the closer scope under `dedupe_by_name`.
///
/// Anything else is refused by name rather than silently falling back: a typo'd scope that quietly
/// flipped the OTHER store would leave the operator sure they had changed the one they named.
fn scoped_store(scope: &str) -> Result<crate::plugin_install::Store, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("no current directory: {e}"))?;
    scoped_store_at(&cwd, scope)
}

/// The same scope resolution as [`scoped_store`], with the project directory passed in rather than
/// read from the process cwd.
///
/// The CLI resolves `project` from `std::env::current_dir()`; an in-session caller (the `/plugins`
/// command, #358) already holds the session's `cwd` and must target the SAME tree the toggle writes
/// into rather than whatever the process cwd happens to be. One rule, two entry points — the paths
/// cannot disagree.
pub(crate) fn scoped_store_at(
    cwd: &std::path::Path,
    scope: &str,
) -> Result<crate::plugin_install::Store, String> {
    match scope {
        "user" => Ok(crate::plugin_install::Store::at(&crate::config_home())),
        "project" => Ok(crate::plugin_install::Store::at(
            &cwd.join(jack_config::PROJECT_SETTINGS_DIR),
        )),
        other => Err(format!(
            "unknown scope `{other}`: pass --scope user or --scope project"
        )),
    }
}

/// `plugin enable|disable --scope <user|project> <name>[@<source-id>]` (#741, #282, #356).
///
/// User scope is the user-wide pin toggle, unchanged. Project scope first acts on the project
/// store's own pin when one exists (#282). When the plugin is NOT pinned in the project store but
/// resolves in the user store, the toggle routes to the project's `exclude-plugins` record
/// ([`crate::plugin_exclude`]): disable excludes the plugin in this project, enable either
/// positively enables a user-disabled plugin here (`+<name>`) or undoes a project exclusion. A
/// name that resolves in neither store keeps the existing store refusal wording.
fn toggle_plugin(scope: &str, rest: &[String], want: bool) -> Result<String, String> {
    let cwd = std::env::current_dir().map_err(|err| format!("no current directory: {err}"))?;
    toggle_plugin_in(&cwd, scope, rest, want)
}

/// The same toggle as [`toggle_plugin`], over an explicit project directory.
///
/// Both the `jack plugin enable|disable` verb and the in-session `/plugins enable|disable` command
/// (#358) come through here, so there is ONE routing rule: the user-wide pin for user scope, the
/// project store's own pin when it has one, and the project's `exclude-plugins` record otherwise.
pub(crate) fn toggle_plugin_in(
    cwd: &std::path::Path,
    scope: &str,
    rest: &[String],
    want: bool,
) -> Result<String, String> {
    let store = scoped_store_at(cwd, scope)?;
    let raw = one_argument(rest, "plugin")?;
    if scope != "project" {
        return if want {
            crate::plugin_install::enable(&store, &raw)
        } else {
            crate::plugin_install::disable(&store, &raw)
        };
    }
    let project_installed = store.installed()?;
    if resolve_entry(&project_installed, &raw)?.is_some() {
        // The plugin is pinned in this project: the existing #282 pin toggle owns it.
        return if want {
            crate::plugin_install::enable(&store, &raw)
        } else {
            crate::plugin_install::disable(&store, &raw)
        };
    }
    let cwd = cwd.to_path_buf();
    let user_store = crate::plugin_install::Store::at(&crate::config_home());
    let user_installed = user_store.installed()?;
    match resolve_entry(&user_installed, &raw)? {
        Some(entry) => {
            let name = entry.name.clone();
            let enabled_user_wide = entry.enabled;
            if want {
                if enabled_user_wide {
                    crate::plugin_exclude::set_excluded(&cwd, &name, false)?;
                    Ok(format!("enabled in this project: {name}"))
                } else {
                    crate::plugin_exclude::set_project_enabled(&cwd, &name, true)?;
                    Ok(format!(
                        "enabled in this project: {name} — its user-wide pin is disabled; it \
                         loads here only"
                    ))
                }
            } else {
                crate::plugin_exclude::set_excluded(&cwd, &name, true)?;
                Ok(format!(
                    "excluded in this project: {name} — no session here loads it"
                ))
            }
        }
        // In neither store: defer to the scoped store's own refusal so the wording is the one it
        // already had (naming `plugin list`), and nothing is written because nothing resolves.
        None => {
            if want {
                crate::plugin_install::enable(&store, &raw)
            } else {
                crate::plugin_install::disable(&store, &raw)
            }
        }
    }
}

/// Split `<name>[@<source-id>]` into its two halves (mirrors `plugin_install::parse_request`).
fn parse_reference(raw: &str) -> Result<(String, Option<String>), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("no plugin named".to_string());
    }
    match raw.split_once('@') {
        Some((name, source)) if name.is_empty() || source.is_empty() => Err(format!(
            "`{raw}` is not a plugin reference: expected `<name>` or `<name>@<source-id>`"
        )),
        Some((name, source)) => Ok((name.to_string(), Some(source.to_string()))),
        None => Ok((raw.to_string(), None)),
    }
}

/// Resolve `raw` to the one pin it names in `installed`, or `None` when no pin matches. An
/// ambiguous bare name is the same refusal `plugin_install::resolve_key` gives.
fn resolve_entry<'a>(
    installed: &'a std::collections::BTreeMap<String, crate::plugin_install::InstalledPlugin>,
    raw: &str,
) -> Result<Option<&'a crate::plugin_install::InstalledPlugin>, String> {
    let (name, source) = parse_reference(raw)?;
    if let Some(source) = source {
        return Ok(installed.get(&format!("{name}@{source}")));
    }
    let prefix = format!("{name}@");
    let matches: Vec<&String> = installed
        .keys()
        .filter(|key| key.starts_with(&prefix))
        .collect();
    match matches.len() {
        0 => Ok(None),
        1 => Ok(installed.get(matches[0])),
        _ => Err(format!(
            "`{name}` is installed from more than one source; name one: {}",
            matches
                .iter()
                .map(|key| key.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// `plugin install <root> --scope user|project` (#160, #736).
///
/// The install itself is unchanged; #736 adds two ADVISORY warnings after it succeeds: when the same
/// plugin name is already pinned in the OTHER scope, and when the project's built-in
/// `<cwd>/.jack/plugin` slot holds a plugin of that name. The install never fails on either — the
/// bytes and the pin are already written — but a silent second copy is how two plugins look like
/// one, which is the whole defect the issue reports.
fn install_verb(scope: &str, rest: &[String]) -> Result<String, String> {
    let store = scoped_store(scope)?;
    let raw = one_argument(rest, "plugin")?;
    let message = crate::plugin_install::install_with_report(&store, &raw)?;
    let cwd = std::env::current_dir().map_err(|e| format!("no current directory: {e}"))?;
    let other_scope = if scope == "project" {
        "user"
    } else {
        "project"
    };
    let other_store = scoped_store_at(&cwd, other_scope)?;
    let project_slot = cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("plugin");
    let mut out = message;
    if let Some(name) = crate::plugin_install::install_name(&raw) {
        for warning in crate::plugin_install::collision_warnings(
            other_scope,
            &other_store,
            &project_slot,
            &name,
        ) {
            out.push('\n');
            out.push_str(&warning);
        }
    }
    Ok(out)
}

/// `plugin list [--scope user|project|both]` (#160, #736) — BOTH scopes by default, each row
/// labelled with the scope that pinned it. `--scope user` and `--scope project` narrow the listing
/// to one store; `both` (the default) shows the two stores side by side.
fn list_verb(scope: &str) -> Result<String, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("no current directory: {e}"))?;
    let user = scoped_store_at(&cwd, "user")?;
    let project = scoped_store_at(&cwd, "project")?;
    match scope {
        "user" => crate::plugin_install::list_scoped(&[("user", &user)]),
        "project" => crate::plugin_install::list_scoped(&[("project", &project)]),
        "both" => crate::plugin_install::list_scoped(&[("user", &user), ("project", &project)]),
        other => Err(format!(
            "unknown scope `{other}`: pass --scope user, --scope project or --scope both"
        )),
    }
}

/// "this silently did nothing".
pub fn run(cmd: Option<&PluginCommand>) -> ExitCode {
    let Some(cmd) = cmd else {
        return refuse(refusal(None));
    };
    let store = crate::plugin_install::Store::at(&crate::config_home());
    let outcome: Result<String, String> = match cmd {
        // #282: the mutating verbs take `--scope` too, or `project` would be a store the operator
        // can enable into but never populate — a pin they could consent to but not create.
        PluginCommand::Install { scope, rest } => install_verb(scope, rest),
        PluginCommand::Uninstall { scope, rest } => scoped_store(scope).and_then(|store| {
            one_argument(rest, "plugin")
                .and_then(|name| crate::plugin_install::uninstall(&store, &name))
        }),
        PluginCommand::Update { scope, rest } => scoped_store(scope).and_then(|store| {
            one_argument(rest, "plugin")
                .and_then(|name| crate::plugin_install::update(&store, &name))
        }),
        PluginCommand::List { scope, .. } => list_verb(scope),
        // #741: enable/disable are ACTS now — the persisted consent that gates whether a pin is a
        // session root.
        //
        // #282: `--scope` picks WHICH store. User-wide is the default because that is where an
        // `install` with no flag writes and what the reported problem was about; `project` targets
        // the current tree's `.jack/plugin` pin set, which is closer under `dedupe_by_name`.
        //
        // #356: `--scope project` on a plugin that is NOT pinned in the project store routes the
        // toggle to the project's `exclude-plugins` record instead.
        PluginCommand::Enable { scope, rest } => toggle_plugin(scope, rest, true),
        PluginCommand::Disable { scope, rest } => toggle_plugin(scope, rest, false),
        PluginCommand::Marketplace { cmd: None } => {
            Err("`plugin marketplace` needs a subcommand: add, list, remove or update".to_string())
        }
        PluginCommand::Marketplace { cmd: Some(market) } => match market {
            MarketplaceCommand::Add { rest } => marketplace_add(rest, &store),
            MarketplaceCommand::List { .. } => crate::plugin_install::marketplace_list(&store),
            MarketplaceCommand::Remove { rest } => marketplace_remove(rest, &store),
            MarketplaceCommand::Update { rest } => marketplace_update(rest, &store),
        },
        // #301: the one leaf that takes a PATH rather than a store verb — it reads a root that may
        // not be installed anywhere yet, which is the whole point of checking it first.
        PluginCommand::Validate { rest, no_run } => validate_verb(rest, *no_run, cmd),
    };
    match outcome {
        Ok(message) => {
            if !message.is_empty() {
                println!("{message}");
            }
            ExitCode::SUCCESS
        }
        Err(message) => refuse(message),
    }
}

/// The single positional argument a store verb takes, or a refusal naming the usage.
fn one_argument(rest: &[String], what: &str) -> Result<String, String> {
    match rest {
        [] => Err(format!(
            "no {what} named: expected `jack plugin <verb> <name>[@<source-id>]`"
        )),
        [one] if !one.trim().is_empty() => Ok(one.clone()),
        _ => Err(format!(
            "expected one {what}, got {}: quote the name if it contains spaces",
            rest.join(" ")
        )),
    }
}

/// `plugin validate [--no-run] <dir>` (#301, #502).
///
/// A validation EXECUTES the root's hooks, so `--no-run` is the consent an untrusted root wants: it
/// keeps the static half (manifest, load, file, mode, secret, mcp, frontmatter) and skips only the
/// sample run. Arguments go through [`split_flags`] rather than [`one_argument`] so a flag is not
/// read as the root.
///
/// No root at all — with or without `--no-run` — takes the crafted message in [`refusal`], not
/// `one_argument`'s store-verb wording.
fn validate_verb(rest: &[String], no_run: bool, cmd: &PluginCommand) -> Result<String, String> {
    let (positional, flags) = split_flags(rest, &["no-run"])?;
    if positional.is_empty() {
        return Err(refusal(Some(cmd)));
    }
    let root = one_argument(&positional, "plugin root")?;
    let sample = if no_run || flags.iter().any(|flag| flag == "no-run") {
        crate::plugin_validate::Sample::Skip
    } else {
        crate::plugin_validate::Sample::Run
    };
    let report = crate::plugin_validate::validate_with(std::path::Path::new(&root), sample);
    if report.ok() {
        Ok(format!("{root}: valid"))
    } else {
        Err(format!(
            "`{root}` did not validate:\n{}\n{} finding(s)",
            report.render(),
            report.findings.len()
        ))
    }
}

/// Split `rest` into positional arguments and the flags this surface understands. Unknown flags
/// refuse rather than being silently dropped as positionals — a mistyped `--forse` must not become
/// a plugin name.
fn split_flags(rest: &[String], known: &[&str]) -> Result<(Vec<String>, Vec<String>), String> {
    let mut positional = Vec::new();
    let mut flags = Vec::new();
    for token in rest {
        if let Some(flag) = token.strip_prefix("--") {
            let name = flag.split('=').next().unwrap_or(flag);
            if !known.contains(&name) {
                return Err(format!(
                    "unknown flag `--{name}` (known: {})",
                    known
                        .iter()
                        .map(|k| format!("--{k}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            flags.push(name.to_string());
        } else {
            positional.push(token.clone());
        }
    }
    Ok((positional, flags))
}

/// `plugin marketplace add <location> [<id>]` (#159 §2.1).
fn marketplace_add(
    rest: &[String],
    store: &crate::plugin_install::Store,
) -> Result<String, String> {
    let (positional, _) = split_flags(rest, &[])?;
    match positional.as_slice() {
        [] => Err(
            "no marketplace location given: `jack plugin marketplace add <dir> [<id>]`".to_string(),
        ),
        [location] => crate::plugin_install::marketplace_add(store, location, None),
        [location, id] => crate::plugin_install::marketplace_add(store, location, Some(id)),
        _ => Err(format!(
            "expected a location and at most one id, got: {}",
            positional.join(" ")
        )),
    }
}

/// `plugin marketplace remove <id> [--force]` (#159).
fn marketplace_remove(
    rest: &[String],
    store: &crate::plugin_install::Store,
) -> Result<String, String> {
    let (positional, flags) = split_flags(rest, &["force"])?;
    let id = match positional.as_slice() {
        [id] => id.clone(),
        [] => return Err("no source id given: `jack plugin marketplace remove <id>`".to_string()),
        _ => {
            return Err(format!(
                "expected one source id, got: {}",
                positional.join(" ")
            ))
        }
    };
    crate::plugin_install::marketplace_remove(store, &id, flags.iter().any(|f| f == "force"))
}

/// `plugin marketplace update [<id>]` (#159). A `dir` source is read live, so this re-reads and
/// reports rather than fetching — it is the honest answer, not a no-op pretending to be one.
fn marketplace_update(
    rest: &[String],
    store: &crate::plugin_install::Store,
) -> Result<String, String> {
    let (positional, _) = split_flags(rest, &[])?;
    let id = positional.first().cloned();
    crate::plugin_install::marketplace_update(store, id.as_deref())
}

/// The refusal for the top-level `--plugin-dir` flag on a command that cannot consume it. Present
/// in `--help`; a top-level **command** with the flag refuses, while `agents` (#158) and a session
/// turn (#282) consume the roots — the observed CLI's own launches pass the flag to a `-p` turn,
/// so a subcommand silently discarding it is the case this guard prevents (#280).
pub fn plugin_dir_refused() -> ExitCode {
    refuse(format!(
        "jack: `--plugin-dir` is not supported on this command: only `agents` and a session load \
         plugin roots — {WHAT_JACK_DOES}"
    ))
}

/// Drop repeated plugin roots in place, keeping the FIRST sighting of each and its position (#912).
///
/// A launch wrapper appends the standard roots (the user's personal and guard plugins, and the
/// project's own), so an operator who also passes them explicitly — relaunching a session from a
/// copied `/proc/<pid>/cmdline`, say — lists every directory twice. Nothing downstream collapses
/// that: each duplicate fires the root's hooks a second time, registers its agents/skills/commands
/// twice, and can start its `.mcp.json` servers twice.
///
/// Two normalisations decide "the same directory". Each path is canonicalised (a realpath:
/// symlinks resolved, `.`/`..` collapsed) as the COMPARISON KEY only, and a trailing separator is
/// the same root — `Path` equality compares components, so it already is. Order is the ARGUMENT
/// order, first sighting wins; nothing is sorted.
///
/// The survivor keeps the **spelling the operator wrote**, not the canonicalised one, because
/// later stages print the root: [`unconsumed_warnings`] names `root.join(entry)` on stderr and the
/// listings carry `row.path`, so substituting a realpath would rewrite paths for EVERY launch, not
/// only a duplicated one. On a host whose temp dir is a symlink that is a visible change for
/// callers who never repeated a directory at all — the macOS runner's `temp_dir()` is
/// `/var/folders/…` for `/private/var/folders/…`. Canonicalising only to compare leaves those
/// paths byte-identical while still matching a duplicate written another way.
///
/// A path that will not canonicalise (the directory is gone, or unreadable) compares as itself and
/// is kept AS GIVEN; it is never a reason to fail the launch — the load path already treats an
/// unreadable root as contributing nothing, so the cost of a missed dedupe there is a repeated
/// read, not a refusal.
///
/// One debug line names each dropped duplicate and the sighting that kept it.
///
/// The line cannot be written here: the dedupe runs at the top of `run`, and the debug sink is
/// only installed much further down (after the argument validations), so a `debug::log` now would
/// find no sink and vanish. [`flush_dedupe_notes`] writes the buffered lines once the sink exists.
pub fn dedupe_roots(roots: &mut Vec<std::path::PathBuf>) {
    let mut kept: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::with_capacity(roots.len());
    for root in roots.drain(..) {
        let key = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        if let Some((_, seen)) = kept.iter().find(|(kept_key, _)| *kept_key == key) {
            note(&format!(
                "plugins: dropped duplicate --plugin-dir {} (already loaded as {})",
                root.display(),
                seen.display()
            ));
            continue;
        }
        kept.push((key, root));
    }
    *roots = kept.into_iter().map(|(_, spelling)| spelling).collect();
}

/// Collapse two roots that carry the SAME plugin name onto one (#122).
///
/// `dedupe_roots` above collapses the same DIRECTORY reached two ways. This collapses the same
/// PLUGIN reached two ways — the project `.jack/plugin` and the installed cache copy of it. Both
/// manifests say `"name": "<n>"`, so listing or firing per root doubles every hook, agent and
/// skill: an append-a-note hook runs twice and the SessionStart context is injected twice.
///
/// **One plugin name = one root.** The key is the manifest `name`; a root with no readable
/// manifest keeps its own place and never collapses another (there is no name to match on).
///
/// **The closer scope wins**, and `roots` arrives in exactly the order [`order_by_scope`] built:
/// an explicit `--plugin-dir` first, then the project `.jack/plugin`, then the installed cache.
/// So first sighting wins and argument order is otherwise untouched — the same first-wins rule
/// `dedupe_roots` already applies, which keeps this consistent with it.
///
/// A dropped root is never silent: one buffered line names it and the root that won, alongside the
/// version each carries. The line goes through [`note`]/[`flush_dedupe_notes`] for the same reason
/// `dedupe_roots` does — the debug sink does not exist yet this early in `run`.
pub fn dedupe_by_name(roots: &mut Vec<std::path::PathBuf>) {
    let mut kept: Vec<(String, std::path::PathBuf)> = Vec::with_capacity(roots.len());
    let mut losers: Vec<(String, std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    for root in roots.drain(..) {
        let Some(name) = plugin_name(&root) else {
            // No readable manifest: nothing to collide on, so it always survives.
            kept.push((String::new(), root));
            continue;
        };
        // `!kept_name.is_empty()` keeps two manifest-less roots distinct: they both key `""`,
        // and matching on that alone would drop the second one although there is no name
        // collision between them.
        if let Some((_, seen)) = kept
            .iter()
            .find(|(kept_name, _)| !kept_name.is_empty() && *kept_name == name)
        {
            losers.push((name, root, seen.clone()));
            continue;
        }
        kept.push((name, root));
    }
    *roots = kept.into_iter().map(|(_, root)| root).collect();
    for (name, dropped, winner) in losers {
        note(&format!(
            "plugins: dropped duplicate plugin `{name}` at {} (kept {}, version {} over {})",
            dropped.display(),
            winner.display(),
            version_at(&winner).unwrap_or_else(|| "unversioned".to_string()),
            version_at(&dropped).unwrap_or_else(|| "unversioned".to_string()),
        ));
    }
}

/// The manifest `version` of a root, or `None` when it carries no readable one.
///
/// Crate-visible so the `/plugins` tab (#358) reports the same version the CLI's duplicate-root
/// note does, rather than reading the manifest a second way.
pub(crate) fn version_at(root: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(
        root.join(crate::plugin_ident::MANIFEST_DIR)
            .join(crate::plugin_ident::PLUGIN_FILE),
    )
    .ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    manifest.get("version")?.as_str().map(str::to_string)
}

/// The buffered `#912` duplicate lines, written by the first caller that has a debug sink.
static DEDUPE_NOTES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Record one dropped-duplicate line for [`flush_dedupe_notes`].
fn note(line: &str) {
    if let Ok(mut notes) = DEDUPE_NOTES.lock() {
        notes.push(line.to_string());
    }
}

/// Write (and drop) every buffered duplicate line. A no-op when nothing was deduped, and safe to
/// call when no sink is installed — `debug::log` swallows that itself, so the lines are cleared
/// either way and cannot be written twice.
pub fn flush_dedupe_notes() {
    let Ok(mut notes) = DEDUPE_NOTES.lock() else {
        return;
    };
    for line in notes.drain(..) {
        jack_provider::debug::log(&line);
    }
}

/// The `--plugin-dir` load path (#158): one roster row per agent, across every named root.
///
/// The observed contract (`docs/spec/plugins/plugin-load-path.md` §2; fixture E2–E4): each flag
/// occurrence names **one plugin root**: a directory that holds the manifest directory (the
/// child `MANIFEST_DIR`, carrying `PLUGIN_FILE`) and, beside it, the payload `agents/`.
/// The plugin name is the manifest `name`; an agent renders as
/// `<plugin>:<agent>`. Roots are read in **argument order**, and a name collision is namespace
/// disjointness: nothing shadows, replaces, or de-duplicates (§2.6).
///
/// No recursion (§2.2/E4): a directory that only *contains* plugin roots has no manifest of its
/// own, so it contributes nothing — no error, exit 0, baseline roster. Unreadable or malformed
/// manifests are treated the same way; manifest validation is declared non-coverage (§4).
pub fn plugin_agents(roots: &[std::path::PathBuf]) -> Vec<(String, String)> {
    plugin_payloads(roots).agents
}

/// The full plugin agent payloads (#388d) for a session: the same `agents/*.md` entries the roster
/// lists, carrying each agent's description, body and `tools:` list so the session can advertise it
/// and resolve a spawn by its `<plugin>:<agent>` name.
pub fn plugin_agent_definitions(roots: &[std::path::PathBuf]) -> Vec<jack_core::PluginAgent> {
    plugin_payloads(roots).agent_defs
}

/// Every agent a session can spawn: the plugin roots' own, then the ones the **installed Squire**
/// ships (#797), named `squire:<agent>`.
///
/// Squire's agents are appended rather than merged into the plugin scan because they come from a
/// machine-wide installation, not from a `--plugin-dir` the caller passed. The prefix is what keeps
/// them clear of a same-named plugin or built-in agent, so nothing is shadowed by adding them.
pub fn plugin_agent_definitions_all(roots: &[std::path::PathBuf]) -> Vec<jack_core::PluginAgent> {
    let mut defs = plugin_agent_definitions(roots);
    if let Some(source) =
        crate::squire_assets::home().and_then(|home| crate::squire_assets::resolve(&home))
    {
        defs.extend(source.agent_definitions());
    }
    defs
}

/// Everything one or more session plugin roots carry (#282, spec §2.7–§2.8).
///
/// Each kind is discovered **independently** from its default directory under the root and a root
/// without that directory contributes nothing — not an error (§3.3). Names are rendered in the
/// namespaced display form `<plugin>:<name>` (§2.7); the prefix is what keeps a plugin payload
/// from colliding with a built-in of the same bare name (§2.6 applied to non-agent kinds).
#[derive(Debug, Default)]
pub struct PluginPayloads {
    /// `agents/*.md` — `(namespaced name, model)` rows for the roster (§2.1–§2.6).
    pub agents: Vec<(String, String)>,
    /// `agents/*.md` in full (#388d): the qualified name, description, body and tools, for the
    /// session's agent-type reminder and spawn resolution. Same entries as `agents`, same order.
    pub agent_defs: Vec<jack_core::PluginAgent>,
    /// `skills/<name>/SKILL.md` — namespaced names, sorted (§2.7, E10).
    pub skills: Vec<String>,
    /// `commands/*.md` — namespaced names, sorted (§2.7, E11).
    pub commands: Vec<String>,
    /// `output-styles/*.md` — namespaced names, sorted (§2.7, E13).
    pub output_styles: Vec<String>,
    /// `hooks/hooks.json` — `(plugin, the file's "hooks" object)` for each root that carries one
    /// (§2.8, E12). Parsed as JSON only; the schema semantics are `jack-hooks`'.
    pub hooks: Vec<(String, serde_json::Value)>,
    /// Top-level entries under a root that **no payload kind consumed** — `(plugin, entry name)`
    /// (#572). An unexpected directory or a stray file lands here instead of vanishing, so a root's
    /// coverage is reported rather than assumed complete. Reporting only: nothing listed here is
    /// loaded, parsed or run.
    pub unconsumed: Vec<(String, String)>,
}

/// Discover every payload kind under each root, in argument order.
///
/// Selection and dispatch for the non-agent kinds are **not observed** (spec §4): this loader
/// establishes what is LOADED, and each consumer decides what it can honestly do with it.
pub fn plugin_payloads(roots: &[std::path::PathBuf]) -> PluginPayloads {
    let mut out = PluginPayloads::default();
    for root in roots {
        let Some(plugin) = plugin_name(root) else {
            continue;
        };
        for agent in agent_files(root) {
            let agent_name = agent.name;
            let name = format!("{plugin}:{agent_name}");
            // The roster row keeps its existing shape and the raw frontmatter spelling (the
            // `inherit` sentinel included), so `plugin agents` output does not change.
            out.agents.push((name.clone(), agent.model.clone()));
            // #622: `model:` is a standing pin, so it must reach the spawn rather than only
            // annotate the roster row. The parser renders an omitted `model:` as the sentinel
            // `inherit`, which means "follow the lead" — carried as `None`, so an unpinned agent
            // takes today's path exactly and only a real pin changes the route.
            let model = Some(agent.model).filter(|model| !model.is_empty() && model != "inherit");
            out.agent_defs.push(jack_core::PluginAgent {
                name,
                description: agent.description,
                system: agent.system,
                tools: agent.tools,
                model,
            });
        }
        for skill in skill_dirs(root) {
            out.skills.push(format!("{plugin}:{skill}"));
        }
        for name in markdown_names(&root.join("commands")) {
            out.commands.push(format!("{plugin}:{name}"));
        }
        for name in markdown_names(&root.join("output-styles")) {
            out.output_styles.push(format!("{plugin}:{name}"));
        }
        for entry in unconsumed_entries(root) {
            out.unconsumed.push((plugin.clone(), entry));
        }
        // #121: the SAME reader the session path uses, so a listing cannot desync from what fires.
        if let Some(hooks) = jack_core::hooks::plugin_hooks_object(root) {
            out.hooks.push((plugin, hooks));
        }
    }
    out
}

/// One `commands/*.md` payload, parsed for DISPATCH (#535).
///
/// The invocation name is the **namespaced** form `<manifest name>:<file stem>`, the only spelling
/// the observed CLI resolves (`docs/spec/plugins/plugin-command-dispatch.md` §2.1, E1/E2): a bare
/// `/<stem>` never reaches a plugin command, it stays a built-in/skill lookup. Storing the name
/// already namespaced is what keeps the two resolvers disjoint without a precedence rule (§5.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCommandDef {
    /// `<plugin>:<file stem>` — the invocation spelling without the leading `/`.
    pub name: String,
    /// The command body after the frontmatter fence, trimmed. `$ARGUMENTS` is still literal here;
    /// substitution belongs to the dispatch site (`crate::slash`), which knows the arguments.
    pub body: String,
    /// The frontmatter `description:` — the one-line annotation the `/commands` listing prints
    /// (#796). Empty when the file declares none; the listing then draws a bare name. `#535`
    /// modelled the body only, so this is read here rather than left unread.
    pub description: String,
    /// The frontmatter `argument-hint:` (e.g. `"[--fix]"`) — the usage line the `/` menu expansion
    /// shows under a loaded command (#350). Empty when the file declares none.
    #[cfg(any(test, feature = "tui"))]
    pub argument_hint: String,
}

// gated: the only non-test caller is the interactive (tui) slash menu; a default-feature build
// has no caller and `-D warnings` refuses dead methods, the same split as `slash::help_text`.
#[cfg(any(test, feature = "tui"))]
impl PluginCommandDef {
    /// The one-line annotation the completion menu shows beside this command (#350).
    ///
    /// Fallback order from the issue: the frontmatter `description:`, then the first non-empty
    /// body line, then `command from <plugin>` — never a generic placeholder.
    ///
    /// #879 F6: the description is stripped when the file is read, so it is already clean for the
    /// menu; the strip here covers the body-line fallback and is the second layer.
    #[must_use]
    pub fn menu_description(&self) -> String {
        if let Some(line) = self
            .description
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
        {
            return line.to_string();
        }
        if let Some(line) = self.body.lines().map(str::trim).find(|l| !l.is_empty()) {
            return jack_skills::strip_control_sequences(line);
        }
        let plugin = self.name.split_once(':').map_or("plugin", |(p, _)| p);
        format!("command from {plugin}")
    }

    /// The usage line for the menu expansion: `/name <argument-hint>`, or `None` when the file
    /// declares no hint (#350).
    #[must_use]
    pub fn menu_usage(&self) -> Option<String> {
        let hint = self.argument_hint.trim();
        (!hint.is_empty()).then(|| format!("/{} {hint}", self.name))
    }
}

/// Discover and parse each root's `commands/*.md` for dispatch (#535).
///
/// Distinct from [`plugin_payloads`], which lists names for accounting only. Roots are visited in
/// argument order and each root's commands in file-name order ([`md_files`]), so the resolved set
/// is deterministic. A root without a readable manifest, or without a `commands/` directory,
/// contributes nothing — not an error (the §3.3 fail-open posture the other kinds share).
#[must_use]
pub fn plugin_commands(roots: &[std::path::PathBuf]) -> Vec<PluginCommandDef> {
    let mut out = Vec::new();
    for root in roots {
        let Some(plugin) = plugin_name(root) else {
            continue;
        };
        for path in md_files(&root.join("commands")) {
            let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            if stem.is_empty() {
                continue;
            }
            let Some(body) = command_body(&path) else {
                continue;
            };
            out.push(PluginCommandDef {
                // #879 F2/F6: the NAME is stripped too. It is the invocation spelling, but it is
                // also what the menu row and `/help` print, and neither sanitises on the way out.
                name: format!("{plugin}:{}", jack_skills::strip_control_sequences(&stem)),
                body,
                // #879 F6: `md_description` strips at the parse, so both the menu and the
                // `/commands` listing get clean text and neither has to remember to.
                description: md_description(&path),
                // #881 G1: the hint is drawn as the usage suffix, so it is stripped HERE at the
                // call site as well as in the parse — `PluginCommandDef::argument_hint` must not
                // hold raw bytes for a consumer that draws it.
                #[cfg(any(test, feature = "tui"))]
                argument_hint: jack_skills::strip_control_sequences(
                    &md_frontmatter(&path, "argument-hint").unwrap_or_default(),
                ),
            });
        }
    }
    out
}

/// A `commands/*.md` file's body — everything after a well-formed frontmatter fence (#535).
///
/// Tolerant by the same rule the agent/skill loaders use (`plugin-load-path.md` §3): a file with no
/// fence is all body, and an **unterminated** block is not an error — the whole file reads as body.
/// The frontmatter is dropped here rather than modelled: the observed CLI annotates its menu row with
/// `description:` and falls back to the first body line (§4.2, P4/P5b), but Jack's completion menu
/// is name-only, exactly like its built-ins' — it has no description column. Rendering one is a
/// menu-shape change beyond this dispatch issue, so the field would be loaded and never read.
fn command_body(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Some(text.trim().to_string());
    }
    let mut closed = false;
    let mut body: Vec<&str> = Vec::new();
    for line in lines {
        if closed {
            body.push(line);
        } else if line.trim_end() == "---" {
            closed = true;
        }
    }
    if !closed {
        return Some(text.trim().to_string());
    }
    Some(body.join("\n").trim().to_string())
}

/// The top-level names a plugin root may carry that the loader CONSUMES: the five payload kinds
/// (§2.7–§2.8), the MCP declaration (§4.4), plus the manifest directory (§2). Every other top-level
/// entry is reported as unconsumed (#572).
pub(crate) const CONSUMED_ENTRIES: [&str; 7] = [
    crate::plugin_ident::MANIFEST_DIR,
    "agents",
    "skills",
    "commands",
    "output-styles",
    "hooks",
    crate::plugin_ident::MCP_FILE,
];

/// The payload kinds the loader DOES implement, as one readable list for the warning text (#741).
/// It sits beside [`CONSUMED_ENTRIES`] because both answer "what does Jack read?", and a kind added
/// to one without the other would make the warning lie.
const SUPPORTED_KINDS: &str =
    "agents/, skills/<name>/SKILL.md, commands/, output-styles/, hooks/hooks.json, .mcp.json";

/// One warning per unconsumed entry, for [`report_unconsumed`] (#741).
///
/// Split from the printing so the sentences are assertable: a session start prints them, a test
/// compares them.
///
/// #741: an unknown file or directory in a third-party plugin is NORMAL — a `bin/`, a `docs/`, an
/// `lsp/`. The entry contributes nothing and the plugin still loads, so the verdict is `ignored`,
/// not `refused`; only the warning stays, because silent acceptance is the opposite failure.
#[must_use]
#[cfg(test)]
pub fn unconsumed_warnings(roots: &[std::path::PathBuf]) -> Vec<String> {
    unconsumed_keyed(roots)
        .into_iter()
        .map(|(_, line)| line)
        .collect()
}

/// [`unconsumed_warnings`] carrying the `plugin@version` each line belongs to (#167).
/// The key is what makes the line sayable once per plugin VERSION rather than once per start: a
/// plugin that ships a `bin/` in 1.0.21 is the same fact tomorrow, and only a version change makes
/// it worth re-reading.
fn unconsumed_keyed(roots: &[std::path::PathBuf]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for root in roots {
        let Some(plugin) = plugin_name(root) else {
            continue;
        };
        let version = version_at(root).unwrap_or_else(|| "unversioned".to_string());
        for entry in unconsumed_entries(root) {
            out.push((
                format!("{plugin}@{version}"),
                format!(
                    "jack: plugin `{plugin}` carries {}, which Jack does not read (reads: \
                     {SUPPORTED_KINDS}) — ignored, the plugin still loads",
                    root.join(&entry).display()
                ),
            ));
        }
    }
    out
}

/// `<config-home>/plugin-unconsumed-shown.json` — the `plugin@version` keys already said (#167).
fn shown_ledger(config_home: &std::path::Path) -> std::path::PathBuf {
    config_home.join("plugin-unconsumed-shown.json")
}

/// Keys already said. A missing or malformed ledger reads as "nothing said yet": one repeated
/// warning is a far smaller fault than a session that will not start.
fn load_shown(config_home: &std::path::Path) -> std::collections::BTreeSet<String> {
    let Ok(body) = std::fs::read_to_string(shown_ledger(config_home)) else {
        return std::collections::BTreeSet::new();
    };
    serde_json::from_str::<std::collections::BTreeSet<String>>(&body).unwrap_or_default()
}

/// Warn, by plugin name and by path, about every top-level entry a root carries that no payload
/// kind consumes (#741) — written to stderr at session start.
///
/// An unsupported payload kind used to be present, trusted and never read — the opposite failure
/// from discovery, and one only `--dump-skills`' `unconsumed` list could show, to a caller who asked
/// for it. A session now says so unprompted: one line per entry, naming the plugin, the path it came
/// from, and the kinds that ARE read.
///
/// The exit status is unchanged, and refusing was never the behaviour: the root's supported
/// payloads load and the entry contributes nothing. #741 is about the WORD — a plugin carrying one
/// extra directory read as a plugin Jack had rejected, which is what the operator reported. A root
/// with no manifest is not a plugin at all (E4) and stays silent, exactly as it does for every
/// other kind.
///
/// #883 L1: it is handed the roots a SESSION LOADS (`roots.kept`), not
/// `PluginRoots::for_report()`. Every caller is a surface whose subject is the load set — the
/// `agents` roster, the `skills`/`commands`/`hooks` listings, and the session/dump path — and the
/// warning's own sentence promises the plugin still loads ("ignored, the plugin still loads"). The
/// trust gate withholds a root from that load set, so warning about a withheld root's `bin/` would
/// promise a load the gate withheld; #382's report-the-withheld rule is about MCP servers that did
/// not RUN, and those surfaces name them through `for_report()` already.
///
/// The ledger key is a second reason not to fold this into the payload walk:
/// `PluginPayloads::unconsumed` yields `(plugin, entry)` pairs, which drop the plugin VERSION the
/// `plugin@version` key needs (#167), so the version and the sentence stay here.
pub fn report_unconsumed(roots: &[std::path::PathBuf]) {
    report_unconsumed_at(roots, &crate::config_home());
}

/// [`report_unconsumed`] with the ledger's directory supplied, so a test need not move `HOME`.
///
/// #167: the line is for the plugin AUTHOR, not the operator, and it printed on every start for as
/// long as the plugin kept shipping the entry. It is now said once per `plugin@version` and not
/// again until that version changes; a version bump re-opens it, because the packaging may have
/// changed with it. Every line is `debug::log`ged regardless, so `--debug` still shows the
/// warnings for a plugin whose notice was already spent, and a fresh entry under an
/// already-notified version stays silent rather than re-announcing the plugin.
///
/// Silence is the point: a start with nothing wrong says nothing. The inspectable surface is
/// unchanged — `--dump-skills`' `unconsumed` list still enumerates every entry on demand.
fn report_unconsumed_at(
    roots: &[std::path::PathBuf],
    config_home: &std::path::Path,
) -> Vec<String> {
    let keyed = unconsumed_keyed(roots);
    if keyed.is_empty() {
        return Vec::new();
    }
    for (_, line) in &keyed {
        jack_provider::debug::log(line);
    }
    let mut shown = load_shown(config_home);
    let mut fresh: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut said = Vec::new();
    for (key, line) in keyed {
        if shown.contains(&key) {
            continue;
        }
        fresh.insert(key);
        eprintln!("{line}");
        said.push(line);
    }
    if fresh.is_empty() {
        return said;
    }
    shown.append(&mut fresh);
    // Advisory in every direction: an unwritable config home costs one repeated warning on the
    // next start, never this session.
    // #386: the tip ledger lives in the config home, so creating that home here goes through the
    // ONE choke point — born owner-only, never the umask's 0755.
    if let Ok(privacy) = jack_config::ensure_private_config_home(config_home) {
        jack_config::report_tightened(privacy, config_home);
        if let Ok(body) = serde_json::to_string(&shown) {
            // #578: the ledger file is written 0600 via the private helper, not at the umask.
            let _ = jack_config::write_private(&shown_ledger(config_home), body.as_bytes());
        }
    }
    said
}

/// Top-level entries under one root that no payload kind consumed, sorted by name (#572).
///
/// This exists because a root's extra entries were previously dropped without a trace, which made
/// "this root carried nothing else" indistinguishable from "this root carried things Jack ignored"
/// — the silent-acceptance failure the `plugin` surface exists to prevent. [`report_unconsumed`] is
/// the loud half of that answer (#741); the `--dump-skills` `unconsumed` list is the inspectable
/// one. Only TOP-LEVEL entries are reported: a file inside a consumed directory that the kind's own
/// reader skipped (say `commands/README.txt`) is not listed, so this does not restate each reader's
/// filter.
///
/// `.mcp.json` is NOT listed any more: this loader reads it, so it is a consumed kind like the
/// other six. A file that is present but will not parse is likewise not listed — the same
/// fail-open posture the other kinds take, where a malformed payload contributes nothing rather
/// than being reported as coverage.
fn unconsumed_entries(root: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| !CONSUMED_ENTRIES.contains(&name.as_str()))
        .collect();
    names.sort();
    names
}

/// `(plugin, its declared servers)` for every root that declares any (#572).
///
/// This is the discovery point `--dump-mcp` was missing: a plugin root's `.mcp.json` is data the
/// loader must read, not an entry it silently drops. It stands beside [`plugin_payloads`] rather
/// than inside [`PluginPayloads`] for two reasons — MCP discovery wants only this kind, so parsing
/// a root's agents and skills to reach its servers would be work no consumer can see; and jack-cli
/// is a binary, so a payload field with no non-test reader is `dead_code` under `-D warnings`.
///
/// A root contributes only when it has a readable manifest AND a non-empty `mcpServers` map: no
/// manifest means it is not a plugin at all (the E4 shape), and an empty map declares no server, so
/// naming it would put a plugin in the listing that adds nothing to the discovered set. Reading is
/// side-effect free — nothing is spawned or approved here (spec §8.4).
pub(crate) fn plugin_mcp_servers(
    roots: &[std::path::PathBuf],
) -> Vec<(
    String,
    std::collections::BTreeMap<String, serde_json::Value>,
)> {
    roots
        .iter()
        .filter_map(|root| {
            let plugin = plugin_name(root)?;
            Some((plugin, read_mcp_servers(root)?.servers))
        })
        .filter(|(_, servers)| !servers.is_empty())
        .collect()
}

/// The manifest field a `mcpServers` entry can come from, as a reader can search for it.
///
/// Built from the identity consts rather than spelled, so the on-disk directory name stays
/// defined in one place and needs no allowlist pin. It is a function, not a `const`: the label
/// is a full path and `format!` is not const.
fn manifest_mcp_source() -> String {
    format!(
        "{}/{}#mcpServers",
        crate::plugin_ident::MANIFEST_DIR,
        crate::plugin_ident::PLUGIN_FILE
    )
}

/// The servers a root declares, which declarations contributed them, and what had to be skipped.
///
/// `sources` exists so a caller can name the FILE in a finding: with two possible declarations
/// (`.mcp.json` and the manifest field) a finding that says only "declares 2 servers" no longer
/// tells the author where to go and fix it. `skipped` is carried rather than only printed, because
/// a dropped `${user_config.*}` server is exactly the case a validation report must not stay quiet
/// about.
pub(crate) struct DeclaredServers {
    pub servers: std::collections::BTreeMap<String, serde_json::Value>,
    /// The declarations that actually contributed a server.
    pub sources: Vec<String>,
    /// Servers dropped for a `${user_config.*}` placeholder, as `(server, variable)`.
    pub skipped: Vec<(String, String)>,
    /// Refused `mcpServers` paths, with the reason. Carried for the same reason `skipped` is: a
    /// refused path means the plugin registers NOTHING, and a stderr line alone let `validate`
    /// report VALID on exactly the case this check exists for.
    pub refused: Vec<String>,
}

/// The `mcpServers` declared by a plugin root, merged from BOTH places a root can declare them.
///
/// 1. The manifest directory's `plugin.json`, under `mcpServers` — the portable manifest field. It is
///    either an inline `{ name → entry }` object or a string path to a JSON file carrying that
///    object (resolved relative to the root).
/// 2. `<root>/.mcp.json` — Jack's established plugin-server location (§4.4).
///
/// `.mcp.json` is merged LAST, so it WINS on a name collision: every plugin that declared a server
/// there keeps the exact entry it declared, and adding the manifest field can only ADD servers, never
/// silently displace one. A server declared in both places is therefore registered exactly once.
///
/// A root without either file, or with an unreadable/malformed one, contributes nothing: the same
/// fail-open posture as [`plugin_hooks`], and the one the session's own bridging already takes for
/// a plugin whose declaration will not parse (spec §8.5: skipped, never fatal).
///
/// `${user_config.*}` placeholders are NOT resolved — Jack has no keychain here. A server whose
/// entry references one is DROPPED rather than registered with a literal placeholder (a literal
/// would spawn a bogus command and fail confusingly, where dropping plus a named warning is what the
/// operator can act on). The warning names the plugin, the server, and the variable.
pub(crate) fn read_mcp_servers(root: &std::path::Path) -> Option<DeclaredServers> {
    let mut sources = Vec::new();
    let mut refused = Vec::new();
    let mut servers = manifest_mcp_servers(root, &mut refused).unwrap_or_default();
    if !servers.is_empty() {
        sources.push(manifest_mcp_source());
    }
    if let Ok(Some(from_file)) =
        jack_config::read_mcp_servers(&root.join(crate::plugin_ident::MCP_FILE))
    {
        // `.mcp.json` wins on a collision; BTreeMap::extend replaces existing keys.
        if !from_file.is_empty() {
            sources.push(crate::plugin_ident::MCP_FILE.to_string());
        }
        servers.extend(from_file);
    }
    // A refusal MUST still be returned: with no `.mcp.json` beside it the plugin declares nothing,
    // and `None` let `check_mcp` return early and report the plugin VALID — on exactly the case the
    // confinement check exists for.
    if servers.is_empty() && refused.is_empty() {
        return None;
    }

    let plugin = plugin_name(root).unwrap_or_else(|| root.display().to_string());
    let mut kept = std::collections::BTreeMap::new();
    let mut skipped = Vec::new();
    for (name, config) in servers {
        if let Some(var) = first_user_config_var(&config) {
            let line = format!(
                "jack: plugin `{plugin}` MCP server `{name}` references \
                 `${{user_config.{var}}}`, which Jack does not resolve — server skipped"
            );
            jack_provider::debug::log(&line);
            eprintln!("{line}");
            skipped.push((name, var));
            continue;
        }
        kept.insert(name, config);
    }
    // `Some` even when every server was skipped: the caller must still be able to REPORT the skips,
    // where `None` means "this root declares no server at all".
    Some(DeclaredServers {
        servers: kept,
        sources,
        skipped,
        refused,
    })
}

/// The file a manifest's string-form `mcpServers` names, refused unless it stays in the root.
///
/// The string form is a path, so it can leave the plugin: `/etc/servers.json` is absolute,
/// `../../x.json` climbs out, and `~/x` is neither absolute nor expanded by anything. All three are
/// refused by shape, before any filesystem call. What survives must then RESOLVE: a path merely
/// inside the root by its text can still be a symlink pointing elsewhere, and one that will not
/// resolve at all is a typo the reader would otherwise swallow in silence. So the survivor is
/// canonicalised and must start with the canonical root, and the CANONICAL path is what is handed
/// back — check and open then name one inode, so a concurrent writer cannot repoint a link between
/// the two. An in-root link is still accepted.
///
/// Refusal is `Err(reason)` with the offending value named, so the caller can report what it
/// skipped rather than silently contributing nothing.
fn confined(root: &std::path::Path, rel: &str) -> Result<std::path::PathBuf, String> {
    let shown = rel.trim();
    if shown.is_empty() {
        return Err("declares an empty `mcpServers` path".to_string());
    }
    // Nothing expands a tilde, and `~/x` is not absolute either, so it would be joined to the root
    // and silently miss — a natural spelling with no diagnostic at all.
    if shown.starts_with('~') {
        return Err(format!(
            "names `mcpServers` file `{shown}`, whose `~` is not expanded — it must be relative to the plugin root"
        ));
    }
    let raw = std::path::Path::new(shown.trim_start_matches("./"));
    if raw.is_absolute() {
        return Err(format!("names `mcpServers` file `{shown}`, which is absolute — it must be relative to the plugin root"));
    }
    if raw
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "names `mcpServers` file `{shown}`, which climbs out of the plugin root with `..`"
        ));
    }
    let path = root.join(raw);
    // A path that will not canonicalise cannot be confined, so REFUSE it rather than skip the check
    // and accept it unverified: shape alone already excluded absolute and `..`, but a dangling link
    // or a typo'd name slipped through and then failed open in the reader with no diagnostic.
    // The canonical path is returned, so the check and the subsequent open name one inode (TOCTOU).
    let real_root = std::fs::canonicalize(root).map_err(|e| {
        format!("names `mcpServers` file `{shown}`, but the plugin root will not resolve ({e})")
    })?;
    let real_path = std::fs::canonicalize(&path)
        .map_err(|e| format!("names `mcpServers` file `{shown}`, which does not resolve ({e})"))?;
    if !real_path.starts_with(&real_root) {
        return Err(format!(
            "names `mcpServers` file `{shown}`, which resolves outside the plugin root"
        ));
    }
    Ok(real_path)
}

/// The `mcpServers` object inside a root's manifest `plugin.json`, when it declares one.
///
/// `mcpServers` is either an inline object or a string path to a JSON file with that object. A
/// missing manifest, a malformed one, or a value of any other shape contributes nothing. A refused
/// string path is pushed onto `refused` as well as printed, so a caller can turn it into a finding.
fn manifest_mcp_servers(
    root: &std::path::Path,
    refused: &mut Vec<String>,
) -> Option<std::collections::BTreeMap<String, serde_json::Value>> {
    let text = std::fs::read_to_string(
        root.join(crate::plugin_ident::MANIFEST_DIR)
            .join(crate::plugin_ident::PLUGIN_FILE),
    )
    .ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    match manifest.get("mcpServers")? {
        serde_json::Value::Object(map) => Some(
            map.iter()
                .map(|(name, config)| (name.clone(), config.clone()))
                .collect(),
        ),
        serde_json::Value::String(rel) => match confined(root, rel) {
            Ok(path) => jack_config::read_mcp_servers(&path).ok().flatten(),
            Err(why) => {
                let line = format!("jack: plugin `{}` {why}", root.display());
                jack_provider::debug::log(&line);
                eprintln!("{line}");
                refused.push(why);
                None
            }
        },
        _ => None,
    }
}

/// The first `${user_config.<var>}` variable referenced anywhere in a server entry, if any.
fn first_user_config_var(config: &serde_json::Value) -> Option<String> {
    match config {
        serde_json::Value::String(text) => user_config_var(text),
        serde_json::Value::Array(items) => items.iter().find_map(first_user_config_var),
        serde_json::Value::Object(map) => map.values().find_map(first_user_config_var),
        _ => None,
    }
}

/// Extract `<var>` from the first `${user_config.<var>}` token in `text`.
fn user_config_var(text: &str) -> Option<String> {
    const PREFIX: &str = "${user_config.";
    let start = text.find(PREFIX)? + PREFIX.len();
    let rest = &text[start..];
    let end = rest.find('}')?;
    Some(rest[..end].to_string())
}

/// The manifest `name`, or `None` when the root carries no readable manifest (the E4 shape).
pub(crate) fn plugin_name(root: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(
        root.join(crate::plugin_ident::MANIFEST_DIR)
            .join(crate::plugin_ident::PLUGIN_FILE),
    )
    .ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    let name = manifest.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// `agents/*.md` under one root, sorted by file name so the roster is stable.
fn agent_files(root: &std::path::Path) -> Vec<AgentFile> {
    md_files(&root.join("agents"))
        .iter()
        .filter_map(|path| parse_agent_file(path))
        .collect()
}

/// One `agents/*.md` payload, parsed (#388d): the roster row plus the spawn-resolution fields.
struct AgentFile {
    /// Frontmatter `name:`, else the file stem.
    name: String,
    /// Frontmatter `model:`, else `inherit`.
    model: String,
    /// Frontmatter `description:`, else empty.
    description: String,
    /// Frontmatter `tools:` list, or `None` when absent/empty.
    tools: Option<Vec<String>>,
    /// Everything after the closing frontmatter fence — the agent's system prompt.
    system: String,
}

/// `skills/<dir>/SKILL.md` under one root, in file-name order: each skill's bare name (frontmatter
/// `name`, else the directory name — the tolerant fallback `jack-skills` uses, §2.7).
fn skill_dirs(root: &std::path::Path) -> Vec<String> {
    let dir = root.join("skills");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<std::path::PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs.iter()
        .filter_map(|dir| {
            let skill_md = dir.join("SKILL.md");
            skill_md.is_file().then(|| {
                let fallback = dir
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                md_name(&skill_md, &fallback)
            })
        })
        .collect()
}

/// The bare names of the `*.md` files directly under a kind's directory (§2.7: `commands/*.md`,
/// `output-styles/*.md`), in file-name order.
fn markdown_names(dir: &std::path::Path) -> Vec<String> {
    md_files(dir)
        .iter()
        .map(|path| {
            let fallback = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            md_name(path, &fallback)
        })
        .collect()
}

/// The `*.md` files directly under `dir`, sorted. A missing/unreadable directory yields nothing.
fn md_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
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
    files
}

/// A markdown file's frontmatter `name:`, else `fallback`. The same tolerant read the skill loader
/// uses (§3): no fence means no frontmatter, never an error.
///
/// #879 F2: the value is stripped inside [`md_frontmatter`] itself (both readers), so a frontmatter
/// `name:` — agent-authored text every roster row and menu row prints verbatim — arrives clean here
/// without a second wrap. Only the `fallback` (a file stem, not agent text) is left as-is.
fn md_name(path: &std::path::Path, fallback: &str) -> String {
    md_frontmatter(path, "name").unwrap_or_else(|| fallback.to_string())
}

/// A markdown file's frontmatter `description:`, or `None` when it declares none.
///
/// Empty is reported as absent: a bare `description:` annotates nothing, and the `/commands`
/// listing draws a bare name rather than a blank column (#796).
fn md_description(path: &std::path::Path) -> String {
    md_frontmatter(path, "description").unwrap_or_default()
}

/// One frontmatter scalar: the value of `want` before the closing fence.
///
/// The tolerant read shared by [`md_name`] and [`md_description`] — no fence, or no such key,
/// yields `None` rather than an error (§3).
///
/// #883: the block is YAML, so it goes through the shared reader the skill loader uses. Read line
/// by line, a `description: >-` indexed as the literal indicator `>-` and its indented body was
/// dropped, so the model never saw a real description. Malformed YAML falls back to the old
/// tolerant line reader (a malformed file still loads) and says so, naming the file — without the
/// note a parse defect is indistinguishable from frontmatter that was merely absent.
fn md_frontmatter(path: &std::path::Path, want: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return None;
    }
    let lines: Vec<&str> = lines.collect();
    // No closing fence means no frontmatter, never an error — the same tolerant fence the loaders
    // use (§3).
    let close = lines.iter().position(|line| line.trim_end() == "---")?;
    let block = &lines[..close];
    let value = match jack_skills::frontmatter::block(block) {
        Ok(map) => map.get(want).cloned(),
        Err(reason) => {
            jack_provider::debug::log(&format!(
                "markdown frontmatter: {} is not YAML ({reason}); using the line reader",
                path.display()
            ));
            block.iter().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                let value = value.trim().trim_matches('"');
                (key.trim() == want && !value.is_empty()).then(|| value.to_string())
            })
        }
    };
    // Empty is absent (#796): a bare `description:` — or a block scalar that came back blank —
    // annotates nothing, and the `/commands` listing draws a bare name rather than a blank column.
    // An empty `name:` likewise falls back.
    //
    // #879: stripped HERE so BOTH readers (the YAML one and the malformed-YAML line fallback) and
    // every key a caller reads come out clean. The `block` path already strips its values; this
    // covers the fallback, which `split_once(':')`-s the raw line and would smuggle an ESC through.
    value
        .filter(|value| !value.is_empty())
        .map(|value| jack_skills::strip_control_sequences(value.trim_end_matches('\n')))
}

/// Parse one agent file: frontmatter `name`/`model`/`description`/`tools` and the body after the
/// closing `---` fence (the system prompt). Falls back to the file stem and `inherit` when `name`
/// or `model` is omitted — an unprobed edge, since every observed file carried both. A file with
/// no frontmatter fence is treated as all body, named by its stem (the tolerant read [`md_name`]
/// uses).
fn parse_agent_file(path: &std::path::Path) -> Option<AgentFile> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    let (mut name, mut model, mut description, mut tools) = (None, None, None, None);
    let mut lines = text.lines();
    let has_fence = lines.next().map(str::trim_end) == Some("---");
    let mut body = String::new();
    if has_fence {
        let lines: Vec<&str> = lines.collect();
        let close = lines.iter().position(|line| line.trim_end() == "---");
        if let Some(close) = close {
            let block = &lines[..close];
            // #883: the same YAML reader the skill loader uses — a block-scalar description
            // (`description: >-`) is the identical defect here, and this file had its own copy of
            // the broken `split_once(':')` reader.
            match jack_skills::frontmatter::block(block) {
                Ok(map) => {
                    name = map.get("name").map(|value| value.trim().to_string());
                    model = map.get("model").map(|value| value.trim().to_string());
                    description = map.get("description").cloned();
                    tools = map.get("tools").and_then(|value| parse_tools(value.trim()));
                }
                // Malformed YAML: fall back to the tolerant line reader (a malformed agent file
                // still loads) and say so, exactly as the skill loader does.
                Err(reason) => {
                    jack_provider::debug::log(&format!(
                        "agent frontmatter: {} is not YAML ({reason}); using the line reader",
                        path.display()
                    ));
                    for line in block {
                        if let Some((key, value)) = line.split_once(':') {
                            let value = value.trim().trim_matches('"');
                            match key.trim() {
                                "name" => name = Some(value.to_string()),
                                "model" => model = Some(value.to_string()),
                                "description" => description = Some(value.to_string()),
                                "tools" => tools = parse_tools(value),
                                _ => {}
                            }
                        }
                    }
                }
            }
            body = lines[close + 1..].join("\n");
        }
    } else {
        // No fence: the whole file is the body (never an error, the §3 tolerant read).
        body = text.to_string();
    }
    let name = name.filter(|name| !name.is_empty()).or_else(|| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
    })?;
    // #879 F6: an `agents/*.md` is data a cloned repository can supply, exactly as a SKILL.md is,
    // and this loader has its own frontmatter reader — so it strips here too rather than trusting
    // the renderers downstream to remember. The name matters most (it was never sanitised at all);
    // the description rides a menu row that is drawn on the highlight alone.
    Some(AgentFile {
        name: jack_skills::strip_control_sequences(&name),
        model: model
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| "inherit".to_string()),
        description: jack_skills::strip_control_sequences(&description.unwrap_or_default()),
        tools,
        system: body.trim().to_string(),
    })
}

/// A frontmatter `tools:` value as a list. Accepts the observed comma-separated spelling
/// (`Read, Grep, Glob`) and a bracketed list; an absent or empty value is `None` (every tool).
fn parse_tools(value: &str) -> Option<Vec<String>> {
    let value = value.trim().trim_matches('"');
    let value = value.trim_start_matches('[').trim_end_matches(']');
    let tools: Vec<String> = value
        .split(',')
        .map(|tool| tool.trim().trim_matches('"').to_string())
        .filter(|tool| !tool.is_empty())
        .collect();
    (!tools.is_empty()).then_some(tools)
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// #953: THE lock for the process-global state this binary's unit rows share — the cwd AND the
    /// two config-home variables (`HOME`, `JACK_CONFIG_DIR`).
    ///
    /// ONE lock, not one per module, because they are read through the same seam: `config_home()`
    /// resolves from those variables and `scoped_store("project")` from the cwd, and `install`
    /// treats an argument naming an existing directory as a local install, so a bare name resolves
    /// against whatever the cwd happens to be. A row that moved `HOME` under a lock of its own still
    /// raced a row reading `config_home()` under another — three CI rounds went to exactly that
    /// split, so every other module's local env lock defers to this one.
    ///
    /// A test that moves the cwd or a config home holds this; so does any test that READS them
    /// implicitly. Poisoning is ignored: a panicking sibling leaves the cwd wherever it died and the
    /// next row re-sets it anyway.
    pub(crate) fn process_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The pre-#953 name, for the rows outside this module that only move the cwd.
    pub(crate) fn cwd_lock() -> std::sync::MutexGuard<'static, ()> {
        process_lock()
    }

    /// #282: `install --scope project` puts the pin in the PROJECT store, and enabling it there
    /// makes it a session root — the two halves the supervisor asked to be proved together.
    ///
    /// This is the gap the first cut left: `install` took no `--scope`, so `project` was a store
    /// consent could be given in but no pin could ever be created in. The pin is checked in
    /// `<cwd>/.jack/plugins` and NOT in the config home, so a scope that silently defaulted to
    /// `user` would still pass a naive "did something get installed" assertion.
    #[test]
    fn install_at_project_scope_pins_there_and_the_pin_loads() {
        let _cwd = cwd_lock();
        let project = crate::plugin_install::tests::Scratch::new("scope-proj");
        let home = crate::plugin_install::tests::Scratch::new("scope-home");
        let source = crate::plugin_install::tests::local_plugin(project.path(), "widget");

        let was = std::env::current_dir().expect("cwd");
        let had_home = std::env::var_os("HOME");
        std::env::set_var("HOME", home.path());
        std::env::set_var("JACK_CONFIG_DIR", home.path().join("cfg"));
        std::env::set_current_dir(project.path()).expect("enter project");

        let outcome = run(Some(&PluginCommand::Install {
            scope: "project".into(),
            rest: vec![source.to_string_lossy().into_owned()],
        }));
        let project_store = scoped_store("project").expect("project store");
        let user_store = scoped_store("user").expect("user store");
        let installed_here = project_store.installed().expect("project lockfile");
        let enabled = run(Some(&PluginCommand::Enable {
            scope: "project".into(),
            rest: vec!["widget".into()],
        }));

        std::env::set_current_dir(&was).expect("restore cwd");
        match had_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        std::env::remove_var("JACK_CONFIG_DIR");

        assert_eq!(
            outcome,
            ExitCode::SUCCESS,
            "install at project scope failed"
        );
        assert_eq!(enabled, ExitCode::SUCCESS, "enable at project scope failed");
        assert!(
            installed_here.contains_key("widget@local"),
            "the pin must be in the PROJECT store: {:?}",
            installed_here.keys().collect::<Vec<_>>()
        );
        assert!(
            !user_store
                .installed()
                .expect("user lockfile")
                .contains_key("widget@local"),
            "a project install must not also pin the user store"
        );
        assert_eq!(
            crate::plugin_install::installed_roots(&project_store).len(),
            1,
            "the enabled project pin must be a session root"
        );
    }

    /// silently defaulting — a typo that quietly flipped the OTHER store would leave the operator
    /// certain they had changed the one they named.
    #[test]
    fn a_scope_resolves_to_its_own_store_and_an_unknown_one_is_refused() {
        // Both scopes are read from process-global state (`HOME`/`JACK_CONFIG_DIR` and the cwd), so
        // pin them: run straight from an inherited `$HOME` the two paths coincide and the identity
        // check below passes or fails on where the runner happened to start.
        let _cwd = cwd_lock();
        let home = crate::plugin_install::tests::Scratch::new("scope-resolve-home");
        let project = crate::plugin_install::tests::Scratch::new("scope-resolve-proj");
        let was = std::env::current_dir().expect("cwd");
        let had_home = std::env::var_os("HOME");
        std::env::set_var("HOME", home.path());
        std::env::set_var("JACK_CONFIG_DIR", home.path().join("cfg"));
        std::env::set_current_dir(project.path()).expect("enter project");

        let user = scoped_store("user").expect("user scope");
        let project_store = scoped_store("project").expect("project scope");
        let refused = scoped_store("usre").expect_err("a typo is refused");
        // Resolve the expectations HERE, while the scratch env is still in place: `config_home()`
        // re-reads `JACK_CONFIG_DIR`, so computing it after the restore below compares against the
        // real `$HOME` instead.
        let expected_user = crate::config_home().join("plugins");
        let expected_project = project
            .path()
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("plugins");

        std::env::set_current_dir(&was).expect("restore cwd");
        match had_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        std::env::remove_var("JACK_CONFIG_DIR");

        assert_eq!(
            user.path(),
            expected_user,
            "`user` is the config home's plugin store"
        );
        assert_eq!(
            project_store.path(),
            expected_project,
            "`project` is the current tree's own plugin store"
        );
        assert_ne!(
            user.path(),
            project_store.path(),
            "the two scopes must never be the same store"
        );
        assert!(refused.contains("usre"), "{refused}");
        assert!(refused.contains("--scope user"), "{refused}");
    }

    /// #356: `disable --scope project` on a plugin pinned in the USER store (not in the project
    /// store) writes an exclusion to `<cwd>/.jack/exclude-plugins` and leaves the user pin alone;
    /// `enable --scope project` then undoes it.
    #[test]
    fn project_scope_disable_excludes_and_enable_undoes_in_the_record() {
        let _cwd = cwd_lock();
        let project = crate::plugin_install::tests::Scratch::new("356-proj");
        let home = crate::plugin_install::tests::Scratch::new("356-home");
        let source = crate::plugin_install::tests::local_plugin(project.path(), "widget");
        let was = std::env::current_dir().expect("cwd");
        let had_home = std::env::var_os("HOME");
        std::env::set_var("HOME", home.path());
        std::env::set_var("JACK_CONFIG_DIR", home.path().join("cfg"));
        std::env::set_current_dir(project.path()).expect("enter project");

        // Install and enable user-wide (the default scope).
        let installed = run(Some(&PluginCommand::Install {
            scope: "user".into(),
            rest: vec![source.to_string_lossy().into_owned()],
        }));
        let enabled = run(Some(&PluginCommand::Enable {
            scope: "user".into(),
            rest: vec!["widget".into()],
        }));
        let disabled_here = run(Some(&PluginCommand::Disable {
            scope: "project".into(),
            rest: vec!["widget".into()],
        }));
        let excluded_after_disable = crate::plugin_exclude::excluded(project.path());
        let pin_still_enabled = crate::plugin_install::Store::at(&crate::config_home())
            .installed()
            .expect("user lockfile")
            .get("widget@local")
            .map(|entry| entry.enabled);
        let enabled_here = run(Some(&PluginCommand::Enable {
            scope: "project".into(),
            rest: vec!["widget".into()],
        }));
        let excluded_after_enable = crate::plugin_exclude::excluded(project.path());

        std::env::set_current_dir(&was).expect("restore cwd");
        match had_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        std::env::remove_var("JACK_CONFIG_DIR");

        assert_eq!(installed, ExitCode::SUCCESS);
        assert_eq!(enabled, ExitCode::SUCCESS);
        assert_eq!(disabled_here, ExitCode::SUCCESS);
        assert_eq!(
            excluded_after_disable,
            vec!["widget".to_string()],
            "a project-scope disable must exclude the plugin in this project"
        );
        assert_eq!(
            pin_still_enabled,
            Some(true),
            "the user-wide pin must be untouched"
        );
        assert_eq!(enabled_here, ExitCode::SUCCESS);
        assert!(
            excluded_after_enable.is_empty(),
            "enable --scope project must undo the exclusion for a user-enabled plugin"
        );
    }

    /// #356: `enable --scope project` on a user-DISABLED plugin writes a positive `+<name>`
    /// record, so the project loads what the user pin holds disabled.
    #[test]
    fn project_scope_enable_records_a_positive_project_enable() {
        let _cwd = cwd_lock();
        let project = crate::plugin_install::tests::Scratch::new("356pe-proj");
        let home = crate::plugin_install::tests::Scratch::new("356pe-home");
        let source = crate::plugin_install::tests::local_plugin(project.path(), "widget");
        let was = std::env::current_dir().expect("cwd");
        let had_home = std::env::var_os("HOME");
        std::env::set_var("HOME", home.path());
        std::env::set_var("JACK_CONFIG_DIR", home.path().join("cfg"));
        std::env::set_current_dir(project.path()).expect("enter project");

        // Install user-wide (inert: `enabled = false` by spec §7).
        let installed = run(Some(&PluginCommand::Install {
            scope: "user".into(),
            rest: vec![source.to_string_lossy().into_owned()],
        }));
        let enabled_here = run(Some(&PluginCommand::Enable {
            scope: "project".into(),
            rest: vec!["widget".into()],
        }));
        let positively = crate::plugin_exclude::project_enabled(project.path());
        let excluded = crate::plugin_exclude::excluded(project.path());

        std::env::set_current_dir(&was).expect("restore cwd");
        match had_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        std::env::remove_var("JACK_CONFIG_DIR");

        assert_eq!(installed, ExitCode::SUCCESS);
        assert_eq!(enabled_here, ExitCode::SUCCESS);
        assert_eq!(
            positively,
            vec!["widget".to_string()],
            "a user-disabled plugin enabled in this project is a `+name` record"
        );
        assert!(excluded.is_empty(), "the file must not also exclude it");
    }

    /// #356: a name in neither store keeps today's refusal wording — it is not silently written
    /// into the exclude file.
    #[test]
    fn project_scope_unknown_name_keeps_the_store_refusal() {
        let _cwd = cwd_lock();
        let project = crate::plugin_install::tests::Scratch::new("356u-proj");
        let home = crate::plugin_install::tests::Scratch::new("356u-home");
        let was = std::env::current_dir().expect("cwd");
        let had_home = std::env::var_os("HOME");
        std::env::set_var("HOME", home.path());
        std::env::set_var("JACK_CONFIG_DIR", home.path().join("cfg"));
        std::env::set_current_dir(project.path()).expect("enter project");

        let refused = toggle_plugin("project", &["ghost".into()], false).expect_err("must refuse");
        let refused_enable =
            toggle_plugin("project", &["ghost".into()], true).expect_err("must refuse");
        let record_exists = project
            .path()
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("exclude-plugins")
            .exists();

        std::env::set_current_dir(&was).expect("restore cwd");
        match had_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        std::env::remove_var("JACK_CONFIG_DIR");

        assert!(refused.contains("not installed"), "{refused}");
        assert!(refused.contains("plugin list"), "{refused}");
        assert!(refused_enable.contains("not installed"), "{refused_enable}");
        assert!(
            !record_exists,
            "an unknown name must not create the exclude record"
        );
    }

    #[test]
    fn every_leaf_names_its_own_operation() {
        assert_names(
            Some(&PluginCommand::Disable {
                scope: "user".into(),
                rest: vec![],
            }),
            "`plugin disable`",
        );
        assert_names(
            Some(&PluginCommand::Enable {
                scope: "user".into(),
                rest: vec![],
            }),
            "`plugin enable`",
        );
        assert_names(
            Some(&PluginCommand::Install {
                scope: "user".into(),
                rest: vec![],
            }),
            "`plugin install`",
        );
        assert_names(
            Some(&PluginCommand::List {
                scope: "both".into(),
                rest: vec![],
            }),
            "`plugin list`",
        );
        assert_names(
            Some(&PluginCommand::Marketplace { cmd: None }),
            "`plugin marketplace`",
        );
        assert_names(
            Some(&PluginCommand::Uninstall {
                scope: "user".into(),
                rest: vec![],
            }),
            "`plugin uninstall`",
        );
        assert_names(
            Some(&PluginCommand::Update {
                scope: "user".into(),
                rest: vec![],
            }),
            "`plugin update`",
        );
        assert_names(
            Some(&PluginCommand::Validate {
                no_run: false,
                rest: vec![],
            }),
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

    /// #502: `--no-run` is a REAL `#[arg]`, not a token swept into `rest` and ignored. The parse is
    /// the gate: it must set the flag and leave the positional alone, in either order, and the flag
    /// must not swallow the root.
    ///
    /// The wrapper exists because `PluginCommand` derives `Subcommand`, not `Parser` — a
    /// `Parser` over the SAME leaf is the real grammar, not a stand-in that could drift from it.
    #[derive(clap::Parser)]
    struct Wrapper {
        #[command(subcommand)]
        cmd: PluginCommand,
    }

    #[test]
    fn no_run_parses_as_a_flag_in_either_order_and_never_as_the_root() {
        use clap::Parser;
        let parse = |argv: &[&str]| {
            let mut full = vec!["jack"];
            full.extend_from_slice(argv);
            Wrapper::try_parse_from(full)
                .unwrap_or_else(|err| panic!("{argv:?}: {err}"))
                .cmd
        };
        match parse(&["validate", "--no-run", "some/root"]) {
            PluginCommand::Validate { no_run, rest } => {
                assert!(no_run, "--no-run must set the flag");
                assert_eq!(
                    rest,
                    vec!["some/root".to_string()],
                    "the root is the positional"
                );
            }
            other => panic!("not a validate: {other:?}"),
        }
        match parse(&["validate", "some/root", "--no-run"]) {
            PluginCommand::Validate { no_run, rest } => {
                assert!(no_run, "the flag is order-independent");
                assert_eq!(rest, vec!["some/root".to_string()]);
            }
            other => panic!("not a validate: {other:?}"),
        }
        match parse(&["validate", "some/root"]) {
            PluginCommand::Validate { no_run, .. } => assert!(!no_run, "default is to run"),
            other => panic!("not a validate: {other:?}"),
        }
    }

    /// #502 end to end: validation EXECUTES the root's hooks, so `--no-run` is what lets an
    /// unread root be checked. The same root whose hook exits 1 is refused without the flag and
    /// clean with it — and `--no-run` with no root takes the crafted refusal, not the run.
    #[test]
    fn no_run_skips_the_hook_and_the_same_root_fails_without_it() {
        let root = ScratchRoot::new("no-run-verb");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(
            &manifest,
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project"}"#,
        );
        root.write(
            "hooks/hooks.json",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"exit 1"}]}]}}"#,
        );
        let rest = vec![root.0.to_string_lossy().into_owned()];
        assert_eq!(
            run(Some(&PluginCommand::Validate {
                no_run: true,
                rest: rest.clone(),
            })),
            ExitCode::SUCCESS,
            "--no-run must keep the static, valid half"
        );
        assert_eq!(
            run(Some(&PluginCommand::Validate {
                no_run: false,
                rest: rest.clone(),
            })),
            ExitCode::from(1),
            "without the flag the failing hook is a finding"
        );
        assert_eq!(
            run(Some(&PluginCommand::Validate {
                no_run: true,
                rest: vec![],
            })),
            ExitCode::from(1),
            "`--no-run` alone names no root"
        );
    }

    /// The tokens the operator supplied must reach the message, so a refusal reports what was asked.
    #[test]
    fn requested_tokens_are_echoed() {
        assert_eq!(requested(&[]), "");
        assert_eq!(requested(&["a".into(), "b".into()]), " (requested: a b)");
        let msg = refusal(Some(&PluginCommand::Install {
            scope: "user".into(),
            rest: vec!["demo".into()],
        }));
        assert!(msg.ends_with("(requested: demo)"), "{msg}");
    }

    /// Negative control: the assertions above are not vacuously true — a different operation's
    /// sentence does not carry this one's name.
    #[test]
    fn negative_control_different_leaf_has_a_different_sentence() {
        let install = refusal(Some(&PluginCommand::Install {
            scope: "user".into(),
            rest: vec![],
        }));
        let list = refusal(Some(&PluginCommand::List {
            scope: "both".into(),
            rest: vec![],
        }));
        assert_ne!(install, list);
        assert!(!list.contains("`plugin install`"));
    }

    /// A plugin agent markdown file: frontmatter (`name`, `description`, `tools`) then the body.
    const AGENT_MD: &str = "---\nname: jack-core\ndescription: Core & Provider for the Jack rewrite.\ntools: Read, Grep, Glob, Bash, Edit, Write\n---\nYou are **jack-core**.\n\n**You build:** the agent loop.\n";

    /// An agent file with no `tools:` key — the allowlist must fall back to every tool.
    const HELPER_MD: &str = "---\nname: helper\ndescription: no tools key\n---\nbody\n";

    /// A unique scratch plugin root for one test, cleaned up by `Drop`.
    struct ScratchRoot(std::path::PathBuf);

    impl ScratchRoot {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = format!("jack-388d-{}-{seq}-{tag}", std::process::id());
            let root = std::env::temp_dir().join(dir);
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("scratch root");
            Self(root)
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("scratch parent");
            }
            std::fs::write(path, text).expect("scratch write");
        }
    }

    impl Drop for ScratchRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// #388d: the loader splits frontmatter from the body, parses the `tools:` list, and emits a
    /// full payload keyed by the plugin-qualified name — plus the roster row it already emitted.
    #[test]
    fn agent_file_frontmatter_body_and_tools_are_parsed() {
        let root = ScratchRoot::new("parse");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"jack-dev"}"#);
        root.write("agents/jack-core.md", AGENT_MD);

        let defs = plugin_agent_definitions(std::slice::from_ref(&root.0));
        assert_eq!(defs.len(), 1, "one agent payload");
        let agent = &defs[0];
        assert_eq!(agent.name, "jack-dev:jack-core");
        assert_eq!(agent.description, "Core & Provider for the Jack rewrite.");
        assert_eq!(
            agent.tools,
            Some(vec![
                "Read".to_string(),
                "Grep".to_string(),
                "Glob".to_string(),
                "Bash".to_string(),
                "Edit".to_string(),
                "Write".to_string(),
            ])
        );
        // The body is everything after the closing fence — never the frontmatter.
        assert_eq!(
            agent.system,
            "You are **jack-core**.\n\n**You build:** the agent loop."
        );
        assert!(!agent.system.contains("tools:"));
        // #622: no `model:` in this file, so the payload carries no pin and the child follows the
        // lead — the roster row's `inherit` sentinel must NOT leak through as a model name.
        assert_eq!(
            agent.model, None,
            "an omitted `model:` means follow the lead"
        );
        // The roster row still names the same entry (the model defaults to `inherit`).
        assert_eq!(
            plugin_agents(std::slice::from_ref(&root.0)),
            vec![("jack-dev:jack-core".to_string(), "inherit".to_string())]
        );
    }

    /// #622: a declared frontmatter `model:` reaches the payload, so the spawn can apply it.
    ///
    /// Before this, the loader read `model:` only to annotate the roster row: the value was listed
    /// and then dropped, so a pinned agent ran on the lead's model. This asserts the payload — the
    /// object the child factory actually resolves a spawn through — carries the pin.
    #[test]
    fn a_declared_model_reaches_the_spawn_payload() {
        let root = ScratchRoot::new("modelpin");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"translator"}"#);
        root.write(
            "agents/translate.md",
            "---\nname: translate\nmodel: cheap-model\ndescription: translates\n---\nbody\n",
        );
        let defs = plugin_agent_definitions(std::slice::from_ref(&root.0));
        assert_eq!(defs.len(), 1);
        assert_eq!(
            defs[0].model.as_deref(),
            Some("cheap-model"),
            "the declared pin must reach the payload the factory resolves spawns through"
        );
        // The roster row keeps its existing shape and value.
        assert_eq!(
            plugin_agents(std::slice::from_ref(&root.0)),
            vec![(
                "translator:translate".to_string(),
                "cheap-model".to_string()
            )]
        );
    }

    #[test]
    fn missing_tools_list_means_every_tool() {
        let root = ScratchRoot::new("notools");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"demo"}"#);
        root.write("agents/helper.md", HELPER_MD);
        let defs = plugin_agent_definitions(std::slice::from_ref(&root.0));
        assert_eq!(defs.len(), 1);
        assert!(defs[0].tools.is_none(), "no tools key → None (All)");
        assert_eq!(defs[0].allowlist(), jack_core::ToolAllowlist::All);
    }

    /// #572: a root's top-level entries outside the five payload kinds are REPORTED rather than
    /// dropped in silence. `.mcp.json` is the spec's own example of a kind this loader does not
    /// consume (§4.4); a directory no reader looks for is the other shape.
    #[test]
    fn unconsumed_root_entries_are_reported() {
        let root = ScratchRoot::new("unconsumed");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"oddplug"}"#);
        root.write("agents/helper.md", HELPER_MD);
        // #572: `.mcp.json` is a consumed kind now, so it must NOT be listed as unconsumed — this
        // is the assertion that used to encode the gap. It carries an empty `mcpServers` map, so it
        // is also not a server-contributing root (asserted below).
        root.write(crate::plugin_ident::MCP_FILE, r#"{"mcpServers":{}}"#);
        root.write("vendor-notes/README.txt", "notes\n");

        let payloads = plugin_payloads(std::slice::from_ref(&root.0));
        assert_eq!(
            payloads.unconsumed,
            vec![("oddplug".to_string(), "vendor-notes".to_string())],
            "only the entry no kind consumes is reported, sorted, under the plugin namespace"
        );
        assert!(
            !payloads
                .unconsumed
                .iter()
                .any(|(_, entry)| entry == crate::plugin_ident::MCP_FILE),
            "the MCP declaration is consumed by this loader and must not be reported as a gap"
        );
        // Reporting is add-only: the consumed kinds are unchanged, and being LISTED as unconsumed
        // never means being loaded — the unexpected directory contributes no payload of any kind.
        assert_eq!(payloads.agents.len(), 1, "the agent still loads");
        assert!(payloads.skills.is_empty());
        assert!(payloads.commands.is_empty());
        assert!(payloads.output_styles.is_empty());
        assert!(payloads.hooks.is_empty());
        assert!(
            plugin_mcp_servers(std::slice::from_ref(&root.0)).is_empty(),
            "an EMPTY mcpServers map declares no server, so the root contributes nothing"
        );
    }

    /// #572: a root whose `.mcp.json` declares servers contributes them under the plugin namespace,
    /// and the file is consumed rather than reported as a gap. The negative control is the sibling
    /// test above: the same file with an EMPTY map contributes nothing, so a non-empty `mcp` is
    /// attributable to the declared servers and not to the file merely existing.
    #[test]
    fn a_plugin_root_contributes_its_mcp_servers() {
        let root = ScratchRoot::new("mcp-servers");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"srvplug"}"#);
        root.write(
            crate::plugin_ident::MCP_FILE,
            r#"{"mcpServers":{"squire":{"command":"python3","args":["s.py"]},"probe":{"command":"probe"}}}"#,
        );

        let roots = std::slice::from_ref(&root.0);
        let found = plugin_mcp_servers(roots);
        assert_eq!(found.len(), 1, "one declared root: {found:?}");
        let (plugin, servers) = &found[0];
        assert_eq!(plugin, "srvplug");
        assert_eq!(
            servers.keys().cloned().collect::<Vec<_>>(),
            vec!["probe".to_string(), "squire".to_string()],
            "both declared servers, in the map's own sorted order"
        );
        assert_eq!(
            servers["probe"]["command"], "probe",
            "each entry is handed on verbatim — the shape is MCP discovery's to interpret"
        );
        let payloads = plugin_payloads(roots);
        assert!(
            !payloads
                .unconsumed
                .iter()
                .any(|(_, entry)| entry == crate::plugin_ident::MCP_FILE),
            "a root that declares servers is still a CONSUMED root: {:?}",
            payloads.unconsumed
        );
    }

    /// The portable manifest field (`plugin.json#mcpServers`, an inline object) registers a server
    /// exactly like a `.mcp.json` one — the gap this issue reports.
    #[test]
    fn plugin_json_mcp_servers_register() {
        let root = ScratchRoot::new("plugin-json-mcp");
        root.write(
            &format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            ),
            r#"{"name":"manifestplug","mcpServers":{"pgsql":{"command":"python3","args":["s.py"]}}}"#,
        );

        let found = plugin_mcp_servers(std::slice::from_ref(&root.0));
        assert_eq!(found.len(), 1, "one declaring root: {found:?}");
        let (plugin, servers) = &found[0];
        assert_eq!(plugin, "manifestplug");
        assert_eq!(
            servers.keys().cloned().collect::<Vec<_>>(),
            vec!["pgsql".to_string()],
            "the manifest-declared server is discovered"
        );
        assert_eq!(servers["pgsql"]["command"], "python3");
    }

    /// `plugin.json#mcpServers` may also be a string path to a JSON file; it is resolved relative to
    /// the root, exactly like the inline object.
    #[test]
    fn plugin_json_mcp_servers_accept_a_path() {
        let root = ScratchRoot::new("plugin-json-mcp-path");
        root.write(
            &format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            ),
            r#"{"name":"pathplug","mcpServers":"./servers.json"}"#,
        );
        root.write(
            "servers.json",
            r#"{"mcpServers":{"api":{"command":"api-server"}}}"#,
        );

        let found = plugin_mcp_servers(std::slice::from_ref(&root.0));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1["api"]["command"], "api-server");
    }

    /// The string form is a path, so it must not leave the plugin. An absolute path and one that
    /// climbs out with `..` are refused by shape, before any file is read.
    #[test]
    fn plugin_json_mcp_servers_path_stays_in_the_root() {
        let root = ScratchRoot::new("plugin-json-mcp-escape");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        let body = r#"{"mcpServers":{"api":{"command":"api-server"}}}"#;

        root.write(
            &manifest,
            r#"{"name":"abs","mcpServers":"/etc/servers.json"}"#,
        );
        assert!(
            plugin_mcp_servers(std::slice::from_ref(&root.0)).is_empty(),
            "absolute path"
        );

        root.write(&manifest, r#"{"name":"up","mcpServers":"../servers.json"}"#);
        assert!(
            plugin_mcp_servers(std::slice::from_ref(&root.0)).is_empty(),
            "parent dir"
        );

        // The control: the SAME body reached by a plain relative name is accepted, so the two
        // refusals above are about the shape of the path and not about the file being unreadable.
        root.write("servers.json", body);
        root.write(&manifest, r#"{"name":"ok","mcpServers":"./servers.json"}"#);
        assert_eq!(plugin_mcp_servers(std::slice::from_ref(&root.0)).len(), 1);
    }

    /// A path that is inside the root by its text can still be a symlink pointing elsewhere; the
    /// resolved path is what decides. An escaping link is refused, an in-root one is not.
    #[test]
    fn plugin_json_mcp_servers_path_refuses_an_escaping_symlink() {
        let outside = ScratchRoot::new("plugin-json-mcp-outside");
        outside.write(
            "real.json",
            r#"{"mcpServers":{"api":{"command":"api-server"}}}"#,
        );

        let root = ScratchRoot::new("plugin-json-mcp-link");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"link","mcpServers":"./link.json"}"#);

        let link = root.0.join("link.json");
        std::os::unix::fs::symlink(outside.0.join("real.json"), &link).expect("symlink");
        assert!(
            plugin_mcp_servers(std::slice::from_ref(&root.0)).is_empty(),
            "a link to another tree must not be followed"
        );

        // Repoint the same link INSIDE the root: now it resolves in, so it is accepted.
        let inner = root.0.join("inner.json");
        std::fs::write(&inner, r#"{"mcpServers":{"api":{"command":"api-server"}}}"#).unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&inner, &link).expect("symlink in");
        assert_eq!(plugin_mcp_servers(std::slice::from_ref(&root.0)).len(), 1);
    }

    /// #873 F4 (the hand-back half): `confined` returns the RESOLVED path, not the lexical one.
    ///
    /// The check and the subsequent open must name one inode, or a concurrent writer can repoint a
    /// link between the two. Nothing else pins it: reverting `Ok(real_path)` to `Ok(path)` leaves
    /// every other test green, because a lexical path still opens and still reads the same bytes on
    /// a quiet tree. Here the root is reached through a symlink, so the two spellings differ and
    /// the returned path must be the resolved one.
    #[test]
    fn plugin_json_mcp_servers_hands_back_the_canonical_path() {
        let real = ScratchRoot::new("plugin-json-mcp-canonical");
        real.write(
            "servers.json",
            r#"{"mcpServers":{"api":{"command":"api-server"}}}"#,
        );
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        real.write(&manifest, r#"{"name":"c","mcpServers":"./servers.json"}"#);

        // A second spelling of the SAME directory: `confined` is given the link, and what it hands
        // back must already be the target, so the caller cannot be pointed at the link itself.
        let link = real
            .0
            .parent()
            .expect("parent")
            .join(format!("-{}-link", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real.0, &link).expect("root symlink");

        let handed = confined(&link, "./servers.json").expect("the in-root path is accepted");
        assert_ne!(
            handed,
            link.join("servers.json"),
            "the lexical path was handed back; a writer could repoint the link before it is opened"
        );
        assert!(
            handed.starts_with(std::fs::canonicalize(&real.0).expect("canonical root")),
            "the handed path must be the resolved one under the real root, got {}",
            handed.display()
        );
        let _ = std::fs::remove_file(&link);
    }

    /// #873 F4/F5: a path that cannot be RESOLVED is refused, not accepted unverified.
    ///
    /// F4: `if let (Ok, Ok)` skipped the containment check when canonicalize failed, so a typo'd
    /// name or a dangling link was accepted and then failed open in the reader with no diagnostic.
    /// F5: a leading `~` is neither absolute nor expanded, so it silently missed.
    #[test]
    fn plugin_json_mcp_servers_path_must_resolve() {
        let root = ScratchRoot::new("plugin-json-mcp-unresolved");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        let body = r#"{"mcpServers":{"api":{"command":"api-server"}}}"#;
        root.write("servers.json", body);

        for bad in ["~/servers.json", "./nope.json", "./dangling.json"] {
            if bad.ends_with("dangling.json") {
                std::os::unix::fs::symlink(
                    root.0.join("no-such-target.json"),
                    root.0.join("dangling.json"),
                )
                .expect("dangling symlink");
            }
            root.write(
                &manifest,
                &format!(r#"{{"name":"u","mcpServers":"{bad}"}}"#),
            );
            let declared = read_mcp_servers(&root.0).expect("a refusal is still reported");
            assert!(declared.servers.is_empty(), "`{bad}` contributes no server");
            assert_eq!(
                declared.refused.len(),
                1,
                "`{bad}` must be carried as a refusal, not skipped: {:?}",
                declared.refused
            );
        }

        // The control: the same body reached by a plain relative name resolves and is accepted, so
        // the three refusals above are about resolution and not about the file being unreadable.
        root.write(&manifest, r#"{"name":"ok","mcpServers":"./servers.json"}"#);
        let declared = read_mcp_servers(&root.0).expect("the control resolves");
        assert_eq!(declared.servers.len(), 1);
        assert!(declared.refused.is_empty(), "{:?}", declared.refused);
    }

    /// A malformed or absent `mcpServers` field contributes nothing and never aborts.
    #[test]
    fn malformed_or_absent_manifest_mcp_servers_are_harmless() {
        let absent = ScratchRoot::new("mcp-absent");
        absent.write(
            &format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            ),
            r#"{"name":"plain"}"#,
        );
        assert!(
            plugin_mcp_servers(std::slice::from_ref(&absent.0)).is_empty(),
            "no `mcpServers` field → no servers"
        );

        let malformed = ScratchRoot::new("mcp-malformed");
        malformed.write(
            &format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            ),
            r#"{"name":"bad","mcpServers":42}"#,
        );
        assert!(
            plugin_mcp_servers(std::slice::from_ref(&malformed.0)).is_empty(),
            "a non-object/string `mcpServers` is ignored, not fatal"
        );
    }

    /// A server declared in BOTH places is registered ONCE, and `.mcp.json` wins on the collision so
    /// adding the manifest field can never displace an existing declaration.
    #[test]
    fn manifest_and_mcp_file_do_not_duplicate_and_mcp_file_wins() {
        let root = ScratchRoot::new("mcp-no-dup");
        root.write(
            &format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            ),
            r#"{"name":"both","mcpServers":{"shared":{"command":"from-manifest"},"only-manifest":{"command":"m"}}}"#,
        );
        root.write(
            crate::plugin_ident::MCP_FILE,
            r#"{"mcpServers":{"shared":{"command":"from-mcp-file"},"only-file":{"command":"f"}}}"#,
        );

        let found = plugin_mcp_servers(std::slice::from_ref(&root.0));
        assert_eq!(found.len(), 1, "{found:?}");
        let servers = &found[0].1;
        assert_eq!(
            servers.keys().cloned().collect::<Vec<_>>(),
            vec![
                "only-file".to_string(),
                "only-manifest".to_string(),
                "shared".to_string()
            ],
            "both files contribute, but the shared name appears exactly once"
        );
        assert_eq!(
            servers["shared"]["command"], "from-mcp-file",
            "`.mcp.json` wins the collision, preserving existing plugin behaviour"
        );
    }

    /// An unresolved `${user_config.*}` placeholder drops the server (with a named warning) rather
    /// than registering a bogus command or inventing a secret store.
    #[test]
    fn user_config_servers_are_skipped_not_registered() {
        let root = ScratchRoot::new("mcp-user-config");
        root.write(
            &format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            ),
            r#"{"name":"cfgplug","mcpServers":{"needs-key":{"command":"${user_config.api_key}","args":["--key","${user_config.api_key}"]},"plain":{"command":"ok"}}}"#,
        );

        let found = plugin_mcp_servers(std::slice::from_ref(&root.0));
        assert_eq!(found.len(), 1, "{found:?}");
        let servers = &found[0].1;
        assert_eq!(
            servers.keys().cloned().collect::<Vec<_>>(),
            vec!["plain".to_string()],
            "only the resolvable server is registered: {servers:?}"
        );
    }

    /// #741: an unknown payload kind is IGNORED with a warning by name and by path at session
    /// start, naming the kinds that ARE read — so "present but unread" stops looking like "read",
    /// while the verdict no longer implies the plugin was rejected (#628's word was the pain).
    #[test]
    fn an_unsupported_kind_is_ignored_with_a_warning() {
        let root = ScratchRoot::new("refuse");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"oddplug"}"#);
        root.write("agents/helper.md", HELPER_MD);
        root.write("lsp/servers.json", "{}");
        root.write("vendor.md", "notes\n");

        let lines = unconsumed_warnings(std::slice::from_ref(&root.0));
        assert_eq!(lines.len(), 2, "one line per ignored entry: {lines:?}");
        // Sorted, so `lsp/` precedes `vendor.md`: the message order is the list's order.
        let lsp = &lines[0];
        assert!(lsp.contains("oddplug"), "must name the plugin: {lsp}");
        assert!(
            lsp.contains(&root.0.join("lsp").display().to_string()),
            "must name the path it came from: {lsp}"
        );
        assert!(
            lsp.contains("reads: ") && lsp.contains("agents/"),
            "must say which kinds ARE read: {lsp}"
        );
        assert!(lsp.contains("ignored, the plugin still loads"), "{lsp}");
        assert!(
            !lsp.contains("refused"),
            "#741: the verdict must not claim the plugin was refused: {lsp}"
        );
        assert!(lines[1].contains("vendor.md"), "{:?}", lines[1]);

        // Add-only, exactly like the #572 list: the supported payload still loads either way.
        let agents = plugin_agents(std::slice::from_ref(&root.0));
        assert_eq!(
            agents.len(),
            1,
            "the supported payload still loads: {agents:?}"
        );
        assert_eq!(agents[0].0, "oddplug:helper");
    }

    /// #167: the line is for the plugin AUTHOR and printed on every start, for as long as the
    /// plugin kept shipping the entry. It is now said once per `plugin@version` and not again
    /// until that version changes — so a start with nothing wrong says nothing, which is the
    /// operator's actual complaint (five such lines, every start).
    ///
    /// Asserted through the real writer with a real ledger, not the pure helper: the silence lives
    /// in the ledger, so a test of `unconsumed_warnings` alone would pass while every start still
    /// printed. The version bump re-opening the notice is the other half — packaging may have
    /// changed with it.
    #[test]
    fn an_ignored_entry_is_said_once_per_version_and_not_again() {
        let root = ScratchRoot::new("once");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"noisyplug","version":"1.0.0"}"#);
        root.write("bin/tool", "#!/bin/sh\n");
        let home = ScratchRoot::new("once-home");

        let first = capture_report(&root.0, &home.0);
        assert_eq!(first.len(), 1, "one line per ignored top-level entry");
        assert!(first[0].contains("noisyplug"), "{}", first[0]);
        assert!(
            first[0].contains(&format!("{}bin", std::path::MAIN_SEPARATOR)),
            "must name the path it came from: {}",
            first[0]
        );
        assert!(
            first[0].contains("reads: ") && first[0].contains("agents/"),
            "must still say which kinds ARE read: {}",
            first[0]
        );

        // Second start, unchanged version: the entry is still there and ungated, but already said.
        let second = capture_report(&root.0, &home.0);
        assert!(second.is_empty(), "said once, silently: {second:?}");

        // A version bump re-opens it: the packaging that carried the entry may have changed.
        root.write(&manifest, r#"{"name":"noisyplug","version":"1.0.1"}"#);
        let third = capture_report(&root.0, &home.0);
        assert_eq!(third.len(), 1, "a new version may re-pack the entry");
        assert!(
            third[0].contains(&format!("{}bin", std::path::MAIN_SEPARATOR)),
            "{}",
            third[0]
        );
    }

    /// The lines a report actually said, through the real ledger.
    ///
    /// `report_unconsumed_at` returns what it printed, so a test asserts the silence without
    /// capturing fd 2 — the cargo harness owns that fd and the swap was invisible to it. The
    /// ledger directory is a parameter, so the tests never move `HOME`.
    fn capture_report(root: &std::path::Path, home: &std::path::Path) -> Vec<String> {
        let owned = root.to_path_buf();
        let roots = std::slice::from_ref(&owned);
        report_unconsumed_at(roots, home)
    }

    /// #628 negative control: a fully consumed root warns about nothing, so a line above is
    /// attributable to the extra entry and not to the reporter always speaking.
    #[test]
    fn a_fully_consumed_root_warns_about_nothing() {
        let root = ScratchRoot::new("quiet");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"cleanplug"}"#);
        root.write("agents/helper.md", HELPER_MD);
        root.write("skills/probe/SKILL.md", "---\nname: probe\n---\nbody\n");
        root.write(crate::plugin_ident::MCP_FILE, r#"{"mcpServers":{}}"#);
        root.write("hooks/hooks.json", r#"{"hooks":{}}"#);

        assert!(
            unconsumed_warnings(std::slice::from_ref(&root.0)).is_empty(),
            "a fully consumed root must stay quiet"
        );
    }

    /// #628: a directory with no manifest is not a plugin (E4) and warns about nothing, even though
    /// it carries entries of its own — the reporter must not claim a plugin that does not exist.
    #[test]
    fn a_manifestless_root_warns_about_nothing() {
        let root = ScratchRoot::new("nomanifest");
        root.write("lsp/servers.json", "{}");
        assert!(unconsumed_warnings(std::slice::from_ref(&root.0)).is_empty());
    }

    /// #572 negative control: a root carrying ONLY consumed entries reports nothing unconsumed, so
    /// a non-empty list is attributable to the extra entry and not to the surface always ticking.
    #[test]
    fn a_fully_consumed_root_reports_no_unconsumed_entries() {
        let root = ScratchRoot::new("consumed");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"cleanplug"}"#);
        root.write("agents/helper.md", HELPER_MD);
        root.write(
            "skills/probe-skill/SKILL.md",
            "---\nname: probe-skill\n---\nbody\n",
        );

        let payloads = plugin_payloads(std::slice::from_ref(&root.0));
        assert!(
            payloads.unconsumed.is_empty(),
            "a fully consumed root must report nothing: {:?}",
            payloads.unconsumed
        );
        assert_eq!(payloads.agents.len(), 1);
        assert_eq!(payloads.skills.len(), 1);
    }

    /// #883, the exact defect: a folded (`>-`) description used to index as the literal `>-` and
    /// drop its indented body, so the model never saw a real description. The whole text must come
    /// back, and the `#796` empty-is-absent rule must not eat it.
    #[test]
    fn a_folded_description_is_not_the_indicator() {
        let root = ScratchRoot::new("folded");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"deploy-tools"}"#);
        root.write(
            "commands/ship.md",
            "---\ndescription: >-\n  Ship the build.\n  Use before ANY release.\n---\n\nBody.\n",
        );

        let commands = plugin_commands(std::slice::from_ref(&root.0));
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].description, "Ship the build. Use before ANY release.",
            "the folded text, not its indicator"
        );
        assert_ne!(commands[0].description, ">-");
    }

    /// Every remaining scalar form the issue names — literal, quoted and plain — reads its value
    /// through the same helper, for a `description:` and for a `name:`.
    #[test]
    fn every_scalar_form_reads_its_value() {
        for (tag, written, expects) in [
            (
                "literal",
                "description: |-\n  line one\n  line two\n",
                "line one\nline two",
            ),
            (
                "quoted",
                "description: \"A quoted description.\"\n",
                "A quoted description.",
            ),
            (
                "plain",
                "description: A plain single-line description.\n",
                "A plain single-line description.",
            ),
        ] {
            let root = ScratchRoot::new(tag);
            let manifest = format!(
                "{}/{}",
                crate::plugin_ident::MANIFEST_DIR,
                crate::plugin_ident::PLUGIN_FILE
            );
            root.write(&manifest, r#"{"name":"forms"}"#);
            root.write(
                &format!("commands/{tag}.md"),
                &format!("---\nname: {tag}-name\n{written}---\nBody.\n"),
            );

            let commands = plugin_commands(std::slice::from_ref(&root.0));
            assert_eq!(commands.len(), 1);
            assert_eq!(
                commands[0].description, expects,
                "the {tag} form reads its value"
            );
            assert_eq!(
                commands[0].name,
                format!("forms:{tag}"),
                "the stem names the command"
            );
            assert_eq!(
                md_name(
                    &root.0.join("commands").join(format!("{tag}.md")),
                    "fallback"
                ),
                format!("{tag}-name"),
                "the {tag} form's `name:` reads too"
            );
        }
    }

    /// #796 unchanged: a bare `description:` — or one whose block scalar is empty — is absent, so
    /// the `/commands` listing draws a bare name rather than a blank column.
    #[test]
    fn an_empty_scalar_description_is_still_absent() {
        let root = ScratchRoot::new("empty");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"bare"}"#);
        root.write("commands/bare.md", "---\ndescription:\n---\nBody.\n");
        root.write(
            "commands/blank-block.md",
            "---\ndescription: >-\n---\nBody.\n",
        );

        for command in plugin_commands(std::slice::from_ref(&root.0)) {
            assert_eq!(
                command.description, "",
                "no description: {:?}",
                command.name
            );
        }
    }

    /// #350: `argument-hint:` is read off the frontmatter and rendered as `/name <hint>`; a file
    /// without one has no usage line.
    #[test]
    fn an_argument_hint_becomes_the_menu_usage_line() {
        let root = ScratchRoot::new("hint");
        let manifest = format!(
            "{}/{}",
            crate::plugin_ident::MANIFEST_DIR,
            crate::plugin_ident::PLUGIN_FILE
        );
        root.write(&manifest, r#"{"name":"review"}"#);
        root.write(
            "commands/ship.md",
            "---\ndescription: Ship it.\nargument-hint: \"[--fix]\"\n---\nBody.\n",
        );
        // #881 G4: the hint is agent-writable and is drawn as the usage suffix, so a sequence in it
        // is stripped on the way in. BEL-terminated OSC 52 (a clipboard write) and a CSI, which are
        // the two that reach a cell as text if the strip is dropped.
        root.write(
            "commands/hostile.md",
            "---\ndescription: Hostile.\nargument-hint: \"\x1b]52;c;SGk=\x07\x1b[1m[--now]\x1b[0m\"\n---\nBody.\n",
        );
        root.write(
            "commands/bare.md",
            "---\ndescription: No hint.\n---\nBody.\n",
        );

        let commands = plugin_commands(std::slice::from_ref(&root.0));
        assert_eq!(commands.len(), 3);
        let ship = commands
            .iter()
            .find(|c| c.name == "review:ship")
            .expect("ship");
        assert_eq!(ship.argument_hint, "[--fix]");
        assert_eq!(ship.menu_usage().as_deref(), Some("/review:ship [--fix]"));
        // #881 G1/G4: nothing of either sequence survives, and neither reaches the usage line.
        let hostile = commands
            .iter()
            .find(|c| c.name == "review:hostile")
            .expect("hostile");
        assert_eq!(hostile.argument_hint, "[--now]");
        assert_eq!(hostile.argument_hint.matches('\u{1b}').count(), 0);
        assert!(
            !hostile.argument_hint.contains("52;c;"),
            "the OSC payload is consumed: {:?}",
            hostile.argument_hint
        );
        assert_eq!(
            hostile.menu_usage().as_deref(),
            Some("/review:hostile [--now]")
        );
        let bare = commands
            .iter()
            .find(|c| c.name == "review:bare")
            .expect("bare");
        assert_eq!(bare.argument_hint, "");
        assert_eq!(bare.menu_usage(), None);
    }

    /// #350 fallback order: a description when present, else the first non-empty body line, else
    /// `command from <plugin>` — never the generic placeholder.
    #[test]
    fn a_loaded_commands_menu_description_falls_back_to_body_then_plugin() {
        let with_desc = PluginCommandDef {
            name: "review:ship".into(),
            body: "Body line.".into(),
            description: "Ship the build.".into(),
            argument_hint: String::new(),
        };
        assert_eq!(with_desc.menu_description(), "Ship the build.");

        let body_only = PluginCommandDef {
            description: String::new(),
            body: "\n  First real line.  \nSecond.\n".into(),
            ..with_desc.clone()
        };
        assert_eq!(body_only.menu_description(), "First real line.");

        let neither = PluginCommandDef {
            description: String::new(),
            body: "   \n".into(),
            ..with_desc
        };
        assert_eq!(neither.menu_description(), "command from review");
    }
}
