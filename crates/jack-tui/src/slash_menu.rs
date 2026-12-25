//! Tab-completion for slash commands (#213, T-52/T-53/T-55) and the ONE command registry (#512).
//!
//! **Scope:** slash commands only — file paths and `@` are a later seam (T-54). [`COMMANDS`] is
//! the **single source of truth** for every surface that names or offers a command: the completion
//! menu ([`matches`]), the `/help` reply, and the interactive interception table (both read
//! [`COMMANDS`] through `jack-cli`'s `slash` module). A command added here appears in all three,
//! and a menu can never offer a command Jack does not serve (T-51's fabrication) or withhold one
//! Jack does serve (#512 — the menu withheld three commands `/help` advertised because each
//! surface kept its own hand-maintained list).
//!
//! **Operator-specified, not observed** (`docs/TUI_ARCHITECTURE_SPEC.md` §12).

/// One command Jack serves: the name as typed (with the leading `/`) and a one-line description.
///
/// The suggestion source is fuzzy-indexed by name **and** description (`docs/TUI_ARCHITECTURE_SPEC.md`
/// §12), so the description travels with the name in the one registry rather than in a second
/// table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    /// The command as typed, including the leading `/` (e.g. `/help`).
    pub name: &'static str,
    /// A one-line description of what the command does.
    pub description: &'static str,
    /// How to type the command when it takes arguments (e.g. `/model [name]`), or `None` for a
    /// command that takes none (#253).
    ///
    /// Filled exactly when the handler parses an argument, and a registry test enforces that
    /// pairing in both directions — so a new command cannot ship with arguments and no usage, nor
    /// advertise a usage its handler ignores.
    pub usage: Option<&'static str>,
    /// The IRC name this row aliases (#866), or `None` for a command under its own name.
    ///
    /// An alias row carries its OWN name and the canonical one here, and the dispatcher matches
    /// the canonical — so an alias is never a second handler, only a second name for the first.
    pub alias_of: Option<&'static str>,
}

