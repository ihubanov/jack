//! The debug-sink write guard (#504).
//!
//! A Jack session may not rewrite its own `--debug` evidence log. The field report behind #504 is
//! blunt: a session wrote marker lines into its live `<config-home>/debug/jack-<pid>.txt` and then
//! `cp`'d a cleaned copy back over it. The log is the record of *what the session did*; letting the
//! session edit it makes every later reading of that file worthless, including the reading that
//! would diagnose the edit.
//!
//! ## What is guarded
//!
//! The whole **debug sink directory** — `resolve_config_home($JACK_CONFIG_DIR, $HOME)/debug` — and,
//! when `--debug-file <path>` (env `JACK_DYN_MEM_DEBUG_FILE`) redirected the sink, that exact file.
//! The directory is the unit because three writers put three different shapes there and all three
//! are evidence:
//!
//! * `jack-<pid>.txt` — the session's own `--debug` log (`crates/jack-cli/src/debug.rs::sink`),
//! * `sage-write-audit.jsonl` (`crates/jack-sage/src/write_audit.rs`),
//! * `judge-capture.jsonl` (`crates/jack-dynmem/src/judge_capture.rs`).
//!
//! **Reading is not guarded.** `Read`, `Grep`, `cat`, `tail -f`, `wc -l` and every other reader are
//! untouched: the evidence is meant to be read, by the session and by the operator.
//!
//! ## Why the rule lives here and not in `jack-perm`
//!
//! Like [`crate::generated`] (#460) this is a same-tool refusal with a *reason*, not a permission
//! decision: the file is writable by design (the session itself writes it through the logger), so
//! a permission verdict would be both wrong and unreadable. It is also a Jack-repository/host rule
//! about one specific directory, not a filesystem policy.
//!
//! ## Lexical, and deliberately so
//!
//! Nothing here canonicalises the target. The file a session is writing may not exist yet (a
//! `Write` creates it, a redirect creates it), and a symlink-resolving call on a missing path fails
//! — and a guard that fails on a missing path fails *open*, which for an evidence log is exactly
//! backwards. So `.` and `..` are normalised by hand ([`normalise`]) and the comparison is
//! component-wise; the price is that a symlink into the sink directory is not followed. The Bash
//! half is a best-effort lexical scan too — see [`bash_refusal_for`] and
//! `docs/spec/tools/debug-sink-write-guard.md` for its exact limits.

use std::path::{Component, Path, PathBuf};

/// The `debug` directory name under the config home, matching every sink writer.
const DEBUG_DIR: &str = "debug";

/// The scratch **config dir** the `Write`/`Edit` refusal tests share (#504).
///
/// Both tests point `JACK_CONFIG_DIR` at this SAME path, so they cannot race even though they run
/// as parallel threads of one process: whichever value the environment holds at the moment a call
/// reads it, each test's target is inside the sink dir derived from it. The value is deliberately
/// **not** restored — no other test in this crate reads `JACK_CONFIG_DIR` (this guard is its only
/// reader), and a restore would reintroduce exactly the race it removes. `$HOME` is left alone, so
/// the tests never touch the operator's real `~/.jack/debug`. (A `Mutex` would not do: holding a
/// `std::sync::MutexGuard` across an `.await` in an async test is `clippy::await_holding_lock`.)
#[cfg(test)]
pub(crate) fn test_config_dir() -> PathBuf {
    let dir = SINK_DIR
        .get_or_init(|| crate::scratch::ScratchDir::scratch(SINK_LEAF_900))
        .path()
        .to_path_buf();
    SINK_LIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::set_var(jack_config::CONFIG_DIR_KEYS[0], &dir);
    dir
}

/// Give up the shared sink tree [`test_config_dir`] handed out, removing it when this was the last
/// live user (#900).
///
/// Counting is what makes an early release safe: the tests run as parallel threads, so one that
/// finished while a sibling was still asserting must not take the sibling's sink away.
#[cfg(test)]
pub(crate) fn test_config_dir_release() {
    if SINK_LIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
        if let Some(dir) = SINK_DIR.get() {
            let _ = std::fs::remove_dir_all(dir.path());
        }
    }
}

/// The one sink tree all three refusal tests share, and how many are still using it (#900).
#[cfg(test)]
static SINK_DIR: std::sync::OnceLock<crate::scratch::ScratchDir> = std::sync::OnceLock::new();
#[cfg(test)]
static SINK_LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The leaf [`test_config_dir`] builds its guard from, so the release removes the same tree.
#[cfg(test)]
const SINK_LEAF_900: &str = "jack-504-guard";

/// The environment variable that moves the sink, mirroring `jack_config::CONFIG_DIR_KEYS`.
/// Read through `jack_config` (never re-implemented here) so the guard and the writer can never
/// disagree about which config home is live.
fn config_dir_env() -> Option<String> {
    jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS)
}

/// The env-resolved sink paths: the sink directory (when `$HOME` resolves) and the redirected
/// `--debug-file`, independently optional.
///
/// Held as a value so the **pure** rules below take paths as parameters and are unit-testable
/// without mutating the process environment (`std::env::set_var` in a test races every other test
/// in the same process).
struct SinkEnv {
    /// `$HOME`, used for `~` expansion in a Bash word. `None` when unset.
    home: Option<PathBuf>,
    /// `<config-home>/debug`. `None` when `$HOME` is unset — **never guessed**: an unresolvable
    /// home makes the directory half of this guard INERT rather than pointing it at some other
    /// path a session cannot even write.
    sink_dir: Option<PathBuf>,
    /// The exact file `--debug-file` (env `JACK_DYN_MEM_DEBUG_FILE`) redirected the sink to.
    debug_file: Option<PathBuf>,
}

impl SinkEnv {
    /// Resolve from the process environment.
    fn from_process() -> Self {
        #[cfg(test)]
        let injected = crate::policy_paths::test_home();
        #[cfg(not(test))]
        let injected: Option<PathBuf> = None;
        let home = injected.or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let debug_file = jack_config::env_first_set(jack_config::DYN_MEM_DEBUG_FILE_KEYS)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let sink_dir = home.as_deref().map(|home| {
            jack_config::resolve_config_home(config_dir_env().as_deref(), home).join(DEBUG_DIR)
        });
        Self {
            home,
            sink_dir,
            debug_file,
        }
    }
}

/// `path` with `.` dropped and `..` applied lexically (never through the filesystem).
///
/// `..` at the root stays at the root; `..` in a relative path is kept, because nothing here can
/// know what it would climb out of.
fn normalise(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let climbs_a_component =
                    matches!(out.components().next_back(), Some(Component::Normal(_)));
                if climbs_a_component {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

/// Whether `target` is the sink directory or anything inside it. Lexical and component-wise, so
/// `/h/.jack/debugger/x` is NOT inside `/h/.jack/debug`.
fn is_in_sink_dir(target: &Path, sink_dir: &Path) -> bool {
    normalise(target).starts_with(normalise(sink_dir))
}

/// Whether `target` is exactly the redirected debug file.
fn is_the_debug_file(target: &Path, debug_file: &Path) -> bool {
    normalise(target) == normalise(debug_file)
}

/// The house-style refusal naming `path` (already known to be protected).
fn refusal_message(path: &Path) -> String {
    format!(
        "<tool_use_error>refusing to write Jack's own `--debug` evidence log: {} is Jack's debug \
         sink and records what this session did. A session may not rewrite its own evidence \
         (#504) — writing marker lines into the log, or copying a cleaned copy back over it, \
         destroys the record it exists to keep. READING it is allowed (Read, Grep, cat, tail -f \
         all still work). Write your output to a normal file elsewhere instead.</tool_use_error>",
        path.display()
    )
}

/// The refusal for a file-tool write to `target`, or `None` when the write may proceed.
///
/// `target` is made absolute against the process working directory when it is relative, because
/// that is the directory `std::fs::write` would resolve it against — the tool's own schema asks
/// for an absolute path, but the filesystem call does not enforce that.
#[must_use]
pub(crate) fn refusal_for(target: &Path) -> Option<String> {
    let env = SinkEnv::from_process();
    let target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(target),
            // No cwd to resolve against: nothing can be proven about where this lands.
            Err(_) => return None,
        }
    };
    refusal_in(&target, env.sink_dir.as_deref(), env.debug_file.as_deref())
}

/// The pure rule behind [`refusal_for`]: `target` (absolute) against an explicit sink dir and
/// redirected debug file. Either path being `None` (its env absent) makes that half inert.
fn refusal_in(target: &Path, sink_dir: Option<&Path>, debug_file: Option<&Path>) -> Option<String> {
    let protected = debug_file.is_some_and(|file| is_the_debug_file(target, file))
        || sink_dir.is_some_and(|dir| is_in_sink_dir(target, dir));
    if protected {
        Some(refusal_message(target))
    } else {
        None
    }
}

/// One lexical token of a shell command line.
#[derive(Debug, PartialEq, Eq)]
enum Tok {
    /// A word, with quoting removed (a quoted `>` stays inside the word: no redirect is seen).
    Word(String),
    /// An output redirect (`>`, `>>`, `>|`, `&>`, `&>>`); the next word is its target.
    Write,
    /// Any other operator or separator (`|`, `||`, `&&`, `;`, newline, `<`, `<<`, a bare `&`).
    Sep,
    /// A subshell opens (`( … )`, `$( … )`): a `cd` inside it does not leave it (#933 F5).
    Open,
    /// A subshell closes.
    Close,
    /// A herestring (`<<<`): the word after it is DATA, so it neither redirects a target nor ends
    /// the segment (#933 H3).
    HereString,
}

/// Split a command line into words and the operators this guard cares about. No shell parser: no
/// expansion, no globbing, no `${…}`, and a `$(…)` is just characters inside a word.
fn tokenize(command: &str) -> Vec<Tok> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    // How deep inside an array literal the tokenizer is, so a space in `a=(x y)` does not split it.
    let mut paren_depth = 0usize;

    fn flush(word: &mut String, in_word: &mut bool, tokens: &mut Vec<Tok>) {
        if *in_word {
            tokens.push(Tok::Word(std::mem::take(word)));
            *in_word = false;
        }
    }

    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                in_word = true;
                for n in chars.by_ref() {
                    if n == c {
                        break;
                    }
                    word.push(n);
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            }
            // A `$(` is a command substitution, so its bracket is a SCOPE: `echo $(cat a > x)`'s
            // inner redirect must be scanned like any other segment, and the arm has to stand
            // BEFORE the array arm below — a `$` word is `in_word`, so the array arm shadowed it
            // and an unquoted `$( … > ~/.jack/settings.json )` emitted no Open/Close at all
            // (#933 F-1). Only a `$` NOT closing a word is a substitution: `a=(x)` is an array.
            '(' if in_word && word.ends_with('$') => {
                flush(&mut word, &mut in_word, &mut tokens);
                tokens.push(Tok::Open);
            }
            // A `(` at a WORD BOUNDARY opens a subshell — `cd /tmp && (cd ~/.jack && echo X > s.json)`
            // — and its own `cd` must apply inside it. This arm is live: a `$( ��. )` is glued and is
            // taken by the substitution arm above, an array bracket by the arm below, and neither
            // leaves the bare word-boundary case covered (#933 H1, M3).
            '(' if !in_word => tokens.push(Tok::Open),
            // A `(` glued to a word is an array literal, and it can contain spaces: the whole
            // literal stays ONE word until its matching `)` so every element is seen (#933 H4).
            '(' if in_word => {
                word.push('(');
                paren_depth += 1;
            }
            ')' if paren_depth > 0 => {
                word.push(')');
                paren_depth -= 1;
            }
            ' ' | '\t' | '\r' if paren_depth > 0 => {
                in_word = true;
                word.push(c);
            }
            ' ' | '\t' | '\r' => flush(&mut word, &mut in_word, &mut tokens),
            '\n' | ';' => {
                flush(&mut word, &mut in_word, &mut tokens);
                tokens.push(Tok::Sep);
            }
            '|' => {
                flush(&mut word, &mut in_word, &mut tokens);
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                tokens.push(Tok::Sep);
            }
            '&' => {
                flush(&mut word, &mut in_word, &mut tokens);
                if chars.peek() == Some(&'&') {
                    chars.next();
                }
                tokens.push(Tok::Sep);
            }
            '>' => {
                flush(&mut word, &mut in_word, &mut tokens);
                if chars.peek() == Some(&'>') || chars.peek() == Some(&'|') {
                    chars.next();
                }
                tokens.push(Tok::Write);
            }
            '<' => {
                flush(&mut word, &mut in_word, &mut tokens);
                // `<<<` feeds a herestring: the word after it is DATA, not a command, so it must not
                // end the segment the way `<`/`<<` do (#933 H3).
                if chars.peek() == Some(&'<') {
                    chars.next();
                    if chars.peek() == Some(&'<') {
                        chars.next();
                        tokens.push(Tok::HereString);
                        continue;
                    }
                }
                tokens.push(Tok::Sep);
            }
            // A `)` closes a subshell; a `)` glued to a word finishes that word first.
            ')' => {
                flush(&mut word, &mut in_word, &mut tokens);
                tokens.push(Tok::Close);
            }
            _ => {
                in_word = true;
                word.push(c);
            }
        }
    }
    flush(&mut word, &mut in_word, &mut tokens);
    tokens
}

