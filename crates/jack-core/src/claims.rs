// #820 (cause A, the mechanical half): before a turn ends done, the stop gate checks the claims it
// can settle without asking a judge - a named run that exited 0, a named file that was written, a
// push that landed - and refuses the ending ONCE when the run's own call log does not show one.
//
// #820's evidence is operator sessions where the stop gate said ok and the operator's next turn
// named a concrete miss: a branch committed but unpushed, a red pipeline the gate called clean, a
// proof that had never been run. The subjective arm asserts "no confident failure" and lets them
// through, so the miss only surfaces a turn later.
//
// Generality (#824): nothing here knows a task, a prompt, a verifier or a benchmark. The claim
// vocabulary is the ordinary words a reply uses for a check it ran (passes, exited 0), a file it
// touched (wrote, created) and a push (pushed).
//
// Only a claim that is SPELLABLE is checked. A claim is taken only from a backtick-quoted token
// with a write or pass word around it, so the detector reads the shapes a reply really uses and
// stays silent on prose. A false positive costs one correction round and a false negative is the
// status quo, so every set here is deliberately narrow.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::read_budget;
use crate::verify::ToolCall;

/// How many gaps one refusal names. Past this the message stops being actionable in one round.
pub const MAX_GAPS: usize = 4;

// Words that claim a file was written. Read in the context around a path-shaped token.
const WRITE_VERBS: &[&str] = &[
    "wrote", "written", "created", "saved", "updated", "edited", "appended", "added to",
];

// Words that claim a named command passed. Read in the same context.
const PASS_WORDS: &[&str] = &[
    "passes",
    "passed",
    "exited 0",
    "exit 0",
    "went green",
    "is green",
    "succeeded",
];

// The word a push claim is read from. It is `pushed`, not the `push` stem: `push` also fires inside
// "Next I push after the review", "the push hook refused it", "ready to push" and "push-once", which
// are a plan, a noun and a flag rather than a report that the push happened (#974 review). The
// `unpushed` form is excluded separately, in [`claims_push`].
const PUSH_WORDS: &[&str] = &["pushed"];

// The ONLY words that may stand between a negator and `pushed` and still leave it an admission:
// "nothing was pushed", "it has not been pushed", "not yet pushed", "no files pushed" (one noun,
// allowed directly after `no`/`nothing`). Anything else between them means the negator belongs to a
// different verb and the push claim stands — "No test failed and it is pushed" is a claim.
const NEGATOR_FILLERS: &[&str] = &[
    "is", "was", "been", "yet", "has", "have", "be", "got", "still",
];

// Words that, in the same CLAUSE and before the stem, say the push has not happened — the honest
// admission, not the claim.
const PUSH_NEGATORS: &[&str] = &[
    "not", "no", "nothing", "none", "never", "nor", "neither", "yet",
];

// Where a clause ends, for the look-back above. Punctuation only: a conjunction would run two
// separate statements together and let one clause's "no" silence the other's claim.
const CLAUSE_BREAKS: &[char] = &['.', ',', ';', ':', '!', '?', '\n', '(', ')', '—'];

// Words that only PRINT the text they were given, so their output repeats the reply rather than
// reporting a run. A heredoc `cat` is the same thing spelled as a note.
const PRINT_WORDS: &[&str] = &["echo", "printf"];

/// One claim in the final message that the run's own call log can settle.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Claim {
    /// The reply says the work was pushed.
    Push,
    /// The reply says this path was written.
    Wrote(String),
    /// The reply says this command passed.
    Ran(String),
}

/// A claim the reply made and the log does not back. The model's next round is asked to close it.
/// `remedy` is the check itself, with no task knowledge in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    /// What the reply claimed.
    pub claim: Claim,
    /// The check that would settle it, in the model's own terms.
    pub remedy: String,
}

/// The claims in `reply` that `used` does not settle, in a stable order.
///
/// `used` is the RUN's log, not this turn's slice: a push or a write made earlier in the same run
/// still backs a claim made at its end, and the wider window is the direction that avoids refusing
/// a run which really did the work.
///
/// `clock` is where and when this run began, and `used` is also read for the directories it `cd`-ed
/// into — a relative claim may belong to another tree. See [`written`] for the order the witnesses
/// are taken in.
#[must_use]
pub fn gaps(reply: &str, used: &[ToolCall], clock: &RunClock) -> Vec<Gap> {
    let mut found: BTreeSet<Claim> = BTreeSet::new();
    if claims_push(reply) && !push_landed(used) {
        found.insert(Claim::Push);
    }
    for (start, end) in backticked(reply) {
        let span = &reply[start..end];
        let context = window(reply, start, end).to_ascii_lowercase();
        // A path-shaped token introduced by a write verb, or a command-shaped one carrying a pass
        // word. The path arm is tried first, so a path containing a SPACE still lands on it rather
        // than falling through to the command arm (#882 F4) — the old order checked the
        // whitespace-only classifier first and misclassified those as commands.
        if path_shaped(span) && contains_any(&context, WRITE_VERBS) {
            if !written(span, used, clock) {
                found.insert(Claim::Wrote(span.to_string()));
            }
        } else if is_command_like(span)
            && contains_any(&context, PASS_WORDS)
            && !states_own_failure(span)
            && !ran(span, used)
        {
            found.insert(Claim::Ran(span.to_string()));
        }
    }
    found
        .into_iter()
        .take(MAX_GAPS)
        .map(|claim| Gap {
            remedy: remedy_for(&claim),
            claim,
        })
        .collect()
}

/// The corrective message: per gap, the claim, that the log does not back it, and the two honest
/// exits - close it, or say plainly that it is still open and cannot be closed here.
#[must_use]
pub fn refusal(gaps: &[Gap]) -> String {
    let mut text = String::from(
        "Before this turn is accepted, back each completion claim with the check that settles it. \
         This run's own call log does not show them, so the reply is the only evidence there is:\n",
    );
    for gap in gaps {
        text.push_str("\n- ");
        text.push_str(&gap.remedy);
    }
    text.push_str(
        "\n\nClose them now, or state plainly which ones are still open and why they cannot be \
         closed here.",
    );
    text
}

fn remedy_for(claim: &Claim) -> String {
    match claim {
        Claim::Push => {
            "the reply says the work was pushed, but no successful `git push` ran in this \
                        run. Push it, or say plainly that the branch is still local."
                .to_string()
        }
        Claim::Wrote(path) => format!(
            "the reply says `{}` was written, but no call in this run changed it. Write it, or \
             correct the claim.",
            path
        ),
        Claim::Ran(command) => format!(
            "the reply says `{}` passed, but no successful call ran it in this run. Run it and \
             report the exit, or say plainly that it was not run.",
            command
        ),
    }
}

// Whether the reply claims a push, ignoring the NEGATED forms: "committed but not pushed", "nothing
// pushed" and "unpushed" all say the push has NOT happened, which is the honest admission, not the
// claim.
//
// **#956 (axis F)**: the first cut counted six characters back from the stem, which caught exactly
// "not pushed" and "unpushed" and nothing else — "nothing pushed" is eight back, and "there is no
// push yet" spells its negator where no count could see it. A count also has no idea where the
// previous clause ended, so "nothing built, the branch is pushed" read the far "nothing" as this
// claim's negator. The word is now read, by [`negated_before`], from the same clause only.
fn claims_push(reply: &str) -> bool {
    let lower = reply.to_ascii_lowercase();
    PUSH_WORDS
        .iter()
        .flat_map(|word| lower.match_indices(word))
        .any(|(index, _)| {
            // `index` is a char boundary, but `index - 6` is a BYTE offset that can land inside a
            // multibyte char, so slicing there panics — "✓✓✓ pushed" panicked the stop gate and took
            // the turn end with it (#873 F2). Slice by char count from a known boundary instead.
            let before = &lower[..index];
            // "unpushed": the stem carries its own negator.
            !before.ends_with("un") && !negated_before(before)
        })
}

/// Whether a negator stands in the SAME CLAUSE as the claim word whose `before` text this is.
///
/// Clause-local on purpose: `before` is cut at the last [`CLAUSE_BREAKS`] char, so a negator
/// belonging to a previous statement cannot silence this one. Within the clause the negator only
/// counts BEFORE the stem ("pushed, not tagged" is a claim), which is what makes "nothing p" an
/// admission while "p, nothing broke" stays a claim.
fn negated_before(before: &str) -> bool {
    let clause = before
        .rsplit_once(CLAUSE_BREAKS)
        .map_or(before, |(_, after_break)| after_break);
    let words: Vec<String> = clause
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_ascii_lowercase()
        })
        .collect();
    // Walk BACK from the stem and let the negator be reached only over the fillers (or a single noun
    // after `no`/`nothing`/`none`). Anything else in between owns the negator. The window is three
    // words, so a far negator cannot reach the stem at all.
    let mut steps = 0;
    let mut noun_taken = false;
    let mut index = words.len();
    while index > 0 && steps < 3 {
        index -= 1;
        steps += 1;
        let word = words[index].as_str();
        if PUSH_NEGATORS.contains(&word) {
            return true;
        }
        if NEGATOR_FILLERS.contains(&word) {
            continue;
        }
        if !noun_taken {
            noun_taken = true;
            continue;
        }
        return false;
    }
    // Reaching a noun and then the window's end is not a negation either ("the branch is pushed").
    false
}

