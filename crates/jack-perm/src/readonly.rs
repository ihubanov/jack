//! Read-only `Bash` enforcement for read-only sub-agents (issue #219).
//!
//! `Explore` / `Plan` are documented as read-only: their prompts say "READ-ONLY MODE" and
//! enumerate the shell they may run (`ls`, `find`, `git log`, `git diff`, `wc`, `head`, `tail`,
//! `cat`, `git status`, `tree`). The named write tools (`Edit` / `Write` / `NotebookEdit`) are
//! removed from a read-only child's tool set (#219, `ChildFactory`), but `Bash` is not — and a
//! redirection (`echo … > file`) is a complete write path. [`ReadOnlyBashEngine`] closes that
//! path by refusing a `Bash` command that is not a **read-only** invocation, while every other
//! tool, and every child that is *not* read-only, keeps the inner engine's verdict unchanged.
//!
//! ## What "read-only" means here
//!
//! A command is read-only when **all** of these hold:
//! - it carries no output redirection (`>` / `>>` / `&>`) and no command substitution
//!   (`` ` `` / `$(`) — writes and arbitrary exec, the two ways a "read" command mutates;
//! - every segment of its pipeline / sequence begins with a command from
//!   [`READ_ONLY_COMMANDS`] — **default-deny**, so an unrecognised command (including a wrapper
//!   such as `env` / `xargs` / `command`, which could smuggle another command past a first-word
//!   check) is refused;
//! - the documented write-capable `find` predicates (`-exec`, `-delete`, …) and write-capable
//!   `git` subcommands are refused;
//! - an allowlisted command is not invoked with one of its own write-capable options
//!   ([`WRITE_OPTIONS`]: `git`'s `--output`, `xxd`'s `-r`) — the write-flag hole of issue #246;
//! - no segment carries a leading `VAR=value` assignment — it is the `env` wrapper with no
//!   command name to refuse, and it can point an allowlisted name at a different binary
//!   (`PATH=/tmp/evil ls`, `LD_PRELOAD=…`);
//! - the command is a bare name, not a path — a command word containing `/` is refused, so a
//!   planted `./ls` does not inherit `ls`'s verdict;
//! - tokens are compared with shell quote and escape removal applied, so a quoted predicate or
//!   option (`find . "-delete"`, `git diff "--output=x"`) does not slip past an equality rule.
//!
//! Default-deny is deliberate: these types *are* the harness's read-only posture, so an
//! unrecognised command fails closed rather than being trusted. The **documented** read-only
//! shell is preserved (every command named in the `Explore` / `Plan` prompts is in the
//! allowlist).
//!
//! ## Scope / limits
//!
//! The classifier is a **best-effort syntactic** guard, not a shell parser: quoting is honoured
//! when splitting segments and detecting redirection, and quote/escape removal is applied before
//! tokens are compared against the allowlists, so a benign quoted argument that happens to spell a
//! refused predicate (`find . -name '-delete'`) is refused too — over-refusal in the safe
//! direction. A command can still write through a channel this list does not name (e.g. a language
//! runtime reached by a bare-name command that is *not* allowlisted is refused, which is the
//! common case; the residual risk is an allowlisted command taking a write-capable flag **not**
//! named in [`WRITE_OPTIONS`]). It is a safety net
//! over the documented contract, not a kernel boundary — the sandbox (`jack-sandbox`) remains the
//! enforcement of last resort.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use async_trait::async_trait;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// The bare commands a read-only sub-agent may run. Default-deny: anything absent is refused.
///
/// Every command named in the `Explore` / `Plan` prompts (`ls`, `find`, `wc`, `tree`, `cat`,
/// `head`, `tail`, `git log` / `git diff` / `git status`) is here, together with their immediate
/// read-only relatives. Commands that can write without a redirection (`sed -i`, `tee`, `sort -o`,
/// `awk`'s `system()`, …) and command *wrappers* (`env`, `xargs`, `command`, `sudo`) are
/// deliberately **absent**.
pub const READ_ONLY_COMMANDS: &[&str] = &[
    "ls",
    "find",
    "tree",
    "cat",
    "head",
    "tail",
    "wc",
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "pwd",
    "echo",
    "printf",
    "basename",
    "dirname",
    "realpath",
    "readlink",
    "stat",
    "file",
    "du",
    "df",
    "cut",
    "tr",
    "column",
    "nl",
    "tac",
    "rev",
    "paste",
    "comm",
    "diff",
    "cmp",
    "true",
    "false",
    "test",
    "expr",
    "seq",
    "uname",
    "whoami",
    "id",
    "groups",
    "which",
    "type",
    "less",
    "more",
    "strings",
    "od",
    "xxd",
    "hexdump",
    "cksum",
    "md5sum",
    "sha1sum",
    "sha256sum",
    "sha512sum",
    "jq",
    "git",
    // Liveness / environment probes (#9): every ssh payload in a 24 h corpus was one of these,
    // and none of them touches a file. `date` reads the clock (`-s` sets it, not counted here).
    "hostname",
    "uptime",
    "ps",
    "pgrep",
    "fuser",
    "nproc",
    "free",
    "getconf",
    "locale",
    "date",
];

/// `find` predicates that write or run a command — refused even though `find` is read-only.
pub(crate) const MUTATING_FIND_PREDICATES: &[&str] = &[
    "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls",
];

/// `git` subcommands that only read. A write-capable subcommand (`add`, `commit`, `checkout`, …)
/// is refused by omission — default-deny again.
const READ_ONLY_GIT_SUBCOMMANDS: &[&str] = &[
    "log",
    "diff",
    "status",
    "show",
    "rev-parse",
    "rev-list",
    "ls-files",
    "ls-tree",
    "blame",
    "describe",
    "grep",
    "cat-file",
    "shortlog",
    "reflog",
    "whatchanged",
    "show-ref",
    "for-each-ref",
    "diff-tree",
    "diff-files",
    "merge-base",
    "name-rev",
    "symbolic-ref",
    "count-objects",
    "var",
];

/// Write-capable options of otherwise-read-only commands, keyed by the command's basename
/// (issue #246).
///
/// [`READ_ONLY_COMMANDS`] admits a command by *name*; a handful of those commands can still be
/// turned into a write by an *argument* — `git diff` / `git log` accept `--output=<file>`, and
/// `xxd -r` reverts a hex dump back to binary, writing `outfile`. A segment carrying one of these
/// options is refused even though its command is allowlisted.
///
/// Spellings are taken from each tool's own documentation, not guessed:
/// - `--output=<file>` — git-diff(1), git-log(1); also matched in the `--output <file>` form.
/// - `-r` / `-revert` — xxd(1) (`xxd -r [options] [infile [outfile]]`).
///
/// This is deliberately a small allowlist of *known* write options, not a blanket `-o` / `-O`
/// rule: `-o` is read-only for several allowlisted commands (`grep -o`, `ls -o`), so refusing it
/// by name alone would break the documented read-only shell.
const WRITE_OPTIONS: &[(&str, &[&str])] = &[("git", &["--output"]), ("xxd", &["-r", "-revert"])];