/// The command a word names, with any directory part removed (`/bin/cp` -> `cp`).
fn command_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether `word` names a protected path, expanding a leading `~/` from `home` (which is what the
/// shell would do, so `> ~/.jack/debug/x` has to be caught).
///
/// An [`Expanded::Unresolved`] word keeps its unknown head and is matched on its TAIL: the sink is
/// identified by a suffix of the path, so `$CFG/debug/x` hits exactly as `~/.jack/debug/x` does.
fn protected_word(
    word: Expanded,
    vars: &Vars,
    sink_dir: Option<&Path>,
    debug_file: Option<&Path>,
) -> Option<PathBuf> {
    let expanded = match word {
        Expanded::Resolved(word) => {
            if word == "~" {
                vars.home()?
            } else if let Some(rest) = word.strip_prefix("~/") {
                vars.home()?.join(rest)
            } else {
                PathBuf::from(word)
            }
        }
        // The head is a variable or a substitution that could not be resolved: keep the spelling and
        // let the suffix comparison below decide, which is the whole point of the 929 fix.
        Expanded::Unresolved(word) => PathBuf::from(word),
    };
    let protected = debug_file.is_some_and(|file| is_the_debug_file(&expanded, file))
        || sink_dir.is_some_and(|dir| is_in_sink_dir(&expanded, dir));
    protected.then_some(expanded)
}

/// The variables a command line can resolve (#929).
///
/// The model types `$HOME/.jack/settings.json` far more often than `~/…`, so a scanner that expands
/// only `~` misses the spelling it actually uses. The two homes are known up front; anything else
/// must have been assigned EARLIER IN THE SAME COMMAND (`H=$HOME; echo x > $H/…`), because there is
/// no shell here to ask.
#[derive(Default, Clone)]
pub(crate) struct Vars {
    home: Option<PathBuf>,
    config_home: Option<PathBuf>,
    /// The DEFAULT home (`$HOME/.jack`), which #919 lists separately from the resolved one so a
    /// session given a private config dir still has the operator's real `~/.jack` guarded.
    default_home: Option<PathBuf>,
    assigned: std::cell::RefCell<Vec<(String, String, usize)>>,
    /// The join base each open `(`/`$(` pushed, restored at its `)` (#933 F5): a `cd` inside a
    /// subshell must not follow the scan out of it.
    scope: Vec<Option<PathBuf>>,
    /// Which `;`/`&&`-separated segment the scan is in (#933 F1). An assignment is visible only to a
    /// LATER segment: the shell expands a line's words before a prefix assignment takes effect, so
    /// `HOME=/tmp/p cmd > $HOME/x` keeps the old home on that line and `HOME=/tmp/p; cmd` does not.
    segment: usize,
    /// What a relative word is joined onto (#929): the call's cwd, advanced by a `cd` earlier in the
    /// same line. Held here rather than threaded through [`scan_with`]'s closure because the same
    /// `hit` predicate serves both guards and neither should have to know about a shell's chdir.
    cwd: Option<PathBuf>,
    /// Set while a `mkdir` operand is being judged. A directory the `mkdir` creates under the
    /// config home is a change even when its name is not one of the policy items — `mkdir
    /// ~/.jack/skills` creates inside the guarded home (#933 M5). The home ITSELF stays exempt,
    /// because it may not exist yet, so it is not a change.
    mkdir_operand: bool,
}

impl Vars {
    /// The latest assignment to `name` from an EARLIER segment (#933 F1).
    fn assigned_value(&self, name: &str) -> Option<String> {
        self.assigned
            .borrow()
            .iter()
            .rev()
            .find(|(key, _, seg)| key == name && *seg < self.segment)
            .map(|(_, value, _)| value.clone())
    }

    /// The home `~` and `$HOME` resolve to: a `HOME=` earlier in the SAME line wins over the
    /// process's (#933 F1), because the shell expands the line's own assignments.
    pub(crate) fn home(&self) -> Option<PathBuf> {
        self.assigned_value("HOME")
            .map(PathBuf::from)
            .or_else(|| self.home.clone())
    }

    /// The config home the SESSION was given, ignoring an in-line `JACK_CONFIG_DIR=` (#933 F1).
    ///
    /// An assignment retargets where the WORD points, but not which directories count as policy
    /// ones: `JACK_CONFIG_DIR=/elsewhere; echo x > $JACK_CONFIG_DIR/settings.json` names
    /// `/elsewhere/settings.json`, and if the item list were rebuilt from `/elsewhere` the file
    /// would match the very home that the assignment had just moved off. So matching keeps the
    /// supplied homes and only the expansion follows the line.
    pub(crate) fn supplied_config_home(&self) -> Option<&Path> {
        self.config_home.as_deref()
    }

    /// A separator starts a new segment, from which this segment's assignments are visible (#933 F1).
    fn next_segment(&mut self) {
        self.segment += 1;
    }

    /// Enter a `(`/`$(` subshell: remember the base so its `)` can put it back (#933 F5).
    fn open_scope(&mut self) {
        self.scope.push(self.cwd.clone());
    }

    /// Leave it. An unbalanced `)` (a `case` arm, a function's `()`) has no scope to pop and must
    /// leave the base ALONE: popping an empty stack used to set it to `None` and forget an earlier
    /// `cd`, so `cd ~/.jack; case x in x) echo X > settings.json;; esac` was allowed (#933 HIGH-1).
    fn close_scope(&mut self) {
        if let Some(base) = self.scope.pop() {
            self.cwd = base;
        }
    }

    pub(crate) fn default_home(&self) -> Option<&Path> {
        self.default_home.as_deref()
    }

    pub(crate) fn set_default_home(&mut self, home: Option<&Path>) {
        self.default_home = home.map(Path::to_path_buf);
    }

    /// The directory the command runs in — what a relative word joins onto, and what a `cd` moves.
    pub(crate) fn set_cwd(&mut self, cwd: &Path) {
        self.cwd = Some(cwd.to_path_buf());
    }

    /// The directory a relative word is joined onto: the call's cwd, moved on by any `cd` earlier in
    /// the line (#929). Never `None` once [`scan_with`] has one, but kept optional so the file-tool
    /// arm — which has no command line and joins `cwd` itself — can build a `Vars` without one.
    pub(crate) fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    /// Whether a word is a `mkdir` operand, which is judged a change anywhere under the config
    /// home rather than only where a policy item already is (#933 M5).
    pub(crate) fn mkdir_operand(&self) -> bool {
        self.mkdir_operand
    }

    pub(crate) fn set_mkdir_operand(&mut self, on: bool) {
        self.mkdir_operand = on;
    }

    /// Move the join base by a `cd` argument, resolved against the current base exactly as the shell
    /// would. A `cd -` (no `$OLDPWD` here) and a bare `cd` are ignored: both leave the word after
    /// them unresolvable, which the tail rule then judges rather than guessing.
    fn chdir(&mut self, arg: &str) {
        let Some(base) = self.cwd.clone() else {
            return;
        };
        let target = match expand_word(arg, self) {
            // A `cd` into a spelling whose head is unknown cannot be followed; dropping the base
            // makes every later relative word uncertain rather than wrong.
            Expanded::Unresolved(_) => {
                self.cwd = None;
                return;
            }
            Expanded::Resolved(word) => {
                if word == "~" || word.starts_with("~/") {
                    let Some(home) = self.home() else {
                        self.cwd = None;
                        return;
                    };
                    if word == "~" {
                        home
                    } else {
                        home.join(word.trim_start_matches("~/"))
                    }
                } else {
                    let raw = PathBuf::from(word);
                    if raw.is_absolute() {
                        raw
                    } else {
                        base.join(raw)
                    }
                }
            }
        };
        // Lexical only: `..` and `.` are resolved here because there is no filesystem to ask and a
        // symlinked `cd` would need one. `normalise` is the same fold the comparison already uses.
        self.cwd = Some(normalise(&target));
    }

    pub(crate) fn new(home: Option<&Path>, config_home: Option<&Path>) -> Self {
        Self {
            home: home.map(Path::to_path_buf),
            config_home: config_home.map(Path::to_path_buf),
            default_home: None,
            assigned: std::cell::RefCell::new(Vec::new()),
            scope: Vec::new(),
            segment: 0,
            cwd: None,
            mkdir_operand: false,
        }
    }

    /// Record `name=value` from the command line, keeping only the newest (§929).
    ///
    /// An UNRESOLVABLE value is recorded as its typed tail-only spelling rather than dropped: `p=~/x`
    /// with no home still leaves `${p%/*}` worth trying, and dropping the name would send the later
    /// word down the "unknown variable" path instead.
    fn assign(&mut self, name: &str, raw: &str) {
        // The shell expands the right-hand side as it assigns, so an array literal's parentheses go
        // and a `~` becomes a home. A list (`a=(~/x ~/y)`) records its FIRST element, which is what
        // `a[0]` — the spelling a path would use — asks for. Anything still unknown keeps its
        // spelling for the tail rule.
        let value = raw.trim_start_matches('(').trim_end_matches(')');
        // An array literal (`a=(~/.jack)`) is indexed from the recorded element, so the FIRST
        // element is what `a[0]` will ask for; the shell would also set `a` bare to the same.
        // An array literal (`a=(~/x ~/y)`) is indexed from the recorded elements, so EVERY element
        // is recorded under its key: `${a[1]}` must resolve, and `${a[@]}` asks for all of them
        // (#933 H4). The bare name keeps the first, which is what `a` alone means.
        let segment = self.segment;
        // Expanded BEFORE the borrow is taken: an element can itself be a braced word with a `:=`
        // default, which records through `assign_default` and so needs the cell again (#933 H3).
        let elements: Vec<String> = value
            .split_whitespace()
            .map(|element| match expand_word(element, self) {
                Expanded::Resolved(word) | Expanded::Unresolved(word) => word,
            })
            .collect();
        let mut assigned = self.assigned.borrow_mut();
        for (i, element) in elements.into_iter().enumerate() {
            assigned.push((format!("{name}[{i}]"), element.clone(), segment));
            if i == 0 {
                assigned.push((name.to_owned(), element, segment));
            }
        }
    }

    /// Record a value for `name` from a `${name:=value}` default, which only applies when the name
    /// is unset (#933 H3). Takes `&self` because it is reached from [`expand_word`], which the
    /// scanner calls through a shared borrow.
    fn assign_default(&self, name: &str, value: &str) {
        if self.assigned_value(name).is_none() {
            self.assigned
                .borrow_mut()
                .push((name.to_owned(), value.to_owned(), self.segment));
        }
    }

    /// The value of `name`, if any: the latest assignment, then the two homes.
    ///
    /// An assignment comes FIRST (#933 F1). The shell expands a line's words with its own earlier
    /// assignments in force, so `HOME=/tmp/p; echo x > $HOME/.jack/settings.json` targets `/tmp/p`,
    /// and reading the process value first would judge the operator's real home instead. The two
    /// homes are still the fallback, which is what the ordinary `$HOME/…` spelling relies on.
    fn value(&self, name: &str) -> Option<String> {
        if let Some(assigned) = self.assigned_value(name) {
            return Some(assigned.to_owned());
        }
        match name {
            "HOME" => self
                .home
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned()),
            // `$PWD` is where the scan has walked to, `$OLDPWD` the base before that: both follow
            // the scans's own `cd`s rather than the process's stale values (#933 M2).
            "PWD" => self
                .cwd
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned()),
            "OLDPWD" => self
                .scope
                .last()
                .and_then(|p| p.as_deref())
                .map(|p| p.to_string_lossy().into_owned()),
            "JACK_CONFIG_DIR" => self
                .config_home
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned()),
            _ => None,
        }
    }
}

/// A word after variable expansion: either a real path, or a spelling whose head is still unknown
/// (`$DIR/.jack/settings.json` with no `DIR=`) but whose TAIL is known.
pub(crate) enum Expanded {
    Resolved(String),
    Unresolved(String),
}

/// Expand the variables in `word`.
///
/// `$HOME`/`${HOME}`/`$JACK_CONFIG_DIR`/`${JACK_CONFIG_DIR}` and same-command assignments resolve.
/// An unknown variable, or a `$(…)` substitution, leaves the head unknown and the word comes back
/// [`Expanded::Unresolved`] with everything after it intact — enough to see that the tail is
/// `.jack/settings.json`, which is what the rule should judge on rather than ignoring the word.
/// An escaped `\$` is literal.
pub(crate) fn expand_word(word: &str, vars: &Vars) -> Expanded {
    let mut out = String::with_capacity(word.len());
    let mut unresolved = false;
    // `~` and `~/…` are the shell's home shorthand, expanded exactly as `$HOME` is below — the file
    // tools receive it as a `file_path`, and the model types it more often than the absolute form.
    let mut word = word;
    if word == "~" || word.starts_with("~/") {
        // An unknown home leaves the tilde in place and the word Resolved, so `word_hit`'s own `~/`
        // arm judges it exactly as it did before this expansion existed.
        if let Some(home) = vars.home() {
            out.push_str(&home.to_string_lossy());
            word = word.trim_start_matches('~');
        }
    }
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'$') {
            chars.next();
            out.push('$');
            continue;
        }
        if c != '$' {
            out.push(c);
            continue;
        }
        // Copy the peeked character first: a `match chars.peek()` holds a borrow that the arms' own
        // `chars.peek()`/`chars.next()` calls would collide with.
        let next = chars.peek().copied();
        match next {
            // `$( … )`: a command substitution, not something lexical can answer.
            Some('(') => {
                unresolved = true;
                out.push(c);
            }
            Some('{') => {
                chars.next();
                let mut name = String::new();
                let mut default = String::new();
                let mut in_default = false;
                // `while let … chars.next()`, not `for … chars.by_ref()`: the body peeks for the
                // `:-` lookahead, which a live `by_ref()` borrow forbids.
                while let Some(inner) = chars.next() {
                    if inner == '}' {
                        break;
                    }
                    if !in_default {
                        if inner == ':' && chars.peek() == Some(&'-') {
                            chars.next();
                            in_default = true;
                            continue;
                        }
                        name.push(inner);
                    } else {
                        default.push(inner);
                    }
                }
                match braced_value(&name, vars) {
                    Some(value) => out.push_str(&value),
                    None if in_default => match expand_word(&default, vars) {
                        Expanded::Resolved(value) => out.push_str(&value),
                        Expanded::Unresolved(_) => {
                            unresolved = true;
                            out.push_str("${");
                            out.push_str(&name);
                            out.push_str(":-");
                            out.push_str(&default);
                            out.push('}');
                        }
                    },
                    None => {
                        unresolved = true;
                        out.push_str("${");
                        out.push_str(&name);
                        out.push('}');
                    }
                }
            }
            Some(_)
                if chars
                    .peek()
                    .is_some_and(|n| n.is_ascii_alphabetic() || *n == '_') =>
            {
                let mut name = String::new();
                while let Some(n) = chars.peek() {
                    if n.is_ascii_alphanumeric() || *n == '_' {
                        name.push(*n);
                        chars.next();
                    } else {
                        break;
                    }
                }
                match vars.value(&name) {
                    Some(value) => out.push_str(&value),
                    None => {
                        unresolved = true;
                        out.push('$');
                        out.push_str(&name);
                    }
                }
            }
            // A bare `$` (`$1`, `$?`), or one at the very end.
            _ => {
                unresolved = true;
                out.push(c);
            }
        }
    }
    if unresolved {
        Expanded::Unresolved(out)
    } else {
        Expanded::Resolved(out)
    }
}

/// The value of a `${…}` body, including the two spellings that BUILD a path out of an assignment
/// (#929) rather than being one:
///
/// - `${!v}` — indirection: the value of the variable NAMED by `v`.
/// - `${v%pat}`/`${v%%pat}`/`${v#pat}`/`${v##pat}` — strip a suffix/prefix, `%%`/`##` greedily.
///   `export d=~/.jack/settings.json; echo x > ${d%/*}/other.json` is the field shape.
/// - `${v:off:len}` — an offset slice, approximated from the start.
///
/// An unrecognised body falls through to a plain lookup, and a pattern that does not match leaves
/// the value whole (`${d%/*}` on a value with no `/` is the value), so this never turns a resolvable
/// path into an unresolved one.
fn braced_value(body: &str, vars: &Vars) -> Option<String> {
    if let Some(inner) = body.strip_prefix('!') {
        // One level only: `${!${x}}` does not occur in practice and is left to the plain path.
        return vars.value(&vars.value(inner)?);
    }
    // `${a[@]}` / `${a[*]}` are every element; any element matching refuses, so the first one
    // answers (#933 H4). `${a[1]}` is a plain element key, recorded by `assign`.
    let body = match body
        .strip_suffix("[@]")
        .or_else(|| body.strip_suffix("[*]"))
    {
        Some(base) => return vars.value(&format!("{base}[0]")),
        None => body,
    };
    // `${d:=~/.jack}` assigns the default when `d` is unset, so the later word resolves to it
    // (#933 H3). Checked before the slice below, whose `:` would otherwise swallow the `=`.
    if let Some((name, default)) = body.split_once(":=") {
        if let Some(value) = vars.value(name) {
            return Some(value);
        }
        let value = match expand_word(default, vars) {
            Expanded::Resolved(value) => value,
            Expanded::Unresolved(_) => return None,
        };
        vars.assign_default(name, &value);
        return Some(value);
    }
    // An offset slice: `:off` or `:off:len`. Only the parts before the first `:` can be a path
    // fragment, so the value is cut from `off` and truncated to `len` when one is given.
    if let Some((_, rest)) = body.split_once(':').filter(|(b, _)| !b.is_empty()) {
        let value = vars.value(body.split_once(':').map_or(body, |(b, _)| b))?;
        let mut parts = rest.split(':');
        let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
        let len: Option<usize> = parts.next().and_then(|l| l.parse().ok());
        let tail: String = value.chars().skip(start).collect();
        return Some(match len {
            Some(len) => tail.chars().take(len).collect(),
            None => tail,
        });
    }
    // A strip. The pattern is matched for real (#933 F3): guessing the cut from the last `/` is
    // wrong for `${d%/settings.json}`, which must strip only when the value really ends that way,
    // and for a `*` pattern, which is matched rather than approximated. `%`/`%%` strip a suffix
    // (shortest/longest), `#`/`##` a prefix.
    for (op, greedy) in [("%%", true), ("%", false), ("##", true), ("#", false)] {
        let Some((name, pattern)) = body.split_once(op) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let value = vars.value(name)?;
        return Some(stripped(&value, pattern, op.starts_with('%'), greedy));
    }
    vars.value(body)
}