fn push_landed(used: &[ToolCall]) -> bool {
    // #873 F3: `--dry-run` reports a push that did not happen, so it must not settle it.
    // #882 F3: `-n` is the short spelling of the same flag, and a whole-input `contains` both
    // missed it and threw away a real push that merely shared its command with an unrelated
    // `--dry-run`. Tokenize, find the push's own `git`/`push` pair, and read only what follows.
    used.iter().any(|call| {
        if call.failed {
            return false;
        }
        let tokens: Vec<&str> = call.input.split_whitespace().collect();
        let Some(pair) = tokens
            .windows(2)
            .position(|w| w[0] == "git" && w[1] == "push")
        else {
            return false;
        };
        // Only the push's OWN arguments, so a `--dry-run` belonging to a LATER command in the same
        // input (`git push ... && cargo test --dry-run`) does not throw the real push away.
        let own_args = tokens[pair + 2..]
            .iter()
            .take_while(|token| !matches!(**token, "&&" | "||" | ";" | "|"));
        !own_args.into_iter().any(|token| {
            let token = token.trim_matches('"');
            token == "-n" || token.starts_with("--dry-run")
        })
    })
}

/// Characters that CONTINUE a path, so a match beside one of them is a different file: `.` (`out.md`
/// must not match inside `out.md.bak`, #873 F3), `-`/`_` (a name that keeps going). `/` continues it
/// on the right (`out.md/child`) but not on the left — there it is the component boundary that makes
/// `app/x.md` a tail of `/app/x.md` (#882 F1).
fn path_continues(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '-' | '_')
}

/// Whether `needle` appears in `input` as a whole command-line path token.
///
/// #820 (cause A): `written()` matched only a `"`-anchored JSON value, which a path named inside a
/// `command` string never is — an interpreter invocation writes its file without ever spelling it as
/// a JSON value. The right edge refuses `/` as well as `.`, so the sharper #873 3 boundary cannot
/// reopen through this arm.
///
/// The arm is an INFERENCE about the command text (a script may name a file it only reads), so it is
/// the FALLBACK: it answers only when the disk cannot be statted. See [`written`].
fn wrote_as_token(input: &str, needle: &str) -> bool {
    input.match_indices(needle).any(|(at, _)| {
        let left_ok = input[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !path_continues(c));
        let right_ok = input[at + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| !path_continues(c) && c != '/');
        left_ok && right_ok
    })
}

/// Where and when this run began — what the disk verdict is read against.
///
/// `cwd` because a claim may spell the path relative to the session's own directory; `started`
/// because a file older than the run was not written by it.
#[derive(Debug, Clone)]
pub struct RunClock {
    /// The session's working directory, which a relative claim resolves against.
    pub cwd: PathBuf,
    /// When the run started.
    pub started: SystemTime,
}

// The tolerance the freshness comparison allows past `started`. A filesystem stamps a coarse mtime
// (whole seconds on ext4 and APFS, two on FAT), so a file written a few hundred milliseconds INTO
// the run can carry an mtime fractionally BEFORE its start. Two seconds absorbs that without
// letting a genuinely older file through.
const DISK_SLACK: std::time::Duration = std::time::Duration::from_secs(2);

/// The tolerance a stamp with sub-second detail gets (#913 review 2). Even a fine mtime comes from a
/// coarse kernel clock and lags the write by a few milliseconds (see `verdict_in`), so an exact
/// comparison would call a file written a moment ago Stale. Small on purpose: the 2 s `DISK_SLACK`
/// above, applied to a fine stamp, also let a file written two seconds BEFORE the run through.
const DISK_LAG: std::time::Duration = std::time::Duration::from_millis(100);

/// Resolve a claimed path against the session's directory. An absolute claim is already resolved.
fn resolve(path: &str, cwd: &Path) -> PathBuf {
    let path = path.strip_prefix("./").unwrap_or(path);
    if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        cwd.join(path)
    }
}

/// What the DISK says about a claimed path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskVerdict {
    /// It exists and was touched at or after the run's start: this run wrote it.
    Fresh,
    /// It exists but predates the run: nothing in this run wrote it.
    Stale,
    /// The directory that would hold it is here, and the file is not: nothing wrote it.
    Missing,
    /// The disk cannot answer — the path lives somewhere this process cannot see, such as another
    /// host or a container's own root.
    Unknown,
}

/// The tools whose input carries the written path outright, so a successful one is a direct witness
/// rather than an inference about a command line.
///
/// Deliberately NOT its own list (#913 review 3): `MultiEdit` writes a file exactly as `Edit` does
/// and was missing here, so it fell through to the weaker arms with nothing saying so. Delegating to
/// [`read_budget::WRITE_TOOLS`] — the write-tool list the rest of the turn already keys on — is what
/// keeps the two from separating; `the_file_tool_list_is_the_write_tool_list` pins it.
fn is_file_tool(name: &str) -> bool {
    crate::read_budget::WRITE_TOOLS.contains(&name)
}

/// Whether a successful file tool wrote this path, at a component boundary (#873 F3/#882 F1): the
/// value is `"`-anchored and a suffix is `/`-anchored, so a write to `out.md.bak` cannot settle
/// `out.md`, while a claim and a call may spell one file from different sides of the cwd.
fn written_by_a_file_tool(path: &str, used: &[ToolCall]) -> bool {
    let suffixes = path_suffixes(path);
    used.iter().any(|call| {
        !call.failed
            && is_file_tool(&call.name)
            && suffixes.iter().any(|suffix| {
                call.input.contains(&format!("\"{suffix}\""))
                    || call.input.contains(&format!("/{suffix}\""))
            })
    })
}

/// Whether a call this run binds `path` as a write TARGET — not merely a command that mentions it.
///
/// Naming is too loose to settle anything on its own: `shell_writes` looked only for a `>` anywhere,
/// so `cat out.md 2>/dev/null`, `grep x out.md 2>&1`, `git status out.md` and `sed -n 1p out.md` —
/// the commonest reads there are — all settled `Wrote out.md` over a Stale file.
///
/// [`read_budget::shell_write_destinations`] already answers this: it returns the paths the call's
/// own text leaves the file AT, taking a redirect only at its target and a copy program only at its
/// destination. It is called rather than copied so the two classifiers cannot drift.
///
/// The budget's sibling [`read_budget::shell_write_paths`] is deliberately NOT used here: it answers
/// the wider fence question, "what may this call touch", where both ends of a `mv` count and
/// `git add`/`rm`/`apply` name a path. Touching a path is not leaving a file there.
fn written_by_a_command(path: &str, used: &[ToolCall]) -> bool {
    let suffixes = path_suffixes(path);
    // The flag is required as well as the text: an interpreter's write is a CUE in its body, which
    // the text alone reads the same way whether the run let it write or not, so a read-only
    // `python3 -c 'open(x,"w")'` would otherwise settle an old file by its own spelling.
    used.iter()
        .filter(|call| !call.failed && call.wrote)
        .any(|call| {
            // The input is a tool's argument JSON in a real run, but the fixtures here spell a bare
            // command line; both reach `shell_write_destinations` as its `command` field. A claim
            // asks where a file ENDS UP, not what the call may touch: `mv x /tmp` touches `x` but
            // removes it, and `git add x` writes the index, so neither settles a claim about `x`.
            let command = serde_json::from_str::<serde_json::Value>(&call.input)
                .ok()
                .and_then(|input| {
                    input
                        .get("command")
                        .or_else(|| input.get("cmd"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
            let input = match command {
                Some(command) => serde_json::json!({ "command": command }),
                None => serde_json::json!({ "command": call.input }),
            };
            read_budget::shell_write_destinations(&call.name, &input).is_some_and(|targets| {
                targets
                    .iter()
                    .any(|target| suffixes.iter().any(|suffix| wrote_as_token(target, suffix)))
            })
        })
}

/// The directories this run's commands `cd` into, resolved against the session directory.
///
/// A relative claim only means the session's own directory until a command moves: after a `cd` into
/// tree B, `crates/x.rs` is a real file there while the session directory holds an older copy.
///
/// Only a call that WROTE contributes a directory (#913 review 1). "Fresh anywhere wins" otherwise
/// counted a tree the run merely passed THROUGH — `cd tree-b && ls` — so a fresh file somebody else
/// had left there settled a claim about the stale copy in the session's own directory. A `cd` in a
/// call that wrote is the case the arm exists for: the run really did work in that tree.
fn cd_dirs(used: &[ToolCall], clock: &RunClock) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for call in used.iter().filter(|call| !call.failed && call.wrote) {
        for (at, _) in call.input.match_indices("cd ") {
            if call.input[..at]
                .chars()
                .next_back()
                .is_some_and(path_continues)
            {
                continue;
            }
            let dir = call.input[at + 3..]
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, '\'' | '"' | '&' | '|' | ';' | ')')
                })
                .next()
                .unwrap_or_default();
            if dir.is_empty() || dir.starts_with('-') {
                continue;
            }
            let resolved = resolve(dir, &clock.cwd);
            if resolved.is_dir() && !dirs.contains(&resolved) {
                dirs.push(resolved);
            }
        }
    }
    dirs
}