/// A [`PermissionEngine`] decorator that refuses a `Bash` command which is not read-only,
/// deferring **every** other decision to the inner engine (issue #219).
///
/// Wrap the lead's engine with this for a read-only sub-agent's runtime only; a child of any
/// other type keeps the inner engine directly, so nothing about a general child's `Bash` changes.
pub struct ReadOnlyBashEngine {
    inner: Arc<dyn PermissionEngine>,
    /// #960: how many `Bash` programs this helper's fence has refused. Reading commands are never
    /// refused, so they cannot move this; only a command the fence stopped does.
    refusals: AtomicU8,
}

impl ReadOnlyBashEngine {
    /// Constrain `inner` so a non-read-only `Bash` command is denied.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>) -> Self {
        Self {
            inner,
            refusals: AtomicU8::new(0),
        }
    }

    /// Refuse one `Bash` line, counting it, with the half of the answer its own command word
    /// deserves (#960).
    ///
    /// The count is the fence's own and is telemetry only: it moves here and nowhere else, and the
    /// loop keeps its own separate tally of consecutive refused replies. `verification` keeps its
    /// own engine (it CAN run programs) and is out of scope.
    ///
    /// EVERY refusal carries the marker prefix, so the loop tallies markers rather than reading
    /// `jack-perm` prose. The tail is chosen from the line itself: a command word that is a
    /// **program** earns "no other spelling will help", because that is true — but a word that is
    /// already a READING command was allowed by the word rule and only its line was not, and for
    /// those the tired sentence is a lie: the operator measured helpers that went on to make 300,
    /// 85 and 64 more calls after two refusals, mostly on `git`, `ls`, `sed` and `grep` in a form
    /// the fence does not take. Those get told WHAT in the line is refused and that the plain form
    /// works instead.
    fn refuse(&self, command: &str, body: String) -> Decision {
        self.refusals.fetch_add(1, Ordering::Relaxed);
        let tail = match judged_word(command) {
            Some(word) if READ_ONLY_COMMANDS.contains(&word.as_str()) => {
                let (what, cure) = if scan(command).unsafe_token {
                    (
                        "a redirection or a command substitution in the line is not read-only",
                        "the plain form works: the same command with no `>` and no `$(...)`",
                    )
                } else {
                    (
                        "an option or a wrapper in the line is not read-only",
                        "the plain form works: the same command without that option",
                    )
                };
                format!("`{word}` is a reading command and is allowed by name, but {what}. {cure}.")
            }
            Some(word) => format!(
                "`{word}` is not a program this helper can run: read-only sub-agents run reading \
                 commands only. This helper can run no program at all, so no other spelling of \
                 `{command}` will help."
            ),
            None => "The line names no command word at all, so nothing can be judged read-only."
                .to_string(),
        };
        Decision::Deny {
            reason: format!("{READ_ONLY_FENCE_REFUSED_PREFIX}: {body} {tail}"),
        }
    }
}

/// The command word the fence actually judged: the first word of the first segment that is not a
/// `cd` and not a `VAR=value` wrapper (both are skipped by the same rules as the verdict itself).
///
/// Used only to choose the refusal's wording, never to decide it — a `None` here is a line with no
/// word to explain, not a second verdict.
fn judged_word(command: &str) -> Option<String> {
    scan(command).segments.iter().find_map(|segment| {
        let word = unquote(segment.split_whitespace().next()?);
        (!word.is_empty() && word != "cd" && !is_assignment(&word)).then_some(word)
    })
}

/// #960: the marker at the head of EVERY program refusal, so the loop can tell this fence apart
/// from any other denial.
///
/// A helper that can run no program cannot be steered towards one, and until this marker existed
/// the loop could not tell the fence's refusals apart from any other denial: the reason is
/// `jack-perm` prose, so a text read in the loop is a guess. The prefix is written by the producer,
/// the same contract `BUILTIN_REDIRECT_DENIAL_PREFIX` uses, and the loop only reads it back — it
/// counts the markers, folds them per reply, and ends the run only after three refused replies in
/// a row.
pub const READ_ONLY_FENCE_REFUSED_PREFIX: &str = "read-only-fence-refused";