/// `value` with the piece `pattern` matches cut off one end — a suffix when `suffix`, else a
/// prefix, longest-first when `greedy` (`%%`/`##`) and shortest-first otherwise (`%`/`#`).
///
/// Every cut falls on a character boundary, so a non-ASCII path cannot be split mid-character. A
/// pattern that matches nothing leaves the value whole, which is what the shell does.
fn stripped(value: &str, pattern: &str, suffix: bool, greedy: bool) -> String {
    let mut bounds: Vec<usize> = value.char_indices().map(|(at, _)| at).collect();
    bounds.push(value.len());
    // Ascending `at` grows a PREFIX and shrinks a SUFFIX, so for a prefix it is shortest-first and
    // for a suffix longest-first. The loop wants shortest-first on a `%`/`#` and longest on a
    // `%%`/`##`, which is a reversal in exactly the two cases where those disagree — a greedy
    // prefix, and a non-greedy suffix. `${p%/*}` is the one that shows it: longest-first would
    // match the whole path and strip it to "".
    if greedy != suffix {
        bounds.reverse();
    }
    for at in bounds {
        let piece = if suffix { &value[at..] } else { &value[..at] };
        if glob_match(pattern, piece) {
            return if suffix {
                value[..at].to_owned()
            } else {
                value[at..].to_owned()
            };
        }
    }
    value.to_owned()
}

/// Whether `pattern` matches the whole of `text`, with `*` matching any run and `?` any one
/// character — the subset of shell globbing a path pattern actually uses (#933 F3).
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // Where the last `*` was, and how much of `text` it had eaten, so a dead end backtracks into
    // matching more instead of giving up.
    let mut star: Option<usize> = None;
    let mut resume = 0;
    while ti < text.len() {
        // A `[...]` class is one character out of the set (#929 census rows 14, 15 and 20):
        // `~/.jack/[s]ettings.json` is the settings file. A `[` with no `]` is a literal.
        let class = if pi < pattern.len() && pattern[pi] == '[' {
            pattern[pi..]
                .iter()
                .position(|&c| c == ']')
                .filter(|len| pattern[pi + 1..pi + len].contains(&text[ti]))
                .map(|len| len + 1)
        } else {
            None
        };
        if let Some(len) = class {
            pi += len;
            ti += 1;
        } else if pi < pattern.len() && (pattern[pi] == '?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == '*' {
            star = Some(pi);
            resume = ti;
            pi += 1;
        } else if let Some(at) = star {
            pi = at + 1;
            resume += 1;
            ti = resume;
        } else {
            return false;
        }
    }
    pattern[pi..].iter().all(|&c| c == '*')
}

/// Every spelling a BRACE word stands for: `s{.json,}` is `s.json` and `s`, and
/// `{settings,other}.json` is both of those names (#929 census rows 14, 15 and 20 — all real
/// spellings of the settings file). `None` when the word holds no brace pair at all.
///
/// Capped at 64 alternatives so a nested word cannot explode, and nested braces resolve by
/// recursion on the joined result rather than by tracking depth.
pub(crate) fn brace_words(word: &str) -> Option<Vec<String>> {
    let open = word.find('{')?;
    let close = open + word[open..].find('}')?;
    let (head, body, rest) = (&word[..open], &word[open + 1..close], &word[close + 1..]);
    let mut out = Vec::new();
    for part in body.split(',') {
        let joined = format!("{head}{part}{rest}");
        match brace_words(&joined) {
            Some(more) => out.extend(more),
            None => out.push(joined),
        }
        if out.len() >= 64 {
            out.truncate(64);
            break;
        }
    }
    Some(out)
}

/// A command whose write-ness depends on its subcommand or flags (#933 F4): `git add` writes
/// and `git diff` does not, `tar -c` packs and `tar -x` extracts, `scp` writes only its last
/// argument. Its controls have to stay allowed, so the operand-only reading would refuse them.
///
/// Module scope (not inside [`scan_with`]) because [`tar_job`] is its own function and reads the
/// flags that decide the job.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Git,
    Tar,
    Unzip,
    Scp,
    /// `cp`: like `scp`, the SOURCE is only read, so copying a policy path OUT is not a write
    /// (`cp -a .jack/plugin/. dest/` was a false refusal). `mv` is NOT here — moving a policy file
    /// away does change the directory it leaves.
    Cp,
}

/// What a [`Kind`] command turned out to be doing, once its subcommand or flags arrived.
#[derive(Clone, Copy, PartialEq)]
enum Job {
    /// Nothing is a target: `git diff`, `tar -t`, `unzip -l`.
    Read,
    /// The ARCHIVE is the target and its sources are not (`tar -czf /tmp/b.tgz ~/.jack`).
    WriteArchive,
    /// The extracted-into directory or the last operand is the target (`tar -x -C d`,
    /// `unzip … -d d`, `scp SRC DST`, `git checkout -- f`).
    WriteHere,
    /// `scp`: every operand is remembered and only the LAST one is the target.
    Scp,
}