/// What the DISK says about `path` resolved against one directory.
fn verdict_in(path: &str, dir: &Path, clock: &RunClock) -> DiskVerdict {
    let resolved = resolve(path, dir);
    let Ok(meta) = std::fs::metadata(&resolved) else {
        // Absent. Absence only means "not written" when the directory that would hold it exists
        // HERE — `/app/x` is a container path and its absence on this host proves nothing, while
        // `out.mxl` under a real session directory is genuinely missing.
        let local_dir = resolved.parent().is_some_and(Path::exists);
        return if local_dir {
            DiskVerdict::Missing
        } else {
            DiskVerdict::Unknown
        };
    };
    let Ok(modified) = meta.modified() else {
        return DiskVerdict::Unknown;
    };
    // A stamp WITH sub-second detail still lags the clock a little (#913 review 2): the filesystem
    // takes its time from a coarse kernel clock, so a file written microseconds ago can carry a stamp
    // a few milliseconds BEFORE `started`. Measured on the build host: five consecutive writes land
    // ~4-5 ms behind, with an identical nanosecond field across them, i.e. the granularity is jiffy
    // sized rather than nanosecond. `DISK_LAG` absorbs exactly that and no more, which is what stops
    // a file written a second before the run from passing.
    //
    // A stamp with whole seconds only (nanoseconds zero — FAT, and some network mounts) is far
    // coarser than any jiffy, so it keeps the wide `DISK_SLACK`.
    let coarse = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .is_ok_and(|since| since.subsec_nanos() == 0);
    let tolerance = if coarse { DISK_SLACK } else { DISK_LAG };
    // `SystemTime + Duration` is the stable spelling; the `saturating_add` method is not yet.
    if modified + tolerance >= clock.started {
        DiskVerdict::Fresh
    } else {
        DiskVerdict::Stale
    }
}

/// What the DISK says about a claimed path: against the session directory, and — for a RELATIVE
/// claim — against every directory the run `cd`-ed into. Fresh anywhere wins, because one real
/// fresh file is the file; otherwise the first definite answer stands.
fn disk_verdict(path: &str, clock: &RunClock, used: &[ToolCall]) -> DiskVerdict {
    if std::env::var_os("JACK_CLAIMS_DISK_OFF").is_some() {
        return DiskVerdict::Unknown;
    }
    let mut dirs = vec![clock.cwd.clone()];
    if !Path::new(path.strip_prefix("./").unwrap_or(path)).is_absolute() {
        dirs.extend(cd_dirs(used, clock));
    }
    let mut first_definite = None;
    for dir in dirs {
        match verdict_in(path, &dir, clock) {
            DiskVerdict::Fresh => return DiskVerdict::Fresh,
            DiskVerdict::Unknown => {}
            other => {
                if first_definite.is_none() {
                    first_definite = Some(other);
                }
            }
        }
    }
    first_definite.unwrap_or(DiskVerdict::Unknown)
}

/// Whether this run wrote `path` — the order is FILE TOOL, then the DISK, then a writing form.
///
/// (1) A settled file tool outranks everything (#913). The operator's own case is a session whose
/// cwd is tree A editing `/…/tree-B/crates/x.rs` and claiming it as `crates/x.rs`: resolving that
/// against the session directory finds an old copy and the disk says Stale, while the successful
/// `Edit` in the log is right there and is the better witness. Main had this arm alone.
///
/// (2) Otherwise the DISK answers whenever it can speak (#820) — Fresh settles. It is the only
/// witness that tells a write from a read: an interpreter call always `wrote`, so
/// `python3 -c "print(open(x).read())"` would otherwise settle a claim about a file it never
/// touched, while a script that writes the file without naming it would settle nothing.
///
/// (3) Stale and Missing REFUSE, but only when no call names the path in a writing form (#913): the
/// mtime is blind to a file moved or unpacked into place (`mv`, `cp -p`, `tar`, `git checkout`), and
/// a relative path may belong to another tree. An interpreter that merely names a path is not
/// enough by itself.
///
/// (4) Unknown — a container path, a remote host — falls back to the value-boundary arm.
fn written(path: &str, used: &[ToolCall], clock: &RunClock) -> bool {
    if written_by_a_file_tool(path, used) {
        return true;
    }
    let verdict = disk_verdict(path, clock, used);
    if verdict == DiskVerdict::Fresh {
        return true;
    }
    // An ABSOLUTE path that is Missing refuses whatever a command says: `mv out.md elsewhere` leaves
    // nothing at that absolute address to claim, however clearly the run names it.
    if verdict == DiskVerdict::Missing && Path::new(path).is_absolute() {
        return false;
    }
    if written_by_a_command(path, used) {
        return true;
    }
    if verdict != DiskVerdict::Unknown {
        return false;
    }
    // The disk cannot see it at all, so the flag and the value boundary are the only evidence —
    // #873 F3: `out.md` is a prefix of `out.md.bak`, so a write to the backup must not settle it.
    let suffixes = path_suffixes(path);
    used.iter().any(|call| {
        call.wrote
            && !call.failed
            && suffixes.iter().any(|suffix| {
                call.input.contains(&format!("\"{suffix}\""))
                    || call.input.contains(&format!("/{suffix}\""))
                    || wrote_as_token(&call.input, suffix)
            })
    })
}

/// `path` and every shorter trailing component suffix of it, longest first — `a/b/c.md` yields
/// `a/b/c.md`, `b/c.md`, `c.md`.
///
/// The shorter forms are what meet an absolute/relative split in the middle: the claim and the
/// tool call can name one file from different sides of the cwd, without a cwd to resolve against.
fn path_suffixes(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    (0..parts.len())
        .map(|start| parts[start..].join("/"))
        .collect()
}

/// Whether some successful call in the run shows `command` — in the call's own ARGUMENTS, or in its
/// RESULT.
///
/// **#956 (axis F): the result arm is the one that was missing.** A backticked span is not always a
/// command the model typed; it is very often a RESULT line the run printed (`1 passed`,
/// `1 failed, finished in 30.00s`). A run that went through a script spells the invocation as
/// `bash /.../892-f-commit.sh`, so the result line never appears in `input`: the matcher looked only
/// there, could not match the very output that settled the claim, its remedy said "run it and report
/// the exit", and re-running the identical script changed nothing. Reading the excerpt too is what
/// lets the printed line settle its own claim.
///
/// The `!call.failed` bar is unchanged: a red line in a FAILED call still cannot settle a GREEN
/// claim on its own. A span that is ITSELF a red report is handled a level up by
/// [`states_own_failure`] — it is not a pass claim at all, so it is never asked to match.
///
/// **One limit on the result arm: the call must have done something.** A call that only PRINTS the
/// text it was given repeats the reply rather than reporting a run — [`prints_its_own_text`] decides
/// that, and it gates the argument arm too, because `echo "3 passed"` and a heredoc note spell the
/// line inside their own input. Without the limit echoing the line would settle a claim on words the
/// model itself typed.
fn ran(command: &str, used: &[ToolCall]) -> bool {
    let wanted = squash(command);
    !wanted.is_empty()
        && used.iter().any(|call| {
            if call.failed {
                return false;
            }
            // #956 (1): a spawn call is settled by its CHILD's printed lines, not by the brief the
            // lead wrote — a brief names the command whether or not it was ever run. Those lines are
            // carried pre-filtered (successful, non-print calls of the child only).
            //
            // The EMPTY case is the same rule: no child lines (its calls all failed, or it is still
            // running in the background) means no evidence, so a spawn is never read on its own
            // input. `haystack()` already answers the bare name for it, and nothing in the brief can
            // match a command. An ordinary call keeps its own input as evidence — that is where its
            // proof is when it is the one that ran something.
            if !call.child_lines.is_empty() || crate::dispatch::is_handoff_tool(&call.name) {
                return squash(&call.haystack()).contains(&wanted);
            }
            !prints_its_own_text(&call.input)
                && (squash(&call.input).contains(&wanted)
                    || squash(&call.excerpt).contains(&wanted))
        })
}