#[async_trait]
impl PermissionEngine for ReadOnlyBashEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        if request.tool == "Bash" {
            // #352: fail CLOSED. A `Bash` request with no `command`, or one whose `command` is
            // not a string, is not provably read-only — so it is denied here rather than
            // deferred. Deferring it let the one check this decorator exists to make fall
            // through to an inner engine that knows nothing about the read-only posture.
            let Some(command) = request.input.get("command").and_then(|v| v.as_str()) else {
                return self.refuse(
                    "",
                    "Permission to use Bash has been denied: read-only sub-agents may not run a \
                     Bash request whose `command` is missing or is not a string."
                        .to_string(),
                );
            };
            if !is_read_only_command(command) {
                return self.refuse(
                    command,
                    format!(
                        "Permission to use Bash has been denied: read-only sub-agents may not run \
                         a command that writes or is not recognised as read-only ({command:?})."
                    ),
                );
            }
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

/// Whether a shell `command` is a read-only invocation (see the module docs for the contract).
#[must_use]
pub fn is_read_only_command(command: &str) -> bool {
    let scan = scan(command);
    if scan.unsafe_token {
        return false;
    }
    scan.segments
        .iter()
        .all(|segment| segment_is_read_only(segment))
}

/// Whether `command` sends output to a **file**, as opposed to a duplicated descriptor.
///
/// Exported so a caller that does its own accounting (the read budget, #907) shares this
/// definition instead of testing `contains('>')`. `2>&1`, `>&2` and `2>/dev/null` create no file
/// and write nothing, so they are not writes; `echo x > f` is.
#[must_use]
pub fn writes_via_redirection(command: &str) -> bool {
    scan(command).unsafe_token
}

/// Whether `word`, the operand of a `>&` / `N>&`, names a DESCRIPTOR rather than a file.
///
/// The bound is the whole word, never its first character: `>&0x1`, `>&1x` and `>&1-2` all start
/// with a digit yet bash opens a file named after them, so a peek at one digit allows a write.
/// Probed against real bash in a scratch dir, classifying by whether a file appeared. Harmless is
/// an all-digit word (`>&2`, `2>&01` — a leading zero is still fd 1), an all-digit word with one
/// trailing `-` (`2>&1-`, bash's "ambiguous redirect": an error, but no file), an all-digit word
/// naming an unopened fd (`2>&12`, "Bad file descriptor", again no file), or a word leading with
/// `-` (`2>&-`, `2>&-x`, `2>&--`). Everything else is a file target.
///
/// Exported so the fence's tokenizer and the read budget's residue filter share this one test
/// rather than each re-deriving a weaker one (#877).
#[must_use]
pub fn is_descriptor_word(word: &str) -> bool {
    if word.starts_with('-') {
        return true;
    }
    let digits = word.strip_suffix('-').unwrap_or(word);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// The result of a quote-aware walk over a command line.
struct Scan {
    /// The pipeline / sequence segments, with separators removed.
    segments: Vec<String>,
    /// A write redirection or command substitution was seen outside single quotes.
    unsafe_token: bool,
}

/// Walk `command`, splitting on unquoted separators (`|`, `&`, `;`, newline) and flagging an
/// unquoted output redirection (`>`) or command substitution (`` ` `` / `$(`). Single quotes are
/// literal; double quotes still expand substitutions and are therefore scanned for those.
fn scan(command: &str) -> Scan {
    let mut segments: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut unsafe_token = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                }
                current.push(c);
            }
            Some('"') => match c {
                '\\' => {
                    current.push(c);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                '"' => {
                    quote = None;
                    current.push(c);
                }
                _ => {
                    if c == '`' || (c == '$' && chars.peek() == Some(&'(')) {
                        unsafe_token = true;
                    }
                    current.push(c);
                }
            },
            _ => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    current.push(c);
                }
                '\\' => {
                    current.push(c);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                '`' => {
                    unsafe_token = true;
                    current.push(c);
                }
                '$' => {
                    if chars.peek() == Some(&'(') {
                        unsafe_token = true;
                    }
                    current.push(c);
                }
                '>' => {
                    // A redirection. Two things must not leak out of it: the descriptor
                    // number already buffered (`2>` leaves a bare `2`), and the target —
                    // `2>&1` splits at the `&` arm below, so an unconsumed `1` becomes its
                    // own segment whose program nothing allowlists (#907).
                    let digits = current.len()
                        - current.trim_end_matches(|c: char| c.is_ascii_digit()).len();
                    let whole_word = digits == current.len()
                        || current[..current.len() - digits].ends_with(char::is_whitespace);
                    if digits > 0 && whole_word {
                        current.truncate(current.len() - digits);
                    }
                    if chars.peek() == Some(&'>') {
                        chars.next(); // `>>`, an append
                    }
                    // `>&N` / `N>&M` / `N>&-`: a descriptor is duplicated or closed, so no file is
                    // created and nothing is written. That holds ONLY when a descriptor follows
                    // the `&` — bash spells the stdout+stderr redirects `>&` and `&>` too, and
                    // `echo x >& f`, `echo x &> f`, `echo x &>> f` all open a real file. So read
                    // the target as a file unless a descriptor or `-` is there.
                    //
                    // The bound is the WHOLE word, never its first character — see
                    // `is_descriptor_word` for the probed grammar and why a peek is not enough.
                    if chars.peek() == Some(&'&') {
                        chars.next();
                        while chars.peek().is_some_and(|c| c.is_whitespace()) {
                            chars.next();
                        }
                        let mut word = String::new();
                        while chars.peek().is_some_and(|c| {
                            !c.is_whitespace() && !matches!(c, '|' | '&' | ';' | '>' | '<')
                        }) {
                            word.push(chars.next().expect("peeked"));
                        }
                        if !is_descriptor_word(&word) && word != "/dev/null" {
                            unsafe_token = true;
                        }
                        continue;
                    }
                    // A real file — except `/dev/null`, which keeps nothing.
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                    let mut target = String::new();
                    while chars.peek().is_some_and(|c| {
                        !c.is_whitespace() && !matches!(c, '|' | '&' | ';' | '>' | '<')
                    }) {
                        target.push(chars.next().expect("peeked"));
                    }
                    if target != "/dev/null" {
                        unsafe_token = true;
                    }
                }
                // `&>` and `&>>` are the stdout+stderr spellings of `>`, so unlike a bare `&`
                // they open a FILE — `&>2` writes a file literally named `2`, where `>&2`
                // duplicates a descriptor. Read the target here, because the `&` separator would
                // otherwise tear them in half and leave `> f` as its own segment.
                '&' => {
                    if chars.peek() != Some(&'>') {
                        segments.push(std::mem::take(&mut current));
                        continue;
                    }
                    chars.next();
                    if chars.peek() == Some(&'>') {
                        chars.next(); // `&>>`, an append
                    }
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                    let mut target = String::new();
                    while chars.peek().is_some_and(|c| {
                        !c.is_whitespace() && !matches!(c, '|' | '&' | ';' | '>' | '<')
                    }) {
                        target.push(chars.next().expect("peeked"));
                    }
                    if target != "/dev/null" {
                        unsafe_token = true;
                    }
                }
                '|' | ';' | '\n' => segments.push(std::mem::take(&mut current)),
                _ => current.push(c),
            },
        }
    }
    segments.push(current);
    Scan {
        segments,
        unsafe_token,
    }
}

/// `token` with shell quoting and backslash escapes removed, for comparing against the allowlists.
///
/// The shell performs quote and escape removal before it runs a command, so `"-delete"`,
/// `'-delete'` and `\-delete` all reach `find` as exactly `-delete`. Comparing the raw token lets
/// any of them slip past an equality rule (issue #352). Removing every quote and backslash
/// over-approximates the shell's word — a quote with no closing pair is dropped too — so a benign
/// quoted argument that spells a refused token is refused; that errs in the safe direction.
fn unquote(token: &str) -> String {
    token
        .chars()
        .filter(|c| *c != '\'' && *c != '"' && *c != '\\')
        .collect()
}

/// Program names that ARE Jack: the `jack` binary this crate's own CLI builds, and its `jack-cli`
/// alias.
///
/// A worker may not start a second Jack through the shell (issue #394). The child it starts is
/// absent from the lead's agent rows, attaches its own node and reports nothing back, so the work
/// silently leaves the session that owns it. The supported route is the `Agent` tool: the lead
/// dispatches `Plan` (`subagent_type: "Plan"`) before the hand-off.
const JACK_PROGRAMS: &[&str] = &["jack", "jack-cli"];

/// Shell wrappers that run the rest of their segment as a command, with the number of non-option
/// arguments each consumes before that command. The program after a wrapper is still the segment's
/// program, so `timeout 420 jack -p …` is a nested Jack while `timeout 420 cargo test` is not.
const WRAPPERS: &[(&str, usize)] = &[
    ("timeout", 1),
    ("env", 0),
    ("nice", 0),
    ("nohup", 0),
    ("setsid", 0),
    ("command", 0),
    ("exec", 0),
    ("stdbuf", 0),
];

/// Whether `word` names a Jack to run — by bare name, or by a path whose final component is one.
///
/// Paths are accepted in every form a worker actually spells the binary (`./jack`,
/// `target/debug/jack`, `/usr/local/bin/jack`): the directory it sits in says nothing about
/// whether running it starts a second Jack, so the final component alone decides. Refusing a
/// directory's worth of lookalikes is the safe direction — the only false positive is another
/// program literally named `jack`, which a worker should not be running either.
fn embedded_jack_program(word: &str) -> bool {
    let file = word.rsplit('/').next().unwrap_or(word);
    JACK_PROGRAMS.contains(&file)
}

/// The program a shell segment runs: its first token that is neither a leading `VAR=value`
/// assignment, an option, nor one of [`WRAPPERS`] (or a wrapper's own argument).
///
/// This is a *command position* test, not a substring test: `grep -rn jack src` names Jack in an
/// argument and must stay allowed, while `timeout 420 jack -p …` runs it.
fn command_program(segment: &str) -> Option<String> {
    let tokens: Vec<String> = segment.split_whitespace().map(unquote).collect();
    let mut i = 0;
    loop {
        while i < tokens.len() && (is_assignment(&tokens[i]) || tokens[i].starts_with('-')) {
            i += 1;
        }
        let word = tokens.get(i)?;
        match WRAPPERS.iter().find(|(name, _)| *name == word.as_str()) {
            Some((_, nargs)) => i += 1 + nargs,
            None => return Some(word.clone()),
        }
    }
}

/// Shells whose `-c` argument is itself a command line, so `bash -c 'jack -p …'` runs Jack even
/// though the segment's program is `bash` (issue #394).
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];

/// How many nested shells deep [`runs_jack`] will look. Each pass dequotes one level, so a worker
/// gains nothing from nesting further: the level that spells `jack` is reached by pass three.
const NESTED_SCAN_DEPTH: usize = 3;