/// The commands Jack serves, in the order `/help` advertises them. THE single registry: the
/// completion menu, the `/help` reply, and the interactive interception table all derive from it.
///
/// `/model` (#507) is served: no argument opens the model picker, `/model <name>` switches the
/// session's model.
pub const COMMANDS: &[Command] = &[
    // #866: the IRC/BitchX names sit directly ABOVE the command they rename, so `/help` and the
    // menu read as one pair per line with the IRC name first. Each is an ALIAS: the plain name
    // keeps working and no handler is duplicated — the dispatcher matches `alias_of`'s target.
    // `session` is the channel and an agent/peer is a user, which is what makes `/join` read right.
    Command {
        name: "/help",
        description: "show the commands Jack serves",
        usage: Some("/help [command]"),
        alias_of: None,
    },
    Command {
        name: "/effort",
        description: "show the session's reasoning effort",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/server",
        description: "pick or switch the model endpoint (alias of /model)",
        usage: Some("/server [name]"),
        alias_of: Some("/model"),
    },
    Command {
        name: "/model",
        description: "pick or switch the session model",
        usage: Some("/model [name]"),
        alias_of: None,
    },
    Command {
        name: "/review-queue",
        description: "list and decide memories the gate holds (formerly /review)",
        usage: Some("/review-queue [list|decide|rejudge] [id]"),
        alias_of: None,
    },
    // #708: Jack's built-in self-check — the same registry `jack vitals` runs. It belongs in the
    // registry because it is SERVED: an entry that does nothing is the fabrication this module's
    // note forbids (T-51), and `/vitals` runs the real checks and shows the real lines.
    Command {
        name: "/stats",
        description: "check Jack's own subsystems (alias of /vitals)",
        usage: None,
        alias_of: Some("/vitals"),
    },
    Command {
        name: "/vitals",
        description: "check Jack's own subsystems and report what is broken",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/rewind",
        description: "restore the files of an earlier turn",
        usage: Some("/rewind [turn]"),
        alias_of: None,
    },
    // #587: the importer as a slash command, so the operator need not leave the session. It ACTS
    // — it runs the same `takeover` code the CLI runs, with its two streams captured instead of
    // written — so the verbs and flags are the CLI's own clap grammar rather than a second one.
    Command {
        name: "/takeover",
        description: "import agents, skills and sessions from an upstream install",
        usage: Some("/takeover [verb] [args]"),
        alias_of: None,
    },
    // #693: the session picker as a command, and a name the picker can address it by. Both are
    // registry entries rather than hidden words, so `/help` and the completion menu advertise the
    // surface the operator can actually reach.
    Command {
        name: "/join",
        description: "join a session: the picker, or one by id or name (alias of /resume)",
        usage: Some("/join [id|name]"),
        alias_of: Some("/resume"),
    },
    Command {
        name: "/resume",
        description: "switch to another session in this folder",
        usage: Some("/resume [id|name]"),
        alias_of: None,
    },
    Command {
        name: "/topic",
        description: "show or set this session's name (alias of /rename)",
        usage: Some("/topic [name]"),
        alias_of: Some("/rename"),
    },
    Command {
        name: "/rename",
        description: "name this session, for /resume and the window title",
        usage: Some("/rename [name]"),
        alias_of: None,
    },
    // #546: `/version` is the name an operator reaches for when they want to know the build, so it
    // is an ALIAS of `/status` — one handler, two spellings, and the menu/`/help` carry both.
    Command {
        name: "/version",
        description: "show the running build and this session's identity (alias of /status)",
        usage: None,
        alias_of: Some("/status"),
    },
    // #860: widen THIS session's readable scope without a relaunch. Only an operator's own slash
    // line reaches the handler — it is intercepted before the turn exists, so the model cannot add
    // a directory on its own behalf.
    Command {
        name: "/add-dir",
        description:
            "add an existing directory to this session's readable scope, without a relaunch",
        usage: Some("/add-dir <path>"),
        alias_of: None,
    },
    // #860: the write half, deliberately a SEPARATE command from `/add-dir` above — `--add-dir` is
    // readable only and `--add-write-dir` is the write grant, and the flags are separate for the
    // same reason.
    Command {
        name: "/add-write-dir",
        description: "grant writes into an existing directory for this session, without a relaunch",
        usage: Some("/add-write-dir <path>"),
        alias_of: None,
    },
    // #737: the full identity of the session this terminal is in — the whole id and the
    // transcript path, which the one-row header cannot carry. #546: also the RUNNING build stamp.
    Command {
        name: "/status",
        description: "show the running build, this session's full id and transcript path",
        usage: None,
        alias_of: None,
    },
    // #819: the footer run cell says HOW MANY timers are armed; this says which they are, and is
    // the only way to cancel them without a model turn.
    Command {
        name: "/schedules",
        description: "list this session's armed schedules; `/schedules cancel <id>|all`",
        usage: Some("/schedules [cancel <id>|all]"),
        alias_of: None,
    },
    Command {
        name: "/part",
        description: "leave this session for the picker (alias of /quit)",
        usage: None,
        alias_of: Some("/quit"),
    },
    Command {
        name: "/quiet",
        description: "show tool calls, thoughts and narration as one line each",
        usage: Some("/quiet [on|off]"),
        alias_of: None,
    },
    Command {
        name: "/quit",
        description: "end the session",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/exit",
        description: "end the session (same as /quit)",
        usage: None,
        alias_of: None,
    },
    // #398: `/restart` re-execs onto the INSTALLED build, resuming this session, and only a
    // human keypress can approve it. It is a plain row — no alias, no arguments — so the menu,
    // `/help` and the dispatcher name the one command a human reaches for, and the approval
    // stays a keystroke at the dialog rather than anything a command line can assert.
    Command {
        name: "/restart",
        description: "restart Jack onto the installed build and resume this session",
        usage: None,
        alias_of: None,
    },
    // #739: the four listings of what the session actually loads, each row with its source layer
    // and file path. They belong in the registry for the same reason `/vitals` does — they are
    // SERVED, running the same discovery the CLI runs, so the menu never offers a dead entry (T-51).
    Command {
        name: "/list",
        description:
            "the agents, skills, commands, hooks, tools and MCP listings (alias of /agents)",
        usage: None,
        alias_of: Some("/agents"),
    },
    Command {
        name: "/agents",
        description: "list the agents this session can spawn and where each came from",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/skills",
        description: "list the skills this session loads and where each came from",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/commands",
        description: "list the slash commands this session serves and where each came from",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/hooks",
        description: "list the hook entries this session runs and where each came from",
        usage: None,
        alias_of: None,
    },
    // #847: the two listings that are not on the filesystem, and therefore had no command. Both
    // open the same full-frame menu as the four above — tools from the live roster, MCP servers with
    // their reconnect/disable actions.
    Command {
        name: "/tools",
        description: "list the tools this session offers, with the server each comes from",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/mcp",
        description: "list the MCP servers this session resolved, with reconnect and disable",
        usage: None,
        alias_of: None,
    },
    // #358: plugins are managed with `jack plugin` outside a session and their contents were only
    // visible through /agents and /skills. This opens the same brower as /agents with one row per
    // plugin — where it came from, its state, and what it brings — and takes
    // `enable|disable <name> [--project]`.
    Command {
        name: "/plugin",
        description: "see and manage the plugins this session loads (alias of /plugins)",
        usage: None,
        alias_of: Some("/plugins"),
    },
    Command {
        name: "/plugins",
        description: "the plugins this session loaded or could load, with source and state",
        usage: Some("/plugins [enable|disable <name> [--project]]"),
        alias_of: None,
    },
    // #89: the node's own brain view (with its MRI mode), and the federation connections page
    // behind the IRC `/links` name (#866). Both open a browser, so both are SERVED rather than
    // advertised-and-dead.
    Command {
        name: "/brain",
        description: "open the node's brain view (MRI mode) in a browser",
        usage: None,
        alias_of: None,
    },
    Command {
        name: "/links",
        description: "open the node's federation connections page (alias of /brain)",
        usage: None,
        alias_of: Some("/brain"),
    },
    // #301: the plugin builder is an AGENT, so this row is a DOOR rather than a handler — the
    // dispatcher rewrites the submitted line into an agent invocation and lets the turn run
    // (`slash::plugin_builder_prompt`). It is registered rather than left a bare skill so the ask
    // is discovered in the menu and `/help`, which is the half the issue's "offered when the user
    // says 'make a plugin for X'" depends on.
    Command {
        name: "/plugin-builder",
        description: "build a complete Jack plugin with the plugin-builder agent",
        usage: Some("/plugin-builder [what the plugin should do]"),
        alias_of: None,
    },
];