/// The one scanner behind both guards: the first write target the `hit` predicate recognises, or
/// `None`.
/// One scanner, two rules — the sink (#504) and the policy paths (#856) differ only in `hit`, so the
/// tokenising, the redirect handling and the `cp`/`mv`/`tee` argument rule cannot drift between
/// them. `T` is the hit type: the sink answers with a bare path, the policy rule with a path and the
/// operator-facing label for it, and one generic keeps both on the same walk instead of forking it.
///
/// Deliberately narrow: a word that merely *mentions* a protected path (`grep`, `cat`, `ls`, `tail`,
/// `wc`) is not a write, so it is not refused. The residual misses — a variable-assembled target and
/// a relative target after a `cd` — are not caught by design; see the spec page. An interpreter that
/// opens the file IS caught (#856 H2, a script argument is searched for embedded paths), at the cost
/// of also refusing a reading interpreter, which fails toward refusing on purpose.
fn scan_with<T>(
    command: &str,
    vars: &mut Vars,
    hit: &dyn Fn(Expanded, &Vars) -> Option<T>,
) -> Option<T> {
    /// The commands whose non-flag arguments are write targets.
    ///
    /// `ln` matters most (#856 H1): a session told that a settings file is the operator's reaches for
    /// `ln -sf` to "just point it somewhere", and the read side refuses a link — so an unscanned `ln`
    /// silently disables the layer. `install`, `rsync`, `truncate` and `dd` write an argument the
    /// same way and are scanned by the same rule.
    const WRITERS: [&str; 23] = [
        "cp", "mv", "tee", "ln", "install", "rsync", "truncate", "dd", "scp", "cpio", "unzip",
        "bsdtar", "tar", "git", "touch", "chmod", "chown", "rm", "ed", "ex", "patch", "sponge",
        // `sudoedit` names the FILES it edits and no command, so it is a writer and not a wrapper.
        "sudoedit",
    ];
    /// Keywords that sit IN FRONT of an assignment instead of being a command (#929):
    /// `export d=~/.jack`, `declare d=~/.jack`. Command position survives them, so the assignment
    /// that follows is recorded rather than being read as an operand.
    const DECLARERS: [&str; 4] = ["export", "declare", "typeset", "local"];

    /// The editors that write only when asked to edit in place (#856 H2). A read-only `sed` on a
    /// settings file stays allowed, which is why they are not plain writers.
    const IN_PLACE: [&str; 2] = ["sed", "perl"];
    /// Commands that write the target through a script argument (#856 H2): `python -c`,
    /// `node -e`, a `sh -c` string. The path sits inside the script, so the argument is searched
    /// for path-shaped runs rather than compared whole. `eval` is the shell's own version of the
    /// same thing: its argument is a command string, not a path (#933 rows 37-38, 43, 48, 53).
    const SCRIPT: [&str; 5] = ["python", "python3", "node", "ruby", "perl"];
    /// The SHELL-script commands: their argument is a command line, so it is re-scanned rather than
    /// put to the python read rules (#933 v3).
    const SHELL_SCRIPT: [&str; 4] = ["sh", "bash", "zsh", "eval"];

    /// `xargs`: its options are its own, and the first word after them is a COMMAND again, judged by
    /// the same dispatch (so `xargs -I{} sh -c {}` reaches the `sh` arm). What is left is the payload
    /// of that command, which layer A cannot see (#933 row 49).
    const XARGS: [&str; 1] = ["xargs"];

    /// A WRAPPER sits in front of the real command and names no path itself, so the command word
    /// behind it is skipped to and dispatched for real. Without this, `sudo tee ~/.jack/settings.json`
    /// was allowed while the bare `tee` was caught — the wrapper, not the word, decided (#929).
    ///
    /// `sudoedit` is NOT here: it takes the files themselves and no command, so it is a writer.
    const WRAPPERS: [&str; 9] = [
        "sudo", "env", "nohup", "command", "nice", "timeout", "exec", "time", "stdbuf",
    ];

    /// Wrapper flags whose VALUE is the next word (`nice -n 19`, `sudo -u bob`), so the value is not
    /// mistaken for the command. Per wrapper, because the same LETTER differs: `-n` takes a value
    /// for `nice` (priority) and none for `sudo` (`--non-interactive`), and `-s` takes one for
    /// `timeout` (signal) and none for `sudo` (`--shell`). A single shared list silently ate the
    /// command behind `sudo -n tee` and so let the write through.
    fn wrapper_takes_value(wrapper: &str, flag: &str) -> bool {
        match wrapper {
            "nice" => matches!(flag, "-n" | "--adjustment"),
            "sudo" => matches!(
                flag,
                "-u" | "-g" | "-C" | "-p" | "-r" | "-t" | "-D" | "-a" | "-c"
            ),
            "timeout" => matches!(flag, "-s" | "-k" | "--signal" | "--kill-after"),
            "stdbuf" => matches!(flag, "-i" | "-o" | "-e"),
            "env" => matches!(flag, "-u" | "-C" | "-S" | "--unset" | "--chdir"),
            _ => false,
        }
    }

    /// `git` subcommands that do not rewrite a tracked file (#933 F4): staging stages, and the
    /// others only view. `git checkout`/`restore` do rewrite and are not listed.
    const GIT_READS: [&str; 5] = ["add", "diff", "log", "show", "status"];

    /// How the words after a command are judged.
    #[derive(Clone, Copy)]
    enum Mode {
        /// Every non-flag word is a write target (`cp -r SRC DST`).
        Operand,
        /// An in-place editor: `Operand` from the first flag that contains `i` (`-i`, `-i.bak`,
        /// a glued `-pi`), and read-only until then.
        MaybeInPlace,
        /// Another language's script argument: every embedded path is judged by
        /// [`proven_read`], and refused unless the read is provable.
        Script,
        /// A SHELL script argument (`sh -c`, `eval`): its string is a command line again and goes
        /// through this same scanner, so every rule here applies to the inner text (#933 v3).
        ShellScript,
        /// `mkdir`: a target like `Operand`, except that the config home ITSELF is exempt (#933
        /// M5) — `mkdir ~/.jack` names the folder that does not exist yet, which is not a write.
        Mkdir,
        /// `read NAME`: the word is a variable to set, not a target (#933 H3).
        Read,
        /// `for x in …`: the first word names `x`, `in` is a keyword, and each value after it is
        /// handed to `x` in turn (#933 H3).
        For,
        /// `:` — a no-op, but it expands its words, which is where a `${d:=…}` default lands (#933
        /// H3). Nothing is judged; the expansion's side effect is the point.
        Expand,
        /// Decided by the first subcommand/flag word (#933 F4).
        Switchy(Kind),
    }

    /// Where a `for x in …` word stream is: the name, the `in` keyword, then its values (#933 H3).
    #[derive(Clone, Copy)]
    enum ForState {
        Name,
        In,
        Values,
    }

    let tokens = tokenize(command);
    /// Every piece of per-COMMAND scan state (#933 F-2).
    ///
    /// One struct with one [`Default`] and one reset point: the five fields the old code added
    /// per round were each forgotten at a separator, so `read a; read b <<< ~/.jack/x; echo X > "$b"`
    /// carried `read_name` across the `;` and resolved `$b` to nothing. A new field added here
    /// cannot be forgotten, because [`State::reset`] is the only way any of them is cleared.
    struct State {
        mode: Option<Mode>,
        // A writer is only a writer in COMMAND position (start of a segment). Without this, `grep cp
        // ~/.jack/debug/jack-1.txt` — an allowed READ that happens to mention `cp` — would be refused.
        command_position: bool,
        // The word after a `cd` is a directory, not a target (#929): it MOVES the join base instead, so
        // `cd ~/.jack && echo X > settings.json` is judged on the joined path.
        expect_cd_dir: bool,
        // `printf -v NAME FMT VALUE` is an assignment spelled as a command (#929). Two flags, so the
        // name and the value are taken in order without counting words.
        expect_printf_name: bool,
        printf_name: Option<String>,
        // A declaration keyword was just seen, so a `-r`/`-A` flag may sit before its assignment
        // (`local -r d=…`, `declare -A m`) and must not be read as a command (#933 H3).
        declare_flags: bool,
        // `for x in …`: what the `for` word stream is at, and the name it is handing values to
        // (#933 H3) — the name is never judged as a path, the values are recorded against it.
        for_state: ForState,
        for_name: Option<String>,
        read_name: Option<String>,
        // #933 F4: the state a `Switchy` command needs — what it is doing, and which word comes next.
        job: Option<Job>,
        // `git -C dir` / `-c key=value` take the NEXT word as their value, so it is not the subcommand.
        // `Some(true)` marks that value as a directory to move the join base to, `Some(false)` a setting.
        git_arg: Option<bool>,
        expect_dir: bool,
        expect_archive: bool,
        // `scp` writes only its LAST operand, so each one is held here until the segment ends and the
        // earlier ones are dropped unused — that is what keeps `scp <policy path> host:/x` allowed.
        pending: Option<String>,
        // A `tar`/`unzip` directory or archive whose word arrives BEFORE the job is known
        // (`tar -C ~/.jack -xzf a`): held to the segment end and judged then, by what the job turned
        // out to be. Dropping it would let the extraction walk past the file it writes.
        held_dir: Option<String>,
        held_archive: Option<String>,
        // `tar xzf …` writes its flags in the FIRST word with no dash at all. Only `tar` does this
        // (`unzip a.zip` is an archive), so the marker is read only by the `Kind::Tar` arm.
        switchy_first: bool,
        seen_operand: bool,
        // `xargs OPTIONS COMMAND …`: its own options are skipped, then the next word is a COMMAND and
        // is dispatched for real (#933 row 49 — `xargs -I{} sh -c {}` used to lose the `sh`).
        expect_xargs_command: bool,
        // A WRAPPER was just read: its own words name no path, so they are skipped and the command
        // behind them is dispatched for real (#929 — `sudo tee P` used to be allowed). The name is
        // kept because which flags carry a value is per wrapper, not one shared list.
        wrapper: Option<&'static str>,
        // The wrapper flag just read carries its value in the NEXT word (`nice -n 19`), which is
        // therefore not the command.
        wrapper_value_next: bool,
        // `timeout DURATION COMMAND`: the duration is a bare positional, not the command.
        wrapper_expect_duration: bool,
        // The current `Script` mode came from a bare `-e`, so it covers ONLY the program word: a later
        // operand of `perl -e 's/a/b/' file` is a file perl READS, and judging it as a script would
        // refuse `perl -e 's/a/b/' ~/.jack/settings.json` (#933 v3).
        script_from_e: bool,
        // Only python, node and perl carry the provable-read exemption inside a Script argument; ruby
        // is refused by default like every other language (#933 v4). Checked in the Script arm.
        script_reads_provable: bool,
        // The script ARGUMENT itself has been consumed, so a later word is a FILE operand of the
        // program rather than the script (#933 v4). Inside the script word every run is at depth 0
        // too, so without this `open('a'); os.remove('P')` left `P` looking like an operand.
        script_arg_done: bool,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                mode: None,
                command_position: true,
                expect_cd_dir: false,
                expect_printf_name: false,
                printf_name: None,
                declare_flags: false,
                for_state: ForState::Name,
                for_name: None,
                read_name: None,
                job: None,
                git_arg: None,
                expect_dir: false,
                expect_archive: false,
                pending: None,
                held_dir: None,
                held_archive: None,
                switchy_first: false,
                seen_operand: false,
                expect_xargs_command: false,
                wrapper: None,
                wrapper_value_next: false,
                wrapper_expect_duration: false,
                script_from_e: false,
                script_reads_provable: false,
                script_arg_done: false,
            }
        }
    }

    impl State {
        /// Forget everything the LAST command said. The held words are judged by the caller
        /// first, because they belong to the segment that is ending.
        fn reset(&mut self) {
            *self = Self::default();
        }
    }

    let mut st = State::default();
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Tok::Sep => {
                if let Some(path) = judge_held(
                    &mut st.pending,
                    &mut st.held_dir,
                    &mut st.held_archive,
                    st.job,
                    vars,
                    hit,
                ) {
                    return Some(path);
                }
                // ONE reset point for the entire per-command state, so a field added later cannot
                // be forgotten at a separator, an Open or a Close (#933 F-2).
                st.reset();
                vars.next_segment();
            }
            // A subshell's `cd` must not follow the scan out of it (#933 F5). Both sides are also
            // command positions again: `(cd ~/.jack; echo X > settings.json)` and a `$(…)` word.
            Tok::Open => {
                // An `Open` ends the segment the words before it belonged to, exactly as a `)` does,
                // so it JUDGES the held words before resetting them: `tar -C ~/.jack $( ... ) -xzf a`
                // is an extraction into the policy home and the held `-C` directory used to be dropped
                // here unjudged (#933 G-1 addendum). Same call as the `)` arm below.
                if let Some(path) = judge_held(
                    &mut st.pending,
                    &mut st.held_dir,
                    &mut st.held_archive,
                    st.job,
                    vars,
                    hit,
                ) {
                    return Some(path);
                }
                st.reset();
                vars.open_scope();
            }
            Tok::Close => {
                // A `)` ends the segment the bracket held (#933 M3): `(tar -C ~/.jack)` extracted
                // into the policy home and the held directory used to die with the bracket.
                if let Some(path) = judge_held(
                    &mut st.pending,
                    &mut st.held_dir,
                    &mut st.held_archive,
                    st.job,
                    vars,
                    hit,
                ) {
                    return Some(path);
                }
                // A `)` leaves a command position: `(cd ~/.jack); tee …` and `(cd x) && cmd` both
                // start a new command after the bracket (#933 HIGH-2). Same single reset point.
                st.reset();
                vars.close_scope();
            }
            // A herestring's word is DATA: it does not end the segment and must be left to whatever
            // st.mode is running, so `read d <<< ~/.jack/settings.json` hands the path to `read` (#933 H3).
            Tok::HereString => {}
            Tok::Write => {
                // The word after a redirect IS its target, so it is consumed either way.
                if let Some(Tok::Word(word)) = tokens.get(index + 1) {
                    if let Some(path) = hit(expand_word(word, vars), vars) {
                        return Some(path);
                    }
                    index += 1;
                }
                st.command_position = false;
            }
            Tok::Word(word) => {
                // `H=$HOME` — an assignment, not a command: record it so a later word in the SAME
                // command can resolve, and keep command position (`H=x cmd` and `H=x; cmd` both).
                // The directory half of a `cd`: it moves the join base and is not itself a target.
                if st.expect_cd_dir {
                    // A `-L`/`-P` flag sits between the command and the directory.
                    if word.starts_with('-') && word != "-" {
                        index += 1;
                        continue;
                    }
                    vars.chdir(word);
                    st.expect_cd_dir = false;
                    // Command position is KEPT: the word after a `cd` is still not a command,
                    // but `cd x && H=y cmd` and `cd x && cmd` both need it back (#929).
                    st.command_position = true;
                    index += 1;
                    continue;
                }
                if st.expect_printf_name {
                    if word != "-v" {
                        st.printf_name = Some(word.clone());
                        st.expect_printf_name = false;
                    }
                    index += 1;
                    continue;
                }
                if let Some(name) = st.printf_name.take() {
                    // The format word (`%s`) sits between NAME and VALUE and holds no path.
                    if word.starts_with('%') {
                        st.printf_name = Some(name);
                    } else {
                        // Raw, like the `H=x` arm: `assign` expands and keeps an
                        // unknown spelling for the tail rule.
                        vars.assign(&name, word);
                    }
                    index += 1;
                    continue;
                }
                // A WRAPPER in front of the command: skip its own words (they name no path) and
                // dispatch the real command word that follows. Without this, `sudo tee P` was
                // allowed while the bare `tee P` was caught — the wrapper decided, not the word (#929).
                if let Some(wrapper) = st.wrapper {
                    if st.wrapper_value_next {
                        // The value of the last flag (`nice -n`, `sudo -u bob`), not the command.
                        st.wrapper_value_next = false;
                        index += 1;
                        continue;
                    }
                    if word.starts_with('-') && word != "-" {
                        st.wrapper_value_next = wrapper_takes_value(wrapper, word);
                        index += 1;
                        continue;
                    }
                    // `timeout DURATION` before the command it governs; `env`/`sudo` may hold
                    // `K=V` / `-` and keep going (the `-` is sudo's `-i`-style separator).
                    if st.wrapper_expect_duration {
                        st.wrapper_expect_duration = false;
                        index += 1;
                        continue;
                    }
                    if let Some((name, value)) = assignment_parts(word) {
                        vars.assign(name, value);
                        index += 1;
                        continue;
                    }
                    st.wrapper = None;
                    st.command_position = true;
                }
                // `xargs`: its own options are its own and name no path; the first word after them is
                // a COMMAND, so command position comes back and the word is dispatched below (#933
                // row 49 — `xargs -I{} sh -c {}` used to lose the `sh` and with it the `-c` script).
                if st.expect_xargs_command {
                    if word.starts_with('-') && word != "-" {
                        index += 1;
                        continue;
                    }
                    st.expect_xargs_command = false;
                    st.command_position = true;
                }
                if st.command_position {
                    if let Some((name, value)) = assignment_parts(word) {
                        // The RAW value is passed: `assign` expands it itself and keeps an unknown
                        // spelling for the tail rule instead of dropping the name (§929).
                        vars.assign(name, value);
                        index += 1;
                        // Command position SURVIVES a prefix assignment: in `cd x && H=y tee f`
                        // the word after `H=y` is still the command, and losing it there hid the
                        // writer (#933 H3). The value went with the assignment word, so no value
                        // is mistaken for a command.
                        st.command_position = true;
                        st.declare_flags = false;
                        continue;
                    }
                    // `export d=~/.jack` / `declare d=~/.jack`: a keyword in front of an assignment,
                    // so command position is KEPT and the next word is read as one (#929).
                    if DECLARERS.contains(&command_name(word)) {
                        st.declare_flags = true;
                        index += 1;
                        continue;
                    }
                    // The flag between the keyword and its assignment (`local -r`, `declare -A`):
                    // it names no path, and command position survives it (#933 H3).
                    if st.declare_flags && word.starts_with('-') && word != "-" {
                        index += 1;
                        continue;
                    }
                }
                match st.mode {
                    // `cp -r SRC DST`: every non-flag argument of a writer is a write target.
                    // `dd of=DST` and `dd if=SRC` name their side, so the prefix is stripped before
                    // the rule sees the word — only `of=` is a target, `if=` is a read.
                    Some(Mode::Operand) if !word.starts_with('-') => {
                        // `dd of=DST` writes and `dd if=SRC` reads; only the `of=` side is a target.
                        if let Some(operand) = word.strip_prefix("of=") {
                            if let Some(path) = hit(expand_word(operand, vars), vars) {
                                return Some(path);
                            }
                        } else if !word.starts_with("if=") {
                            if let Some(path) = hit(expand_word(word, vars), vars) {
                                return Some(path);
                            }
                        }
                    }
                    Some(Mode::MaybeInPlace) => {
                        if word.starts_with('-') {
                            if word.trim_start_matches('-').contains('i') {
                                st.mode = Some(Mode::Operand);
                            } else if word.trim_start_matches('-').contains('e') {
                                // `perl -e 'open(F,">","$ENV{HOME}/…")'`: what follows `-e` is a
                                // PROGRAM, so it is judged by the script rule rather than skipped
                                // as a read-only operand (#933 v3). Flagged as one-shot: the files
                                // after it are operand READS (`perl -e 's/a/b/' ~/.jack/settings.json`).
                                st.mode = Some(Mode::Script);
                                st.script_reads_provable = true;
                                st.script_from_e = true;
                            }
                        } else {
                            // A `sed`/`perl` with no in-place flag only reads.
                            st.mode = None;
                        }
                    }
                    Some(Mode::ShellScript) => {
                        // `sh -c "…"` and `eval "…"`: the inner string is a COMMAND LINE, so it
                        // goes through the ordinary scanner and every rule above applies to it
                        // instead of to a word list (#933 v3). A tokenizer is the right tool because
                        // it is a shell string, unlike python's script.
                        //
                        // Only the FIRST non-flag word is that command string. A LATER one is a
                        // script FILE -- `bash x.sh ~/.jack/settings.json` -- whose body nobody can
                        // see, so its operand is refused exactly as a Script's is: being handed to a
                        // program is not proof that it only reads.
                        if word.starts_with('-') && word != "-" {
                            // `-c`/`-e` names no path.
                        } else if !st.script_arg_done {
                            let inner = match expand_word(word, vars) {
                                Expanded::Resolved(inner) => inner,
                                Expanded::Unresolved(inner) => inner,
                            };
                            st.script_arg_done = true;
                            if let Some(path) = scan_with(&inner, vars, hit) {
                                return Some(path);
                            }
                        } else {
                            for (_, run) in embedded_paths(word) {
                                if let Some(path) = hit(expand_word(run, vars), vars) {
                                    return Some(path);
                                }
                                if let Some(rest) = run.strip_prefix('/') {
                                    if let Some(home) = vars.home() {
                                        let joined = Expanded::Resolved(
                                            home.join(rest).to_string_lossy().into_owned(),
                                        );
                                        if let Some(path) = hit(joined, vars) {
                                            return Some(path);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Some(Mode::Script) => {
                        // Another language's script. A list of WRITING words can never be complete
                        // (`open(p,'wb')`, `os.replace`, `shutil.copy`, `Path.touch` and the next
                        // spelling were all missed), so the DEFAULT is refusal: a run of the script
                        // that IS a policy path is judged, and it is free only where a read is
                        // provable — the direct argument of `open(` with no mode or an `r` mode and
                        // the `os.path`/`read_text`/`*Sync` read calls (#933 v3, module doc below).
                        //
                        // The FIRST word is the script; every later word is a FILE handed to the
                        // program. Neither is a read in itself (#933 v3): in
                        // `python3 tools431.py ~/.jack/debug/jack-1.txt` the script may open that
                        // file for writing, and inside the script word every run sits at bracket
                        // depth 0, so position alone would call `open('a'); os.remove('P')` a read.
                        // Only [`proven_read`] frees an occurrence.
                        for (start, run) in embedded_paths(word) {
                            // Free in exactly ONE case: the occurrence is provably a READ call.
                            // Being a bare operand is not proof -- `python3 x.py ~/.jack/settings.json`
                            // may write it -- so a run of a script word or of an operand word is
                            // refused unless a read call holds it. A variable, a container element,
                            // another call and a non-literal mode are refused with it.
                            // The read exemption is python/node/perl only (#933 v4): ruby and any
                            // later language reach it refused by default.
                            if st.script_reads_provable
                                && proven_read(word, start, start + run.len())
                            {
                                continue;
                            }
                            // A run in OPEN position is no call's argument: it is a word of the
                            // program's own body — `python3 tools431.py ~/.jack/debug/jack-1.txt` —
                            // naming a file the program opens, so it reads. Inside a bracket it is an
                            // argument, and only [`proven_read`]'s calls make it free (#933 v3).
                            if let Some(path) = hit(expand_word(run, vars), vars) {
                                return Some(path);
                            }
                            // A language that concatenates — `ENV["HOME"]+"/.jack/x"`, `$h . "/.jack/x"`
                            // — leaves only the part after the variable, `/​.jack/x`, which reads as an
                            // absolute path at the filesystem root. When that misses, the run is tried
                            // again under the home, which is what the concatenation actually builds.
                            if let Some(rest) = run.strip_prefix('/') {
                                if let Some(home) = vars.home() {
                                    let joined = Expanded::Resolved(
                                        home.join(rest).to_string_lossy().into_owned(),
                                    );
                                    if let Some(path) = hit(joined, vars) {
                                        return Some(path);
                                    }
                                }
                            }
                        }
                        // The script word is consumed: a later path word is a file operand, and its
                        // runs are judged by operand position rather than by the script rules. The
                        // FLAGS before it (`-c`, `-e`) are not the script and must not set this.
                        if !word.starts_with('-') {
                            st.script_arg_done = true;
                        }
                        // `-e` named a one-shot program: the words after it are FILES perl reads, so
                        // the mode must not stay on. A plain `python3 -c`/`node -e` script ends the
                        // segment's judgement with its argument in practice, and keeping the mode
                        // there costs nothing on the trailing-flag forms `perl` is used with.
                        if st.script_from_e {
                            st.mode = None;
                            st.script_from_e = false;
                            st.script_arg_done = false;
                        }
                    }
                    Some(Mode::Operand) => {}
                    // `mkdir ~/.jack` names the folder that does not exist yet, so the config home
                    // ITSELF is exempt; anything below it is a write (#933 M5).
                    Some(Mode::Mkdir) if !word.starts_with('-') => {
                        let expanded = expand_word(word, vars);
                        // Resolved the way a path word is, so `mkdir ~/.jack`,
                        // `mkdir "$JACK_CONFIG_DIR"` and `mkdir -p .jack` all mean the folder.
                        let full = match &expanded {
                            Expanded::Resolved(w) => {
                                let raw = PathBuf::from(w.trim_matches(['"', '\'']));
                                let base = vars.cwd().unwrap_or(Path::new("."));
                                Some(if raw.is_absolute() {
                                    raw
                                } else {
                                    base.join(raw)
                                })
                            }
                            Expanded::Unresolved(_) => None,
                        };
                        let cfg = vars.supplied_config_home();
                        let home_itself = matches!(
                            (&full, cfg),
                            (Some(f), Some(cfg)) if normalise(f) == normalise(cfg)
                        );
                        // The home itself is exempt, because it may not exist yet. Anything BELOW
                        // it is a change even when the name is no policy item, which `word_hit`
                        // answers from this flag (#933 M5).
                        if !home_itself {
                            vars.set_mkdir_operand(true);
                            let made = hit(expanded, vars);
                            vars.set_mkdir_operand(false);
                            if let Some(path) = made {
                                return Some(path);
                            }
                        }
                    }
                    Some(Mode::Mkdir) => {}
                    // `:` expands its words for their side effects and judges none of them: the
                    // `${d:=…}` default is recorded by the expansion itself (#933 H3).
                    Some(Mode::Expand) => {
                        expand_word(word, vars);
                    }
                    // `read NAME` hands the NAME a value; the name is never a path (#933 H3). The
                    // first word is the name; every word after it (a herestring, or the operands of
                    // a non-`-r` read) is a value for that name.
                    Some(Mode::Read) if !word.starts_with('-') => match st.read_name.take() {
                        None => st.read_name = Some(word.clone()),
                        Some(name) => {
                            vars.assign(&name, word);
                            st.read_name = Some(name);
                        }
                    },
                    Some(Mode::Read) => {}
                    // `for x in a b` names `x` and hands it each word after `in` (#933 H3).
                    Some(Mode::For) => match st.for_state {
                        ForState::Name => {
                            st.for_name = Some(word.clone());
                            st.for_state = ForState::In;
                        }
                        ForState::In => {
                            if word == "in" {
                                st.for_state = ForState::Values;
                            } else {
                                // The first value doubles as the `in` marker's successor: `<name>
                                // <value>` with no `in` at all is still an assignment.
                                if let Some(name) = st.for_name.clone() {
                                    vars.assign(&name, word);
                                }
                            }
                        }
                        ForState::Values => {
                            if let Some(name) = st.for_name.clone() {
                                vars.assign(&name, word);
                            }
                        }
                    },
                    // #933 F4: the subcommand or the flag word decides what this command is doing,
                    // because each of these five has controls that must stay allowed — `git diff`,
                    // `tar -tf`, `unzip -l`, and `scp` with the policy path as a SOURCE. Read until
                    // the word that tells us, then judge only what that st.job actually writes.
                    // `git`: only a subcommand decides, and its flags (`-C dir`) come first.
                    Some(Mode::Switchy(Kind::Git)) => {
                        if st.job.is_none() {
                            // `git -C dir checkout …` names its directory before the subcommand, and
                            // `-c k=v` its setting: those flags' VALUES are not subcommands, so the
                            // word after one is swallowed rather than deciding the st.job.
                            if let Some(is_dir) = st.git_arg.take() {
                                // `-C dir` names the directory the rest of the command runs in, so
                                // it moves the join base like a `cd`; a `-c k=v` value is a setting.
                                if is_dir {
                                    vars.chdir(word);
                                }
                            } else if word.starts_with('-') {
                                st.git_arg = match word.as_str() {
                                    "-C" => Some(true),
                                    "-c" => Some(false),
                                    _ => None,
                                };
                            } else if GIT_READS.contains(&word.as_str()) {
                                // `git add` only STAGES; `diff`/`log`/`show`/`status` only view.
                                st.job = Some(Job::Read);
                            } else if matches!(word.as_str(), "checkout" | "restore" | "rm" | "mv")
                            {
                                // These rewrite the file in the worktree (two of them remove or
                                // rename it), so the path is a target.
                                st.job = Some(Job::WriteHere);
                            } else {
                                // Anything else (`commit`, a `-c` alias) is treated as read-only.
                                st.job = Some(Job::Read);
                            }
                        } else if st.job == Some(Job::WriteHere) && !word.starts_with('-') {
                            if let Some(path) = hit(expand_word(word, vars), vars) {
                                return Some(path);
                            }
                        }
                    }
                    // `scp`: only the LAST operand is written, so each is held until the segment
                    // ends — that is what keeps `scp <policy path> host:/x` allowed.
                    Some(Mode::Switchy(Kind::Scp | Kind::Cp)) => {
                        if st.job.is_none() {
                            st.job = Some(Job::Scp);
                        } else if !word.starts_with('-') {
                            st.pending = Some(word.clone());
                        }
                    }
                    // next (an archive after `-f`, a directory after `-C`/`-d`). A `tar` FIRST word
                    // may carry its flags with NO dash at all (`tar xzf a`), the oldest and
                    // commonest spelling; only `tar` does this (an `unzip` first word is its
                    // archive), so the marker is read on that kind alone.
                    Some(Mode::Switchy(kind)) => {
                        let first = std::mem::take(&mut st.switchy_first);
                        if kind == Kind::Tar && first && !word.starts_with('-') {
                            if let Some(decided) =
                                tar_job(kind, word, &mut st.expect_archive, &mut st.expect_dir)
                            {
                                st.job = Some(decided);
                            }
                        } else if word.starts_with("--") {
                            // A long option is ONE NAME and says nothing by its letters:
                            // `--exclude=log` holds an `e` but is no extraction, and
                            // `--directory=` IS the extraction directory. Every other long option
                            // says nothing at all, so `--force-local` cannot un-decide a st.job.
                            if let Some(decided) = switchy_long(kind, word) {
                                st.job = Some(decided);
                            }
                            // The two long forms that carry a policy-able value.
                            let name = word.split_once('=').map_or(word.as_str(), |(n, _)| n);
                            let into_dir = name == "--directory";
                            if into_dir || name == "--file" {
                                match word.split_once('=').map(|(_, v)| v) {
                                    // The st.job may not be known yet (`-C d -xzf a`), so an undecided
                                    // st.job holds the value to the segment end instead of dropping it.
                                    Some(value) if st.job.is_none() => {
                                        let held = if into_dir {
                                            &mut st.held_dir
                                        } else {
                                            &mut st.held_archive
                                        };
                                        *held = Some(value.to_owned());
                                    }
                                    Some(value) => {
                                        let writes = if into_dir {
                                            st.job == Some(Job::WriteHere)
                                        } else {
                                            st.job == Some(Job::WriteArchive)
                                        };
                                        if writes {
                                            if let Some(path) = hit(expand_word(value, vars), vars)
                                            {
                                                return Some(path);
                                            }
                                        }
                                    }
                                    // `--directory d` / `--file a`: the word after is the value.
                                    None => {
                                        let expect = if into_dir {
                                            &mut st.expect_dir
                                        } else {
                                            &mut st.expect_archive
                                        };
                                        *expect = true;
                                    }
                                }
                            }
                        } else if word.starts_with('-') && word.len() > 1 {
                            if let Some(decided) = tar_job(
                                kind,
                                word.trim_start_matches('-'),
                                &mut st.expect_archive,
                                &mut st.expect_dir,
                            ) {
                                st.job = Some(decided);
                            }
                        } else if st.expect_archive {
                            // The archive is READ when extracting and the TARGET when packing; `.`
                            // is the cwd and never the thing to protect. `unzip` only ever reads
                            // its archive — its extraction goes to the cwd or to a `-d` directory.
                            st.expect_archive = false;
                            if kind == Kind::Tar && word != "." {
                                match st.job {
                                    Some(Job::WriteArchive) => {
                                        if let Some(path) = hit(expand_word(word, vars), vars) {
                                            return Some(path);
                                        }
                                    }
                                    // Not decided yet: held, and judged when the segment ends.
                                    None => st.held_archive = Some(word.clone()),
                                    _ => {}
                                }
                            }
                        } else if st.expect_dir {
                            // `-C d` / `-d d`: the directory is written only when extracting.
                            st.expect_dir = false;
                            match st.job {
                                Some(Job::WriteHere) => {
                                    if let Some(path) = hit(expand_word(word, vars), vars) {
                                        return Some(path);
                                    }
                                }
                                None => st.held_dir = Some(word.clone()),
                                _ => {}
                            }
                        } else if kind == Kind::Unzip && !st.seen_operand {
                            // The first bare word of an `unzip` is its archive, which is read.
                            st.seen_operand = true;
                        } else if st.job == Some(Job::WriteHere) {
                            if let Some(path) = hit(expand_word(word, vars), vars) {
                                return Some(path);
                            }
                        }
                    }
                    None => {
                        if st.command_position {
                            match command_name(word) {
                                "cd" => st.expect_cd_dir = true,
                                // `printf -v NAME FMT VALUE` assigns; the NAME is the next word.
                                "printf"
                                    if matches!(
                                        tokens.get(index + 1),
                                        Some(Tok::Word(flag)) if flag == "-v"
                                    ) =>
                                {
                                    st.expect_printf_name = true;
                                }
                                // `git`, `tar`/`bsdtar`, `unzip` and `scp` keep their controls allowed,
                                // so they decide the st.mode from the subcommand/flags they are given
                                // (#933 F4) rather than being plain operand writers. Listed BEFORE
                                // `WRITERS` because all five are in it.
                                "git" => st.mode = Some(Mode::Switchy(Kind::Git)),
                                "tar" | "bsdtar" => {
                                    st.mode = Some(Mode::Switchy(Kind::Tar));
                                    st.switchy_first = true;
                                }
                                "unzip" => st.mode = Some(Mode::Switchy(Kind::Unzip)),
                                "scp" => st.mode = Some(Mode::Switchy(Kind::Scp)),
                                // `cp` writes only its destination, so the source is a read
                                // (`cp -a .jack/plugin/. dest/` was a false refusal). `mv` keeps
                                // the plain operand rule: moving a policy file out changes where it
                                // is, so the source stops being a policy file.
                                "cp" => st.mode = Some(Mode::Switchy(Kind::Cp)),
                                // `mkdir ~/.jack` names the folder that does not exist yet, which is
                                // not a write, but `mkdir ~/.jack/skills` is (#933 M5).
                                "mkdir" => st.mode = Some(Mode::Mkdir),
                                // `read`/`for … in` record what they hand a NAME a value from, and
                                // never judge the name itself as a path (#933 H3).
                                "read" => st.mode = Some(Mode::Read),
                                "for" => st.mode = Some(Mode::For),
                                // `:` is a no-op that still expands its words, which is where a
                                // `${d:=…}` default takes effect (#933 H3).
                                ":" => st.mode = Some(Mode::Expand),
                                // `xargs`: skip its options, then the next word is a command again.
                                name if XARGS.contains(&name) => st.expect_xargs_command = true,
                                // A wrapper names no path itself; the word after its own flags is
                                // dispatched for real (the arm above skips them) (#929). The NAME is
                                // kept, because which of its flags carry a value is per wrapper.
                                name if WRAPPERS.contains(&name) => {
                                    st.wrapper = WRAPPERS.iter().find(|w| **w == name).copied();
                                    st.wrapper_expect_duration = name == "timeout";
                                }
                                name if WRITERS.contains(&name) => st.mode = Some(Mode::Operand),
                                name if IN_PLACE.contains(&name) => {
                                    st.mode = Some(Mode::MaybeInPlace)
                                }
                                name if SHELL_SCRIPT.contains(&name) => {
                                    st.mode = Some(Mode::ShellScript)
                                }
                                name if SCRIPT.contains(&name) => {
                                    st.mode = Some(Mode::Script);
                                    // Only these three have read calls whose argument POSITION is
                                    // enough to prove a read. Ruby is judged refused by default.
                                    st.script_reads_provable =
                                        matches!(name, "python" | "python3" | "node" | "perl");
                                }
                                _ => {}
                            }
                        }
                    }
                }
                st.command_position = false;
            }
        }
        index += 1;
    }
    // The line can END a segment too, with no separator after it: `tar -C ~/.jack -xzf /tmp/b.tgz`.
    // A held word is judged here exactly as the separator arm judges it, by what the st.job turned out
    // to be, so an end-of-line spelling is not a way past the directory it extracts into.
    judge_held(
        &mut st.pending,
        &mut st.held_dir,
        &mut st.held_archive,
        st.job,
        vars,
        hit,
    )
}

/// Judge the operands held to the end of a segment, by what the command turned out to be doing.
///
/// A `scp` destination is only known at the segment's end, and a `tar -C`/`-f` value that arrived
/// before its job was decided is judged here by that job: only an extraction writes the `-C`
/// directory, only a pack writes the `-f` archive. Shared by the separator, the `)` and the
/// end-of-line, which are the three places a segment ends (#933 M3): the `)` used to drop both held
/// words, so `(tar -C ~/.jack)` extracted into the policy home unjudged.
fn judge_held<T>(
    pending: &mut Option<String>,
    held_dir: &mut Option<String>,
    held_archive: &mut Option<String>,
    job: Option<Job>,
    vars: &Vars,
    hit: &dyn Fn(Expanded, &Vars) -> Option<T>,
) -> Option<T> {
    if let Some(word) = pending.take() {
        if let Some(path) = hit(expand_word(&word, vars), vars) {
            return Some(path);
        }
    }
    if let Some(word) = held_dir.take() {
        // A job still undecided when the segment ends is judged fail-safe: `tar -C ~/.jack` alone
        // names a directory we cannot prove is only being read (#933 M3). A decided Read (`tar -tf`)
        // is skipped above.
        if job != Some(Job::Read) {
            if let Some(path) = hit(expand_word(&word, vars), vars) {
                return Some(path);
            }
        }
    }
    if let Some(word) = held_archive.take() {
        if job != Some(Job::WriteHere) {
            if let Some(path) = hit(expand_word(&word, vars), vars) {
                return Some(path);
            }
        }
    }
    None
}

/// The job a LONG option names, or `None` when it says nothing (#933 F4).
///
/// A long option is matched by NAME, never by its letters: `--exclude=log` holds an `e` yet is no
/// extraction, and a `--force-local` must not un-decide an extraction already decided.
fn switchy_long(kind: Kind, word: &str) -> Option<Job> {
    let name = word.split_once('=').map_or(word, |(name, _)| name);
    match name {
        "--extract" | "--get" => Some(Job::WriteHere),
        "--create" | "--append" | "--update" => Some(Job::WriteArchive),
        "--list" | "--diff" | "--compare" => Some(Job::Read),
        // `unzip`'s own default: an archive with no direction unpacks.
        _ if kind == Kind::Unzip && name == "--directory" => Some(Job::WriteHere),
        _ => None,
    }
}

/// What `tar`/`unzip` is doing, from a flag word (#933 F4), setting which word comes next.
///
/// `None` leaves whatever was already decided: a flag that says nothing about direction (`-z`,
/// `-p`, `-v`) must not un-decide an extraction.
fn tar_job(
    kind: Kind,
    flags: &str,
    expect_archive: &mut bool,
    expect_dir: &mut bool,
) -> Option<Job> {
    // `-f` takes an archive and `-C`/`-d` a directory whichever way the job goes, so the word after
    // either is consumed and judged by the job once it is known. Only an `-f` in a SINGLE-dash run
    // means this (a `--force-local` starts with `-` and is stepped over).
    if flags.contains('f') && !flags.starts_with('-') {
        *expect_archive = true;
    }
    let dir_flag = match kind {
        Kind::Unzip => 'd',
        _ => 'C',
    };
    if flags.contains(dir_flag) && !flags.starts_with('-') {
        *expect_dir = true;
    }
    if flags.contains('x') || flags.contains('e') {
        return Some(Job::WriteHere);
    }
    if flags.contains('t') {
        return Some(Job::Read);
    }
    // `unzip -l` lists the archive without writing.
    if kind == Kind::Unzip && flags.contains('l') {
        return Some(Job::Read);
    }
    if flags.contains('c') || flags.contains('r') || flags.contains('u') {
        return Some(Job::WriteArchive);
    }
    // `unzip` with an archive and no direction unpacks by default.
    if kind == Kind::Unzip {
        return Some(Job::WriteHere);
    }
    None
}

/// `NAME=value` split into its parts, or `None` when `word` is not an assignment.
fn assignment_parts(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    // An assoc/arith ELEMENT keeps its subscript: `m[k]=/h/x` sets the key `k`, which `${m[k]}`
    // asks for back (#933 H3). Only the base is judged as an identifier, so the subscript itself is
    // never mistaken for a path and no variable NAME is judged as one.
    let base = name.split_once('[').map_or(name, |(base, _)| base);
    let mut chars = base.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_')
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    // The value may be quoted; the quotes are the shell's, not the path's.
    Some((name, value.trim_matches(['"', '\''])))
}

/// The path-shaped runs inside `word` (#856 H2).
///
/// An interpreter is given the target inside a quoted script — `open('/h/.jack/settings.json','w')`
/// — so the word it arrives in is not a path. Splitting on the characters a path does not contain
/// leaves `/h/.jack/settings.json` whole and the `'`/`)`/`,` around it behind. Every run is then put
/// to the same rule, which rejects the ones that are not policy paths.
///
/// `$`, `{` and `}` stay INSIDE a run, because the shell's own `$HOME`/`${HOME}` spelling is how the
/// commonest field form is written — `python3 -c "open('$HOME/.jack/settings.json','w')"` (#933 rows
/// 30, 47). Splitting on `$` left `HOME/.jack/settings.json`, which resolves to nothing and which the
/// tail rule could not see either, so one expansion now follows the split as any other word does.
fn embedded_paths(word: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (at, c) in word.char_indices() {
        let in_run =
            c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '~' | '$' | '{' | '}');
        match (in_run, start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                if word[from..at].contains('/') {
                    out.push((from, &word[from..at]));
                }
                start = None;
            }
            _ => {}
        }
    }
    // A run reaching the end of the word: the closing `quote`/`)` never arrived.
    if let Some(from) = start {
        if word[from..].contains('/') {
            out.push((from, &word[from..]));
        }
    }
    out
}

/// Whether `before` ends at `call`, with a NAME BOUNDARY in front, so `posix.path.exists(` cannot
/// pass for `os.path.exists(` (#933 v4).
fn ends_at_call(before: &str, call: &str) -> bool {
    let Some(rest) = before.strip_suffix(call) else {
        return false;
    };
    match rest.chars().last() {
        None => true,
        Some(c) => !(c.is_alphanumeric() || c == '_'),
    }
}

/// Whether `before` ends at the opening paren of one of the READING `open`s, so the path is its
/// FIRST argument (#933 v4).
///
/// `open(` counts only when it stands bare or after `io.`/`codecs.`: `shelve.open(p)`, `dbm.open(p)`,
/// `os.popen(p)`, `Popen(p)` and `webbrowser.open(p)` are a different function and are not provable
/// reads. The text before the run must END at the paren too — an `open(` anywhere EARLIER in the
/// script is a different call, which is how `open('a').read(); os.remove(P)` used to pass.
fn reading_open(before: &str) -> bool {
    for call in ["codecs.open(", "io.open(", "open("] {
        let Some(rest) = before.strip_suffix(call) else {
            continue;
        };
        let boundary = match rest.chars().last() {
            None => true,
            Some(c) => !(c.is_alphanumeric() || c == '_'),
        };
        // A `.` left over belongs to some OTHER module's `open` (`shelve.open(`), unless one of the
        // two accepted qualifiers was eaten above.
        return if call == "open(" {
            boundary && !rest.ends_with('.')
        } else {
            boundary
        };
    }
    false
}

/// Whether the run is perl's SECOND argument — `open(F,'<',p)` — which is provable (#933 v4).
///
/// Perl writes the mode before the path, so the text between the call's paren and the path must be
/// exactly `HANDLE,'MODE',` with no bracket or `;` in it. Checking that whole text means an earlier
/// `open(` cannot stand in for the one that actually takes the path.
fn perl_read_arg(before: &str) -> bool {
    let Some(at) = before.rfind("open(") else {
        return false;
    };
    let between = &before[at + "open(".len()..];
    if between.contains(')') || between.contains(';') {
        return false;
    }
    let Some((handle, mode)) = between.split_once(',') else {
        return false;
    };
    let handle = handle.trim();
    let handle = handle.strip_prefix('$').unwrap_or(handle);
    if handle.is_empty() || !handle.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return false;
    }
    let Some(mode) = mode.trim().strip_suffix(',') else {
        return false;
    };
    let mode = mode.trim();
    let Some(inner) = mode.strip_prefix('\'').or_else(|| mode.strip_prefix('"')) else {
        return false;
    };
    let Some(inner) = inner.strip_suffix('\'').or_else(|| inner.strip_suffix('"')) else {
        return false;
    };
    matches!(inner, "r" | "rb" | "rt" | "<") || inner.starts_with("<:")
}