/// The script a segment hands to a shell, when that shell is the segment's program and takes a
/// `-c`-style flag (`-c`, `-lc`, `-ec`…).
///
/// Returning the script rather than a verdict lets [`runs_jack`] apply the same command-position
/// test to it that it applies to the outer line, instead of looking for `jack` as a substring.
fn shell_script(segment: &str) -> Option<String> {
    let program = command_program(segment)?;
    let file = program.rsplit('/').next().unwrap_or(&program);
    if !SHELLS.contains(&file) {
        return None;
    }
    let tokens: Vec<String> = segment.split_whitespace().map(unquote).collect();
    // Skip past the program's own token, then past its flags until the one carrying the script.
    // `--norc` and friends are skipped: only the single-dash forms take a command.
    let start = tokens.iter().position(|token| *token == program)? + 1;
    let flag = tokens[start..].iter().position(|token| {
        token.starts_with('-') && !token.starts_with("--") && token.contains('c')
    })?;
    let script = tokens[start + flag + 1..].join(" ");
    (!script.is_empty()).then_some(script)
}

/// Whether `command` starts Jack at a command position in any of its segments, or in the script a
/// shell in one of them is told to run.
///
/// Bounded, not a cage: a command substitution (`$(jack -p …)`) still hides the program inside
/// another program's argument, where this test does not look. What it covers is the route a worker
/// actually takes — `jack -p` directly, behind a wrapper, or inside a shell's `-c` script.
fn runs_jack(command: &str) -> bool {
    runs_jack_nested(command, 0)
}

fn runs_jack_nested(command: &str, depth: usize) -> bool {
    command.split(['|', '&', ';', '\n']).any(|segment| {
        command_program(segment).is_some_and(|program| embedded_jack_program(&program))
            || (depth < NESTED_SCAN_DEPTH
                && shell_script(segment).is_some_and(|script| runs_jack_nested(&script, depth + 1)))
    })
}

/// The refusal a worker sees when it tries to start a nested Jack (issue #394). It names the route
/// to take instead, because a refusal that only says "no" leaves the worker with no next step and
/// it retries the same shell call.
pub const NESTED_JACK_REFUSAL: &str = "Permission to use Bash has been denied: a worker may not \
     start a nested Jack through the shell (`jack -p …`). That child runs outside this session — \
     it is invisible to the agent rows, attaches its own node and reports nothing back. The lead \
     dispatches Plan through the `Agent` tool (`subagent_type: \"Plan\"`) before the hand-off; ask \
     the lead for that step instead of starting a second Jack.";

/// Refuse a `Bash` request that would start a second Jack, in place of [`runs_jack`]'s own reason.
///
/// Wrap every worker sub-agent's runtime with this. It denies only Jack at a command position and
/// defers everything else to the inner engine, so it is a narrow guard rather than a write check
/// (that is [`ReadOnlyBashEngine`]'s job).
pub struct NoNestedJackEngine {
    inner: Arc<dyn PermissionEngine>,
}

