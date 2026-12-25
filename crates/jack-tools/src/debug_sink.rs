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
}

/// Split a command line into words and the operators this guard cares about. No shell parser: no
/// expansion, no globbing, no `${…}`, and a `$(…)` is just characters inside a word.
fn tokenize(command: &str) -> Vec<Tok> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();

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
                if chars.peek() == Some(&'<') {
                    chars.next();
                    if chars.peek() == Some(&'<') {
                        chars.next();
                    }
                }
                tokens.push(Tok::Sep);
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
fn protected_word(
    word: &str,
    home: Option<&Path>,
    sink_dir: Option<&Path>,
    debug_file: Option<&Path>,
) -> Option<PathBuf> {
    let expanded = if word == "~" {
        home.map(Path::to_path_buf)?
    } else if let Some(rest) = word.strip_prefix("~/") {
        home?.join(rest)
    } else {
        PathBuf::from(word)
    };
    let protected = debug_file.is_some_and(|file| is_the_debug_file(&expanded, file))
        || sink_dir.is_some_and(|dir| is_in_sink_dir(&expanded, dir));
    protected.then_some(expanded)
}

/// The one scanner behind both guards: the first write target the `hit` predicate recognises, or
/// `None`.
///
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
fn scan_with<T>(command: &str, hit: &dyn Fn(&str) -> Option<T>) -> Option<T> {
    /// The commands whose non-flag arguments are write targets.
    ///
    /// `ln` matters most (#856 H1): a session told that a settings file is the operator's reaches for
    /// `ln -sf` to "just point it somewhere", and the read side refuses a link — so an unscanned `ln`
    /// silently disables the layer. `install`, `rsync`, `truncate` and `dd` write an argument the
    /// same way and are scanned by the same rule.
    const WRITERS: [&str; 8] = [
        "cp", "mv", "tee", "ln", "install", "rsync", "truncate", "dd",
    ];
    /// The editors that write only when asked to edit in place (#856 H2). A read-only `sed` on a
    /// settings file stays allowed, which is why they are not plain writers.
    const IN_PLACE: [&str; 2] = ["sed", "perl"];
    /// Commands that write the target through a script argument (#856 H2): `python -c`,
    /// `node -e`, a `sh -c` string. The path sits inside the script, so the argument is searched
    /// for path-shaped runs rather than compared whole.
    const SCRIPT: [&str; 7] = ["python", "python3", "node", "ruby", "sh", "bash", "zsh"];

    /// How the words after a command are judged.
    #[derive(Clone, Copy)]
    enum Mode {
        /// Every non-flag word is a write target (`cp -r SRC DST`).
        Operand,
        /// An in-place editor: `Operand` from the first flag that contains `i` (`-i`, `-i.bak`,
        /// a glued `-pi`), and read-only until then.
        MaybeInPlace,
        /// A script command: every word is searched for an embedded path.
        Script,
    }

    let tokens = tokenize(command);
    let mut mode: Option<Mode> = None;
    // A writer is only a writer in COMMAND position (start of a segment). Without this, `grep cp
    // ~/.jack/debug/jack-1.txt` — an allowed READ that happens to mention `cp` — would be refused.
    let mut command_position = true;
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Tok::Sep => {
                mode = None;
                command_position = true;
            }
            Tok::Write => {
                // The word after a redirect IS its target, so it is consumed either way.
                if let Some(Tok::Word(word)) = tokens.get(index + 1) {
                    if let Some(path) = hit(word) {
                        return Some(path);
                    }
                    index += 1;
                }
                command_position = false;
            }
            Tok::Word(word) => {
                match mode {
                    // `cp -r SRC DST`: every non-flag argument of a writer is a write target.
                    // `dd of=DST` and `dd if=SRC` name their side, so the prefix is stripped before
                    // the rule sees the word — only `of=` is a target, `if=` is a read.
                    Some(Mode::Operand) if !word.starts_with('-') => {
                        // `dd of=DST` writes and `dd if=SRC` reads; only the `of=` side is a target.
                        if let Some(operand) = word.strip_prefix("of=") {
                            if let Some(path) = hit(operand) {
                                return Some(path);
                            }
                        } else if !word.starts_with("if=") {
                            if let Some(path) = hit(word) {
                                return Some(path);
                            }
                        }
                    }
                    Some(Mode::MaybeInPlace) => {
                        if word.starts_with('-') {
                            if word.trim_start_matches('-').contains('i') {
                                mode = Some(Mode::Operand);
                            }
                        } else {
                            // A `sed`/`perl` with no in-place flag only reads.
                            mode = None;
                        }
                    }
                    Some(Mode::Script) => {
                        if let Some(path) =
                            hit(word).or_else(|| embedded_paths(word).into_iter().find_map(hit))
                        {
                            return Some(path);
                        }
                    }
                    Some(Mode::Operand) => {}
                    None => {
                        if command_position {
                            mode = match command_name(word) {
                                name if WRITERS.contains(&name) => Some(Mode::Operand),
                                name if IN_PLACE.contains(&name) => Some(Mode::MaybeInPlace),
                                name if SCRIPT.contains(&name) => Some(Mode::Script),
                                _ => None,
                            };
                        }
                    }
                }
                command_position = false;
            }
        }
        index += 1;
    }
    None
}