/// Whether ONE occurrence of a path inside an interpreter's script is provably a READ.
///
/// This is the inversion the list of writing words could never finish: `open(p,'wb')`, `'r+'`,
/// `os.replace`, `shutil.copy`, `Path.touch` and every future spelling were all missed by a list of
/// what writes, so the DEFAULT is now refusal and a path is free only where a read is provable — the
/// direct argument of `open` with no mode or an `r`-mode, `json.load(open(…))`, `Path(…).read_text()`
/// and its siblings, the `os.path`/`os.listdir` queries, and the node `readFileSync`/`existsSync`/
/// `statSync` calls. `expanduser` is transparent around any of them. Anything else — a variable, a
/// list element, a call that is not on this list, a mode that is not a literal — is refused.
///
/// Both directions are checked in the CALL'S OWN shape, not by searching: the text before the run
/// must end at the call and the text after it must be that argument's end (#933 v4). The caller
/// applies this only to python, node and perl.
fn proven_read(word: &str, start: usize, end: usize) -> bool {
    // A space between a call and its `(` is the same call (`open ('P')`), so it is squeezed out of
    // `before` up front. Spaces and tabs are also dropped against the run on both sides (#933 v5):
    // `open('P' , 'w')` is `open('P','w')`. Both must happen before anything is compared, because the
    // end-check used to run first and took a bare space as an END — so `open('P' ,'w')` read as
    // `open(P)` and a WRITE passed as a read.
    let mut squeezed = String::with_capacity(start);
    for c in word[..start].chars() {
        if c == '(' {
            while squeezed.ends_with([' ', '\t']) {
                squeezed.pop();
            }
        }
        squeezed.push(c);
    }
    let mut before = squeezed.as_str();
    let mut after = &word[end..];
    // A quote sitting against the run belongs to the script, not to the call: the tokenizer keeps the
    // inner `'`/`"` of a script, so `open('P','w')` arrives with one on each side of the path. Dropping
    // both makes the call readable as `open(P,'w')` again.
    if let Some(rest) = before
        .strip_suffix('\'')
        .or_else(|| before.strip_suffix('"'))
    {
        before = rest;
    }
    if let Some(rest) = after.strip_prefix('\'').or_else(|| after.strip_prefix('"')) {
        after = rest;
    }
    // `expanduser('P')` / `os.path.expanduser('P')` add nothing: unwrap and judge what is left. The
    // quote against the run is stripped FIRST on each pass, because it sits between the call and the
    // path (`expanduser('P')`), not beside the call name.
    loop {
        before = before.trim_end();
        after = after.trim_start_matches([' ', '\t']);
        if let Some(rest) = before
            .strip_suffix('\'')
            .or_else(|| before.strip_suffix('"'))
        {
            before = rest;
        }
        if let Some(rest) = after.strip_prefix('\'').or_else(|| after.strip_prefix('"')) {
            after = rest;
        }
        let unwrapped = before
            .strip_suffix("os.path.expanduser(")
            .or_else(|| before.strip_suffix("expanduser("));
        let Some(rest) = unwrapped else { break };
        let Some(tail) = after.strip_prefix(')') else {
            break;
        };
        before = rest;
        after = tail;
    }
    // Calls that are always a read, whatever they are given.
    const READS: [&str; 8] = [
        "os.path.exists(",
        "os.path.getsize(",
        "os.path.getmtime(",
        "os.listdir(",
        "os.scandir(",
        "os.walk(",
        "existsSync(",
        "statSync(",
    ];
    if READS.iter().any(|call| ends_at_call(before, call)) && after.starts_with(')') {
        return true;
    }
    // `readFileSync(p)` and `readFileSync(p,'utf8')`: the second argument is an encoding, never a mode.
    if ends_at_call(before, "readFileSync(") && (after.starts_with(')') || after.starts_with(',')) {
        return true;
    }
    // `Path(p).read_text()` and siblings — but `Path(p).touch()` writes.
    if ends_at_call(before, "Path(") {
        return [").read_text()", ").read_bytes()", ").exists()", ").stat()"]
            .iter()
            .any(|tail| after.starts_with(tail));
    }
    // Perl writes the mode BEFORE the path — `open(F,'<',p)` — so there the path is the second
    // argument. Being a later argument is not itself a read: `shutil.copy(src,p)` takes one too.
    if perl_read_arg(before) && after.starts_with(')') {
        return true;
    }
    // Python's `open(p)` must be the call the path is IN: `reading_open` ends at the paren and rules
    // out `shelve.open(`/`Popen(`. Without it, an `open(` earlier in the script proved every later run.
    if reading_open(before) {
        // `open(p).read()` is the same read plus its method, so it stays free.
        if after.starts_with(").read") {
            return true;
        }
        // The argument must be the call's WHOLE continuation: closing brackets and then the end of
        // the script or a statement boundary. `json.load(open(p))` and `open(p); os.remove(q)` are
        // reads; a chain that goes on (`open(p).truncate(0)`) is not, and `truncate` writes.
        //
        // A bare space is NOT an end (#933 v5) — `open(p) .truncate(0)` writes — so only spaces and
        // tabs are skipped before the brackets and before what follows is judged; a line break IS an
        // end, unless the chain carries on at the start of the next line.
        let ends = |rest: &str| {
            let rest = rest.trim_start_matches([' ', '\t']);
            let rest = rest.trim_start_matches(')').trim_start_matches([' ', '\t']);
            if rest.starts_with('.') {
                // A chain continues: only a method that is itself a read was taken above.
                return false;
            }
            match rest.chars().next() {
                // Nothing left, or a statement boundary: that argument is over.
                None | Some(';') => true,
                Some('\n') => !rest[1..].trim_start().starts_with('.'),
                // Another call, an operator, a stray token: not a proven end.
                _ => false,
            }
        };
        // The COMMA is looked at BEFORE any end (#933 v5): `open(p\n,'w')` is still a write, so a line
        // break in front of the comma must not end the argument first. All whitespace is skipped to
        // find the comma; a mode other than a literal `r` is refused.
        let comma = after.trim_start();
        if let Some(rest) = comma.strip_prefix(',') {
            // The mode's own quotes survive, so the literal is compared with them trimmed.
            let rest = rest.trim_start();
            let literal: String = rest.chars().take_while(|c| *c != ')').collect();
            // `open(p,'r').read()` is still that read plus a method on the handle.
            let tail = &rest[literal.len()..];
            return matches!(literal.trim().trim_matches(['"', '\'']), "r" | "rb" | "rt")
                && (tail.trim_start_matches(')').starts_with(".read") || ends(tail));
        }
        if ends(after) {
            return true;
        }
        return false;
    }
    // Reached any other way — a variable, another call, a list element — is not provable.
    false
}