impl NoNestedJackEngine {
    /// Wrap `inner` so a `Bash` request running Jack is denied with [`NESTED_JACK_REFUSAL`].
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl PermissionEngine for NoNestedJackEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        // A `Bash` request with no readable `command` cannot be judged here; unlike the
        // read-only decorator, deferring it is safe — this decorator is not a write guard, so
        // the inner engine still decides it.
        let command = request
            .input
            .get("command")
            .and_then(serde_json::Value::as_str);
        if request.tool == "Bash" && command.is_some_and(runs_jack) {
            return Decision::Deny {
                reason: NESTED_JACK_REFUSAL.to_string(),
            };
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

/// Whether one pipeline / sequence segment is a read-only invocation.
fn segment_is_read_only(segment: &str) -> bool {
    // Compare the dequoted token, or quoting one character defeats every equality rule below
    // (issue #352).
    let tokens: Vec<String> = segment.split_whitespace().map(unquote).collect();
    let Some(word) = tokens.first() else {
        return true; // an empty segment (`;;`) imposes nothing
    };
    // #352: a leading `VAR=value` is the `env` wrapper with no command name to refuse. It can
    // point an allowlisted name at a different binary (`PATH=/tmp/evil ls`, `LD_PRELOAD=…`), so
    // refuse the segment instead of skipping the assignment and judging only the command word.
    if is_assignment(word) {
        return false;
    }
    // #352: judge a command by NAME, not by a path's basename. A planted executable (`./ls`,
    // `/tmp/attacker/ls`) must not inherit `ls`'s verdict, and a read-only invocation has no
    // need to name its command by path.
    if word.contains('/') {
        return false;
    }
    let args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();
    // #907: `cd <dir>` only changes which tree the NEXT segment reads; it cannot write. Without
    // this, `cd /repo && grep …` — the canonical survey, and the opening segment of most fleet
    // shell calls — was refused as a whole although every other segment is a read. It sits AFTER
    // the assignment and path rules, so `PATH=x cd` stays refused, and a substitution inside it
    // (`cd "$(rm -rf x)"`) is already flagged by `scan`.
    if word == "cd" {
        return true;
    }
    if has_write_option(word, &args) {
        return false;
    }
    match word.as_str() {
        "git" => git_is_read_only(&args),
        "ssh" => ssh_is_read_only(segment),
        "find" => !args.iter().any(|a| MUTATING_FIND_PREDICATES.contains(a)),
        _ => READ_ONLY_COMMANDS.contains(&word.as_str()),
    }
}

/// `-o Key=Value` keys that cannot run a local program. `ProxyCommand`, `LocalCommand` and
/// `KnownHostsCommand` name programs, so they are refused by omission — this is an allowlist.
const HARMLESS_SSH_OPTION_KEYS: &[&str] = &[
    "batchmode",
    "connecttimeout",
    "identitiesonly",
    "loglevel",
    "port",
    "proxyjump",
    "serveralivecountmax",
    "serveraliveinterval",
    "stricthostkeychecking",
    "userknownhostsfile",
];

/// `ssh` options that are refused outright, because something beyond a read happens.
///
/// Each one either loads code that runs on THIS machine or leaves a lasting side effect:
///
/// - `-I <lib>` loads a PKCS#11 shared library — arbitrary native code, inside this process.
/// - `-L`/`-R`/`-D`/`-w`/`-W` forward ports, so a tunnel survives the command; `-W` hands stdio to
///   one.
/// - `-f`/`-N` background the process, which is the tunnel's usual spelling — the call returns
///   while something is still running.
/// - `-M`/`-S`/`-O` are connection-master control: `-O exit`/`stop`/`forward`/`cancel` act on an
///   existing master rather than on a new connection.
/// - `-E` appends a client log and `-F` swaps the whole config, which may carry a `ProxyCommand`.
const REFUSED_SSH_LETTERS: &[char] = &[
    'D', 'E', 'F', 'I', 'L', 'M', 'N', 'O', 'R', 'S', 'W', 'f', 'w',
];

/// Single-letter `ssh` options that consume the next word as their value.
const SSH_LETTER_OPTS_WITH_ARG: &[char] = &[
    'b', 'c', 'D', 'F', 'I', 'i', 'J', 'L', 'l', 'm', 'O', 'o', 'p', 'Q', 'R', 'S', 'W', 'w',
];

/// Whether an `ssh` invocation reads (#9).
///
/// `ssh` was not allowlisted at all, so every remote probe was refused — 158 in one 24 h corpus,
/// all of them `hostname`/`true`/`uptime`-shaped. Two things make an ssh call safe to call a read:
/// nothing it can run **locally** executes (that is what the option walk polices), and the payload
/// it hands the remote shell is itself read-only — judged by this same function, so `ssh h
/// 'rm -rf x'` is refused by the identical rules a local `rm -rf x` would be.
///
/// A bare `ssh host` with no payload is refused: ssh then starts an interactive session, whose
/// contents this cannot see. `ssh -V`/`-G`/`-Q` connect to nothing and are allowed.
pub fn ssh_is_read_only(segment: &str) -> bool {
    let tokens = shell_words(segment);
    let args: Vec<&str> = tokens.iter().map(|(raw, _, _)| *raw).collect();
    let mut i = 1; // tokens[0] is the `ssh` word itself
    let mut connects = true;
    let mut seen_destination = false;
    let mut payload_at: Option<usize> = None;
    while i < args.len() {
        let arg = args[i];
        if arg == "--" {
            i += 1;
            if seen_destination {
                payload_at = tokens.get(i).map(|token| token.1);
                break;
            }
            continue;
        }
        if let Some(long) = arg.strip_prefix("--") {
            if matches!(long, "version" | "help") {
                connects = false;
            }
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            let letters: Vec<char> = arg[1..].chars().collect();
            // Anything that executes locally or outlives the call. `-I` loads a library, the
            // forwarding and master-control letters act beyond a read, and `-f`/`-N` background the
            // process. `-E` writes a log and `-F` swaps the config out from under every other rule
            // here — see REFUSED_SSH_LETTERS.
            if letters.iter().any(|c| REFUSED_SSH_LETTERS.contains(c)) {
                return false;
            }
            for (j, c) in letters.iter().enumerate() {
                if matches!(c, 'V' | 'h' | 'G' | 'Q') {
                    connects = false;
                }
                if *c == 'o' {
                    // Attached (`-oKey=value`) or the following word — and `i` is advanced only
                    // by the valued-option branch below, never here, or the destination is skipped.
                    let value: String = if j + 1 < letters.len() {
                        letters[j + 1..].iter().collect()
                    } else {
                        match args.get(i + 1) {
                            Some(value) => (*value).to_string(),
                            None => return false,
                        }
                    };
                    let (key, setting) = match value.split_once('=') {
                        Some((key, setting)) => (key, setting),
                        None => (value.as_str(), ""),
                    };
                    let key = key.to_ascii_lowercase();
                    if !HARMLESS_SSH_OPTION_KEYS.contains(&key.as_str()) {
                        return false;
                    }
                    // Two allowlisted keys are only inert at one particular value. Both decide
                    // whether a HOST KEY IS WRITTEN DOWN: a non-`/dev/null` known_hosts is opened
                    // for writing, and any StrictHostKeyChecking other than `yes` (`ask`,
                    // `accept-new`, `no`) either prompts or writes the key. So the pair is allowed
                    // only in the spelling that provably writes nothing.
                    match key.as_str() {
                        "userknownhostsfile" if setting != "/dev/null" => return false,
                        "stricthostkeychecking" if setting != "yes" => return false,
                        _ => {}
                    }
                }
                if SSH_LETTER_OPTS_WITH_ARG.contains(c) {
                    if j + 1 == letters.len() {
                        i += 1; // the value is the following word
                    }
                    break;
                }
            }
            i += 1;
            continue;
        }
        if seen_destination {
            payload_at = Some(tokens[i].1); // start of the payload token
            break;
        }
        seen_destination = true; // the destination; options may still follow it before the payload
        i += 1;
    }
    let Some(at) = payload_at else {
        return !connects;
    };
    if i >= args.len() {
        return !connects;
    }
    // The rest is the remote payload, taken from the RAW segment so its own quoting survives — a
    // token re-join loses it and `grep -n "^fn \|^#\[test\]"` then splits on its own `|`. One
    // layer of surrounding quotes is stripped because that quoting was ssh's, not the shell's.
    let payload = segment[at..].trim();
    let payload = payload
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
        .or_else(|| {
            payload
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
        })
        .unwrap_or(payload);
    is_read_only_command(payload)
}

/// Split `segment` into `(raw token, start, end)` on whitespace, keeping a quoted run whole.
/// The offsets are byte positions into `segment`, so a caller can slice the original text.
fn shell_words(segment: &str) -> Vec<(&str, usize, usize)> {
    let bytes = segment.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
        } else {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
        }
        out.push((&segment[start..i], start, i));
    }
    out
}

/// Whether an otherwise-read-only `command` is invoked with one of its write-capable options
/// ([`WRITE_OPTIONS`], issue #246).
///
/// An option matches both bare (`--output file`) and assigned (`--output=file`); the assigned form
/// is matched by prefix of `option=` so a *different*, read-only option that merely shares the
/// stem (`--output-indicator-new`) is left alone.
///
/// Exported alongside [`writes_via_redirection`] so the read budget (#907) judges the same write
/// channels the fence does instead of treating `git log --output=f` as a read.
pub fn has_write_option(command: &str, args: &[&str]) -> bool {
    for &(cmd, options) in WRITE_OPTIONS {
        if cmd != command {
            continue;
        }
        for &option in options {
            if args
                .iter()
                .any(|arg| *arg == option || arg.starts_with(&format!("{option}=")))
            {
                return true;
            }
        }
    }
    false
}