/// The path-shaped runs inside `word` (#856 H2).
///
/// An interpreter is given the target inside a quoted script — `open('/h/.jack/settings.json','w')`
/// — so the word it arrives in is not a path. Splitting on the characters a path does not contain
/// leaves `/h/.jack/settings.json` whole and the `'`/`)`/`,` around it behind. Every run is then put
/// to the same rule, which rejects the ones that are not policy paths.
fn embedded_paths(word: &str) -> Vec<&str> {
    word.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '~')))
        .filter(|run| run.contains('/'))
        .collect()
}

/// [`scan_with`] bound to the sink rule: the sink dir or the redirected debug file.
fn scan_in(
    command: &str,
    home: Option<&Path>,
    sink_dir: Option<&Path>,
    debug_file: Option<&Path>,
) -> Option<PathBuf> {
    scan_with(command, &|word| {
        protected_word(word, home, sink_dir, debug_file)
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
    if let Some(path) = scan_in(
        command,
        env.home.as_deref(),
        env.sink_dir.as_deref(),
        env.debug_file.as_deref(),
    ) {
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
    let config_home = crate::policy_paths::config_home_from_process();
    let default_home = crate::policy_paths::default_home_from_process();
    let (path, label, depth) = scan_with(command, &|word| {
        crate::policy_paths::word_hit(
            word,
            env.home.as_deref(),
            cwd,
            config_home.as_deref(),
            default_home.as_deref(),
        )
    })?;
    Some(crate::policy_paths::bash_message(&path, label, depth))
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
    fn a_variable_assembled_redirect_is_a_known_miss() {
        // The KNOWN MISS, pinned in the tree rather than only in the MR text: the target is a
        // shell variable, so no lexical scan can see where the redirect lands.
        let home = Path::new("/h");
        let sink = default_sink();
        assert_eq!(
            scan_in(
                "f=~/.jack/debug/x; echo hi > \"$f\"",
                Some(home),
                Some(&sink),
                None
            ),
            None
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
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(cfg), None)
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

    /// #856: the LOCAL layer reached through the shell — `settings.local.json` gets its own case
    /// rather than riding inside the loop above, where a panic on an earlier iteration would shadow
    /// it. Both spellings are exercised: absolute, and relative to the call cwd.
    #[test]
    fn a_redirect_into_the_local_settings_file_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
    /// an ordinary redirect and the discard targets (`2&gt;/dev/null`, `2&gt;&1`).
    /// #856 H1: `ln` is what a session reaches for after being told the file is the operator's, and
    /// the read side refuses a link — so an unscanned `ln` silently killed the layer. The TARGET
    /// operand is the hit; the source it links from is not.
    #[test]
    fn an_ln_into_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
        // A reading interpreter is caught too: once a script command is in hand its arguments are
        // searched for any policy path, not only a written one. That fails toward refusing, which
        // for a settings file is the correct direction.
        assert!(hit("python3 -c \"print(open('/h/.jack/settings.json').read())\"").is_some());
    }

    /// #856 H1: `dd of=` writes its destination and `if=` only reads, so the operand prefix is
    /// stripped before the rule sees the word.
    #[test]
    fn a_dd_redirect_into_a_policy_path_is_refused() {
        let home = Some(Path::new("/h"));
        let cwd = Path::new("/w");
        let hit = |command: &str| {
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(Path::new("/h/.jack")), None)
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
            scan_with(command, &|word| {
                crate::policy_paths::word_hit(word, home, cwd, Some(cfg), None)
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