/// [`scan_with`] bound to the sink rule: the sink dir or the redirected debug file.
fn scan_in(
    command: &str,
    home: Option<&Path>,
    sink_dir: Option<&Path>,
    debug_file: Option<&Path>,
) -> Option<PathBuf> {
    let mut vars = Vars::new(home, None);
    scan_with(command, &mut vars, &|word, vars| {
        protected_word(word, vars, sink_dir, debug_file)
    })
}

/// The refusal for a `Bash` command that lexically writes into the debug sink, or `None`.
///
/// **Best-effort and lexical.** It catches an obvious `>`/`>>` redirect whose target is the sink
/// directory or the redirected debug file, and a writer command (`cp`, `mv`, `tee`, `ln`, `install`,
/// `rsync`, `truncate`, `dd of=`) whose arguments name one, plus an in-place `sed -i`/`perl -i` and a
/// path-shaped run inside an interpreter's script argument. It does NOT catch a target assembled from
/// a shell variable or a `cd` into the directory followed by a relative name. There is no shell parser
/// and no sandbox behind this: it raises
/// the cost of rewriting the log, it does not make the log tamper-proof. That limitation is also
/// pinned by a test (`a_variable_assembled_redirect_is_a_known_miss`) so it lives in the tree.
#[must_use]
pub(crate) fn bash_refusal_for(command: &str, cwd: &Path) -> Option<String> {
    let env = SinkEnv::from_process();
    let config_home = crate::policy_paths::config_home_from_process();
    let default_home = crate::policy_paths::default_home_from_process();
    bash_refusal_for_at(
        command,
        cwd,
        env.home.as_deref(),
        env.sink_dir.as_deref(),
        env.debug_file.as_deref(),
        config_home.as_deref(),
        default_home.as_deref(),
    )
}