/// Whether the command only prints text it was GIVEN — `echo`, `printf`, or a heredoc (`<<`), which
/// is a note spelled into the call itself.
///
/// Deliberately narrow the other way too: reading a run back is NOT a print and does settle a claim,
/// whether it is `tail`, `cat some.log`, or the same over `ssh`. Likewise a real command that merely
/// ends in `echo done` still reports its own output. So a command counts as a run when any one of its
/// separate statements (split on the shell's own separators) starts with something other than a print
/// word — after stepping over the inert openers `cd`/`export` and their operand, since
/// `cd /app && echo x` prints nothing of its own either.
pub(crate) fn prints_its_own_text(input: &str) -> bool {
    // A heredoc is a note only when the heredoc is what PRINTS it — the statement's head command is
    // `cat` or `tee`, with or without a redirect and target. `bash <<EOF … EOF`, `python3 - <<EOF`
    // and `ssh host bash <<EOF` run a real command and their output is a run's output: that is how
    // the lanes test on the build host, and taking every `<<` for a note stopped those calls settling
    // anything (#974 review). The head is read from the STATEMENT carrying the heredoc, not from the
    // word before `<<`, because `cat > file <<EOF` puts the target there.
    if input.contains("<<") {
        for statement in input.split(['&', '|', ';', '\n']) {
            if !statement.contains("<<") {
                continue;
            }
            let words: Vec<&str> = statement
                .split_whitespace()
                .map(|word| {
                    word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
                })
                .filter(|word| !word.is_empty())
                .collect();
            let mut index = 0;
            while index < words.len() && matches!(words[index], "cd" | "export") {
                index += 2;
            }
            return words
                .get(index)
                .is_some_and(|head| matches!(*head, "cat" | "tee"));
        }
        return true;
    }
    let mut ran_something = false;
    for statement in input.split(['&', '|', ';', '\n']) {
        let words: Vec<&str> = statement
            .split_whitespace()
            .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-'))
            .filter(|word| !word.is_empty())
            .collect();
        let mut index = 0;
        while index < words.len() && matches!(words[index], "cd" | "export") {
            index += 2;
        }
        let Some(head) = words.get(index) else {
            continue;
        };
        if !PRINT_WORDS.contains(head) {
            ran_something = true;
        }
    }
    !ran_something
}

/// Whether the span states its OWN failure count, and it is above zero — the form that makes it a
/// RED report rather than a claim that something passed (#956 axis F).
///
/// Nothing in the span is a pass when it carries `2 failed` beside its `20 passed`: in the corpus 50
/// quoted spans carry `failed` and 58 carry `passed`, and they overlap. The shapes are a count and
/// the word (`1 failed`, `1 failed, finished in 30.00s`, `20 passed; 2 failed`) and the all-caps
/// pytest/npm summary (`FAILED`).
///
/// Deliberately narrow: a count of ZERO (`0 failed`) is not a red report, so it stays a pass claim
/// and is still held to a successful call. The guard only mutes the spans that say something broke.
fn states_own_failure(span: &str) -> bool {
    if span.contains("FAILED") {
        return true;
    }
    let lower = span.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    words.windows(2).any(|pair| {
        pair[1].trim_end_matches(|c: char| !c.is_alphanumeric()) == "failed"
            && pair[0].parse::<u32>().is_ok_and(|failures| failures > 0)
    })
}

// Whitespace-normalise, so two spellings of one command compare equal.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

// Byte ranges of every backtick-quoted span. A backtick is ASCII, so the offsets are char
// boundaries and the slices are safe.
fn backticked(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut open: Option<usize> = None;
    for (index, byte) in text.bytes().enumerate() {
        if byte != b'`' {
            continue;
        }
        match open {
            None => open = Some(index + 1),
            Some(start) => {
                if index > start {
                    spans.push((start, index));
                }
                open = None;
            }
        }
    }
    spans
}

// The text CONTEXT_CHARS either side of a span, clamped to char boundaries. The write verb usually
// precedes its path and the pass word usually follows its command, so both sides are read.
fn window(text: &str, start: usize, end: usize) -> &str {
    const CONTEXT_CHARS: usize = 80;
    let mut low = start.saturating_sub(CONTEXT_CHARS);
    while !text.is_char_boundary(low) {
        low -= 1;
    }
    let mut high = (end + CONTEXT_CHARS).min(text.len());
    while !text.is_char_boundary(high) {
        high += 1;
    }
    &text[low..high]
}

// A token spelled like a filesystem path: no whitespace, and a separator or an extension.
fn is_path_like(span: &str) -> bool {
    !span.is_empty()
        && !span.contains(char::is_whitespace)
        && (span.contains('/') || span.contains('\\') || has_extension(span))
}

fn has_extension(span: &str) -> bool {
    span.rsplit(['/', '\\'])
        .next()
        .is_some_and(|base| !base.starts_with('.') && base.contains('.'))
}

// Whether a span is spelled like a path by its FIRST token, whitespace or not.
//
// #882 F4: `is_path_like` requires no whitespace, so a path with a space in it
// (`/work/project/my dir/f.rs`) failed it and fell through to the command arm. The separator on the
// first token is what decides a path, and it survives the space.
fn path_shaped(span: &str) -> bool {
    let first = span.split_whitespace().next().unwrap_or_default();
    !first.is_empty() && is_path_like(first)
}