/// The command names in registry order, leading `/` included.
pub fn names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().map(|command| command.name)
}

/// The command a registry name DISPATCHES to, leading `/` included: the name itself for a plain
/// command, or its row's `alias_of` for an IRC alias (#866).
///
/// This is the one place an alias is resolved, so neither a handler nor a match arm is duplicated:
/// the dispatcher resolves its word once and matches the result. `None` for a name the registry
/// does not carry, which lets the caller fall through to the skill registry.
///
/// The spelling may be given with or without its leading `/` (as [`entry`] accepts): the
/// interactive dispatcher strips the `/` before it calls this, so a lookup that only matched the
/// slash form resolved every alias to `None` and left the typed name unmatched.
#[must_use]
pub fn canonical(name: &str) -> Option<&'static str> {
    let want = name.strip_prefix('/').unwrap_or(name);
    COMMANDS
        .iter()
        .find(|command| command.name.strip_prefix('/') == Some(want))
        .map(|command| command.alias_of.unwrap_or(command.name))
}

/// A session-loaded slash command — a `--plugin-dir` root's `commands/*.md`, as the completion
/// menu names and describes it (#535, #350).
///
/// The runner parses the frontmatter once at session start and hands the menu these descriptors,
/// so a plugin command is shown with its own description and usage instead of a placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedCommand {
    /// The invocation spelling including the leading `/` (e.g. `/jack-dev:claim`).
    pub name: String,
    /// The one-line menu annotation (#350): the frontmatter description, then the first non-empty
    /// body line, then `command from <plugin>`.
    pub description: String,
    /// The expansion's usage line (`/name <argument-hint>`), or `None` when no hint is declared.
    pub usage: Option<String>,
}

/// Collapse duplicate menu rows by name, keeping the FIRST occurrence — the one discovery order
/// places highest.
///
/// A discovered skill can appear in more than one layer (the operator's 12 `dkg-*` skills live at
/// both the user and project tier, and the compatibility roots can repeat a layer skill). The menu
/// must offer each ONCE, and the winner is the first copy in discovery order (`SkillSet::get`'s
/// rule), so the row a skill invocation reaches is the row the menu shows — the same winner the
/// `/skills` listing names in its `shadowed_by` column.
#[must_use]
pub fn dedupe_loaded(commands: Vec<LoadedCommand>) -> Vec<LoadedCommand> {
    let mut seen: Vec<String> = Vec::new();
    commands
        .into_iter()
        .filter(|command| {
            if seen.contains(&command.name) {
                false
            } else {
                seen.push(command.name.clone());
                true
            }
        })
        .collect()
}

/// The registry row for `name`, whether typed with or without its leading `/` (#253).
///
/// The one lookup behind `/help <command>` and the menu's detail line, so both speak the same
/// description and usage. `None` for a name the registry does not carry — including a plugin
/// command, which has no registry row and therefore no usage to show.
#[must_use]
pub fn entry(name: &str) -> Option<&'static Command> {
    let want = if name.starts_with('/') {
        name.to_string()
    } else {
        format!("/{name}")
    };
    COMMANDS.iter().find(|command| command.name == want)
}