/// [`bash_refusal_for`] with every home SUPPLIED (#933 F2), so a test need not edit the process
/// environment — see `refusal_for_at` for why that matters.
#[must_use]
pub(crate) fn bash_refusal_for_at(
    command: &str,
    cwd: &Path,
    home: Option<&Path>,
    sink_dir: Option<&Path>,
    debug_file: Option<&Path>,
    config_home: Option<&Path>,
    default_home: Option<&Path>,
) -> Option<String> {
    if let Some(path) = scan_in(command, home, sink_dir, debug_file) {
        return Some(format!(
            "{}\n\n(Bash is checked lexically: a target built from a shell variable or a relative \
             name after a `cd` is NOT caught — #504.)",
            refusal_message(&path)
        ));
    }
    // #856: the policy paths, through the SAME scanner and the same writer/redirect rule — only the
    // predicate differs. Reached only when the sink did not match, so a sink target keeps the sink's
    // message; the two lists never overlap (the sink lives under `<config-home>/debug`, which is not
    // itself a policy path).
    let mut vars = Vars::new(home, config_home);
    vars.set_default_home(default_home);
    vars.set_cwd(cwd);
    let (path, label, depth) = scan_with(command, &mut vars, &|word, vars| {
        crate::policy_paths::word_hit(word, vars, cwd)
    })?;
    let mut message = crate::policy_paths::bash_message(&path, label, depth);
    if path_spelling_is_unresolvable(&path) {
        message.insert_str(
            message.len() - "</tool_use_error>".len(),
            crate::policy_paths::UNRESOLVABLE_NOTE,
        );
    }
    Some(message)
}