// A token spelled like a command: whitespace-separated words.
//
// #873 F4: it must NOT also require the absence of a separator. A command that names a path —
// `./scripts/check.sh --all`, `/usr/bin/cargo test` — carries whitespace, so the path classifier
// (which requires none) did not take it either, and it was matched by neither arm: never checked,
// silently. Dropping the veto cannot steal a path from the arm above, because that arm needs a
// span with NO whitespace and this one requires whitespace.
fn is_command_like(span: &str) -> bool {
    span.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, input: &str, failed: bool, wrote: bool) -> ToolCall {
        ToolCall::new(name, failed, "ok")
            .with_input(input)
            .with_effect(0, wrote)
    }

    /// A clock whose directory does not exist, so the disk never answers and every case below grades
    /// the LOG fallback — the path taken on a remote host or a container path.
    fn unstattable() -> RunClock {
        RunClock {
            cwd: PathBuf::from("/nonexistent-jack-820"),
            started: SystemTime::now(),
        }
    }

    /// A real scratch directory and a clock begun at `started`, so the disk answers.
    fn disk(name: &str, started: SystemTime) -> (PathBuf, RunClock) {
        let dir =
            std::env::temp_dir().join(format!("jack-claims-820-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let clock = RunClock {
            cwd: dir.clone(),
            started,
        };
        (dir, clock)
    }

    /// #956 (1): a pooled row's line settles the lead's claim — the whole point, because the lead
    /// never ran the command and its own call text is the brief.
    #[test]
    fn a_pooled_rows_printed_line_settles_the_leads_claim() {
        let spawn = call("Agent", "run the suite", false, false)
            .with_child_lines(vec!["1 passed; 0 failed".to_string()]);
        assert!(gaps("The suite said `1 passed`.", &[spawn], &unstattable()).is_empty());
    }

    /// And the sharpness the other way: the BRIEF names the command too, so a row that ran nothing
    /// must not settle it. `1 passed` sits in the lead's own words and nowhere in the child's output.
    #[test]
    fn a_brief_that_names_the_command_is_not_the_rows_output() {
        let spawn = call("Agent", "run `pytest -q` and report 1 passed", false, false)
            .with_child_lines(vec!["collected 3 items".to_string()]);
        let found = gaps("The suite said `1 passed`.", &[spawn], &unstattable());
        assert_eq!(found[0].claim, Claim::Ran("1 passed".into()));
    }

    /// #956 (1), the empty case: a spawn whose child printed NOTHING has no evidence at all. Its
    /// `input` is the brief, and the brief names the command whether or not anything ran — so a
    /// child whose calls all failed, or that did nothing, settles nothing by its own text.
    #[test]
    fn a_spawn_with_no_child_lines_settles_nothing_by_its_brief() {
        let bare = call("Agent", "run `pytest -q` and report 1 passed", false, false);
        assert_eq!(
            gaps("The suite said `1 passed`.", &[bare], &unstattable())[0].claim,
            Claim::Ran("1 passed".into()),
            "the brief's own words are not the row's output"
        );
    }

    /// The control, and the half that must NOT be tightened: an ordinary call is still judged on its
    /// own input, because that is where its evidence is when it is the one that ran something.
    #[test]
    fn an_ordinary_call_without_child_lines_still_settles_by_its_own_input() {
        let ran_it = call("Bash", "pytest -q -> 1 passed", false, false);
        assert!(
            gaps("The suite said `1 passed`.", &[ran_it], &unstattable()).is_empty(),
            "a real call's own text is its evidence"
        );
    }

    /// #820: the disk settles it and the LOG CANNOT. `build_mxl.py` writes `harmony.mxl` without the
    /// name reaching the command line, so no token matches; only the file itself does.
    #[test]
    fn a_script_that_writes_the_file_settles_it_without_naming_it() {
        let (dir, clock) = disk("silent-write", SystemTime::now());
        std::fs::write(dir.join("harmony.mxl"), "notes").expect("write");
        let used = vec![call("Bash", "python3 build_mxl.py", false, true)];
        assert!(gaps("Wrote `harmony.mxl`.", &used, &clock).is_empty());
    }

    /// The other direction, and the gap in the command-text inference: an interpreter call ALWAYS
    /// `wrote`, so reading a file back proves nothing. The file exists but predates the run.
    #[test]
    fn a_read_only_interpreter_call_does_not_settle_an_old_file() {
        let old = SystemTime::now() - std::time::Duration::from_secs(600);
        let (dir, _) = disk("read-only", SystemTime::now());
        std::fs::write(dir.join("out.mxl"), "notes").expect("write");
        // The mtime is now, so backdate the clock instead: a run that started later found it there.
        let clock = RunClock {
            cwd: dir,
            started: old + std::time::Duration::from_secs(1200),
        };
        let used = vec![call(
            "Bash",
            r#"python3 -c "print(open('out.mxl').read())""#,
            false,
            true,
        )];
        assert_eq!(gaps("Wrote `out.mxl`.", &used, &clock).len(), 1);
    }

    /// A file that is missing altogether is refused even when a command names it — the naming is only
    /// an inference, and the disk contradicts it.
    #[test]
    fn a_missing_file_is_refused_though_the_call_names_it() {
        let (_dir, clock) = disk("missing", SystemTime::now());
        let used = vec![call("Bash", "python3 build.py --out out.mxl", false, true)];
        assert_eq!(gaps("Wrote `out.mxl`.", &used, &clock).len(), 1);
    }

    /// A file written before the run began, by anything, is not evidence for this run.
    #[test]
    fn a_file_older_than_the_run_is_refused() {
        let (dir, _) = disk("old-file", SystemTime::now());
        let path = dir.join("report.md");
        std::fs::write(&path, "stale").expect("write");
        // An hour later, with the file untouched since.
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        // The command NAMES the file, so the call log alone would settle it — only the mtime refuses
        // it. That is what makes this row a witness for the disk rather than for the log.
        let used = vec![call(
            "Bash",
            "python3 write_report.py --out report.md",
            false,
            true,
        )];
        assert_eq!(gaps("Wrote `report.md`.", &used, &clock).len(), 1);
    }

    /// A RELATIVE claim resolves against the session's directory, and a touch during the run by
    /// ANOTHER process settles too — the claim is about the file being there, freshly.
    #[test]
    fn a_relative_claim_resolves_against_the_session_directory() {
        let (dir, clock) = disk("relative", SystemTime::now());
        std::fs::write(dir.join("sub.md"), "made elsewhere").expect("write");
        assert!(gaps("Wrote `sub.md`.", &[], &clock).is_empty());
    }

    /// #913 (1) — the operator's own case, and the one the disk alone refuses. The session's
    /// directory is tree A and holds an OLD copy of `crates/x.rs`; the Edit actually made the change
    /// in tree B and claimed it relatively. `resolve()` joins the claim to tree A, finds the old copy
    /// and says Stale, while the successful Edit is right there in the log.
    #[test]
    fn an_edit_in_another_tree_settles_a_relative_claim_the_disk_calls_stale() {
        let (dir, _) = disk("two-trees", SystemTime::now());
        std::fs::create_dir_all(dir.join("tree-a/crates")).expect("dir");
        std::fs::write(dir.join("tree-a/crates/x.rs"), "old").expect("write");
        let clock = RunClock {
            cwd: dir.join("tree-a"),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        let used = vec![call(
            "Edit",
            r#"{"file_path":"/w/tree-b/crates/x.rs"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `crates/x.rs`.", &used, &clock).is_empty());
    }

    /// #913 (3) — the mtime is blind to a file put in place rather than written: `mv` and `cp -p`
    /// carry the OLD mtime across, and `tar`/`git checkout` restore one, so the disk says Stale over
    /// real work. A command naming the path in a writing FORM settles it.
    #[test]
    fn a_move_or_a_copy_into_place_settles_an_old_file() {
        let (dir, _) = disk("moved", SystemTime::now());
        std::fs::write(dir.join("out.md"), "moved in").expect("write");
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        for cmd in [
            "mv staging/out.md out.md",
            "cp -p backup/out.md out.md",
            "tar -xf bundle.tar out.md",
            "git checkout -- out.md",
            "cat src.md > out.md",
        ] {
            let used = vec![call("Bash", cmd, false, true)];
            assert!(gaps("Wrote `out.md`.", &used, &clock).is_empty(), "{cmd}");
        }
    }

    /// #913 (3) — but a mention is not a writing form, and neither is a call whose only redirect is
    /// a descriptor copy. These are the commonest READ shapes there are: a `2>/dev/null`, a `2>&1`, a
    /// `git status` and a plain `sed -n`, each naming the path without putting it there. Every one
    /// settled before `shell_write_paths` replaced the bare `>` test. This is the row that keeps the
    /// arm from accepting any command that names a path.
    #[test]
    fn a_command_that_merely_names_an_old_file_does_not_settle_it() {
        let (dir, _) = disk("named-not-written", SystemTime::now());
        std::fs::write(dir.join("out.md"), "old").expect("write");
        let clock = RunClock {
            cwd: dir,
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        for cmd in [
            "grep -n out.md",
            "cat out.md",
            "cat out.md 2>/dev/null",
            "grep x out.md 2>&1",
            "git status out.md",
            "sed -n 1p out.md",
        ] {
            let used = vec![call("Bash", cmd, false, true)];
            assert_eq!(gaps("Wrote `out.md`.", &used, &clock).len(), 1, "{cmd}");
        }
    }

    /// #913 — an ABSOLUTE claim that is Missing refuses whatever a command says. `mv out.md
    /// elsewhere/out.md` still names `out.md` — as the address it moved the file AWAY from — and the
    /// destination happens to end in the same name too, so both the old and the new name are in the
    /// command. Nothing is at the old absolute address to claim.
    #[test]
    fn a_file_moved_away_settles_nothing_at_its_old_absolute_address() {
        let (dir, _) = disk("moved-away", SystemTime::now());
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now() + std::time::Duration::from_secs(3600),
        };
        let claim = format!("Wrote `{}`.", dir.join("out.md").display());
        for cmd in [
            "mv out.md elsewhere/out.md",
            "mv out.md elsewhere/renamed.md",
        ] {
            let used = vec![call("Bash", cmd, false, true)];
            assert_eq!(gaps(&claim, &used, &clock).len(), 1, "{cmd}");
        }
    }

    /// #913 — what a "run" is: `used` is the SESSION's log, not this prompt's, so a write made two
    /// prompts ago still settles a claim made now, with unrelated calls in between.
    #[test]
    fn a_write_two_prompts_ago_still_settles_the_claim() {
        let (_dir, clock) = disk("two-prompts", SystemTime::now());
        let used = vec![
            call("Write", r#"{"file_path":"reports/out.md"}"#, false, true),
            call("Bash", "cargo test -p jack-core", false, false),
            call("Bash", "git status --short", false, false),
        ];
        assert!(gaps("Wrote `reports/out.md`.", &used, &clock).is_empty());
    }

    /// Set a file's mtime exactly, so a stamp can be placed at a chosen distance from a clock's start.
    fn set_mtime(path: &std::path::Path, at: SystemTime) {
        let file = std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open the file to stamp it");
        file.set_times(std::fs::FileTimes::new().set_modified(at))
            .expect("set the mtime");
    }

    /// #913 review (1) — "Fresh anywhere wins" also counted a directory the run merely PASSED
    /// THROUGH: a `cd tree-b` on a read-only call made tree-b a place to resolve the claim against,
    /// so a fresh copy somebody else had left there settled a claim about a file this run never
    /// wrote. Only a call that actually wrote may contribute a directory; the session's own stays.
    #[test]
    fn a_directory_the_run_only_passed_through_does_not_settle_the_claim() {
        let (dir, _) = disk("passed-through", SystemTime::now());
        std::fs::create_dir_all(dir.join("crates")).expect("dir");
        std::fs::create_dir_all(dir.join("tree-b/crates")).expect("dir");
        let old = dir.join("crates/x.rs");
        std::fs::write(&old, "old").expect("write");
        // The session's own directory is `dir`, and its copy of the relative name is what a claim
        // means until a command moves. `tree-b` sits inside it, so the `cd` below resolves.
        let clock = RunClock {
            cwd: dir.clone(),
            started: SystemTime::now(),
        };
        // Backdated well before the run, so the session's copy is genuinely Stale.
        set_mtime(&old, clock.started - std::time::Duration::from_secs(600));
        // Somebody else's FRESH file of the same relative name, in a tree a read-only `cd` reached.
        std::fs::write(dir.join("tree-b/crates/x.rs"), "fresh elsewhere").expect("write");

        let used = vec![call("Bash", "cd tree-b && ls", false, false)];
        assert_eq!(
            gaps("Wrote `crates/x.rs`.", &used, &clock).len(),
            1,
            "a directory a read-only call only stepped into is not a place this run wrote, so its \
             fresh copy must not settle a claim about the session's own stale one"
        );

        // The same `cd`, in a call that WROTE: tree-b is now somewhere the run may have written.
        let used = vec![call("Bash", "cd tree-b && python3 gen.py", false, true)];
        assert!(
            gaps("Wrote `crates/x.rs`.", &used, &clock).is_empty(),
            "a write in tree-b makes that directory answer the claim"
        );
    }

    /// #913 review (2) — the 2 s slack absorbs COARSE mtime rounding (whole seconds on ext4/APFS),
    /// where a file written just inside the run can carry a stamp fractionally before its start. A
    /// stamp with sub-second detail is compared against `DISK_LAG` instead: otherwise a file written
    /// seconds BEFORE the run settled a claim this run never wrote.
    #[test]
    fn the_slack_is_only_for_a_coarse_stamp() {
        let started = SystemTime::now();
        // (a) a FINE stamp (nanoseconds present) ONE second before the start — outside `DISK_LAG`
        // (100 ms) and inside the 2 s `DISK_SLACK`. That is the band that matters: it fails if the
        // comparison reaches for the coarse slack at all, and at 5 s it would still pass on the old
        // 2 s slack, so a mutation widening `DISK_LAG` back to it went unnoticed.
        let (fine_dir, _) = disk("fine-stamp", started);
        let fine = fine_dir.join("fine.md");
        std::fs::write(&fine, "old").expect("write");
        let fine_stamp = started - std::time::Duration::from_secs(1);
        set_mtime(&fine, fine_stamp);
        let since_epoch = fine_stamp
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after the epoch");
        assert_ne!(
            since_epoch.subsec_nanos(),
            0,
            "this case is only meaningful with a fine stamp"
        );
        let clock = RunClock {
            cwd: fine_dir,
            started,
        };
        assert_eq!(
            gaps("Wrote `fine.md`.", &[], &clock).len(),
            1,
            "a fine stamp before the start is Stale; the slack must not reach back for it"
        );

        // (b) a COARSE stamp — whole seconds, nanoseconds zero — inside the same second the run
        // began. That is exactly the rounding the slack is for, so it stays Fresh.
        let seconds = started
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs();
        let coarse = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let (coarse_dir, _) = disk("coarse-stamp", started);
        let coarse_file = coarse_dir.join("coarse.md");
        std::fs::write(&coarse_file, "just written").expect("write");
        set_mtime(&coarse_file, coarse);
        let clock = RunClock {
            cwd: coarse_dir,
            started: coarse + std::time::Duration::from_millis(300),
        };
        assert!(
            gaps("Wrote `coarse.md`.", &[], &clock).is_empty(),
            "a coarse stamp in the run's own second is the rounding case, and must stay Fresh"
        );
    }

    /// #913 review (3) — [`is_file_tool`] is the witness list, so it has to be the SAME list as
    /// `read_budget::WRITE_TOOLS`. A tool in one and not the other drifts silently: `MultiEdit`
    /// writes a file exactly as `Edit` does and was missing here, so it fell through to the weaker
    /// arms with nothing to say it had. This row is what stops the two lists separating again.
    #[test]
    fn the_file_tool_list_is_the_write_tool_list() {
        for tool in crate::read_budget::WRITE_TOOLS {
            assert!(
                is_file_tool(tool),
                "{tool} writes files, so a successful call of it is a direct witness and must be \
                 in `is_file_tool` as well as `WRITE_TOOLS`"
            );
        }
    }

    /// #913 review (3) — and the drift row's other half: a `MultiEdit` result really does settle.
    #[test]
    fn a_multiedit_settles_the_claim_it_names() {
        let (_dir, clock) = disk("multiedit", SystemTime::now());
        let used = vec![call(
            "MultiEdit",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &used, &clock).is_empty());
    }

    #[test]
    fn a_push_claim_with_no_push_call_is_a_gap() {
        let gaps = gaps("Done - the branch is pushed.", &[], &unstattable());
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert_eq!(gaps[0].claim, Claim::Push);
    }

    #[test]
    fn a_negated_push_is_the_admission_not_the_claim() {
        assert!(gaps(
            "The fixes are committed but not pushed.",
            &[],
            &unstattable()
        )
        .is_empty());
        assert!(gaps("The branch is unpushed.", &[], &unstattable()).is_empty());
    }

    #[test]
    fn a_push_call_settles_the_claim() {
        let used = vec![call("Bash", "git push origin HEAD", false, false)];
        assert!(gaps("Pushed.", &used, &unstattable()).is_empty());
    }

    #[test]
    fn a_failed_push_does_not_settle_it() {
        let used = vec![call("Bash", "git push origin HEAD", true, false)];
        assert_eq!(gaps("Pushed.", &used, &unstattable()).len(), 1);
    }

    #[test]
    fn a_named_file_the_log_never_wrote_is_a_gap() {
        let gaps = gaps(
            "Wrote `reports/out.md` with the findings.",
            &[],
            &unstattable(),
        );
        assert_eq!(gaps[0].claim, Claim::Wrote("reports/out.md".into()));
    }

    #[test]
    fn a_write_call_settles_it() {
        let used = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps(
            "Wrote `reports/out.md` with the findings.",
            &used,
            &unstattable()
        )
        .is_empty());
    }

    #[test]
    fn a_read_of_the_file_does_not_settle_a_write_claim() {
        let used = vec![call(
            "Read",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            false,
        )];
        assert_eq!(
            gaps("Wrote `reports/out.md`.", &used, &unstattable()).len(),
            1
        );
    }

    /// #820 (cause A, the operator's own sequence): the run wrote its answer from a SCRIPT, and the
    /// output path was therefore named on the command line, inside the call's `command` string — not
    /// as a tool's `file_path`. The settlement arm matched only a `"`-anchored JSON value, so
    /// `python3 build_mxl.py` followed by a check naming `/app/harmony.mxl` — a real, successful
    /// write — settled nothing, and the stop gate refused a TRUE claim in the reply already on
    /// screen.
    ///
    /// The path here is spelled the way the operator's log spells it: in the script's own single
    /// quotes, MID-string, so the closing `"` belongs to the whole JSON field and not to the path.
    /// A row that puts the path last would pass even against the broken arm, because the field's own
    /// `"` then sits right after it.
    ///
    /// `true` on the write flag is `call_changed_state`'s fold of `Unknown`: an interpreter may
    /// write, so the runner marks the call that way, and an arm that reads the flag has to accept
    /// it — the classifier is deliberately not exhaustive (it cannot read a script's body).
    #[test]
    fn a_file_written_by_a_script_this_run_settles_it() {
        let used = vec![call(
            "Bash",
            r#"{"command":"cd /app && python3 -c 'open(\"/app/harmony.mxl\",\"w\")' && echo done"}"#,
            false,
            true,
        )];
        assert!(gaps(
            "Done. `/app/harmony.mxl` is written.",
            &used,
            &unstattable()
        )
        .is_empty());
    }

    /// The control the other direction: the same command shape settles nothing when the call
    /// FAILED, was read-only, or the file is somewhere else.
    #[test]
    fn a_command_that_did_not_write_the_file_does_not_settle_it() {
        let claim = "Wrote `/app/out.mxl`.";
        let named = r#"{"command":"python3 -c 'open(\"/app/out.mxl\",\"w\")' && echo written ok"}"#;
        // Failed: the script may have half-written it and the run learned nothing.
        assert_eq!(
            gaps(claim, &[call("Bash", named, true, true)], &unstattable()).len(),
            1
        );
        // Read-only: the path appears, but no flag says this call changed anything.
        assert_eq!(
            gaps(claim, &[call("Bash", named, false, false)], &unstattable()).len(),
            1
        );
        // A different file, and nothing touched the claimed one at all.
        assert_eq!(
            gaps(
                claim,
                &[call(
                    "Bash",
                    r#"{"command":"cat /app/other.mxl now"}"#,
                    false,
                    false
                )],
                &unstattable()
            )
            .len(),
            1
        );
        assert_eq!(gaps(claim, &[], &unstattable()).len(), 1);
    }

    /// #873 F3's hole, reopened for the command arm: a path is a whole command-line token, not a
    /// substring, so writing the BACKUP must not settle a claim about the file. `.` is a normal
    /// path character, which is why the boundary is checked rather than the prefix. The control
    /// shows the file itself is still settled by the same sentence shape.
    #[test]
    fn a_script_writing_the_backup_does_not_settle_the_file() {
        let backup = vec![call(
            "Bash",
            r#"{"command":"python3 build.py --out '/app/out.mxl.bak' && echo ok"}"#,
            false,
            true,
        )];
        assert_eq!(
            gaps("Wrote `/app/out.mxl`.", &backup, &unstattable()).len(),
            1
        );
        let own = vec![call(
            "Bash",
            r#"{"command":"python3 build.py --out '/app/out.mxl' && echo ok"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `/app/out.mxl`.", &own, &unstattable()).is_empty());
    }

    #[test]
    fn a_named_command_that_never_ran_is_a_gap() {
        let gaps = gaps(
            "`clippy --all-targets` passes on the box.",
            &[],
            &unstattable(),
        );
        assert_eq!(gaps[0].claim, Claim::Ran("clippy --all-targets".into()));
    }

    #[test]
    fn a_matching_successful_call_settles_it_ignoring_spacing() {
        let used = vec![call("Bash", "clippy  --all-targets", false, false)];
        assert!(gaps(
            "`clippy --all-targets` passes on the box.",
            &used,
            &unstattable()
        )
        .is_empty());
    }

    // --- #956 axis F: a printed result line, and a span that states its own failure count ------

    /// **#956 (axis F): the claim is a RESULT line and the run spelled the invocation as a script.**
    /// The matcher read only `input`, so it could not match the very output that settled the claim;
    /// the remedy said "run it and report the exit", and re-running the identical script — the same
    /// `input` — could never close it. Reading the excerpt too is the fix.
    #[test]
    fn a_result_line_settles_the_claim_the_script_printed_it() {
        let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s")
            .with_input("bash /work/lane/892-f-commit.sh")];
        // Precondition: the invocation alone does NOT carry the line, so the input arm cannot match.
        assert!(!squash(&used[0].input).contains("3 passed"));
        let reply = "The suite reported `3 passed in 2.10s`.";
        assert!(gaps(reply, &used, &unstattable()).is_empty());
    }

    /// The control for the arm above: a call that neither names the line nor printed it still
    /// refuses, so the excerpt arm has not simply made everything pass.
    #[test]
    fn a_call_that_neither_named_nor_printed_the_line_still_refuses() {
        let used =
            vec![ToolCall::new("Bash", false, "All good")
                .with_input("bash /work/lane/892-f-commit.sh")];
        let reply = "The suite reported `3 passed in 2.10s`.";
        let gaps = gaps(reply, &used, &unstattable());
        assert_eq!(
            gaps.len(),
            1,
            "nothing in this run shows that line: {gaps:?}"
        );
    }

    /// **#956 (axis F), the misreading: a RED report is not a pass claim.** `PASS_WORDS` holds
    /// `passed` and the context window is +/-80 chars, so `1 failed, finished in 30.00s` quoted in a
    /// sentence that also says "passed" was claimed as a pass whatever its failure. With no call at
    /// all, the count was the only thing to go on and it was ignored.
    #[test]
    fn a_span_stating_its_own_failure_count_is_not_a_pass_claim() {
        assert!(states_own_failure("1 failed, finished in 30.00s"));
        assert!(states_own_failure("20 passed; 2 failed"));
        assert!(states_own_failure("FAILED tests/test_x.py::test_y"));
        let reply = "The lane wrote it RED first: `1 failed, finished in 30.00s` passed.";
        assert!(
            gaps(reply, &[], &unstattable()).is_empty(),
            "a RED report is the row's own proof, not a claim that it passed"
        );
    }

    /// Narrow in the other direction: a count of ZERO states no failure, so `0 failed` stays a pass
    /// claim and is still held to a successful call.
    #[test]
    fn a_zero_failure_count_is_still_a_pass_claim() {
        assert!(!states_own_failure("0 failed"));
        assert!(!states_own_failure("3 passed in 2.10s"));
        let gaps = gaps("The suite reported `0 failed` passed.", &[], &unstattable());
        assert_eq!(
            gaps.len(),
            1,
            "nothing ran, so the claim is still open: {gaps:?}"
        );
    }

    /// And the green half of the same pair is NOT muted with the red one: in one reply the green line
    /// must still be backed by a call, while the red line beside it is excused. Only one gap comes
    /// back, and it is the green one.
    #[test]
    fn the_green_line_of_a_red_green_pair_still_needs_its_run() {
        let reply = "Before the fix `2 failed` and after it `0 failed`; the suite passed.";
        // Nothing ran at all: the red span is muted, the green one is a claim with no call.
        let found = gaps(reply, &[], &unstattable());
        assert_eq!(
            found.iter().map(|gap| &gap.claim).collect::<Vec<_>>(),
            vec![&Claim::Ran("0 failed".into())],
            "only the green span is held to a run: {found:?}"
        );
        // A call printing the green line closes it; the red span stays muted throughout.
        let used = vec![ToolCall::new("Bash", false, "0 failed in 4.00s").with_input("cargo test")];
        assert!(gaps(reply, &used, &unstattable()).is_empty());
    }

    /// **#956 (axis F), the limit on the excerpt arm.** A call whose output is only text it was GIVEN
    /// repeats the reply instead of reporting a run: `echo "3 passed in 2.10s"` settles a claim on
    /// words the model itself typed, and so does a heredoc note. Neither exercised anything.
    #[test]
    fn an_echo_of_the_line_does_not_settle_the_claim() {
        let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s")
            .with_input(r#"echo "3 passed in 2.10s""#)];
        // Precondition: the line IS in the input, so only the self-print limit can refuse it.
        assert!(squash(&used[0].input).contains("3 passed"));
        let gaps = gaps(
            "The suite reported `3 passed in 2.10s`.",
            &used,
            &unstattable(),
        );
        assert_eq!(
            gaps.len(),
            1,
            "echoing the line is not running it: {gaps:?}"
        );
    }

    /// The same limit for a heredoc note — the text is spelled in the call itself.
    #[test]
    fn a_heredoc_note_does_not_settle_the_claim() {
        for input in [
            "cat > /work/lane/note.md <<'EOF'\nbuild ok: 3 passed in 2.10s\nEOF",
            "cat <<EOF\nbuild ok: 3 passed in 2.10s\nEOF",
            "tee /work/lane/note.md <<'EOF'\nbuild ok: 3 passed in 2.10s\nEOF",
        ] {
            let used = vec![ToolCall::new("Bash", false, "").with_input(input)];
            let gaps = gaps(
                "The suite reported `3 passed in 2.10s`.",
                &used,
                &unstattable(),
            );
            assert_eq!(gaps.len(), 1, "a note is not a run ({input}): {gaps:?}");
        }
    }

    /// **#974 review, fault 3.** `<<` alone is NOT a note. A heredoc fed to an interpreter is a real
    /// command whose output is the run's: that is how the lanes test on the build host, and the first
    /// cut stopped all of them settling anything.
    #[test]
    fn a_heredoc_fed_to_a_shell_or_an_interpreter_is_a_run() {
        for input in [
            "ssh build-host bash <<'EOF'\ncargo test -p jack-core\nEOF",
            "bash <<'EOF'\ncargo test -p jack-core\nEOF",
            "python3 - <<'EOF'\nprint('3 passed in 2.10s')\nEOF",
            "cd /work/lane && bash <<'EOF'\ncargo test\nEOF",
        ] {
            let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s").with_input(input)];
            let gaps = gaps(
                "The suite reported `3 passed in 2.10s`.",
                &used,
                &unstattable(),
            );
            assert!(gaps.is_empty(), "this heredoc RAN ({input}): {gaps:?}");
        }
    }

    /// Reading back the LOG of a run is the thing that does settle it — `tail`, `cat` a log, or the
    /// same over `ssh`. That is a real observation, not a repeat.
    #[test]
    fn reading_the_run_back_settles_the_claim() {
        for input in [
            "tail -25 /work/lane/run.log",
            "cat /work/lane/run.log",
            "ssh build-host 'tail -25 /work/lane/run.log'",
        ] {
            let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s").with_input(input)];
            let gaps = gaps(
                "The suite reported `3 passed in 2.10s`.",
                &used,
                &unstattable(),
            );
            assert!(
                gaps.is_empty(),
                "reading the log back settles it ({input}): {gaps:?}"
            );
        }
    }

    /// And an `echo` at the END of a real command does not disable the arm: the output is the run's.
    #[test]
    fn a_real_run_that_also_echoes_still_settles() {
        let used = vec![ToolCall::new("Bash", false, "3 passed in 2.10s")
            .with_input("cargo test -p jack-core && echo done")];
        let gaps = gaps(
            "The suite reported `3 passed in 2.10s`.",
            &used,
            &unstattable(),
        );
        assert!(gaps.is_empty(), "the command ran something: {gaps:?}");
    }

    /// The operator's own boundary on the count: `1 passed; 0 failed` names no failure, so it stays a
    /// pass claim and is still held to a call.
    #[test]
    fn a_passed_and_zero_failed_pair_is_still_a_pass_claim() {
        assert!(!states_own_failure("1 passed; 0 failed"));
        let gaps = gaps("The suite said `1 passed; 0 failed`.", &[], &unstattable());
        assert_eq!(gaps.len(), 1, "zero failures is not a red report: {gaps:?}");
    }

    /// **#956 (axis F), the push negation.** Six characters of look-back covered "not pushed" and
    /// "unpushed" and nothing else: "nothing pushed" is EIGHT back, and "there is no push yet" is
    /// spelled with a negator the budget could not see. The word has to be read, not a count guessed.
    #[test]
    fn a_longer_negator_before_the_stem_is_no_claim() {
        for reply in [
            "Nothing pushed.",
            "Committed; nothing pushed.",
            "There is no push yet.",
            "The work is not pushed.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert!(
                gaps.is_empty(),
                "an admission is not a claim: {reply} -> {gaps:?}"
            );
        }
    }

    /// "nothing built, nothing pushed" — TWO negators in one sentence. The comma ends the clause, so
    /// the second one is read on its own and both are admissions.
    #[test]
    fn two_negated_clauses_are_both_admissions() {
        assert!(gaps("Nothing built, nothing pushed.", &[], &unstattable()).is_empty());
        assert!(gaps(
            "Nothing built, nothing pushed, nothing reviewed.",
            &[],
            &unstattable()
        )
        .is_empty());
    }

    /// Narrow in the other direction: a plain claim is still a claim, and a negator that belongs to
    /// an EARLIER clause does not silence it.
    #[test]
    fn a_plain_push_claim_is_still_a_claim() {
        for reply in [
            "The branch is pushed.",
            "Nothing built, the branch is pushed.",
            "No test failed; it is pushed.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert_eq!(gaps.len(), 1, "this IS a claim: {reply} -> {gaps:?}");
        }
    }

    /// **#974 review, fault 1.** Reading the `push` stem took in sentences where no push is reported:
    /// a plan, a noun, an intention. With `pushed` back, these carry no claim word at all.
    #[test]
    fn a_push_plan_a_push_noun_and_a_push_intention_are_no_claim() {
        for reply in [
            "Next I push after the review.",
            "The push hook refused it.",
            "Ready to push.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert!(
                gaps.is_empty(),
                "no push happened here: {reply} -> {gaps:?}"
            );
        }
    }

    /// And the flag spelling keeps the claim it belongs to: `push-once` is the `git` mode of a push
    /// that WAS made.
    #[test]
    fn a_push_once_flag_does_not_lose_the_claim() {
        let gaps = gaps(
            "Pushed with push-once, so a re-run is safe.",
            &[],
            &unstattable(),
        );
        assert_eq!(gaps.len(), 1, "this IS a claim: {gaps:?}");
    }

    /// And the negator counts only for its OWN verb. "No test failed and it is pushed" has a `no`
    /// in the same clause as `pushed`, but it belongs to the test: the push claim stands. The
    /// agreement is that a filler may stand between them, not any word.
    #[test]
    fn a_negator_belonging_to_another_verb_does_not_silence_the_claim() {
        for reply in [
            "No test failed and it is pushed.",
            "Nothing broke, so the branch is now pushed.",
            "No files changed and the branch has been pushed.",
        ] {
            let gaps = gaps(reply, &[], &unstattable());
            assert_eq!(gaps.len(), 1, "this IS a claim: {reply} -> {gaps:?}");
        }
    }

    #[test]
    fn prose_without_backticks_or_claims_is_silent() {
        assert!(gaps("Everything looks fine to me.", &[], &unstattable()).is_empty());
    }

    /// #873 F2 (security review of #867, MEDIUM): the 6-byte look-back sliced MID-CHARACTER.
    ///
    /// `match_indices` yields byte offsets and `index - 6` was only clamped at zero, so a multibyte
    /// char in the six bytes before `pushed` put the slice boundary inside it and panicked — a
    /// panic in the stop gate takes the turn end with it. Banners are exactly the shape that does
    /// this, and the negation control keeps the rule working through the same path.
    #[test]
    fn a_multibyte_banner_does_not_panic_the_push_claim() {
        assert!(claims_push("✓✓✓ pushed."));
        assert!(claims_push("✓✓✓ pushed all three commits."));
        assert!(!claims_push("✓✓✓ unpushed."));
        assert!(!claims_push("the work is committed but not pushed."));
    }

    /// #873 F3: a `--dry-run` push reports a push that did not happen, so it must not settle.
    #[test]
    fn a_dry_run_push_does_not_settle_the_claim() {
        let used = vec![call("Bash", "git push --dry-run origin HEAD", false, false)];
        assert_eq!(gaps("Pushed.", &used, &unstattable()).len(), 1);
    }

    /// #873 F3: `out.md` is a prefix of `out.md.bak`, so substring containment let a write to the
    /// BACKUP settle a claim about the file. The value match is exact; the control shows a write to
    /// the file itself still settles it.
    #[test]
    fn a_write_to_a_prefix_sibling_does_not_settle_the_claim() {
        let sibling = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md.bak"}"#,
            false,
            true,
        )];
        assert_eq!(
            gaps("Wrote `reports/out.md`.", &sibling, &unstattable()).len(),
            1
        );
        let own = vec![call(
            "Write",
            r#"{"file_path":"reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &own, &unstattable()).is_empty());
    }

    /// #873 F4: a command carrying a path was matched by NEITHER classifier — the path arm needs a
    /// span with no whitespace and the command arm vetoed any separator — so it was silently never
    /// checked. Pinned in both spellings.
    ///
    /// #882 F4: the path arm is now tried FIRST, so a path containing a SPACE lands on it instead
    /// of falling through to the command arm. Both arms are still pinned: the rows below have only
    /// a pass word, so the path-shaped ones stay commands through the write-verb gate, and the
    /// `Wrote` row proves the arm order — a path-shaped span with a write verb is a write claim.
    #[test]
    fn a_command_carrying_a_path_is_checked() {
        for cmd in ["./scripts/check.sh --all", "/usr/bin/cargo test"] {
            let gaps = gaps(&format!("`{cmd}` passes."), &[], &unstattable());
            assert_eq!(gaps[0].claim, Claim::Ran(cmd.into()), "{cmd}");
        }
    }

    /// #882 F4: a path with a space in it is a PATH, not a command — the separator on its first
    /// token decides, so it reaches the write arm and is settled by a write rather than by any
    /// Bash call that merely mentions the text.
    #[test]
    fn a_path_with_a_space_is_a_write_not_a_run() {
        let path = "/work/project/my dir/f.rs";
        let found = gaps(
            &format!("Updated `{path}` with the fix."),
            &[],
            &unstattable(),
        );
        assert_eq!(found[0].claim, Claim::Wrote(path.into()));

        let used = vec![call(
            "Write",
            r#"{"file_path":"/work/project/my dir/f.rs"}"#,
            false,
            true,
        )];
        assert!(gaps(
            &format!("Updated `{path}` with the fix."),
            &used,
            &unstattable()
        )
        .is_empty());
    }

    /// #882 F1: the claim and the call may spell ONE file from different sides of the cwd — a
    /// relative claim against an absolute write. The quoted anchor alone refused it and the stop
    /// gate then refused a true claim. The suffix match settles it, and the `.bak` row above shows
    /// the component boundary still holds.
    #[test]
    fn a_relative_claim_settles_against_an_absolute_write() {
        let used = vec![call(
            "Write",
            r#"{"file_path":"/work/project/reports/out.md"}"#,
            false,
            true,
        )];
        assert!(gaps("Wrote `reports/out.md`.", &used, &unstattable()).is_empty());

        let backup = vec![call(
            "Write",
            r#"{"file_path":"/work/project/reports/out.md.bak"}"#,
            false,
            true,
        )];
        assert_eq!(
            gaps("Wrote `reports/out.md`.", &backup, &unstattable()).len(),
            1
        );
    }

    /// #882 F3: `-n` is the short form of `--dry-run`, so it must not settle a push; and the flag
    /// is read from the push's OWN arguments, so an unrelated `--dry-run` elsewhere in the command
    /// no longer throws a real push away.
    #[test]
    fn the_short_dry_run_flag_does_not_settle_and_a_later_command_does_not_spoil_it() {
        let short = vec![call("Bash", "git push -n origin HEAD", false, false)];
        assert_eq!(gaps("Pushed.", &short, &unstattable()).len(), 1);

        let unrelated = vec![call(
            "Bash",
            "git push origin HEAD && cargo test --dry-run",
            false,
            false,
        )];
        assert!(gaps("Pushed.", &unrelated, &unstattable()).is_empty());
    }
}