/// The `/help <command>` reply: the usage when it takes arguments, and the description (#253).
///
/// `None` when the name is not in the registry, so the caller can say so rather than answer with
/// a silently empty row.
#[must_use]
pub fn usage_line(name: &str) -> Option<String> {
    let command = entry(name)?;
    Some(match command.usage {
        Some(usage) => format!("{usage} — {}", command.description),
        None => format!("{} — takes no arguments", command.description),
    })
}

/// Commands fuzzy-matching `input`, merging the ONE static registry with SESSION-SUPPLIED names/// (#535) — the `--plugin-dir` roots' commands, read at session start and therefore `String`s
/// rather than `&'static str`.
///
/// Same subsequence rule and ranking as [`matches`], so a plugin command is offered exactly the
/// way a built-in is: the caller cannot accidentally give one source a different matching
/// behaviour. The static registry is listed first at equal rank, keeping built-ins discoverable
/// under a bare `/`.
#[must_use]
pub fn matches_with(input: &str, extra: &[String]) -> Vec<String> {
    let Some(rest) = input.strip_prefix('/') else {
        return Vec::new();
    };
    let needle: Vec<char> = rest.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut out: Vec<String> = names()
        .filter(|&cmd| is_subsequence(&needle, cmd))
        .map(str::to_string)
        .chain(
            extra
                .iter()
                .filter(|cmd| is_subsequence(&needle, cmd))
                .cloned(),
        )
        .collect();
    out.sort_by_key(|c| (!c.starts_with(input), c.len(), c.clone()));
    out
}

/// Commands fuzzy-matching `input` — `input` starts with `/`, and its non-`/` part is a
/// **subsequence** of the command's non-`/` part (so `/q` → `/quit`, `/ef` → `/effort`). A lone `/`
/// matches every command. Ranking is a **prefix hit first**, then shorter, then alphabetical: a
/// command the input is an actual prefix of outranks one it merely fuzzy-matches (`/e` ranks
/// `/effort` above `/help`, because the `e` in "h-e-lp" is only a subsequence). Without the prefix
/// term the shorter fuzzy match wins and Enter fires the wrong command.
#[must_use]
pub fn matches(input: &str) -> Vec<&'static str> {
    let merged = matches_with(input, &[]);
    // `matches_with` returns owned names; map each back to its static entry. Every row it produced
    // with an EMPTY `extra` came from `COMMANDS`, so the lookup always succeeds.
    merged
        .into_iter()
        .filter_map(|name| names().find(|&cmd| cmd == name.as_str()))
        .collect()
}

/// `needle` is a subsequence of `cmd` (case-insensitive, ignoring the command's leading `/`).
fn is_subsequence(needle: &[char], cmd: &str) -> bool {
    let hay: Vec<char> = cmd
        .trim_start_matches('/')
        .chars()
        .flat_map(|c| c.to_lowercase())
        .collect();
    let mut it = hay.into_iter();
    needle.iter().all(|n| it.any(|h| h == *n))
}

/// `/quiet` shares a stem with `/quit`. Up to where they part, Tab keeps meaning `/quit`, so
/// `/quiet` stays in the dropdown but out of the completion.
pub(crate) fn yields_to_quit(input: &str, command: &str) -> bool {
    command == "/quiet" && input.len() > 1 && "/qui".starts_with(input)
}

/// The longest unambiguous completion of `input` against the real command list, if Tab should
/// change it: the sole match, or the longest common prefix of several — but only when that prefix
/// is longer than `input` (otherwise Tab would do nothing and should be a no-op). `None` means
/// "leave the composer alone".
///
/// Tab **extends** what was typed, so the actual-prefix matches are preferred: a command the input
/// merely fuzzy-matches must not block a real prefix completion. This is what keeps `/q` → `/quit`
/// now that `/review-queue` contains a `q` (#519); the fuzzy matches still populate the dropdown.
#[must_use]
pub fn complete(input: &str) -> Option<String> {
    let ms = matches(input);
    let prefixed: Vec<&'static str> = ms
        .iter()
        .copied()
        .filter(|command| command.starts_with(input) && !yields_to_quit(input, command))
        .collect();
    let candidates = if prefixed.is_empty() { ms } else { prefixed };
    match candidates.as_slice() {
        [] => None,
        [only] => Some((*only).to_string()),
        many => {
            let lcp = longest_common_prefix(many)?;
            (lcp.len() > input.len()).then_some(lcp)
        }
    }
}