/// Whether a token is a leading `VAR=value` assignment (not a command or an option).
pub(crate) fn is_assignment(token: &str) -> bool {
    let Some((name, _)) = token.split_once('=') else {
        return false;
    };
    !name.is_empty()
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `-c <key>=<value>` settings that cannot execute anything. Deliberately an ALLOWLIST of display
/// keys: a key git adds later is refused until it is named here, so a new exec hook cannot arrive
/// silently allowed. `alias.*` is a refusal (#907).
const HARMLESS_GIT_CONFIG_PREFIXES: &[&str] = &["color.", "log."];
const HARMLESS_GIT_CONFIG_KEYS: &[&str] = &["core.quotepath", "core.pager"];
/// `core.pager` runs whatever it names, so it is harmless only for the stock pagers.
const HARMLESS_GIT_PAGERS: &[&str] = &["cat", "less"];

/// Whether one `-c` setting is inert.
fn git_config_is_harmless(setting: &str) -> bool {
    let Some((key, value)) = setting.split_once('=') else {
        return false;
    };
    // A `.cmd` / `.command` suffix names an external program, whatever the prefix.
    if key.ends_with(".cmd") || key.ends_with(".command") {
        return false;
    }
    if key == "core.pager" {
        return HARMLESS_GIT_PAGERS.contains(&value.trim());
    }
    HARMLESS_GIT_CONFIG_KEYS.contains(&key)
        || HARMLESS_GIT_CONFIG_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

/// Whether a `git` invocation reads (its subcommand is in [`READ_ONLY_GIT_SUBCOMMANDS`]).
///
/// Three of git's global options can run arbitrary code and are what this walks so carefully
/// (#907): `--exec-path` points git at another binary's directory, and `-c` sets any config key —
/// `core.pager`, `core.fsmonitor`, `core.sshCommand`, `core.hooksPath`, `alias.*` and friends are
/// all commands in disguise. So `-c` is admitted only for [`git_config_is_harmless`] keys and
/// `--exec-path` is refused outright, in both its `=` form and its bare form.
/// Public because the read-budget counter in `jack-core` asks the same question and must not
/// keep a weaker second copy of it.
pub fn git_is_read_only(args: &[&str]) -> bool {
    match walk_git_globals(args) {
        GitGlobal::Subcommand(sub) => READ_ONLY_GIT_SUBCOMMANDS.contains(&sub),
        // `git --version` is no subcommand, but it neither reads nor writes; the verification
        // engine has always allowed it, and both share the fixture, so they must agree here too.
        GitGlobal::Nothing => git_is_version_query(args),
        GitGlobal::Executes => false,
    }
}

/// Where a `git` argument list lands once its global options have been walked.
pub(crate) enum GitGlobal<'a> {
    /// The first positional token — the subcommand, and nothing after it matters here.
    Subcommand(&'a str),
    /// Only global options, no positional token at all.
    Nothing,
    /// A global option can execute code, so nothing after it is guaranteed inert.
    Executes,
}

/// Walk `git`'s global options up to the subcommand, policing the three that execute.
fn walk_git_globals<'a>(args: &[&'a str]) -> GitGlobal<'a> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        // `--exec-path=<dir>` and `--exec-path <dir>`: both point git at another binary.
        if arg.starts_with("--exec-path") {
            return GitGlobal::Executes;
        }
        match arg {
            // `-c k=v`: a setting, harmless only if the key cannot execute.
            "-c" => {
                let Some(setting) = args.get(i + 1) else {
                    return GitGlobal::Executes;
                };
                if !git_config_is_harmless(setting) {
                    return GitGlobal::Executes;
                }
                i += 2;
            }
            // `-C <dir>` and the options that only relocate the repository.
            "-C" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            // `--no-pager` and any other option (`--git-dir=x` included) is a bare flag.
            _ if arg.starts_with('-') => i += 1,
            // The first positional token is the subcommand.
            _ => return GitGlobal::Subcommand(arg),
        }
    }
    GitGlobal::Nothing
}