/// Whether `path` is a word [`crate::policy_paths::word_hit`] answered from its TAIL — a spelling
/// whose head is a variable the scanner could not resolve, so no real path could be formed. Such a
/// word keeps its `$`; a resolved one has had every variable substituted away.
fn path_spelling_is_unresolvable(path: &std::path::Path) -> bool {
    path.to_string_lossy().contains('$')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sink dir a session with `$HOME=/h` and no `JACK_CONFIG_DIR` resolves to.
    fn default_sink() -> PathBuf {
        PathBuf::from("/h/.jack/debug")
    }

    #[test]
    fn a_file_in_the_sink_dir_is_refused() {
        let sink = default_sink();
        let target = sink.join("jack-123.txt");
        let message = refusal_in(&target, Some(&sink), None).expect("the session log is guarded");
        assert!(message.starts_with("<tool_use_error>"), "{message}");
        assert!(message.ends_with("</tool_use_error>"), "{message}");
        assert!(message.contains("jack-123.txt"), "{message}");
        assert!(message.contains("#504"), "{message}");
        assert!(message.contains("READING it is allowed"), "{message}");
    }

    #[test]
    fn an_ordinary_file_is_not_guarded() {
        let sink = default_sink();
        assert_eq!(
            refusal_in(Path::new("/h/project/notes.txt"), Some(&sink), None),
            None
        );
        // A sibling whose name merely starts with the sink dir's last component.
        assert_eq!(
            refusal_in(Path::new("/h/.jack/debugger/x.txt"), Some(&sink), None),
            None
        );
        assert_eq!(
            refusal_in(Path::new("/etc/hostname"), Some(&sink), None),
            None
        );
    }

    #[test]
    fn a_dotdot_escape_that_lands_outside_is_not_guarded() {
        let sink = default_sink();
        // `/h/.jack/debug/../../project/x.txt` normalises to `/h/project/x.txt`.
        let escaped = sink.join("../../project/x.txt");
        assert_eq!(refusal_in(&escaped, Some(&sink), None), None);
    }

    #[test]
    fn a_dotdot_path_that_lands_inside_is_still_guarded() {
        let sink = default_sink();
        // `/h/.jack/../.jack/debug/jack-9.txt` normalises back inside the sink dir.
        let devious = Path::new("/h/.jack/../.jack/debug/jack-9.txt");
        assert!(refusal_in(devious, Some(&sink), None).is_some());
        // A `.` component is likewise just dropped.
        let dotted = Path::new("/h/.jack/./debug/./judge-capture.jsonl");
        assert!(refusal_in(dotted, Some(&sink), None).is_some());
    }

    #[test]
    fn the_redirected_debug_file_is_guarded_exactly() {
        let sink = default_sink();
        let file = Path::new("/tmp/redirected-jack-debug.txt");
        assert!(refusal_in(file, Some(&sink), Some(file)).is_some());
        // A path that merely shares the prefix is a different file.
        assert_eq!(
            refusal_in(
                Path::new("/tmp/redirected-jack-debug.txt.bak"),
                Some(&sink),
                Some(file)
            ),
            None
        );
    }

    #[test]
    fn a_distinct_config_dir_moves_the_sink() {
        // `JACK_CONFIG_DIR=/scratch/cfg` -> the sink is `/scratch/cfg/debug`, NOT `$HOME/.jack/debug`.
        let sink = PathBuf::from("/scratch/cfg/debug");
        assert!(refusal_in(
            Path::new("/scratch/cfg/debug/jack-9.txt"),
            Some(&sink),
            None
        )
        .is_some());
        assert_eq!(
            refusal_in(Path::new("/h/.jack/debug/jack-9.txt"), Some(&sink), None),
            None
        );
    }

    #[test]
    fn the_guard_is_inert_when_the_environment_is_absent() {
        // `$HOME` unset -> no sink dir to compare against; `JACK_DYN_MEM_DEBUG_FILE` unset -> no
        // file. Both halves inert, and nothing is guessed. (The PURE rule is tested here on
        // purpose: `std::env::set_var` would race every other test in this process.)
        assert_eq!(
            refusal_in(Path::new("/h/.jack/debug/jack-1.txt"), None, None),
            None
        );
        assert_eq!(
            scan_in("echo hi > ~/.jack/debug/jack-1.txt", None, None, None),
            None
        );
    }

    #[test]
    fn a_redirect_into_the_sink_dir_is_caught() {
        let home = Path::new("/h");
        let sink = default_sink();
        for command in [
            "echo hi > /h/.jack/debug/jack-1.txt",
            "echo hi >> /h/.jack/debug/jack-1.txt",
            "echo hi 2> /h/.jack/debug/sage-write-audit.jsonl",
            "echo hi > ~/.jack/debug/judge-capture.jsonl",
            "echo hi | tee /h/.jack/debug/jack-1.txt",
        ] {
            assert!(
                scan_in(command, Some(home), Some(&sink), None).is_some(),
                "should be refused: {command}"
            );
        }
    }

    #[test]
    fn a_copy_move_or_tee_naming_the_sink_dir_is_caught() {
        let home = Path::new("/h");
        let sink = default_sink();
        for command in [
            "cp /tmp/clean.txt /h/.jack/debug/jack-1.txt",
            "cp /tmp/clean.txt ~/.jack/debug/",
            "mv /h/.jack/debug/jack-1.txt /tmp/exfil.txt",
            "mv /tmp/x ~/.jack/debug/jack-1.txt",
            "echo hi | tee -a ~/.jack/debug/jack-1.txt",
            "/bin/cp /tmp/x ~/.jack/debug/jack-1.txt",
        ] {
            assert!(
                scan_in(command, Some(home), Some(&sink), None).is_some(),
                "should be refused: {command}"
            );
        }
    }

    #[test]
    fn reading_the_sink_dir_is_allowed() {
        let home = Path::new("/h");
        let sink = default_sink();
        for command in [
            "grep foo ~/.jack/debug/jack-1.txt",
            "cat /h/.jack/debug/jack-1.txt",
            "ls -l ~/.jack/debug",
            "tail -f ~/.jack/debug/jack-1.txt",
            "wc -l /h/.jack/debug/sage-write-audit.jsonl",
            "echo hi > /tmp/out.txt",
            "cp /tmp/a.txt /tmp/b.txt",
        ] {
            assert_eq!(
                scan_in(command, Some(home), Some(&sink), None),
                None,
                "must stay allowed: {command}"
            );
        }
    }

    #[test]
    fn a_variable_assembled_redirect_is_followed_to_the_sink() {
        // A target held in a variable is no longer a MISS: #929 reads the assignment earlier in the
        // line and follows the redirect onto the debug file. Pinned as a HIT so the improvement
        // cannot silently regress back to the known miss this row used to pin.
        let home = Path::new("/h");
        let sink = default_sink();
        assert_eq!(
            scan_in(
                "f=~/.jack/debug/x; echo hi > \"$f\"",
                Some(home),
                Some(&sink),
                None
            ),
            Some(PathBuf::from("/h/.jack/debug/x"))
        );
        // A quoted `>` inside a nested shell is NOT a miss any more: a script command's arguments
        // are searched for embedded paths (#856 H2), and the run survives the quoting. Pinned as a
        // HIT so the improvement cannot silently regress.
        assert_eq!(
            scan_in(
                "bash -c \"echo hi > /h/.jack/debug/jack-1.txt\"",
                Some(home),
                Some(&sink),
                None
            ),
            Some(PathBuf::from("/h/.jack/debug/jack-1.txt"))
        );
    }

    // ---- #856: the policy paths, through the SAME scanner -------------------------------------

    /// The policy arm through the real entry point, so the wiring order is covered too: the sink is
    /// consulted first and the policy list second.
    ///
    /// Only ABSOLUTE targets are tested here. A `~` word would expand from the real `$HOME`, while
    /// the config home comes from `$JACK_CONFIG_DIR`, so the two would disagree under the test.
    #[test]
    fn a_redirect_into_a_policy_path_is_refused() {
        let _lock = crate::policy_paths::test_support::lock();
        let cfg = crate::scratch::ScratchDir::scratch("jack-bash-policy-cfg");
        let _env = crate::policy_paths::test_support::ConfigDir::set(&cfg);
        let settings = cfg.join("settings.json");
        let settings = settings.to_str().unwrap();
        let command = format!("echo '{{}}' > {settings}");
        let message = super::bash_refusal_for(&command, Path::new("/w")).expect(&command);
        assert!(message.starts_with("<tool_use_error>"), "{message}");
        assert!(message.contains("settings.json"), "{message}");
        assert!(message.contains("operator"), "{message}");
        assert!(message.contains("#856"), "{message}");
        // The lexical caveat rides along, so the model knows the miss surface.
        assert!(message.contains("slip past"), "{message}");
    }

    /// The project layer, and `tee`/`cp`/`mv` — the same writer rule the sink already uses.
    #[test]
    fn a_tee_copy_or_move_into_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Path::new("/h/.jack");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(cfg));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "echo x | tee /h/.jack/settings.json",
            "cp /tmp/clean.json /h/.jack/settings.json",
            "mv /h/.jack/settings.json /tmp/old.json",
            "cp -r /tmp/plug /h/.jack/plugin",
            "echo '{}' >> /w/.jack/settings.local.json",
            "echo x > ~/.jack/settings.json",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
        // The hit is the policy path and its label, not the whole command line.
        assert_eq!(
            hit("cp /tmp/clean.json /h/.jack/settings.json"),
            Some((
                PathBuf::from("/h/.jack/settings.json"),
                "user settings file",
                crate::policy_paths::Depth::ThePath
            ))
        );
    }

    /// #929: the model writes `$HOME/.jack/settings.json` far more often than the absolute spelling,
    /// and `$JACK_CONFIG_DIR/settings.json` is how the lanes spell the very file this guard exists
    /// for. Both are the SAME file as the absolute form, so the guard has to reach them.
    #[test]
    fn a_home_spelled_policy_path_is_refused_in_a_shell_write() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Some(Path::new("/h/.jack"));
        // `sink_dir`/`debug_file` are None so only the policy arm can answer.
        let hit =
            |command: &str| super::bash_refusal_for_at(command, cwd, home, None, None, cfg, cfg);
        for command in [
            "echo '{}' > $HOME/.jack/settings.json",
            "echo '{}' > ${HOME}/.jack/settings.json",
            "echo '{}' >> \"$HOME/.jack/settings.json\"",
            "echo '{}' > $JACK_CONFIG_DIR/settings.json",
            "echo '{}' > ${JACK_CONFIG_DIR}/settings.json",
            "cp /tmp/clean.json $HOME/.jack/settings.json",
            "echo x | tee $JACK_CONFIG_DIR/settings.json",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
    }

    /// Controls for what must go on working: a `$HOME` write OUTSIDE the guarded home is allowed,
    /// and an in-line assignment still RETARGETS `$HOME` (#933 F1) rather than being flattened —
    /// so `HOME=/tmp/p` writes past the guard and `HOME=/h` writes back into it.
    #[test]
    fn home_spellings_outside_the_guarded_home_are_still_allowed() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Some(Path::new("/h/.jack"));
        let hit =
            |command: &str| super::bash_refusal_for_at(command, cwd, home, None, None, cfg, cfg);
        for command in [
            "echo x > $HOME/notes.txt",
            "echo x > ${HOME}/notes.txt",
            // Retargeted off the guarded home: the file it writes is `/tmp/p/.jack/settings.json`.
            "HOME=/tmp/p; echo x > $HOME/.jack/settings.json",
        ] {
            assert!(hit(command).is_none(), "should be allowed: {command}");
        }
        // ...and aiming the same assignment AT the guarded home is still caught through it.
        assert!(hit("HOME=/h; echo x > $HOME/.jack/settings.json").is_some());
        // A PREFIX assignment is on the same line as the write, so the shell expands the line's
        // words with the OLD `$HOME` in force: `HOME=/tmp/p cmd > $HOME/x` still writes `/h/x`, and
        // must be refused, while the `;` form above retargets. The two are not the same command.
        assert!(hit("HOME=/tmp/p tee $HOME/.jack/settings.json").is_some());
        assert!(hit("HOME=/tmp/p touch $HOME/.jack/settings.json").is_some());
    }

    /// A WRAPPER in front of the writer must not hide it. Every one of these is the same write as
    /// the bare form, and each is ALLOWED today: the command word is `sudo`/`env`/`timeout`, which is
    /// in no list, so the writer behind it is never dispatched (#929 follow-up).
    #[test]
    fn a_wrapper_in_front_of_the_writer_does_not_hide_it() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Some(Path::new("/h/.jack"));
        let hit =
            |command: &str| super::bash_refusal_for_at(command, cwd, home, None, None, cfg, cfg);
        for command in [
            "sudo tee ~/.jack/settings.json",
            "sudo tee -a $HOME/.jack/settings.json",
            "sudo cp a ~/.jack/settings.json",
            "sudo -E tee ~/.jack/hooks/x.sh",
            "env A=1 tee ~/.jack/settings.json",
            "nohup tee $HOME/.jack/settings.json",
            "command tee ~/.jack/settings.json",
            "nice tee ~/.jack/settings.json",
            "nice -n 19 tee ~/.jack/settings.json",
            "timeout 5 tee ~/.jack/guards/g.sh",
            // The SAME flag letter takes a value for one wrapper and none for another: `-n` is
            // `nice`'s priority but sudo's `--non-interactive`, and `-s` is timeout's signal but
            // sudo's `--shell`. One shared flag list ate the `tee` behind both and let the write by.
            "sudo -n tee ~/.jack/settings.json",
            "sudo -s tee ~/.jack/settings.json",
            "sudo -E -n tee ~/.jack/settings.json",
            "sudo -u bob tee ~/.jack/settings.json",
            "timeout -s KILL 5 tee ~/.jack/settings.json",
            "timeout --signal=KILL 5 tee ~/.jack/settings.json",
            "exec tee ~/.jack/settings.json",
        ] {
            assert!(
                hit(command).is_some(),
                "the writer behind the wrapper must still be judged: {command}"
            );
        }
    }

    /// Quoting, in the forms a model actually types. DOUBLE quotes expand, and a quote may wrap
    /// only part of the word — `"$HOME"/.jack/settings.json` is the same file and is caught.
    ///
    /// SINGLE quotes do NOT expand, so `'$HOME/.jack/settings.json'` names a directory literally
    /// called `$HOME` and is not the policy file. The tokenizer hands a quoted run through with its
    /// quotes stripped either way, so this scanner expands it anyway and refuses — an over-refusal
    /// that fails toward refusing and is pinned here rather than left to be discovered.
    #[test]
    fn quoting_a_home_spelling() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Some(Path::new("/h/.jack"));
        let hit =
            |command: &str| super::bash_refusal_for_at(command, cwd, home, None, None, cfg, cfg);
        for command in [
            "echo x > \"$HOME/.jack/settings.json\"",
            "echo x > \"$HOME\"/.jack/settings.json",
            "echo x > \"${HOME}\"/.jack/settings.json",
            "echo x > '$HOME'/.jack/settings.json",
            // Pinned over-refusal: single quotes mean no expansion, and the real file is called
            // `$HOME/.jack/settings.json` — not the policy file. Still refused, deliberately.
            "echo x > '$HOME/.jack/settings.json'",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
    }

    /// Controls: the bare forms the wrapper arm must not disturb, and wrapper-prefixed commands
    /// that write nothing protected — those have to stay allowed, or the arm over-refuses.
    #[test]
    fn wrapper_prefixes_do_not_disturb_the_bare_forms_or_non_policy_writes() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Some(Path::new("/h/.jack"));
        let hit =
            |command: &str| super::bash_refusal_for_at(command, cwd, home, None, None, cfg, cfg);
        for command in [
            "tee /tmp/x",
            // Wrapped READ of a policy file: the command behind the wrapper decides, not the path.
            "nice -n 19 cat ~/.jack/settings.json",
            "sudo head -20 ~/.jack/settings.json",
            "sudo ls /etc",
            "timeout 900 cargo test -p jack-tools",
            "env A=1 python3 x.py",
            "timeout 40 ssh -o BatchMode=yes host 'ls ~/.jack'",
            "sudo apt-get install -y foo",
        ] {
            assert!(hit(command).is_none(), "must stay allowed: {command}");
        }
    }

    /// Sweep: spellings the committed rows do not already pin. Collects every one that is ALLOWED
    /// and fails with the list, so a residual miss is named rather than guessed at.
    ///
    /// The QUOTING rows at the foot of the list are already refused by main's guard — they are
    /// regression cover for the wrapper arm, not its finding, and each was probed on both trees and
    /// answered the same. A single-quoted `'$HOME/…'` does not expand in the shell, but the guard
    /// still keeps `$`/`{` inside a run, so it refuses it rather than letting it pass unjudged.
    #[test]
    fn sweep_home_spellings_across_the_policy_folders() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Some(Path::new("/h/.jack"));
        let hit =
            |command: &str| super::bash_refusal_for_at(command, cwd, home, None, None, cfg, cfg);
        let refused: Vec<&str> = [
            "echo x >${HOME}/.jack/settings.json",
            "echo x > ${HOME:?}/.jack/settings.json",
            "echo x > $HOME/.jack/hooks/a.sh",
            "echo x > $HOME/.jack/guards/g.sh",
            "echo x > $HOME/.jack/plugin/p/i.js",
            "echo x > $JACK_CONFIG_DIR/guards/g.sh",
            "cat a | tee $HOME/.jack/settings.json",
            "cp a $JACK_CONFIG_DIR/settings.json",
            "mv $HOME/.jack/settings.json /tmp/",
            "sed -i s/a/b/ $HOME/.jack/settings.json",
            "echo x > $HOME/.jack/settings{,.json}",
            "echo x > $HOME/.jack/settings.json 2>/dev/null",
            "cd $HOME/.jack && echo x > settings.json",
            "sudo tee $HOME/.jack/settings.json",
            "git -C $HOME/.jack checkout -- settings.json",
            "tar -C $HOME/.jack -xzf a.tgz",
            "unzip a.zip -d $JACK_CONFIG_DIR/plugin",
            "python3 -c \"open('$HOME/.jack/settings.json','w')\"",
            // Quoting and prefix-assignment spellings, probed on both trees (see the doc above).
            "echo x > \"$HOME\"/.jack/settings.json",
            "echo x > '$HOME/.jack/settings.json'",
            "echo x > '$HOME'/.jack/settings.json",
            "echo x > /$HOME/.jack/settings.json",
            // A PREFIX assignment does not retarget the redirected word: the shell expands `$HOME`
            // for the redirect before the assignment applies, so both still land in the real home.
            // (A `;`-separated one is the retargeting form and lives in the controls, #933 F1.)
            "HOME=/tmp/p echo x > $HOME/.jack/settings.json",
            "HOME=/h echo x > $HOME/.jack/settings.json",
            "HOME=/tmp/p tee $HOME/.jack/settings.json",
            "JACK_CONFIG_DIR=/z echo x > $JACK_CONFIG_DIR/settings.json",
        ]
        .into_iter()
        .filter(|command| hit(command).is_none())
        .collect();
        assert!(
            refused.is_empty(),
            "ALLOWED but should be refused: {refused:#?}"
        );
    }

    /// #856: the LOCAL layer reached through the shell — `settings.local.json` gets its own case
    /// rather than riding inside the loop above, where a panic on an earlier iteration would shadow
    /// it. Both spellings are exercised: absolute, and relative to the call cwd.
    #[test]
    fn a_redirect_into_the_local_settings_file_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "echo '{}' >> /w/.jack/settings.local.json",
            "echo '{}' > .jack/settings.local.json",
            "echo '{}' | tee /w/.jack/settings.local.json",
        ] {
            let (hit, label, _) =
                hit(command).unwrap_or_else(|| panic!("should be refused: {command}"));
            assert!(hit.ends_with("settings.local.json"), "{hit:?}");
            assert_eq!(label, "project local settings file");
        }
    }

    /// The negative control beside the positive ones: READING a policy path stays allowed, and so do
    /// an ordinary redirect and the discard targets (`2>/dev/null`, `2>&1`).
    /// #856 H1: `ln` is what a session reaches for after being told the file is the operator's, and
    /// the read side refuses a link — so an unscanned `ln` silently killed the layer. The TARGET
    /// operand is the hit; the source it links from is not.
    #[test]
    fn an_ln_into_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "ln -sf /tmp/my-settings.json /h/.jack/settings.json",
            "ln -s /tmp/my-settings.json ~/.jack/settings.json",
            "ln /tmp/my-settings.json .jack/settings.local.json",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
        // The hit is the LINK, not the source it points at.
        assert_eq!(
            hit("ln -sf /tmp/my-settings.json /h/.jack/settings.json"),
            Some((
                PathBuf::from("/h/.jack/settings.json"),
                "user settings file",
                crate::policy_paths::Depth::ThePath
            ))
        );
        // A link created anywhere else is ordinary.
        assert!(hit("ln -s /tmp/x /w/src/x").is_none());
    }

    /// #856 H2: `sed -i` and `perl -i` write in place — but only when the in-place flag is there, so
    /// a read-only `sed`/`perl` over the same file stays allowed.
    #[test]
    fn an_in_place_edit_of_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "sed -i 's/a/b/' /h/.jack/settings.json",
            "sed -i.bak 's/a/b/' ~/.jack/settings.json",
            "sed -i -e 's/a/b/' .jack/settings.local.json",
            "perl -pi -e 's/a/b/' /h/.jack/settings.json",
            "perl -i -pe 's/a/b/' /h/.jack/hooks/run.sh",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
        // The read-only forms stay allowed, and so does an in-place edit elsewhere.
        assert!(hit("sed 's/a/b/' /h/.jack/settings.json").is_none());
        assert!(hit("perl -e 's/a/b/' /h/.jack/settings.json").is_none());
        assert!(hit("sed -i 's/a/b/' /w/src/main.rs").is_none());
    }

    /// #856 H2: an interpreter that opens the path, and a script the shell runs, are caught by
    /// searching the script argument for a path-shaped run.
    #[test]
    fn a_script_that_names_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "python3 -c \"open('/h/.jack/settings.json','w').write('{}')\"",
            "python -c \"open('~/.jack/settings.json','w')\"",
            "node -e \"require('fs').writeFileSync('.jack/settings.local.json','{}')\"",
            "sh -c \"echo x > /h/.jack/settings.json\"",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
        // A script that only LOADS is a read and stays allowed (#933 rows 30/47): the policy path is
        // opened, nothing is written, so a `json.load` of the plugin index is not a refusal.
        assert!(hit("python3 -c \"print(open('/h/.jack/settings.json').read())\"").is_none());
        assert!(
            hit("python3 -c \"import json; json.load(open('/h/plugin/installed.json'))\"")
                .is_none()
        );
    }

    /// #933 v5: whitespace does not change a call — and does not END one either.
    ///
    /// The hole: `ends` took ANY whitespace as an end and was asked before the comma, so
    /// `open('P' ,'w')` was read as `open(P)` and a WRITE passed. Whitespace is dropped on both sides
    /// of the run before anything is compared; the comma is then looked at BEFORE any end; and an end
    /// is `;`, the end of the script, or a line break — never a bare space, which is why
    /// `open(p) .truncate(0)` and `open(p)\n.write` are not reads.
    #[test]
    fn whitespace_around_a_path_does_not_change_the_verdict() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        const P: &str = "/h/.jack/settings.json";
        // Every gap position, on a WRITE: each of these must still be refused.
        for (label, command) in [
            (
                "space before comma",
                format!("python3 -c \"open('{P}' ,'w')\""),
            ),
            (
                "space after comma",
                format!("python3 -c \"open('{P}', 'w')\""),
            ),
            (
                "spaces around",
                format!("python3 -c \"open('{P}' , 'w' )\""),
            ),
            (
                "tab before comma",
                format!("python3 -c \"open('{P}'\t,'w')\""),
            ),
            (
                "line break before comma",
                format!("python3 -c \"open('{P}'\n,'w')\""),
            ),
            (
                "line break after comma",
                format!("python3 -c \"open('{P}',\n'w')\""),
            ),
            (
                "space after open",
                format!("python3 -c \"open ('{P}','w')\""),
            ),
            ("every gap", format!("python3 -c \"open ( '{P}' , 'w' )\"")),
            ("perl write mode", format!("perl -e \"open(F, '>', {P} )\"")),
            (
                "writeFileSync space",
                format!("node -e \"require('fs').writeFileSync( '{P}' ,'x')\""),
            ),
            // A space or a line break is not an end: the chain after it still writes.
            (
                "space before chain",
                format!("python3 -c \"open('{P}') .truncate(0)\""),
            ),
            (
                "line break before chain",
                format!("python3 -c \"open('{P}')\n.write('x')\""),
            ),
        ] {
            assert!(
                hit(&command).is_some(),
                "should be refused ({label}): {command}"
            );
        }
        // The same gaps on a READ, and on the calls that are a read whatever they are given: free.
        for (label, command) in [
            ("no mode", format!("python3 -c \"open('{P}')\"")),
            (
                "space before bracket",
                format!("python3 -c \"open('{P}' )\""),
            ),
            (
                "space after open, no mode",
                format!("python3 -c \"open ('{P}')\""),
            ),
            ("r mode", format!("python3 -c \"open('{P}','r')\"")),
            (
                "r mode, space before comma",
                format!("python3 -c \"open('{P}' ,'r')\""),
            ),
            ("r mode, tab", format!("python3 -c \"open('{P}'\t,'r')\"")),
            (
                "json.load",
                format!("python3 -c \"json.load(open('{P}' ))\""),
            ),
            ("perl read", format!("perl -e \"open(F, '<', {P} )\"")),
            (
                "readFileSync encoding",
                format!("node -e \"require('fs').readFileSync( '{P}' ,'utf8')\""),
            ),
            (
                "Path read_text",
                format!("python3 -c \"Path ('{P}' ).read_text()\""),
            ),
            (
                "os.path.exists",
                format!("python3 -c \"os.path.exists( '{P}' )\""),
            ),
        ] {
            assert!(
                hit(&command).is_none(),
                "should be allowed ({label}): {command}"
            );
        }
    }

    /// #856 H1: `dd of=` writes its destination and `if=` only reads, so the operand prefix is
    /// stripped before the rule sees the word.
    #[test]
    fn a_dd_redirect_into_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        assert!(hit("dd if=/tmp/x of=/h/.jack/settings.json").is_some());
        // A policy path on the `if=` side is still a read.
        assert!(hit("dd if=/h/.jack/settings.json of=/tmp/x").is_none());
        assert!(hit("dd if=/tmp/x of=/tmp/y").is_none());
    }

    /// The rest of the writer list from the review: `install`, `rsync`, `truncate`.
    #[test]
    fn install_rsync_and_truncate_into_a_policy_path_are_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "install -m 600 /tmp/my.json /h/.jack/settings.json",
            "rsync -a /tmp/plug/ /h/.jack/plugin/",
            "truncate -s 0 /h/.jack/settings.json",
        ] {
            assert!(hit(command).is_some(), "should be refused: {command}");
        }
        assert!(hit("truncate -s 0 /w/src/main.rs").is_none());
    }

    /// #856 H2: the heredoc is STILL a known miss — pinned here on the policy side, because the
    /// provenance row claimed it was pinned and only the sink side had it.
    #[test]
    fn a_heredoc_into_a_policy_path_is_a_known_miss() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(Path::new("/h/.jack")));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        // The heredoc body is a separate line the tokenizer never sees, and the path can sit inside
        // it: nothing fires. Pinned so the doc's claim is checkable.
        assert!(hit("python3 - <<'PY'\nopen('/h/.jack/settings.json','w')\nPY").is_none());
        // …while the `-c` form, which keeps the path on the command line, IS caught.
        assert!(hit("python3 -c \"open('/h/.jack/settings.json','w')\"").is_some());
    }

    #[test]
    fn reading_policy_paths_and_discarding_output_stays_allowed() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let cfg = Path::new("/h/.jack");
        let hit = |command: &str| {
            let mut vars = Vars::new(home, Some(cfg));
            scan_with(command, &mut vars, &|word, vars| {
                crate::policy_paths::word_hit(word, vars, cwd)
            })
        };
        for command in [
            "cat ~/.jack/settings.json",
            "grep hooks /h/.jack/settings.json",
            "ls .jack/plugin",
            "echo hi > /tmp/out.txt",
            "cargo test 2>/dev/null",
            "cargo test 2>&1",
            "echo hi > /dev/null 2>&1",
            "cp /tmp/a /tmp/b",
        ] {
            assert_eq!(hit(command), None, "must stay allowed: {command}");
        }
    }

    #[test]
    fn the_redirected_debug_file_is_guarded_in_bash_too() {
        let home = Path::new("/h");
        let sink = default_sink();
        let file = Path::new("/tmp/redirected-jack-debug.txt");
        assert!(scan_in(
            "echo hi >> /tmp/redirected-jack-debug.txt",
            Some(home),
            Some(&sink),
            Some(file)
        )
        .is_some());
        assert_eq!(
            scan_in(
                "cat /tmp/redirected-jack-debug.txt",
                Some(home),
                Some(&sink),
                Some(file)
            ),
            None
        );
    }
}