/// The longest common prefix of `ms` (byte-wise, ASCII command names), or `None` if fewer than two
/// or the prefix is empty.
#[must_use]
pub fn longest_common_prefix(ms: &[&str]) -> Option<String> {
    let first = ms.first()?;
    let mut end = first.len();
    for other in &ms[1..] {
        end = end.min(other.len());
        while end > 0 && first[..end] != other[..end] {
            end -= 1;
        }
    }
    (end > 0).then(|| first[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #253: every command says what it does, and every command that takes arguments also says how
    /// to type them — so a new command cannot ship as a bare name the operator has to guess at.
    ///
    /// Enforced in BOTH directions: a usage on a command that parses nothing is as wrong as a
    /// missing one, because it advertises arguments the handler would ignore. The arg-taking set is
    /// spelled out here rather than derived, so adding arguments to a command means naming it in
    /// this list and filling its `usage` — the deliberate double entry is what catches the miss.
    #[test]
    fn every_command_is_described_and_every_arg_taker_has_a_usage() {
        // The commands whose handlers read an argument (`slash_arg`, `split_whitespace().nth(1)`,
        // or the takeover verb grammar). Anything absent takes none.
        const ARG_TAKERS: &[&str] = &[
            "/help",
            "/quiet",
            "/model",
            "/server",
            "/review-queue",
            "/rewind",
            "/takeover",
            "/resume",
            "/join",
            "/rename",
            "/topic",
            "/schedules",
            "/plugin-builder",
            "/plugins",
            // #860: both read the one path argument they name.
            "/add-dir",
            "/add-write-dir",
        ];
        for command in COMMANDS {
            assert!(
                !command.description.trim().is_empty(),
                "{} has no description",
                command.name
            );
            let takes_args = ARG_TAKERS.contains(&command.name);
            assert_eq!(
                command.usage.is_some(),
                takes_args,
                "{} {} a usage string",
                command.name,
                if takes_args {
                    "is missing"
                } else {
                    "advertises an unused"
                }
            );
            if let Some(usage) = command.usage {
                // The usage must be typeable: it names this very command first.
                assert!(
                    usage.starts_with(command.name),
                    "{} has usage {usage:?}, which does not start with its own name",
                    command.name
                );
            }
        }
        // An arg-taker listed here but since removed from the registry would silently stop being
        // covered by the loop above.
        for name in ARG_TAKERS {
            assert!(
                COMMANDS.iter().any(|c| c.name == *name),
                "{name} is not in the registry"
            );
        }
    }

    /// #253: the lookup behind `/help <command>` and the detail line accepts the name with or
    /// without its slash, and answers `None` for a name the registry does not carry.
    #[test]
    fn entry_finds_both_spellings_and_rejects_nonsense() {
        assert_eq!(entry("/model").map(|c| c.name), Some("/model"));
        assert_eq!(entry("model").map(|c| c.name), Some("/model"));
        assert!(entry("/nope").is_none());
    }

    /// #253: the `/help <command>` reply carries the usage when it takes arguments, and says so
    /// plainly when it takes none.
    #[test]
    fn usage_line_speaks_usage_and_arg_free_commands_alike() {
        let model = usage_line("model").expect("model is a command");
        assert!(model.contains("/model [name]"), "{model}");
        let quit = usage_line("quit").expect("quit is a command");
        assert!(quit.contains("takes no arguments"), "{quit}");
    }

    #[test]
    fn q_tab_resolves_to_quit() {
        // `/review-queue` contains a `q`, so it is a fuzzy match too — but Tab must still extend
        // `/q` to the command it is a prefix of (#519).
        assert_eq!(matches("/q"), vec!["/quit", "/quiet", "/review-queue"]);
        // `/quiet` shares the stem but does not take the completion over.
        assert_eq!(complete("/q").as_deref(), Some("/quit"));
        assert_eq!(complete("/qui").as_deref(), Some("/quit"));
        assert_eq!(complete("/quie").as_deref(), Some("/quiet"));
    }

    /// #866: an IRC name is an ALIAS. It resolves to the command it renames, and the plain name
    /// resolves to ITSELF — so the alias can never drift into being its own command.
    #[test]
    fn an_irc_alias_resolves_to_the_command_it_renames() {
        assert_eq!(canonical("/join"), Some("/resume"));
        assert_eq!(canonical("/list"), Some("/agents"));
        // #358: `/plugin` is an alias of `/plugins` in both spellings the dispatcher uses.
        assert_eq!(canonical("/plugin"), Some("/plugins"));
        assert_eq!(canonical("plugin"), Some("/plugins"));
        assert_eq!(canonical("plugins"), Some("/plugins"));
        assert_eq!(canonical("/resume"), Some("/resume"));
        assert_eq!(canonical("/help"), Some("/help"));
        assert_eq!(canonical("/notacommand"), None);
    }

    /// #546: the interactive dispatcher calls `canonical` with the leading `/` ALREADY stripped, so
    /// the lookup has to accept the bare spelling too. On the slash-only form every alias resolved
    /// to `None` and the typed name fell through to `/version is not implemented`.
    #[test]
    fn canonical_accepts_the_bare_spelling_the_dispatcher_passes() {
        assert_eq!(canonical("version"), Some("/status"));
        assert_eq!(canonical("join"), Some("/resume"));
        assert_eq!(canonical("server"), Some("/model"));
        assert_eq!(canonical("status"), Some("/status"));
        assert_eq!(canonical("help"), Some("/help"));
        assert_eq!(canonical("notacommand"), None);
    }

    /// Every canonical target is itself a registry row, so an alias can never point at a name the
    /// menu does not offer (a typo in the table would otherwise resolve to nothing at dispatch).
    #[test]
    fn every_alias_points_at_a_registered_command() {
        for command in COMMANDS {
            if let Some(target) = command.alias_of {
                assert!(
                    names().any(|name| name == target),
                    "{name} aliases {target}, which the registry does not carry",
                    name = command.name
                );
                // and the target is not itself an alias: one hop, never a chain to resolve.
                let target_row = COMMANDS
                    .iter()
                    .find(|c| c.name == target)
                    .expect("checked just above");
                assert!(
                    target_row.alias_of.is_none(),
                    "{target} is an alias itself; aliases must point at a plain command"
                );
            }
        }
    }

    /// The completion menu offers BOTH names (#866): the alias is a registry row like any other, so
    /// typing `/jo` can reach `/join` and `/resu` still reaches `/resume`.
    #[test]
    fn completion_offers_the_alias_and_the_plain_name() {
        assert!(matches("/jo").contains(&"/join"));
        assert!(matches("/resu").contains(&"/resume"));
        assert_eq!(complete("/joi").as_deref(), Some("/join"));
    }

    #[test]
    fn a_lone_slash_offers_everything_and_tab_is_a_noop() {
        // Every command matches a bare `/` (the empty needle is a subsequence of anything), and the
        // dropdown shows them all.
        assert_eq!(matches("/").len(), COMMANDS.len());
        // Tab cannot extend `/`: it is already the longest common prefix of every command, so it
        // must leave the composer alone. The menu disambiguates instead.
        assert_eq!(complete("/"), None);
        let all: Vec<&str> = names().collect();
        assert_eq!(longest_common_prefix(&all).as_deref(), Some("/"));
    }

    #[test]
    fn an_ambiguous_stem_noops_and_a_unique_stem_completes() {
        // `/e` fuzzily matches every command whose name contains an `e` as a subsequence:
        // `/effort`, `/exit`, `/help`, `/model`, `/review-queue`, `/rewind` and — since #587 added
        // it to the registry — `/takeover` (`t-a-k-e`). Their common prefix is just `/`, which
        // does not extend `/e`, so Tab is a no-op (the dropdown disambiguates). This is the
        // subsequence matcher's behaviour, not prefix matching.
        //
        // The `/takeover` row is the intent, not an incidental: the matcher owes every registered
        // command its fuzzy match (#512 — the menu may never withhold one Jack serves), so a new
        // command whose name carries an `e` MUST appear here. Ranking places it by length (9),
        // after `/rewind` (7) and before `/review-queue` (13).
        assert_eq!(
            matches("/e"),
            vec![
                "/exit",
                "/effort",
                "/help",
                "/model",
                "/quiet",
                // #693 added both: `/rename` (r-e-n-a-m-e) and `/resume` (r-e-s-u-m-e) carry an
                // `e`, so the matcher owes them a match here for the same reason `/takeover`
                // does. Ranking places each by length, beside the other six-letter `/model`.
                //
                // #739 added `/agents` (a-g-`e`-n-t-s), which the same #512 rule obliges the
                // matcher to offer. It is seven characters like `/rename` and `/resume`, so it
                // sorts into that group alphabetically, ahead of both.
                "/agents",
                "/rename",
                "/resume",
                "/rewind",
                // #866 added `/server` (s-`e`-r-v-e-r), which the same #512 rule obliges the
                // matcher to offer. Seven characters like `/rename`, `/resume` and `/rewind`, so
                // it sorts into that group, after all three.
                "/server",
                // #398 added `/restart` (r-`e`-s-t-a-r-t), which the same #512 rule obliges the
                // matcher to offer. Eight characters like `/version`, and it sorts ahead of it
                // alphabetically, after the seven-character group above.
                "/restart",
                // #546 added `/version` (v-`e`-r-s-i-o-n), which the same #512 rule obliges the
                // matcher to offer. Eight characters, so it sorts after the seven-character group
                // above and before `/takeover` (9).
                "/version",
                "/takeover",
                // #819 added `/schedules` (s-ch-`e`-d-u-l-e-s), which the same #512 rule
                // obliges the matcher to offer. Ten characters, so it sorts after
                // `/takeover` (9) and before `/review-queue` (13).
                "/schedules",
                "/review-queue",
                // #895 added `/add-write-dir` (a-d-d-w-r-`i`-t-`e`-d-i-r), which the same #512 rule
                // obliges the matcher to offer. Fourteen characters, so it sorts after
                // `/review-queue` (13) and before `/plugin-builder` (15). `/add-dir` does NOT
                // appear: it carries no `e`, so it is not a subsequence match for `/e`.
                "/add-write-dir",
                // #301 added `/plugin-builder` (p-l-u-g-`i`-n-b-u-i-l-d-`e`-r`), which the same
                // #512 rule obliges the matcher to offer. Fifteen characters — longer than every
                // other row — so it sorts last.
                "/plugin-builder"
            ]
        );
        assert_eq!(complete("/e"), None);
        // A longer, unambiguous stem completes outright.
        assert_eq!(complete("/ef").as_deref(), Some("/effort"));
    }

    #[test]
    fn a_prefix_match_outranks_a_shorter_fuzzy_match() {
        // The RULE, not the one case: when `input` is an actual prefix of a command, that command
        // must rank above any command it merely fuzzy-matches — even a shorter one. Ranking by
        // length alone put `/help` (5) over `/effort` (7), so `/e` + Enter ran the wrong command.
        let ranked = matches("/e");
        assert_eq!(ranked.first().copied(), Some("/exit"));
        // Among the non-prefix fuzzy matches, shorter still sorts first: `/help` (5) before
        // `/model` (6) before `/rewind` (7) before `/review-queue` (13). `/plugin-builder` (15,
        // #301) is longer than all of them, so it is the tail — the row above it is still the
        // shorter one, which is the length property, not just the identity of a single row.
        assert_eq!(ranked.last().copied(), Some("/plugin-builder"));
        let n = ranked.len();
        // #895: `/add-write-dir` (14) is the next-longest after `/plugin-builder` (15), so it is
        // the row above it; `/review-queue` (13) is now the one before that.
        assert_eq!(ranked[n - 2], "/add-write-dir");
        assert_eq!(ranked[n - 3], "/review-queue");
        // #895: the two `/add-` rows share a stem, so the read half must stay ahead of the write
        // grant. `/add-dir` is the common case and the one an operator typing `/ad` + Enter means;
        // `/add-write-dir` widens further. Both are prefix hits of `/add-`, so the shorter-first
        // rule already yields that order — these assertions make it INTENT rather than a side
        // effect of the two lengths, so a future row or rule change that inverts it fails here.
        assert_eq!(matches("/add-"), vec!["/add-dir", "/add-write-dir"]);
        // Tab stops at the shared, disambiguating stem instead of committing to either half.
        assert_eq!(complete("/ad").as_deref(), Some("/add-"));
        assert_eq!(complete("/add-").as_deref(), None);
        // A lone `/` makes EVERY command a prefix hit, so that term is constant and the tie-break
        // is length: `/mcp` (4, #847) now leads the four-character-and-up list that `/exit` (5)
        // used to head. Both are prefix hits, which is the property this case is about.
        assert_eq!(matches("/").first().copied(), Some("/mcp"));
        // Two prefix hits still fall back to shorter-first (`/exit` before `/effort`).
        assert_eq!(
            complete("/ex").as_deref(),
            Some("/exit"),
            "a two-letter unambiguous stem lands, shorter-first"
        );
    }

    #[test]
    fn a_non_slash_is_not_a_command() {
        assert!(matches("hello").is_empty());
        assert_eq!(complete("hello"), None);
    }

    #[test]
    fn no_match_is_a_noop() {
        assert!(matches("/zzz").is_empty());
        assert_eq!(complete("/zzz"), None);
    }

    /// #507: `/model` is served and is offered by the menu. `/m` narrows to it (the one command
    /// whose name starts with `m`), so Enter after `/model` reaches the real dispatch.
    #[test]
    fn model_is_on_the_menu() {
        assert!(COMMANDS.iter().any(|command| command.name == "/model"));
        // `/m` no longer narrows to `/model` alone: #693's `/rename` (r-e-n-a-**m**-e) and
        // `/resume` (r-e-s-u-**m**-e) both fuzzy-match `m`, and the prefix rule puts every true
        // prefix ahead of them.
        //
        // #847 added a SECOND prefix hit: `/mcp`. Both prefixes sort by length, so `/mcp` (4) now
        // leads `/model` (6) and `/m`+Enter reaches `/mcp`. The four-letter prefix is one more key
        // (`/mo`), which is why `complete("/mo")` below still lands on `/model` alone — the
        // guarantee this test is about is that `/model` stays reachable and unambiguous, not that
        // it wins the shortest input.
        //
        // #739's `/commands` (c-o-**m**-mands) fuzzy-matches `m` too, and ranks last of the
        // five: it is not a prefix and, at nine characters, is longer than every other match.
        assert_eq!(
            matches("/m"),
            vec!["/mcp", "/model", "/rename", "/resume", "/commands"]
        );
        // The prefix rule is what keeps a prefix hit ahead of the fuzzy ones.
        assert_eq!(matches("/m").first().copied(), Some("/mcp"));
        assert_eq!(complete("/mo").as_deref(), Some("/model"));
    }

    /// #512: the menu offers EVERY command the registry serves — the direction that was broken
    /// (`/review` (now `/review-queue`), `/rewind` and `/exit` were served and advertised but
    /// absent from the menu).
    #[test]
    fn the_menu_offers_every_registered_command() {
        assert_eq!(matches("/").len(), names().count());
        for name in names() {
            assert!(
                matches("/").contains(&name),
                "the menu withholds the served command {name}"
            );
        }
    }

    /// A discovered skill (a session-supplied name) is offered by `matches_with` exactly as a
    /// built-in is — and a built-in still outranks it when both match: the static registry is listed
    /// first, so at equal rank it stays ahead, and a shorter built-in ranks ahead by length too.
    #[test]
    fn a_session_supplied_skill_is_offered_but_a_builtin_outranks_it() {
        let skills = vec!["/dkg-issue-triage".to_string(), "/dkg-deploy".to_string()];
        assert_eq!(
            matches_with("/dkg-", &skills),
            vec!["/dkg-deploy", "/dkg-issue-triage"],
            "both discovered skills are offered once the input narrows past the slash"
        );
        // `/sk`: the built-in `/skills` (7) outranks the longer `/skillzz` (8) — both prefix hits,
        // so this is the length tie-break, which is the one a skill must never win.
        let overlapping = vec!["/skillzz".to_string()];
        let ranked = matches_with("/sk", &overlapping);
        assert_eq!(ranked.first().map(String::as_str), Some("/skills"));
        assert!(ranked.contains(&"/skillzz".to_string()));
    }

    /// Each discovered skill appears ONCE. A skill present at both the user and project tier (and
    /// the compatibility roots) is deduped by name, keeping the first in discovery order — the same
    /// winner `SkillSet::get` resolves, so the menu row and the loaded body cannot disagree.
    #[test]
    fn duplicate_skill_rows_collapse_to_the_first_in_discovery_order() {
        let rows = vec![
            LoadedCommand {
                name: "/dkg-issue-triage".to_string(),
                description: "USER TIER — triage an issue".to_string(),
                usage: None,
            },
            LoadedCommand {
                name: "/dkg-deploy".to_string(),
                description: "deploy the thing".to_string(),
                usage: None,
            },
            LoadedCommand {
                name: "/dkg-issue-triage".to_string(),
                description: "PROJECT TIER — shadowed copy".to_string(),
                usage: None,
            },
        ];
        let deduped = dedupe_loaded(rows);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].name, "/dkg-issue-triage");
        assert!(
            deduped[0].description.starts_with("USER TIER"),
            "the first (user tier) copy wins: {}",
            deduped[0].description
        );
    }

    /// #519: the built-in that views the SAGE memory queue is `/review-queue`, not `/review` — the
    /// name `/review` belongs to the bundled diff-review skill, and a built-in of that name
    /// silently shadowed it (the interactive resolver consults built-ins before skills). The queue
    /// command stays discoverable under its new, unambiguous name.
    #[test]
    fn review_is_not_a_builtin_name() {
        assert!(
            !names().any(|name| name == "/review"),
            "a built-in named /review would shadow the bundled review skill (#519)"
        );
        assert!(matches("/").contains(&"/review-queue"));
        assert_eq!(complete("/review-q").as_deref(), Some("/review-queue"));
    }
}