/// Whether a `git` argument list is a bare version query — `git --version`, and through
/// exec-safe global options like `git -C dir --version`. It reads nothing and writes nothing, so
/// it is neither a read-only-git subcommand nor a version-control write: allowed in its own
/// right. It walks the same options as [`git_is_read_only`], so `git -c alias.x='!rm -rf y'
/// --version` (where git runs the alias, not the version) is refused there too.
pub(crate) fn git_is_version_query(args: &[&str]) -> bool {
    args.last() == Some(&"--version") && matches!(walk_git_globals(args), GitGlobal::Nothing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PermissionRule, RulesEngine, Ruleset, WorkspaceTrust};
    use serde_json::json;
    use std::path::PathBuf;

    fn req(command: &str) -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: "Bash".into(),
            input: json!({ "command": command }),
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from("/w"),
            trust: WorkspaceTrust::Trusted,
        }
    }

    #[test]
    fn documented_read_only_shell_is_preserved() {
        for command in [
            "ls",
            "ls -la src",
            "find . -name '*.rs'",
            "wc -l src/main.rs",
            "tree",
            "cat README.md",
            "head -20 src/lib.rs",
            "tail -f -n 5 log",
            "git log --oneline -5",
            "git diff",
            "git status",
            "grep -rn 'fn main' src",
            "ls -la | grep target",
            // Positive controls for the #246 write-option check: these must NOT be over-refused.
            "git diff --output-indicator-new=+",
            "grep -o 'pattern' src/main.rs",
            "ls -o src",
            "xxd src/main.rs",
        ] {
            assert!(
                is_read_only_command(command),
                "should be read-only: {command}"
            );
        }
    }

    #[test]
    fn redirection_and_write_commands_are_refused() {
        for command in [
            "echo pwned > src/explore_wrote_this.rs",
            "echo pwned >> src/explore_wrote_this.rs",
            "cat a > b",
            "ls > out.txt",
            "tee src/x.rs",
            "echo $(cat a) > b",
            "rm -f src/main.rs",
            "mkdir -p src/new",
            "touch src/new.rs",
            "mv a b",
            "cp a b",
            "sed -i 's/a/b/' src/main.rs",
            "git add src/main.rs",
            "git commit -m x",
            "git checkout main",
            // Write-capable flags of allowlisted commands (issue #246). Each of these is approved
            // by name alone on the pre-#246 classifier.
            "git diff --output=/tmp/out.txt",
            "git log --output /tmp/out.txt",
            "git show --output=pwn.rs",
            "xxd -r dump.hex out.bin",
            "xxd -revert dump.hex out.bin",
            "sort -o /tmp/out.txt /dev/null",
            "find . -exec rm {} ;",
            "find . -delete",
            "env rm -f src/main.rs",
            "ls | xargs rm",
            "echo `pwned > x`",
        ] {
            assert!(
                !is_read_only_command(command),
                "should be refused: {command}"
            );
        }
    }

    #[test]
    fn the_shared_redirect_fixture_holds() {
        // #907: driven by the same fixture the read-budget classifier reads, so the safety
        // posture and the accounting rule cannot drift apart again.
        for line in include_str!("../tests/fixtures/readonly-redirect.tsv").lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (expect, command) = line.split_once('\t').expect("`<expect>\\t<command>`");
            let allowed = is_read_only_command(command);
            assert_eq!(
                allowed,
                expect == "allow",
                "{}: {command}",
                if expect == "allow" {
                    "should be allowed"
                } else {
                    "should be refused"
                }
            );
        }
    }

    #[test]
    fn a_harmless_descriptor_redirect_is_not_a_write() {
        // #907: the shape that cost 132 refusals in a day of fleet logs — duplicating stderr into
        // stdout, or discarding it, creates no file. Asserted on the predicate directly as well as
        // through the classifier, because the read budget calls this one on its own.
        for harmless in [
            "cat a 2>&1",
            "cat a >&2",
            "cat a 2>/dev/null",
            "cat a >/dev/null",
            "cat a >/dev/null 2>&1",
            "ls 2>&1 | head -5",
            // The bound is the whole descriptor word, not a first digit: a LEADING ZERO is still
            // fd 1, and a leading `-` closes. Probed against real bash (see the fixture).
            "cat a 2>&01",
            "cat a 2>& 1",
            "ls 2>&-",
            "cat a 2>&-x",
            "ls >&-",
            // An unopened fd still names no file ("Bad file descriptor"), and a trailing `-` is
            // bash's "ambiguous redirect" — an error, but again no file.
            "cat a 2>&12",
            "cat a 2>&1-",
        ] {
            assert!(
                !writes_via_redirection(harmless),
                "should not be a write: {harmless}"
            );
            assert!(is_read_only_command(harmless), "should read: {harmless}");
        }
        // A real target still denies, with or without a harmless redirect beside it.
        for writing in [
            "echo x > f",
            "echo x >> f",
            "cat a 2>&1 > f",
            "ls >/dev/null 2>f",
            // These START with a digit but the whole word is not a descriptor, so bash opens a
            // file literally named after it — the hole the first-character test left.
            "echo x >&0x1",
            "echo x >&1x",
            "echo x >&1-2",
            "cat a 2>&0x1",
        ] {
            assert!(
                writes_via_redirection(writing),
                "should be a write: {writing}"
            );
        }
    }

    #[test]
    fn cd_is_not_a_write_but_an_assignment_before_it_still_refuses() {
        // #907: `cd` cannot write; it was refused only because it is not in the program list, and
        // that refused the canonical `cd /repo && grep …` survey whole.
        assert!(is_read_only_command("cd /repo && grep -r x src"));
        assert!(is_read_only_command("cd /repo && git log --oneline -3"));
        // The assignment rule still applies in front of it, and a substitution inside still denies.
        assert!(!is_read_only_command("PATH=/tmp/evil cd /repo"));
        assert!(!is_read_only_command("cd $(rm -rf x) && ls"));
    }

    #[test]
    fn quoting_or_a_path_or_an_assignment_does_not_buy_an_allow() {
        // #352: each shape below was APPROVED by the pre-fix classifier. A quoted token kept its
        // quotes and so missed every equality rule; a leading assignment was skipped and only the
        // allowlisted name was judged; a command word was judged by its basename, so any path was
        // trusted. The shell strips quotes/escapes and applies the assignment, so each of these
        // really writes, execs, or runs a different binary.
        for command in [
            // quoting (or escaping) defeats token equality — the shell removes it first
            r#"find . "-delete""#,
            r#"find . "-exec" rm {} ;"#,
            r#"git diff "--output=/tmp/pwn""#,
            r#"git log "--output" /tmp/pwn"#,
            r#"xxd "-r" dump.hex out.bin"#,
            r#"find . \-delete"#,
            // a leading `VAR=value` is the `env` wrapper without a command name to refuse
            "PATH=/tmp/evil ls",
            "LD_PRELOAD=/tmp/x.so cat f",
            "GIT_EXTERNAL_DIFF=/tmp/x git log -p",
            "RIPGREP_CONFIG_PATH=/tmp/cfg rg x",
            // a command judged by basename trusts any planted executable
            "./ls",
            "/tmp/attacker/ls",
            "/tmp/attacker/find .",
        ] {
            assert!(
                !is_read_only_command(command),
                "should be refused: {command}"
            );
        }
    }

    #[test]
    fn quoting_does_not_hide_a_write_but_is_not_itself_a_write() {
        // A `>` inside single quotes is literal text — not a redirection.
        assert!(is_read_only_command("grep 'a > b' src/main.rs"));
        // A `>` after a close-quote is a real redirection.
        assert!(!is_read_only_command("grep 'x' src/main.rs > out"));
    }

    #[tokio::test]
    async fn decorator_denies_a_write_and_defers_a_read() {
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        assert!(matches!(
            engine.evaluate(&req("echo x > y"), &ctx()).await,
            Decision::Deny { .. }
        ));
        assert_eq!(
            engine.evaluate(&req("ls -la"), &ctx()).await,
            Decision::Allow
        );
        // A non-Bash tool is untouched by the decorator.
        let read = PermissionRequest {
            call_id: "test-call".into(),
            tool: "Read".into(),
            input: json!({ "file_path": "/w/x" }),
        };
        assert_eq!(engine.evaluate(&read, &ctx()).await, Decision::Allow);
    }

    #[tokio::test]
    async fn decorator_denies_a_bash_request_without_a_usable_command() {
        // #352: the guard used to fall through to the inner engine whenever `command` was absent
        // or not a string — a read-only sub-agent could then run whatever that engine allowed.
        // Every arm below is Deny on the fixed guard and Allow on the permissive one, so this
        // test reds if the fall-through is restored.
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        for input in [
            // no `command` key at all
            json!({}),
            // explicitly null
            json!({ "command": null }),
            // wrong type (number)
            json!({ "command": 42 }),
            // wrong type (array)
            json!({ "command": ["ls", "-la"] }),
            // wrong type (object)
            json!({ "command": { "run": "ls" } }),
        ] {
            let request = PermissionRequest {
                call_id: "test-call".into(),
                tool: "Bash".into(),
                input: input.clone(),
            };
            let decision = engine.evaluate(&request, &ctx()).await;
            assert!(
                matches!(decision, Decision::Deny { .. }),
                "a Bash request with input {input} must be denied, got {decision:?}"
            );
        }
        // Positive control: a readable, read-only command still defers to the inner engine, so
        // the cure above is not a blanket deny for every `Bash` request.
        assert_eq!(
            engine.evaluate(&req("ls -la"), &ctx()).await,
            Decision::Allow
        );
    }

    #[tokio::test]
    async fn decorator_defers_to_an_inner_deny_for_other_tools() {
        let inner = RulesEngine::new(Ruleset {
            rules: vec![PermissionRule {
                tool: "Read".into(),
                action: Decision::Deny {
                    reason: "no reads".into(),
                },
                note: None,
            }],
        });
        let engine = ReadOnlyBashEngine::new(Arc::new(inner));
        let read = PermissionRequest {
            call_id: "test-call".into(),
            tool: "Read".into(),
            input: json!({ "file_path": "/w/x" }),
        };
        assert!(matches!(
            engine.evaluate(&read, &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    // #394: a worker must not start a nested Jack through the shell.
    #[test]
    fn jack_at_a_command_position_is_a_nested_run() {
        for command in [
            "jack -p 'do the thing'",
            "jack",
            "./jack -p x",
            "target/debug/jack -p x",
            "/usr/local/bin/jack-cli --help",
            "RUST_LOG=debug jack -p x",
            "timeout 420 jack -p x",
            "env FOO=1 jack -p x",
            "cd /tmp && jack -p x",
            "git status; jack -p x",
            "cargo build | jack -p x",
            // A shell told to run the line is still a nested Jack, not an ordinary `bash` call.
            "bash -c 'jack -p x'",
            "sh -lc 'jack -p x'",
            "bash -c \"cd /tmp && jack -p x\"",
            "/bin/bash -c 'timeout 420 jack -p x'",
            "bash -c 'bash -c ''jack -p x'''",
        ] {
            assert!(
                runs_jack(command),
                "expected a nested Jack to be caught at a command position: {command:?}"
            );
        }
    }

    #[test]
    fn shell_scripts_that_do_not_run_jack_are_not_nested_runs() {
        // Closing the `bash -c` route must not refuse every shell call: only the script's program
        // decides, so a worker's ordinary shell use survives.
        for command in [
            "bash -c 'cargo test'",
            "sh -c 'grep -rn jack src/'",
            "bash -lc 'git status'",
            "bash --norc script.sh",
            "bash -l",
        ] {
            assert!(
                !runs_jack(command),
                "expected an ordinary shell call to stay allowed: {command:?}"
            );
        }
    }

    #[test]
    fn jack_inside_an_argument_is_not_a_nested_run() {
        // The guard is a command-position test, not a substring test: naming Jack is not running it.
        for command in [
            "grep -rn jack src/",
            "git log --grep jack",
            "rg 'jack -p' docs/",
            "echo 'start jack'",
            "timeout 420 cargo test",
            "cat jack.md",
            "ls target/debug",
        ] {
            assert!(
                !runs_jack(command),
                "expected no nested Jack at a command position: {command:?}"
            );
        }
    }

    #[tokio::test]
    async fn no_nested_jack_engine_denies_and_names_the_route() {
        // The inner engine allows everything, so only the decorator can produce this Deny.
        let engine = NoNestedJackEngine::new(Arc::new(RulesEngine::allow_all()));
        let decision = engine
            .evaluate(&req("jack -p 'do the thing'"), &ctx())
            .await;
        let Decision::Deny { reason } = decision else {
            panic!("a nested Jack from a worker must be refused, got {decision:?}");
        };
        // The reason must name the supported route, or the worker has no next step and retries.
        assert!(
            reason.contains("Agent"),
            "route missing from reason: {reason}"
        );
        assert!(
            reason.contains("Plan"),
            "route missing from reason: {reason}"
        );
        assert!(
            reason.contains("nested"),
            "cause missing from reason: {reason}"
        );
    }

    #[tokio::test]
    async fn no_nested_jack_engine_defers_everything_else() {
        let engine = NoNestedJackEngine::new(Arc::new(RulesEngine::allow_all()));
        for command in ["cargo test", "grep -rn jack src/", "git status"] {
            assert_eq!(
                engine.evaluate(&req(command), &ctx()).await,
                Decision::Allow,
                "an ordinary command must be left to the inner engine: {command:?}"
            );
        }
        // Another tool naming Jack in its input is not a shell call at all.
        let read = PermissionRequest {
            call_id: "test-call".into(),
            tool: "Read".into(),
            input: json!({ "file_path": "jack -p x" }),
        };
        assert_eq!(engine.evaluate(&read, &ctx()).await, Decision::Allow);
    }

    #[tokio::test]
    async fn no_nested_jack_engine_still_honours_an_inner_deny() {
        // A guard that swallowed the inner engine would turn a policy deny into an allow.
        let mut rules = Ruleset::default();
        rules.rules.push(PermissionRule {
            tool: "Bash".into(),
            action: Decision::Deny {
                reason: "policy".into(),
            },
            note: None,
        });
        let engine = NoNestedJackEngine::new(Arc::new(RulesEngine::new(rules)));
        assert!(matches!(
            engine.evaluate(&req("cargo test"), &ctx()).await,
            Decision::Deny { .. }
        ));
    }

    // #960: a helper that can run no program is told so on the FIRST refusal, and the second one
    // ends it. The measured helper answered the fence by rewriting the same program (`python3 -c …`,
    // then `python3 --version`), each time as if the spelling had been the problem.
    async fn reason_of(engine: &ReadOnlyBashEngine, command: &str) -> String {
        match engine.evaluate(&req(command), &ctx()).await {
            Decision::Deny { reason } => reason,
            other => panic!("expected a refusal for {command:?}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_fenced_program_is_told_that_no_spelling_will_help() {
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        let reason = reason_of(&engine, "python3 -c 'print(1)'").await;
        assert!(
            reason.starts_with(READ_ONLY_FENCE_REFUSED_PREFIX),
            "every refusal carries the marker: {reason}"
        );
        assert!(
            reason.contains("can run no program at all") && reason.contains("no other spelling"),
            "a PROGRAM refusal says no spelling will help: {reason}"
        );
        assert!(
            reason.contains("`python3` is not a program this helper can run"),
            "the refusing word is named: {reason}"
        );
    }

    /// #960: the sentence "no other spelling will help" is only true when the WORD is a program. A
    /// reading word is allowed by name and only its LINE was refused, so telling it to stop would
    /// end helpers that go on to succeed: the operator measured three that made 300, 85 and 64 more
    /// calls after a second refusal, mostly on `git`, `ls`, `sed` and `grep`.
    #[tokio::test]
    async fn a_refused_reading_line_names_what_in_the_line_and_says_the_plain_form_works() {
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        // A redirection (a write) and a command substitution, on an allowlisted reading word.
        for command in [
            "grep -rn 'fn main' src > /tmp/out.txt",
            "grep -rn 'fn main' $(find . -name '*.rs')",
        ] {
            let reason = reason_of(&engine, command).await;
            assert!(
                reason.contains(
                    "`grep` is a reading command and is allowed by name, but a \
                                 redirection or a command substitution"
                ),
                "the redirection/substitution is named for {command:?}: {reason}"
            );
            assert!(
                reason.contains("the plain form works"),
                "the cure is offered for {command:?}: {reason}"
            );
            assert!(
                !reason.contains("can run no program at all"),
                "and it does not claim the helper can run nothing: {reason}"
            );
        }
    }

    /// The other half of the same distinction: a refused OPTION on a reading word. `git log
    /// --output=` is a real file write through an allowlisted reading command.
    #[tokio::test]
    async fn a_refused_option_names_the_option_and_not_the_program() {
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        let reason = reason_of(&engine, "git log --output=/tmp/x.txt").await;
        assert!(
            reason.contains("an option or a wrapper in the line is not read-only"),
            "the option is what is refused, not the program: {reason}"
        );
        assert!(
            reason.contains("the plain form works"),
            "and the plain form is offered: {reason}"
        );
        assert!(
            reason.starts_with(READ_ONLY_FENCE_REFUSED_PREFIX),
            "it is still a fence refusal: {reason}"
        );
    }

    /// The fence itself no longer decides an ending — the loop does, on a streak across replies —
    /// so the SECOND program refusal is worded exactly like the first. What must hold is that both
    /// carry the marker, because a missing marker on any of them is a missed reply in the tally.
    #[tokio::test]
    async fn the_second_fenced_program_is_worded_like_the_first() {
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        const FIRST: &str = "python3 -c 'print(1)'";
        const SECOND: &str = "python3 --version";
        let first = reason_of(&engine, FIRST).await;
        let second = reason_of(&engine, SECOND).await;
        assert!(
            second.starts_with(READ_ONLY_FENCE_REFUSED_PREFIX),
            "the second refusal still carries the marker: {second}"
        );
        assert!(
            second.contains("can run no program at all") && second.contains("no other spelling"),
            "the second program refusal repeats the true sentence: {second}"
        );
        // The command is quoted TWICE (once in the body, once in the tail), so both occurrences are
        // normalized out and what remains must be identical: this is what would drift if the
        // wording were ever assembled conditionally on a count instead of on the command's word.
        let norm = |reason: &str, command: &str| reason.replace(command, "<CMD>");
        assert_eq!(
            norm(&first, FIRST),
            norm(&second, SECOND),
            "the two program refusals differ only in the command",
        );
    }

    #[tokio::test]
    async fn a_reading_command_between_programs_stays_allowed() {
        // The helper's ordinary work is reading, and the fence must not start refusing it just
        // because a program was refused before.
        let engine = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        let _ = reason_of(&engine, "python3 -c 'print(1)'").await;
        for reading in [
            "ls -la src",
            "git log --oneline -3",
            "grep -rn 'fn main' src",
        ] {
            assert_eq!(
                engine.evaluate(&req(reading), &ctx()).await,
                Decision::Allow,
                "a reading command stays allowed: {reading:?}"
            );
        }
        let reason = reason_of(&engine, "python3 --version").await;
        assert!(
            reason.starts_with(READ_ONLY_FENCE_REFUSED_PREFIX),
            "and the next program refusal is still marked: {reason}"
        );
    }

    #[tokio::test]
    async fn the_count_is_per_helper() {
        // A fresh engine is a fresh helper: one refusal is not yet the end of it.
        let first = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        let second = ReadOnlyBashEngine::new(Arc::new(RulesEngine::allow_all()));
        let _ = reason_of(&first, "python3 -c 'print(1)'").await;
        let reason = reason_of(&second, "python3 --version").await;
        assert!(
            !reason.contains("ending now"),
            "another helper's refusal must not count here: {reason}"
        );
    }
}
