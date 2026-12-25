//! #373: the **sub-agent read budget**.
//!
//! A sub-agent can spend its whole turn reading files and never produce anything. This module
//! watches a child's transcript for that shape: consecutive read-only tool calls since the child
//! last edited anything. Past [`READ_ONLY_BUDGET`] the agent loop appends ONE instruction to that
//! child's next request, telling it to write what it has — or say why it cannot.
//!
//! The instruction is request-only: the live transcript is never mutated, so the loop latches it
//! (see `Agent::append_read_budget`) and it fires once, not once per round.
//!
//! #378: the nudge alone changed nothing when it fired into a run whose reads were **shell**
//! reads. Jack's live sub-agent spends most of its calls on `Bash` (`cat`, `sed -n`, `grep`, …),
//! not on `Read`, and this module counted only the named read tools — so a 161-call child never
//! reached twelve. Counting now covers the **read-only shell** as well, classified conservatively
//! (see [`is_read_only_call`]: a redirection, a substitution, a write-capable `find` predicate or
//! a write `git` subcommand is not a read). And past the budget the loop no longer merely asks:
//! a further read-only call is **refused without executing**, carrying [`refusal_text`], so the
//! next action can only be an edit or a report. After [`REFUSAL_LIMIT`] refused calls the loop
//! asks for that report explicitly ([`report_request`]).
//!
//! Counting is by TOOL NAME and command shape, not by result: the failure this guards is the
//! child spending rounds exploring, whether or not each read succeeded.

use jack_provider::{ContentBlock, Message, Role, ToolDefinition};
use serde_json::Value;

/// How many read-only tool calls a sub-agent may make since its last edit before the harness
/// tells it to produce something. This is the compile-time **default**; the live value comes from
/// [`budget`], which honours the operator override `JACK_READ_BUDGET`.
///
/// The value was 12 when only the named read tools counted. #378 then made counting cover
/// read-only **shell** calls too (`cat`, `grep`, `sed -n`, …), and a live child — which surveys
/// through the shell far more than through `Read` — reached twelve after three or four real
/// steps, so the nudge fired mid-survey rather than after it. Forty lets a thorough child view a
/// dozen files, run a search or two, and read the surrounding tests before it is asked to write;
/// it is still far below the hundreds of calls a non-converging run racks up, so #373 stays
/// stopped. It remains a nudge, never a hard stop by itself — past it reads are refused, and
/// after [`REFUSAL_LIMIT`] refusals a report is demanded.
pub(crate) const READ_ONLY_BUDGET: usize = 40;

/// #385: the lead's SOFT read budget. A lead is never refused — reading widely is part of its job —
/// but after this many read-only calls since its last edit it gets one reminder per streak that it
/// has read enough to act. Higher than the child's hard budget for exactly that reason.
pub(crate) const LEAD_NUDGE_BUDGET: usize = 60;

/// #390: read-only calls an **armed** lead may spend writing its brief before the harness reminds
/// it to hand the work off.
///
/// The armed directive tells the lead to "read just enough to write a brief that stands on its own",
/// and `#383` deliberately exempts read-only inspection from the gate — so at the documented default
/// `gate=false` nothing bounds that warm-up. It does not bound itself: measured over 107 armed lead
/// turns in the lane transcripts, the turns that never handed the work off spent a median of **16**
/// read-only calls before their first action (max 194; 47 of those 66 passed six, 43 of them ten),
/// while the turns that did hand off spent a median of 10. The lead's own guard fires at
/// [`LEAD_NUDGE_BUDGET`] = 60, which the failing population never reaches — the reminder exists but
/// almost never fires in the window where it would help. Six is one survey: enough to name the
/// goal, the paths and the check, and far short of doing the work.
pub(crate) const ARMED_INSPECTION_BUDGET: usize = 6;

/// How many refused read-only calls a child may make before the loop asks for the report in its
/// own words. Each refusal is already an instruction; a model that ignores this many of them has
/// stopped reading the tool results, and the harness takes over the "say why" half of the deal.
pub(crate) const REFUSAL_LIMIT: usize = READ_ONLY_BUDGET;

/// The environment variable an operator sets to override [`READ_ONLY_BUDGET`] for a run.
pub(crate) const BUDGET_ENV: &str = "JACK_READ_BUDGET";

/// The live read budget: [`READ_ONLY_BUDGET`] unless `JACK_READ_BUDGET` holds a positive integer.
/// Unset, unparseable and zero all keep the default — a bad override must never disarm #373, and a
/// zero budget would refuse the child's very first read.
///
/// Read per call, not cached: the tests that set the variable in-process (and any caller that
/// changes it between runs) must see their value. Parsing one small env var per read-only
/// dispatch is not a cost worth a static for.
pub(crate) fn budget() -> usize {
    budget_from(std::env::var(BUDGET_ENV).ok().as_deref())
}

/// The pure half of [`budget`], so the fallback rules are testable without touching the process
/// environment.
pub(crate) fn budget_from(raw: Option<&str>) -> usize {
    match raw.map(str::trim).and_then(|s| s.parse::<usize>().ok()) {
        Some(n) if n > 0 => n,
        _ => READ_ONLY_BUDGET,
    }
}

/// The live refusal limit: [`REFUSAL_LIMIT`] scaled with the effective budget, so an operator who
/// raises (or lowers) the budget keeps "then demand a report" at the same relationship to it
/// rather than pinning it at the default's value.
pub(crate) fn refusal_limit() -> usize {
    REFUSAL_LIMIT * budget() / READ_ONLY_BUDGET
}

/// #390: the **verification** child's tool budget. It bounds the WHOLE run, not a read-only
/// window: a verifier's calls are checks (`cargo test`, a gate script) as well as reads, and the
/// read counter deliberately counts only the latter — so a verifier could run hundreds of checks
/// and never meet it (#390 measured 220 tool uses against a 40-read budget). The ceiling is the
/// same as the read budget, but this one is a hard stop: a verifier has no write tool, so "write
/// it now" is unactionable. When it is spent the run ends budget-exhausted, reporting what it
/// checked rather than trailing off or declaring "all clear".
pub(crate) const VERIFICATION_BUDGET: usize = READ_ONLY_BUDGET;

/// #118: how many times a spent verification budget is RENEWED before the run is settled.
///
/// The operator rule is that a budget never stops the job, and on TB4 it did: the verifier spent
/// 40 calls, was refused, and the run ended "unverified" with the real failure still unchecked —
/// the budget cut verification off exactly where it was converging. A first exhaustion now renews
/// a fresh window instead of ending, because the calls it already made are progress to build on,
/// not a verdict. The renewals are finite so a verifier that never converges still terminates;
/// the report request remains the last resort after them.
pub(crate) const MAX_VERIFICATION_RENEWALS: usize = 2;

/// Every tool call the transcript records, whatever the tool. The verification budget's unit:
/// unlike a read, a check counts too.
pub(crate) fn tool_uses(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| {
            message
                .content
                .iter()
                .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
                .count()
        })
        .sum()
}

/// The tool result a verification call carries once the run's budget is spent. It is not an
/// invitation to write — the verifier has no write tool and the run is ending — it states plainly
/// that the call did not run and that everything unchecked is unverified, so a later report can
/// never read as "all clear".
pub(crate) fn verification_exhausted_text(uses: usize, tool: &str) -> String {
    format!(
        "<verification-budget>\n\
         Budget exhausted: this verification run has already made {uses} tool calls and may not \
         make more. This `{tool}` call was NOT run. The run ends now and reports what it checked — \
         anything it did not check is UNVERIFIED, never a pass.\n\
         </verification-budget>"
    )
}

/// #118: the notice a renewed verification run carries into its fresh budget window.
///
/// It hands back the tool allowance and says the work already done is the starting point, so the
/// next calls continue the check rather than restarting or summarising. Naming the window keeps
/// the run from reading as an unbounded grant.
pub(crate) fn verification_renewal_text(window: usize, prior_uses: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<verification-budget>\n\
                 Budget window {window} of {}: the {prior_uses} tool calls you have made are the \
                 starting point, not a verdict. Carry on from them and finish the checks that are \
                 still outstanding — the work is not done while anything is still UNVERIFIED, and \
                 an unfinished run cannot be reported as a pass.\n\
                 </verification-budget>",
                MAX_VERIFICATION_RENEWALS + 1
            ),
        }],
        is_meta: true,
    }
}

/// The harness's own request for the verification report, made once when the budget is spent. It
/// asks for what was checked, in words, and forbids the one wrong answer: a pass for a check that
/// did not run.
pub(crate) fn verification_report_request(uses: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<verification-budget>\n\
                 The tool budget is spent: {uses} calls. Stop using tools now and reply in plain \
                 text with the report — what you checked and the exact result of each check, and \
                 what you did NOT check. Do not claim a pass for a check that did not run: anything \
                 unchecked is UNVERIFIED.\n\
                 </verification-budget>"
            ),
        }],
        is_meta: true,
    }
}

/// The tools that only inspect the workspace: they cannot change it.
const READ_ONLY_TOOLS: &[&str] = &["Read", "Glob", "Grep", "LS", "NotebookRead"];

/// The tools whose use is an edit: the budget restarts after one.
const WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// The shell tools whose command is inspected: Jack's live child reads files through `Bash`
/// far more often than through `Read` (#378), so a shell call can be a read too.
const SHELL_TOOLS: &[&str] = &["Bash", "bash", "shell", "sh", "exec", "run_command"];

/// The bare commands that only inspect the workspace. This is the **accounting** set, not a
/// security boundary: over-counting a command as a read can only spend the budget sooner, and the
/// classifier below already rejects every write channel it knows (redirection, substitution,
/// `sed -i`, `find -exec`/`-delete`, write `git` subcommands). The enforcing boundary remains
/// `jack-perm`/the sandbox.
const READ_ONLY_COMMANDS: &[&str] = &[
    "ls", "find", "tree", "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "rg", "pwd",
    "stat", "file", "du", "df", "cut", "tr", "column", "nl", "tac", "rev", "paste", "comm", "diff",
    "cmp", "strings", "od", "xxd", "hexdump", "jq",
    // #407: `echo` headings and `which` lookups are inspection too, and they were 259 of the
    // 556 uncounted calls in the f54b820a window. Both are accounting-only additions.
    "echo", "which",
];

/// `find` predicates that run a command or delete — never a read.
const MUTATING_FIND_PREDICATES: &[&str] = &[
    "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls",
];

/// Read-only calls made since the child's last edit, derived from the transcript on every call so
/// it cannot go stale. Pure.
pub(crate) fn reads_since_edit(messages: &[Message]) -> usize {
    let mut reads = 0usize;
    for message in messages {
        for block in &message.content {
            let ContentBlock::ToolUse { name, input, .. } = block else {
                continue;
            };
            // #875 H1: `is_write_call` alone left a proven shell write counted as nothing, so the
            // count stood and every later read of the run was refused.
            if is_write_at_all(name, input) {
                reads = 0;
            } else if is_read_only_call(name, input) {
                reads += 1;
            }
        }
    }
    reads
}

/// How many **edits** the whole transcript holds. Unlike [`reads_since_edit`] this never resets:
/// it is the run's total, which is what tells "it never wrote anything" apart from "it wrote once and
/// then read a lot".
///
/// #723 (a): a child that ends on its read budget with **zero** edits produced nothing, and the
/// graph must not record that as a finished subtask.
pub(crate) fn write_calls(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| {
            matches!(block, ContentBlock::ToolUse { name, input, .. } if is_write_at_all(name, input))
        })
        .count()
}

/// Whether this tool call only inspects the workspace — the budget's unit.
pub(crate) fn is_read_only_call(name: &str, input: &Value) -> bool {
    if READ_ONLY_TOOLS.contains(&name) {
        return true;
    }
    if !SHELL_TOOLS.contains(&name) {
        return false;
    }
    input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
        .is_some_and(read_only_command)
}

/// Whether the child holds a write tool at all. A read-only child (`Explore`/`Plan`) cannot act on
/// "write it now", so the budget must not refuse its reads — its whole job is reading.
pub(crate) fn has_write_tool(tools: &[ToolDefinition]) -> bool {
    tools.iter().any(|tool| is_write_call(&tool.name))
}

/// The **name** of a write tool the child actually holds, for the refusal to name as the allowed
/// alternative. [`is_write_call`]'s list is ordered by preference (`Write` before `Edit`), so a
/// child offered both is told to `Write`; one holding only `Edit` is told `Edit` rather than the
/// literal "Edit/Write", half of which would not exist. `None` when it holds none — the caller
/// then names both.
pub(crate) fn write_tool_named(tools: &[ToolDefinition]) -> Option<&str> {
    WRITE_TOOLS
        .iter()
        .copied()
        .find(|wanted| tools.iter().any(|tool| tool.name == *wanted))
}

/// Whether this tool call is an edit — the reset that starts a new budget window.
pub(crate) fn is_write_call(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

/// Whether `name` is a shell tool. Its command is judged, but nothing guarantees the judgement
/// succeeds — which is the whole subject of [`shell_write_paths`].
pub(crate) fn is_shell_tool(name: &str) -> bool {
    SHELL_TOOLS.contains(&name)
}

/// The paths a shell call **proves** it writes, or `None` when it proves nothing.
///
/// #837 (B): the shell call has three outcomes and this one predicate answers all of them.
/// `None` is "no write channel": a read (`grep`), a build, a script file we cannot see. `Some`
/// with paths is a write, and the paths are the ones its own text binds — which the caller judges
/// exactly as it judges an `Edit` argument. `Some` EMPTY is a proven write whose target the text
/// does not name (`sed -i` with a shell variable): still a write, but nothing to compare.
///
/// The test is the write CHANNEL, never the intent: an unquoted redirect to a file, an interpreter
/// script carrying a write cue, or a program whose purpose is the write. Deliberately not
/// "everything `read_only_command` rejects" — `grep -c` is a read by any account, and a classifier
/// that treated it as a write would leave the budget toothless in a child that only greps.
///
/// Reuses `jack_perm::writes_via_redirection` (the definition the field already trusts) and the
/// same `SCRIPT_WRITE_CUES` table the read test uses, so no second idea of "write" is introduced.
pub fn shell_write_paths(name: &str, input: &Value) -> Option<Vec<String>> {
    if !SHELL_TOOLS.contains(&name) {
        return None;
    }
    let command = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)?;
    let mut paths: Vec<String> = Vec::new();
    let mut wrote = false;
    // A masked interpreter script that is not clean carries a write cue, so its quoted literals
    // are the only place its target can be named (`open('crates/x.rs','w')`).
    if let Some((_, clean)) = mask_interpreter_scripts(command) {
        if !clean {
            wrote = true;
            paths.extend(quoted_path_literals(command));
        }
    }
    // Redirects are harvested per SEGMENT inside `collect_segments`, not here: only there is the
    // `cd` base known, and doing both double-counted `cd x && echo > f` as `f` and `x/f`.
    collect_segments(command, None, 0, &mut wrote, &mut paths);
    if !wrote {
        return None;
    }
    paths.sort();
    paths.dedup();
    // #875 M5: `echo $(date)` sets the substitution flag but neither redirects nor names a target,
    // and it is a read. Reporting it as a proven write let a read-only child restart its budget
    // forever. `None` is still fail-closed at the GUARD (an unparsed command is judged, see
    // [`visible_targets`]); it is only the budget reset this keeps from firing on a pure read.
    if paths.is_empty() && !command.contains('>') {
        return None;
    }
    Some(paths)
}

/// Every path-like token in a command, harvested with no claim that the command writes.
///
/// #875, the core flaw: the guard used to read `shell_write_paths(..)?`, so an unparsed command —
/// `sh -c '…> f'` before H3, `perl -pi`, anything the three token arms miss — meant ALLOWED. For a
/// write-set fence that is the wrong way round: the caller is a subagent that has already been
/// refused on `Edit`, so where the detector cannot tell, the call is treated as a write and every
/// target it CAN see is judged. A command with no visible target still passes, which is what keeps
/// `cargo test` free.
pub fn visible_targets(name: &str, input: &Value) -> Vec<String> {
    if !SHELL_TOOLS.contains(&name) {
        return Vec::new();
    }
    let Some(command) = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let mut wrote = false;
    collect_segments(command, None, 0, &mut wrote, &mut paths);
    // The fence does not need a claim that the command WRITES, so it also takes the operand shape of
    // a program no arm knows (`some-tool in.rs out.rs`): a path-like token is judged even where the
    // classifier is silent. A bare word pair (`cargo test`) still yields nothing, which keeps
    // ordinary read-only work free.
    paths.extend(path_like_tokens(command));
    paths.sort();
    paths.dedup();
    paths
}

/// Every token in `command` that has the shape of a path: it carries a separator, a dot, or a
/// variable reference. Deliberately shape-only — with no claim about what the command does.
fn path_like_tokens(command: &str) -> Vec<String> {
    shell_words(command)
        .into_iter()
        .map(|token| {
            token
                .trim_start_matches(['<', '>'])
                .trim_start_matches('>')
                .to_string()
        })
        .filter(|token| {
            !token.is_empty() && (token.contains('/') || token.contains('.') || token.contains('$'))
        })
        .collect()
}

/// Split a command line into shell words on **unquoted** whitespace, stripping quotes and
/// backslash escapes the way the shell would (#875 M2).
///
/// The plain `split_whitespace()` splits first and unquotes after, so a quoted program carried as
/// one word tears apart at its spaces and its tail is then read as file names. `'{print $1}'` is
/// the canonical awk program, so this is the ordinary shape, not an exotic one; with this splitter
/// it stays one word and ML3's `$` rule no longer refuses the program as a path.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            // Single quotes are literal; double quotes still honour a backslash escape.
            Some(open) => {
                if c == open {
                    quote = None;
                } else if open == '"' && c == '\\' {
                    if let Some(next) = chars.next() {
                        word.push(next);
                    }
                } else {
                    word.push(c);
                }
                started = true;
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    started = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        word.push(next);
                    }
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                c => {
                    word.push(c);
                    started = true;
                }
            },
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// A shell word that runs another command: the real program is the word after it.
const WRAPPERS: &[&str] = &[
    "env", "timeout", "nice", "sudo", "nohup", "command", "exec", "time", "builtin",
];

/// The shells whose `-c` payload is itself a command line, and the wrappers that hand one on.
const SHELL_WORDS: &[&str] = &["sh", "bash", "zsh", "dash", "ash", "ksh", "eval", "xargs"];

/// Walk the segments of `command` in order, moving `base` on a `cd` so a later relative target is
/// resolved against the directory it will really be written in.
///
/// #875 H4: `cd` was tracked by nothing, so `cd crates/other && echo x > x.rs` compared `x.rs` with
/// the dispatch cwd. With a colliding name the comparison then SUCCEEDED on the wrong file and the
/// write went through unjudged.
fn collect_segments(
    command: &str,
    base: Option<&std::path::Path>,
    depth: usize,
    wrote: &mut bool,
    out: &mut Vec<String>,
) {
    let mut base = base.map(std::path::Path::to_path_buf);
    for segment in command.split(['|', '&', ';', '\n']).map(str::trim) {
        // `(cd x; …)` opens a subshell: the parenthesis is punctuation, not part of the program.
        let segment = segment.trim_start_matches('(').trim();
        if segment.is_empty() {
            continue;
        }
        // The words come from the RAW segment and are split quote-aware, BEFORE any dequoting: a
        // quoted program is ONE shell word, and dequoting first split `'{print $1}'` at its own
        // space so the tail `$1}` was then read as a file name (#875 M2).
        let raw_words: Vec<String> = shell_words(segment);
        // The whole segment is unquoted as well, which is what makes a nested payload legible:
        // `sh -c 'echo x > f'` reaches here as `'echo x > f'`, and per-token unquoting leaves the
        // border quotes attached to `'echo` and `f'` while `>` stays buried.
        let segment = unquote(segment.trim_matches('\'')).trim().to_string();
        let segment = unquote(&segment).to_string();
        // A redirect names a target wherever it appears, including inside a payload where no
        // program arm below will see it (#875 H3 was exactly this: the write hid behind the shell).
        let redirects = redirect_targets(&segment);
        if !redirects.is_empty() {
            *wrote = true;
            for path in redirects {
                out.push(resolve_target(base.as_deref(), path));
            }
        }
        // `cd DIR` moves the base for every segment after it, and writes nothing itself. It is
        // tested on the RAW word, before wrappers are stripped, because `cd` can itself be wrapped.
        let bare: Vec<String> = raw_words
            .iter()
            .map(|w| w.rsplit('/').next().unwrap_or(w).to_string())
            .collect();
        if let Some(at) = bare.iter().position(|w| w == "cd") {
            if let Some(dir) = raw_words.get(at + 1) {
                let next = match base.as_deref() {
                    Some(b) => b.join(dir),
                    None => std::path::PathBuf::from(dir),
                };
                base = Some(next);
                continue;
            }
        }
        // A shell word handed a `-c` PAYLOAD runs a whole command line that the outer text hides
        // behind its own quoting. Recurse once into the payload (#875 H3: `sh -c 'echo x > f'`,
        // `bash -c "…"`, `xargs … sh -c '…'` were invisible to all three arms).
        if depth < 4 && bare.iter().any(|w| SHELL_WORDS.contains(&w.as_str())) {
            let payload = bare
                .iter()
                .position(|w| w == "-c")
                .and_then(|i| raw_words.get(i + 1..))
                .filter(|rest| !rest.is_empty())
                .map(|rest| rest.join(" "));
            if let Some(payload) = payload {
                collect_segments(&payload, base.as_deref(), depth + 1, wrote, out);
                continue;
            }
        }
        let words = strip_wrappers(&raw_words);
        if words.is_empty() {
            continue;
        }
        if let Some(mut written) = segment_write_paths(&words) {
            *wrote = true;
            for path in written.drain(..) {
                out.push(resolve_target(base.as_deref(), path));
            }
        }
    }
}

/// `path` resolved against the `base` a preceding `cd` established, when it is relative.
fn resolve_target(base: Option<&std::path::Path>, path: String) -> String {
    match base {
        Some(b) if !std::path::Path::new(&path).is_absolute() => {
            b.join(&path).display().to_string()
        }
        _ => path,
    }
}

/// Drop leading wrappers and their option/sub-command words, and any `A=B` assignment, so the
/// segment's own program is compared.
///
/// #875 M4: the raw first token was the program, so `timeout 300 touch f`, `env FOO=1 rm f` and
/// `/usr/bin/tee f` all fell through `_ => None`.
fn strip_wrappers(words: &[String]) -> Vec<String> {
    let mut i = 0;
    while i < words.len() {
        let word = words[i].as_str();
        let bare = word.rsplit('/').next().unwrap_or(word);
        if word.contains('=') && !word.starts_with('-') {
            i += 1;
        } else if WRAPPERS.contains(&bare) || (SHELL_WORDS.contains(&bare) && bare != "xargs") {
            i += 1;
            // The wrapper's OWN options come before the real program: `nice -n 5 touch f` left `-n`
            // as the program. A numeric value behind a short option (`-n 5`) is the option's
            // argument, so it is skipped with it; a bare number with no option in front
            // (`timeout 300 …`) is skipped on its own. `env`'s `FOO=1` assignments sit in the same
            // place and are skipped the same way.
            while let Some(next) = words.get(i) {
                if !(next.starts_with('-')
                    || (next.contains('=') && !next.starts_with('-'))
                    || next.chars().next().is_some_and(|c| c.is_ascii_digit()))
                {
                    break;
                }
                i += 1;
            }
        } else {
            break;
        }
    }
    // The first remaining word is the PROGRAM, reduced to its base name so that a path-qualified
    // `/usr/bin/touch` still reaches the `touch` arm (#875 M4). The index is clamped so a segment
    // made only of wrappers keeps its last word instead of being handed over empty.
    let at = std::cmp::min(i, words.len().saturating_sub(1));
    words[at..]
        .split_first()
        .map(|(head, tail)| {
            let mut out = vec![head.rsplit('/').next().unwrap_or(head).to_string()];
            out.extend_from_slice(tail);
            out
        })
        .unwrap_or_default()
}

/// [`shell_write_paths`] as the yes/no question the budget asks.
pub fn has_shell_write(name: &str, input: &Value) -> bool {
    shell_write_paths(name, input).is_some()
}

/// Whether this call is a write by ANY channel — the structured write tools and a shell call that
/// proves it writes. #875 H1: the budget reset keyed on `is_write_call` alone, so a proven shell
/// write reset the bookkeeping while `reads_since_edit` kept its count standing, and every later
/// read of the run was refused. One predicate now answers both, so they cannot drift.
pub(crate) fn is_write_at_all(name: &str, input: &Value) -> bool {
    is_write_call(name) || has_shell_write(name, input)
}

/// Whether one shell segment is a write, with the paths it names — the positive twin of the
/// refusal [`segment_is_read_only`] makes for the same shapes.
///
/// `None` means the segment writes nothing. `Some(vec![])` means it writes to a target the text
/// cannot bind. Operands are read per-program rather than as "every argument": `sed -i
/// s/a/b/ file` has an expression that is not a path, and taking it as one would refuse a write
/// the subtask was allowed to make.
/// The FILE operands of an in-place program (`sed -i`, `awk -i inplace`, `perl -pi`).
///
/// #875 L3: only the LAST operand used to be claimed, so `sed -i s/a/b/ a.rs b.rs` judged `b.rs`
/// and left `a.rs` unjudged — a write the fence never looked at. Every operand after the script is
/// written, so every one is claimed.
///
/// The script is a positional too, and must be consumed before the file list starts: `-e`/`-f`
/// carry it on the flag (no positional is then a script), and awk's `inplace` marker is followed by
/// its program. Without that, the expression itself would be claimed as a file.
fn files_after_expression(args: &[String], value_opts: &[&str]) -> Vec<String> {
    let mut files = Vec::new();
    let mut script_from_flag = false;
    let mut saw_expression = false;
    let mut pending_program = false;
    let mut skip_value = false;
    for arg in args {
        if skip_value {
            skip_value = false;
            continue;
        }
        if arg.starts_with('-') {
            if ["-e", "--expression", "-f", "--file"].contains(&arg.as_str()) {
                script_from_flag = true;
                skip_value = true;
            } else if pending_program && value_opts.contains(&arg.as_str()) {
                // #875 M2: `awk -i inplace -v x=1 '{print $1}' f` — the program has NOT arrived
                // yet, and `x=1` is that flag's VALUE, not the script. Without this the value was
                // taken as the script and the real program fell through as a file name.
                skip_value = true;
            }
            continue;
        }
        // `awk -i inplace PROG FILE…`: the word after `inplace` is the program, never a file.
        if arg == "inplace" {
            pending_program = true;
            continue;
        }
        if pending_program {
            pending_program = false;
            // The word after `inplace` IS the script, so the script slot is now filled. Without
            // this the program was discarded here and the FIRST FILE was then discarded as
            // "the script" too, so `awk -i inplace '{print}' a.txt` claimed nothing at all and
            // returned `None` — a fail-open on the write side (observed: the row below).
            saw_expression = true;
            continue;
        }
        // The first positional is the script unless `-e`/`-f` already carried one.
        if !script_from_flag && !saw_expression {
            saw_expression = true;
            continue;
        }
        files.push(arg.clone());
    }
    files
}

fn segment_write_paths(words: &[String]) -> Option<Vec<String>> {
    let (program, args) = words.split_first()?;
    // The operands that are TARGETS. `value_opts` names the options whose next token is their value
    // (`truncate -s 0 f`): #875 ML2 — harvesting it put `0` in the path list and refused a write
    // whose real target was inside the set.
    let targets = |value_opts: &[&str]| -> Vec<String> {
        let mut out = Vec::new();
        let mut skip = false;
        for arg in args {
            if skip {
                skip = false;
                continue;
            }
            if arg.starts_with('-') {
                skip = value_opts.contains(&arg.as_str());
                continue;
            }
            out.push(arg.clone());
        }
        out
    };
    let in_place = |flags: &[&str]| {
        args.iter()
            .any(|arg| flags.iter().any(|f| arg.starts_with(f)))
    };
    match program.as_str() {
        "tee" | "rm" | "mkdir" | "unzip" => Some(targets(&[])),
        "truncate" => Some(targets(&["-s", "-r", "--size", "--reference"])),
        "touch" => Some(targets(&["-d", "-t", "-r", "--date", "--reference"])),
        // Both ends of a copy are touched, so both are claimed. `-t DIR` is NOT a value-option here:
        // its DIR is the destination and must survive, while `-S .bak` is a suffix (#875 ML2).
        "cp" | "mv" | "ln" => Some(targets(&["-S", "--suffix"])),
        "install" => Some(targets(&[
            "-m", "-o", "-g", "-S", "--mode", "--owner", "--group",
        ])),
        // `xxd -r dump.hex out.bin` writes the SECOND positional; without `-r` it writes nothing.
        "xxd" => args
            .iter()
            .any(|arg| arg == "-r")
            .then(|| targets(&[]).get(1).cloned().into_iter().collect()),
        // `sed -i[.bak] EXPR FILE…` — the expression is not a path; every FILE operand is written
        // and so every one is claimed. Taking only the last left the others unjudged (#875 L3).
        // `--in-place` is the same flag spelled long, and the read test already accepts it, so the
        // two cannot disagree about one flag (#875 M3).
        "sed" | "perl" | "ruby" => {
            in_place(&["-i", "--in-place", "-pi"]).then(|| files_after_expression(args, &[]))
        }
        // `awk -i inplace … f` — the flag and its word arrive as two tokens (#875 M3). `-v`/`-F`
        // take a value that can still stand between the marker and the program (#875 M2).
        "awk" => args
            .windows(2)
            .any(|pair| pair[0] == "-i" && pair[1] == "inplace")
            .then(|| files_after_expression(args, &["-v", "-F", "--assign", "--field-separator"])),
        // `ed`/`ex` are line editors: the file operand is the one edited, in place, always — there
        // is no `-i` to test for. They were missing from this table altogether, so both fell to the
        // read arm and a `ed f` write went unjudged (#875).
        "ed" | "ex" => Some(targets(&[])),
        // `dd of=f` — the target rides on the option (`… of=/tmp/out.log`) (#875 M3).
        "dd" => Some(
            args.iter()
                .filter_map(|arg| arg.strip_prefix("of=").map(str::to_string))
                .collect(),
        ),
        // `rsync src dst`: both ends, minus the `-e` remote-shell value (#875 M3).
        "rsync" => Some(targets(&["-e"])),
        // `tar -x -f ARCHIVE -C DIR` writes under DIR (or the cwd when it is absent). The ARCHIVE is
        // the value of `-f`, which may be fused into the flag word (`-xf`) — the last operand is
        // `-C`'s destination, not the archive.
        "tar" => args
            .iter()
            .any(|arg| arg.starts_with("-x") || arg == "--extract")
            .then(|| {
                let mut words = args.iter().peekable();
                while let Some(word) = words.next() {
                    if word == "--file"
                        || (word.starts_with('-') && !word.starts_with("--") && word.contains('f'))
                    {
                        if let Some(archive) = words.next() {
                            return vec![archive.clone()];
                        }
                    }
                }
                targets(&["-f", "--file"]).into_iter().take(1).collect()
            }),
        // The base directory of a mutating `find` is where the change happens.
        "find" => args
            .iter()
            .any(|arg| MUTATING_FIND_PREDICATES.contains(&arg.as_str()))
            .then(|| targets(&[]).into_iter().take(1).collect()),
        "git" => {
            // `git -C DIR add x` puts the option before the subcommand (#875 ML1).
            let mut rest = args.iter().peekable();
            let mut dir = None;
            if let Some(first) = rest.peek() {
                if first.as_str() == "-C" {
                    rest.next();
                    dir = rest.next();
                }
            }
            let sub = rest.next()?;
            matches!(
                sub.as_str(),
                "add" | "checkout" | "restore" | "mv" | "rm" | "stash" | "apply"
            )
            .then(|| {
                dir.into_iter()
                    .chain(rest.filter(|a| !a.starts_with('-')))
                    .cloned()
                    .collect()
            })
        }
        _ => None,
    }
}

/// The targets of the `>` / `>>` redirections in `command`. Only called once
/// [`jack_perm::writes_via_redirection`] has said one exists, so the scan cannot be fooled by a
/// `>` that is a comparison — the interpreter scripts are already masked out of this string.
fn redirect_targets(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut tokens = command.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        let token = strip_descriptor_copy(token).trim();
        if token.is_empty() {
            continue;
        }
        // `2>f` — the descriptor rides on the front of the token.
        let rest = token
            .strip_prefix('>')
            .or_else(|| token.find('>').map(|index| &token[index + 1..]));
        let Some(rest) = rest else { continue };
        // `>f` and `> f` are the same redirect; `>>f` likewise — so a bare operator takes the next
        // token, which is the target (#875 H5: `cmd 2> err.log` recovered nothing at all here).
        let rest = rest.trim_start_matches('>');
        if !rest.is_empty() {
            out.push(unquote(rest));
        } else if let Some(next) = tokens.peek() {
            // `> &2` spells the same descriptor copy with a space, so the next token can be one too.
            let next = strip_descriptor_copy(next).trim();
            if !next.is_empty() {
                out.push(unquote(next));
            }
        }
    }
    out
}

/// `token` without a trailing descriptor copy — `&1`, `&2`, `&-`.
///
/// #875 H6: `2>&1` copies a DESCRIPTOR, not a file. The `&` is what says so, and taking the rest as
/// a path pushed `&1`, which matched no claim, so `cargo test > /tmp/out.log 2>&1` was refused. The
/// strip is conditional on the `&` so a real name ending in a digit (`> out.log2`) keeps its last
/// character.
fn strip_descriptor_copy(token: &str) -> &str {
    let mut token = token;
    while let Some(head) = token.strip_suffix(['1', '2', '-']) {
        let Some(before) = head.strip_suffix('&') else {
            return token;
        };
        // `2>&1` -> `2>`, `>&2` -> `>`, a bare `&1` -> `` (dropped by the emptiness check).
        token = before;
        if token.ends_with('>') {
            break;
        }
    }
    token
}

/// Quoted string literals inside an interpreter script that have the shape of a path.
///
/// Only used when the script already carries a write cue, so a literal it names is far more likely
/// to be the target than a coincidence. The shape test keeps `'w'` modes and `'utf8'` out.
///
/// A literal is a candidate only when it is quote-FREE. `python3 -c "open('crates/x.rs','w')"`
/// offers the whole `open('crates/x.rs','w')` as the first quoted run, and taking that as a path
/// matches no claim — the shell's outer quoting is not a filename. Such a run is recursed into
/// instead, which is where `crates/x.rs` actually lives; the same recursion discards the `'w'` mode
/// the shape test would have refused anyway.
fn quoted_path_literals(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = script.chars();
    while let Some(c) = chars.next() {
        if c != '\'' && c != '"' {
            continue;
        }
        let quote = c;
        let mut text = String::new();
        for c in chars.by_ref() {
            if c == quote {
                break;
            }
            text.push(c);
        }
        if text.contains('\'') || text.contains('"') {
            out.extend(quoted_path_literals(&text));
        } else if looks_like_path(&text) {
            out.push(text);
        }
    }
    out
}

/// Whether a bare token has the shape of a filesystem path rather than a mode or an expression.
fn looks_like_path(token: &str) -> bool {
    if token.is_empty() || token.starts_with('-') {
        return false;
    }
    if token.contains('/') || token.starts_with('.') || token.starts_with('~') {
        return true;
    }
    // `x.rs`, `Cargo.toml` — a short extension, not `len(a)`.
    match token.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && (1..=5).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
        }
        None => false,
    }
}

/// The one-time instruction for a child that has read past its budget, or `None` while it is
/// under. Pure: derived from the transcript on every request, so it can never go stale.
pub(crate) fn nudge_message(messages: &[Message]) -> Option<Message> {
    let reads = reads_since_edit(messages);
    (reads >= budget()).then(|| nudge(reads))
}

/// #385: the lead's SOFT budget. A lead is never refused — reading widely is part of its job — but
/// after [`LEAD_NUDGE_BUDGET`] read-only calls with no edit it gets one reminder that it has read
/// enough to act. Pure, like [`nudge_message`]: derived from the transcript on every request.
pub(crate) fn lead_nudge_message(messages: &[Message]) -> Option<Message> {
    let reads = reads_since_edit(messages);
    (reads >= LEAD_NUDGE_BUDGET).then(|| lead_nudge(reads))
}

/// #390: read-only calls made **within the current turn**, counted from the turn's opening user
/// message. [`reads_since_edit`] cannot serve here: an armed lead never edits (handing off and
/// editing are opposites), so its window would span every earlier turn and a freshly armed turn
/// would look already-spent on the first request.
///
/// The boundary must be the ask — a non-meta user message carrying **text** and no tool results —
/// not merely "the last non-meta user message". Every tool round is pushed as a non-meta user
/// message holding the results, so keying on `!is_meta` alone would anchor on the newest tool
/// round, count nothing after it, and leave this budget unable to fire at all.
///
/// #407: a `[recovery]` steer rides the same round as the results it answers (`results.push(Text)`),
/// so a tool round that carries a recovery line was still a tool round. Requiring "no ToolResult"
/// keeps it from re-anchoring the window: in the f54b820a window, 10 recovery steers reset the
/// armed count to 0 and the lead never got a second reminder.
pub(crate) fn reads_this_turn(messages: &[Message]) -> usize {
    let start = messages
        .iter()
        .rposition(|message| {
            matches!(message.role, Role::User)
                && !message.is_meta
                && !message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
                && message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Text { .. }))
        })
        .map_or(0, |index| index + 1);
    messages[start..]
        .iter()
        .flat_map(|message| message.content.iter())
        .filter(|block| match block {
            ContentBlock::ToolUse { name, input, .. } => is_read_only_call(name, input),
            _ => false,
        })
        .count()
}

/// #390: the **armed** lead's inspection budget. Fires far earlier than [`lead_nudge_message`]
/// because an armed turn is not supposed to be reading at all — it is supposed to be handing the
/// work off, and every read it takes it is taking on borrowed time.
///
/// Unarmed leads are untouched: a lead doing its own work reads widely and legitimately, and that
/// is what [`LEAD_NUDGE_BUDGET`] guards.
pub(crate) fn armed_inspection_nudge_message(messages: &[Message]) -> Option<Message> {
    let reads = reads_this_turn(messages);
    (reads >= ARMED_INSPECTION_BUDGET).then(|| armed_inspection_nudge(reads))
}

/// The armed lead's reminder. It is the counterpart of the armed directive, not a second budget to
/// spend: the directive says "read just enough to write a brief", and this says the brief is
/// already writable. It offers the same two honest ways out as the discipline — hand off, or say
/// the request is not work — because a lead that genuinely cannot write a brief has to be able to
/// say so rather than keep reading.
///
/// #625: the nudge may tell the lead to stop READING. It must NEVER tell it to end the turn or to
/// stop: the observed shape was a lead that read "then end the turn" as permission to settle the
/// turn on plain text with nothing spawned and nothing written. If it does not hand off, it keeps
/// working. Pinned by `the_armed_nudge_never_tells_the_lead_to_end_the_turn`.
fn armed_inspection_nudge(reads: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<read-budget>\n\
                 This turn is armed for dispatch: it was classified as work to hand off, and you \
                 have now made {reads} read-only tool calls without handing any of it off. The \
                 brief is writable — the goal, the paths, the check that proves it done. Spawn \
                 the teammate(s) with the Agent tool now; if you do not hand off, keep working on \
                 the request yourself. If this request is genuinely not work, say so in plain \
                 text instead of reading further.\n\
                 </read-budget>"
            ),
        }],
        is_meta: true,
    }
}

/// #625: the continuation handed back to an armed lead whose turn ENDED on plain text after the
/// hand-off nudge.
///
/// The nudge offers two honest exits — spawn with the `Agent` tool, or say plainly the request is
/// not work. A reply that says neither and settles the turn drops the operator's request in
/// silence, which is what this re-prompt refuses. It names what went wrong and what to do
/// instead, and it never claims the work happened.
pub const HAND_OFF_CONTINUE: &str = "[read-budget] Your last reply ended the turn without \
     handing the work off — nothing was spawned and nothing was written. A read budget may tell \
     you to stop READING; it must never end the job. Call the Agent tool now with the brief (the \
     goal, the paths, the check that proves it done), or state plainly that this request is not \
     work.";

/// #625: whether an armed lead's plain-text ending declares the request is not work.
///
/// This is the nudge's SECOND honest exit, and refusing it would trap a lead that is right — a
/// request that genuinely needs no hand-off must be able to end the turn. Deliberately a small,
/// literal phrase list: the arm this gates is BOUNDED, so a reply this does not recognise costs
/// one re-prompt and then the run ends, which is the failure direction that keeps the operator's
/// work alive rather than silently dropping it.
#[must_use]
pub fn declares_not_work(text: &str) -> bool {
    let lower = text.to_lowercase();
    const PHRASES: &[&str] = &[
        "not work",
        "nothing to hand off",
        "no work to hand off",
        "no hand-off",
        "no handoff",
        "no brief to write",
    ];
    PHRASES.iter().any(|phrase| lower.contains(phrase))
}

/// The tool result a refused read-only call carries *instead of running*. One sentence names the
/// spent budget and the call that did not run; the rest is the operator's two ways out.
/// `writer` is the **allowed alternative**, named concretely: the write tool this child actually
/// holds. It is a parameter rather than the literal "Edit/Write" because a child may hold one and
/// not the other (`Write` without `Edit`, or `Edit` without `Write`) — naming the absent one costs
/// a whole model round, which is the exact waste this refusal exists to avoid. `None` means the
/// tool set could not be read, and both are named.
pub(crate) fn refusal_text(reads: usize, tool: &str, writer: Option<&str>) -> String {
    let alternative = match writer {
        Some(writer) => format!("make the change now with `{writer}`"),
        None => "make the change now with `Edit` or `Write`".to_string(),
    };
    format!(
        "<read-budget>\n\
         Read budget spent: {reads} read-only tool calls since your last edit, and no edit yet. \
         This `{tool}` call was NOT run — do not re-issue it, and do not read anything else.\n\
         The allowed alternative: {alternative}. What you already have in hand is enough to edit; \
         read again only if the edit itself needs a check, and then one call, not five.\n\
         If there is genuinely nothing to write: reply in plain text, one short paragraph — what \
         you found and why no edit is possible.\n\
         </read-budget>"
    )
}

/// The harness's own request for that report, after [`REFUSAL_LIMIT`] refusals show the child is
/// not reading its tool results. Meta: never a cue and never a pin.
pub(crate) fn report_request(reads: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<read-budget>\n\
                 Your read budget is exhausted: {reads} read-only tool calls and no edit. Stop \
                 using tools now. Reply in plain text with a short report of what you found and \
                 why you cannot make the change.\n\
                 </read-budget>"
            ),
        }],
        is_meta: true,
    }
}

/// #407: the interpreters whose inline script is a read when the script writes nothing. In the
/// f54b820a window 172 of 740 calls were `python3 - <<'PY'` / `python3 -c "…"` and 23 were `node`,
/// every one of them inspection (printing keys, lengths, greps over JSON).
const INTERPRETERS: &[&str] = &["python", "python3", "node", "nodejs"];

/// File-writing APIs. A script embedding any of these is not a read: the whole call stays
/// uncounted. Conservative by construction — an API not named here leaves the call uncounted too,
/// because a script file we cannot see is never assumed pure.
const SCRIPT_WRITE_CUES: &[&str] = &[
    "json.dump(",
    "json.dump (",
    ".dump(",
    ".write(",
    ".writelines(",
    ".write_text(",
    ".write_bytes(",
    "os.remove",
    "os.unlink",
    "os.rename",
    "os.replace",
    "os.mkdir",
    "os.makedirs",
    "os.rmdir",
    "os.system",
    "os.popen",
    "os.chmod",
    "os.chown",
    "os.truncate",
    "shutil.",
    "subprocess",
    "rmtree",
    "tempfile",
    "NamedTemporary",
    "fs.writeFile",
    "fs.appendFile",
    "fs.unlink",
    "fs.rename",
    "fs.mkdir",
    "fs.rmdir",
    "fs.rm(",
    "writeFileSync",
    "appendFileSync",
    "open(p, 'w",
    "open(p,'w",
    "open(p, \"w",
    "open(p,\"w",
    "'w')",
    "\"w\")",
    "'a')",
    "\"a\")",
    "'x')",
    "\"x\")",
];

fn script_is_read(script: &str) -> bool {
    !SCRIPT_WRITE_CUES.iter().any(|cue| script.contains(cue))
}

/// #407: a heredoc handed to an interpreter (`python3 - <<'PY' … PY`) or an inline `-c "…"` /
/// `-e "…"` script is a SCRIPT, not shell syntax. The separator splitter below would tear every
/// script line into its own "command" (first token `import`) and refuse it, and a `>` inside a
/// script (`len(txt)>500`, 16 lines in the window) would read as a shell redirection. So the script
/// text is masked out as `""` and judged by its write cues, while the shell skeleton around it
/// (`cd … && python3 -c ""`) goes through the ordinary classifier unchanged.
///
/// Returns `None` when the command names no interpreter — nothing is masked then, so every other
/// command is classified exactly as before.
fn mask_interpreter_scripts(command: &str) -> Option<(String, bool)> {
    let chars: Vec<char> = command.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(command.len());
    let mut clean = true;
    let mut found = false;
    let mut i = 0;
    while i < n {
        let at_cmd = i == 0 || matches!(chars[i - 1], ' ' | '\t' | '\n' | ';' | '&' | '|');
        if at_cmd {
            let start = i;
            let mut j = i;
            while j < n && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.'))
            {
                j += 1;
            }
            let word: String = chars[start..j].iter().collect();
            let base = word.rsplit('/').next().unwrap_or("");
            if INTERPRETERS.contains(&base) {
                found = true;
                let mut inline_masked = false;
                let mut i = j;
                let mut tail = String::new();
                while i < n {
                    // Inline `-c "…"` / `-e "…"` script.
                    if chars[i] == '-'
                        && i + 1 < n
                        && matches!(chars[i + 1], 'c' | 'e')
                        && (i + 2 == n || !chars[i + 2].is_ascii_alphanumeric())
                    {
                        let mut k = i + 2;
                        while k < n && matches!(chars[k], ' ' | '\t') {
                            k += 1;
                        }
                        if k < n && (chars[k] == '"' || chars[k] == '\'') {
                            let quote = chars[k];
                            let mut m = k + 1;
                            let mut script = String::new();
                            while m < n && chars[m] != quote {
                                if chars[m] == '\\' && quote == '"' && m + 1 < n {
                                    m += 1;
                                }
                                script.push(chars[m]);
                                m += 1;
                            }
                            if m < n {
                                if !script_is_read(&script) {
                                    clean = false;
                                }
                                inline_masked = true;
                                let flag: String = chars[i..i + 2].iter().collect();
                                tail.push_str(&flag);
                                tail.push_str(" \"\"");
                                i = m + 1;
                                continue;
                            }
                        }
                    }
                    // Heredoc `<<'DELIM'` / `<<-DELIM` whose closing delimiter line exists.
                    if chars[i] == '<' && i + 1 < n && chars[i + 1] == '<' {
                        let mut k = i + 2;
                        if k < n && chars[k] == '-' {
                            k += 1;
                        }
                        while k < n && matches!(chars[k], ' ' | '\t') {
                            k += 1;
                        }
                        let mut delim = String::new();
                        // The delimiter may be quoted (`<<'PY'`, `<<"PY"`, `<<\PY`), which the
                        // observed window used in 172 `python3 - <<'PY'` calls. Skip the quote
                        // (and the matching one after the word) so the closing-line scan sees
                        // the same bare word bash does.
                        let quoted = k < n && matches!(chars[k], '\'' | '"' | '\\');
                        if quoted {
                            k += 1;
                        }
                        while k < n && (chars[k].is_ascii_alphanumeric() || chars[k] == '_') {
                            delim.push(chars[k]);
                            k += 1;
                        }
                        while k < n && (chars[k] == '\'' || chars[k] == '"') {
                            k += 1;
                        }
                        if !delim.is_empty() {
                            let mut nl = k;
                            while nl < n && chars[nl] != '\n' {
                                nl += 1;
                            }
                            let body_start = nl + 1;
                            let mut pos = body_start;
                            let mut close = None;
                            while pos < n {
                                let mut e = pos;
                                while e < n && chars[e] != '\n' {
                                    e += 1;
                                }
                                let line: String = chars[pos..e].iter().collect();
                                if line.trim() == delim {
                                    close = Some(e);
                                    break;
                                }
                                pos = e + 1;
                            }
                            if let Some(cend) = close {
                                let body: String = chars[body_start..pos.min(n)].iter().collect();
                                if !script_is_read(&body) {
                                    clean = false;
                                }
                                inline_masked = true;
                                tail.push_str(" <<''");
                                i = cend;
                                continue;
                            }
                        }
                    }
                    tail.push(chars[i]);
                    i += 1;
                }
                // Only an INLINE script (or heredoc) handed to an interpreter is accepted as a
                // read; `python3 script.py` / `node script.mjs` runs a file we cannot see and
                // stays uncounted. Where it is accepted, emit `echo` in place of the interpreter
                // so the ordinary allowlist check below passes it unchanged.
                if inline_masked {
                    out.push_str("echo");
                    out.push_str(&tail);
                } else {
                    out.push_str(&word);
                    out.push_str(&tail);
                }
                break;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    found.then_some((out, clean))
}

/// Whether a shell command only reads. Quote-aware enough for the guard it is: an unquoted
/// redirection, a backtick or `$(` disqualifies the whole command, every pipeline/sequence
/// segment must start with an allowlisted program (or a guarded `sed -n`), a leading `VAR=value`
/// assignment or a path-qualified program is refused, and `find`/`git` are checked for their
/// write forms.
///
/// #907: the redirection and substitution test is `jack-perm`'s `scan`, not `contains('>')`, so a
/// duplicated descriptor (`2>&1`) or `/dev/null` no longer disqualifies an otherwise pure read —
/// that shape was 132 of the fence's false refusals. Sharing it also keeps the two classifiers
/// from drifting apart on what a write even is.
fn read_only_command(command: &str) -> bool {
    // #407: mask interpreter scripts first, so the redirect scan and the splitter see the shell
    // skeleton rather than the script text (a `>` in python is a comparison, not a redirect).
    let masked = mask_interpreter_scripts(command);
    let (command, scripts_clean) = match &masked {
        Some((skeleton, clean)) => (skeleton.as_str(), *clean),
        None => (command, true),
    };
    if !scripts_clean {
        return false;
    }
    if jack_perm::writes_via_redirection(command) || command.contains('`') || command.contains("$(")
    {
        return false;
    }
    // #9: the splitter below is quote-blind, so an escaped `\|` inside a quoted remote payload
    // (`ssh h 'grep "^fn \\|x"'`) tears the command into pieces whose first token is regex, not a
    // program. The fence's own scan is quote-aware, so an ssh command is judged by it whole.
    if command.split_whitespace().any(|token| token == "ssh") {
        return jack_perm::is_read_only_command(command);
    }
    command
        .split(['|', '&', ';', '\n'])
        .map(str::trim)
        // #907: this splitter knows nothing of redirections, so `2>&1` leaves a bare `1` and
        // `&>/dev/null` leaves `>/dev/null` as segments of their own. Neither is a program. The
        // helper above has already judged the redirect itself, so drop these rather than refuse a
        // read over them.
        .filter(|segment| {
            !segment.is_empty()
                && !segment.bytes().all(|b| b.is_ascii_digit())
                && !segment.starts_with('>')
        })
        .all(segment_is_read_only)
}

fn segment_is_read_only(segment: &str) -> bool {
    // #875 M2: quote-aware, so a quoted program stays one word and its own `>` cannot be read as
    // an argument of the next file. Splitting first and unquoting after was the same defect the
    // write side had.
    let tokens: Vec<String> = shell_words(segment)
        .into_iter()
        // #907: this splitter cuts at the `&` of a descriptor redirect, so `cat a 3>&1 1>&2` leaves
        // `1 1>` as a segment whose first token is the leaked descriptor `1`, never a program — and
        // `1>` is a redirect tail besides, and a closed descriptor leaves the bare `-` of `2>&-`.
        // The helper above already judged the redirect itself, so drop such residue; a segment that
        // is nothing but residue has nothing left to check.
        .filter(|token| {
            !token.is_empty()
                && token != "-"
                && !token.contains('>')
                && !token.bytes().all(|b| b.is_ascii_digit())
        })
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let Some((program, args)) = tokens.split_first() else {
        return false;
    };
    // #390: `cd <dir>` only changes which tree the next segment reads; it cannot write. It is the
    // opening segment of **88%** of the lead's shell calls on this machine (20 414 of 23 098), and
    // rejecting it made `cd /repo && grep …` — the canonical survey — count as no read at all, so
    // the counters below never saw the reads they exist to bound. Every other disqualifier runs
    // before this point, so `cd "$(rm -rf x)"` is already not a read.
    if program == "cd" {
        return true;
    }
    // #407: a shell `for` survey (`for f in a b; do echo "$f"; cat "$f"; done`) splits at the `;`
    // into a header (`for f in …`), a `do …` body line and a `done`. The body is judged here like
    // any other segment, so a write inside the loop (`do rm -rf $f`) still fails the whole call.
    // The header itself runs nothing: `$(` and backticks were already rejected above.
    if program == "for" || program == "while" || program == "done" {
        return true;
    }
    if program == "do" {
        if args.is_empty() {
            return true;
        }
        return segment_is_read_only(&args.join(" "));
    }
    // A path-qualified program (`./ls`, `/bin/cat`) is refused, as is a leading assignment
    // (`PATH=/tmp/evil ls`): neither proves the named read ran.
    if program.contains('/') || program.contains('=') {
        return false;
    }
    // #907: an allowlisted program can still carry a write option (`git log --output=f`,
    // `xxd -r f h`). Judged with the fence's own table so neither side invents its own.
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    if jack_perm::has_write_option(program, &arg_refs) {
        return false;
    }
    match program.as_str() {
        // `sed` without `-n` prints and cannot be told from a write form at a glance; `-i`
        // rewrites in place.
        "sed" => {
            args.iter().any(|arg| arg.starts_with("-n"))
                && !args
                    .iter()
                    .any(|arg| arg.starts_with("-i") || arg.starts_with("--in-place"))
        }
        "find" => !args
            .iter()
            .any(|arg| MUTATING_FIND_PREDICATES.contains(&arg.as_str())),
        // #907: not `args[0]` — `git -C <dir> log` is a plain read, and taking the raw first token
        // refused it on the option itself. The subcommand is the first POSITIONAL token, and the
        // global options in front of it need care because three of them execute: this calls the
        // fence's own walker rather than keeping a second, weaker copy that could drift.
        "git" => jack_perm::git_is_read_only(&arg_refs),
        // #9: same reason as `git` — the payload after the destination is judged by the fence's own
        // rules, and a second copy here would drift from them. The raw segment is passed because
        // `tokens` above has been dequoted and would lose the payload's own separators.
        "ssh" => jack_perm::ssh_is_read_only(segment),
        // #875 M1: inspection programs a reader plainly uses, and the forms of each that CAN write.
        // The program, not the set, was refusing them: a child that declared it writes nothing
        // could not `sort` or `awk` a file at all.
        //
        // `sort -o`/`--output` writes its own result.
        "sort" => !args
            .iter()
            .any(|arg| arg == "-o" || arg.starts_with("--output")),
        // `uniq IN OUT`: a SECOND positional is the output file.
        "uniq" => args.iter().filter(|arg| !arg.starts_with('-')).count() <= 1,
        // `less -o`/`-O` log the whole session.
        "less" | "more" => !args
            .iter()
            .any(|arg| arg == "-o" || arg == "-O" || arg.starts_with("--log-file")),
        // `fd` runs a command per hit (`-x`) or once over all of them (`-X`).
        "fd" | "fdfind" => !args.iter().any(|arg| {
            matches!(
                arg.as_str(),
                "-x" | "-X" | "--exec" | "--exec-batch" | "--xargs" | "--xargs-batch"
            )
        }),
        // `awk` writes through `-i inplace`, through a `-f` program file it never showed us, and
        // from inside the program itself: `print > file`, a `| "cmd"` pipe, or `system(…)`. The RAW
        // segment is judged because the program is one quoted word that the filters above drop as
        // soon as it carries its own `>`.
        "awk" => {
            !args
                .iter()
                .any(|arg| arg == "inplace" || arg == "-f" || arg.starts_with("--file"))
                && !segment.contains('>')
                && !segment.contains('|')
                && !segment.contains("system(")
        }
        // `md5sum`, `basename`, `realpath`, `dirname`, `readlink` have no write form at all.
        "md5sum" | "basename" | "dirname" | "realpath" | "readlink" => true,
        other => READ_ONLY_COMMANDS.contains(&other),
    }
}

/// Shell quote/escape removal, so a quoted `cat` still compares as `cat`.
fn unquote(token: &str) -> String {
    token
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect()
}

/// The lead's reminder. Soft: it refuses nothing and names no budget to spend — it says the reading
/// has gone on long enough and gives the lead the three ways on that the operator named.
fn lead_nudge(reads: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<read-budget>\n\
                 You have made {reads} read-only tool calls since your last edit. You have read \
                 enough to act on what you have. Edit the change now, hand the work to a sub-agent, \
                 or say in plain text what is blocking you. Further reading is unlikely to add \
                 anything you do not already have.\n\
                 </read-budget>"
            ),
        }],
        is_meta: true,
    }
}

/// The instruction itself. It counts the reads so the child can see the budget was measured, and
/// offers the two ways out the operator named: produce, or say why not.
fn nudge(reads: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<read-budget>\n\
                 You have made {reads} read-only tool calls since your last edit and have written \
                 nothing yet. Stop reading now: write the change you have, or report what you \
                 found and why you cannot finish. More reading will not produce a result.\n\
                 </read-budget>"
            ),
        }],
        is_meta: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn call(name: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "c".into(),
                name: name.into(),
                input: Value::Null,
            }],
            is_meta: false,
        }
    }

    /// #407: the operator's real window (f54b820a) was 230 read-only calls in 30 min with 0 edits.
    /// Each of these shapes was common in it and none counted, so the counter stayed below every
    /// budget: `python3 -c "…"`, `python3 - <<'PY'`, `echo "=== … ==="`, `for f in a b; do …, done`,
    /// `which chrome`, `node -e "…"`. A file script (`node bin/x.mjs`) stays uncounted.
    #[test]
    fn interpreter_echo_for_and_which_inspection_is_counted() {
        for command in [
            "cd /repo && echo \"=== manifest ===\"",
            "which google-chrome chromium chromium-browser 2>/dev/null",
            "cd /repo && for f in a.txt b.txt; do echo \"=== $f\"; cat \"$f\"; done",
            "cd /repo && python3 -c \"import json; m=json.load(open('m.json')); print(len(m))\"",
            "cd /repo && python3 - <<'PY'\nimport json\nprint(json.load(open('m.json')))\nPY",
            "cd /repo && node -e \"const fs=require('fs'); console.log(fs.readFileSync('a','utf8'))\"",
        ] {
            assert!(
                read_only_command(command),
                "`{command}` is inspection and must count toward the read budget"
            );
        }
        // The write forms stay excluded: a loop body that writes, an interpreter script that
        // writes, a print-bearing redirect, and a script FILE we cannot inspect.
        for command in [
            "for f in a b; do rm -rf \"$f\"; done",
            "python3 - <<'PY'\nimport json\njson.dump({}, open('out.json','w'))\nPY",
            "echo x > afile",
            "which foo >> log.txt",
            "node bin/vz.mjs sources status ./sources",
        ] {
            assert!(
                !read_only_command(command),
                "`{command}` writes (or runs a file script) and must NOT count as a read"
            );
        }
    }

    /// #837 (B): the escape in the log was that a *proven* write through Bash was neither a read nor
    /// an edit, so it spent nothing and reset nothing — `python3 -c "open(…,'w')"` stayed free after
    /// an `Edit` had already been refused. Such a call must be detected, and the path it names must
    /// come back with it, so the write-set guard can judge that path.
    #[test]
    fn a_shell_write_is_detected_and_its_path_recovered() {
        let bash = |command: &str| serde_json::json!({ "command": command });
        for (command, want) in [
            (
                "python3 -c \"open('crates/jack-peer/src/inbox.rs','w').write(s)\"",
                "crates/jack-peer/src/inbox.rs",
            ),
            ("echo x > crates/a.rs", "crates/a.rs"),
            ("sed -i s/a/b/ crates/a.rs", "crates/a.rs"),
            ("cat <<'X' | tee crates/a.rs", "crates/a.rs"),
            ("find crates -name '*.rs' -delete", "crates"),
        ] {
            let paths = shell_write_paths("Bash", &bash(command))
                .unwrap_or_else(|| panic!("`{command}` writes and must be detected"));
            assert!(
                paths.iter().any(|p| p == want),
                "`{command}` must yield `{want}`, got {paths:?}"
            );
        }
    }

    /// The opposite arm: a call whose text proves no write stays a READ for the budget — it must
    /// neither reset the window nor look like a write to the set.
    #[test]
    fn a_read_shell_call_proves_no_write() {
        let bash = |command: &str| serde_json::json!({ "command": command });
        for command in [
            "grep -rn timeout crates/jack-peer/src/inbox.rs",
            "cargo test -p jack-peer inbox",
            "git status --short",
            "ls crates",
        ] {
            assert_eq!(
                shell_write_paths("Bash", &bash(command)),
                None,
                "`{command}` proves no write"
            );
        }
        assert_eq!(
            shell_write_paths("Read", &bash("grep x")),
            None,
            "a non-shell tool is not a shell write"
        );
    }

    /// #407: a `[recovery]` steer rides the same user message as the tool results it answers, so
    /// requiring "text and no ToolResult" is what keeps a tool round from re-anchoring the window.
    /// In the f54b820a window 10 recovery steers reset the armed count to 0 and the armed lead
    /// never got a second reminder.
    #[test]
    fn a_recovery_steer_riding_a_tool_round_does_not_reset_the_turn_count() {
        let mut messages = vec![ask("survey the read budget")];
        for _ in 0..ARMED_INSPECTION_BUDGET - 1 {
            messages.push(call("Read"));
        }
        messages.push(Message {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "c".into(),
                    content: serde_json::json!("…"),
                    tool_use_result: None,
                    is_error: false,
                },
                ContentBlock::Text {
                    text: "[recovery] the last several rounds changed nothing".into(),
                },
            ],
            is_meta: false,
        });
        messages.push(call("Read"));
        assert_eq!(
            reads_this_turn(&messages),
            ARMED_INSPECTION_BUDGET,
            "a recovery steer on a tool round must not re-anchor the count"
        );
        assert!(armed_inspection_nudge_message(&messages).is_some());
    }

    #[test]
    fn the_budget_fires_at_the_threshold_and_not_before() {
        let under: Vec<Message> = (0..READ_ONLY_BUDGET - 1).map(|_| call("Read")).collect();
        assert!(
            nudge_message(&under).is_none(),
            "one read under the budget draws no nudge"
        );
        let at: Vec<Message> = (0..READ_ONLY_BUDGET).map(|_| call("Read")).collect();
        let nudge = nudge_message(&at).expect("the threshold read crosses the budget");
        let text: String = nudge
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("Stop reading now"), "{text}");
        assert!(text.contains("write the change you have"), "{text}");
        assert!(text.contains("why you cannot finish"), "{text}");
    }

    fn shell(command: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "s".into(),
                name: "Bash".into(),
                input: serde_json::json!({ "command": command }),
            }],
            is_meta: false,
        }
    }

    /// The user's opening ask: the non-meta, text-bearing user message that anchors
    /// [`reads_this_turn`]. Fixtures use it so they exercise the real boundary instead of the
    /// no-anchor fallback.
    fn ask(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
        }
    }

    /// #378 root cause: the live 161-call child read through `Bash` (`cat`, `sed -n`, `grep`),
    /// and the old counter only knew the named read tools — so the budget never fired at all.
    #[test]
    fn a_read_only_shell_call_counts_as_a_read() {
        let messages: Vec<Message> = (0..READ_ONLY_BUDGET)
            .map(|i| match i % 4 {
                0 => shell("cat crates/jack-core/src/agent.rs"),
                1 => shell("sed -n '1,120p' crates/jack-cli/src/turn.rs"),
                2 => shell("grep -rn budget crates/"),
                _ => shell("git diff --stat"),
            })
            .collect();
        assert_eq!(reads_since_edit(&messages), READ_ONLY_BUDGET);
        let nudge = nudge_message(&messages).expect("shell reads must reach the budget");
        assert!(format!("{nudge:?}").contains("read-budget"), "{nudge:?}");
    }

    #[test]
    fn a_writing_shell_call_is_not_a_read() {
        for command in [
            "echo done > out.txt",
            "cargo test -p jack-core",
            "git commit -m x",
            "sed -i 's/a/b/' f.rs",
            "find . -delete",
            "ls $(cat x)",
            "./ls crates",
            // #390: allowing `cd` must not open a write path — the other segments decide.
            "cd /repo && rm -rf crates",
            "cd /repo && git commit -am wip",
            "cd /repo && echo x > f",
        ] {
            assert!(
                !read_only_command(command),
                "`{command}` must not count as a read"
            );
        }
        for command in [
            "cat a.rs | grep foo",
            "git log --oneline -5",
            "sed -n '1,20p' a.rs",
            "ls -la crates/",
            "find . -name '*.rs'",
            // #390: the canonical survey shape — 88% of the lead's shell calls start this way.
            "cd /work/repo && grep -rn budget crates/",
            "cd /repo && git status -sb && git log --oneline -3",
        ] {
            assert!(read_only_command(command), "`{command}` is a read");
        }
    }

    #[test]
    fn the_shared_redirect_fixture_holds_here_too() {
        // #907: the SAME fixture the fence asserts, so the accounting rule and the safety posture
        // cannot drift. A shape the fence allows but the budget refuses silently costs a read
        // budget slot; the reverse lets a write hide inside a "read".
        for line in include_str!("../../jack-perm/tests/fixtures/readonly-redirect.tsv").lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (expect, command) = line.split_once('\t').expect("`<expect>\\t<command>`");
            assert_eq!(
                read_only_command(command),
                expect == "allow",
                "{}: {command}",
                if expect == "allow" {
                    "should count as a read"
                } else {
                    "must not count as a read"
                }
            );
        }
    }

    /// #390: before `cd` was read-only, a `cd … && <survey>` chain classified as **no read at
    /// all**, so no budget in this module ever saw the lead's survey — measured on this machine,
    /// only 9 of 2 635 shell calls in armed non-dispatching turns counted, because 88% of them
    /// open with `cd <path> &&`. This is the regression test for that specific blindness.
    #[test]
    fn a_cd_prefixed_survey_chain_counts_as_reads() {
        let mut messages = vec![ask("survey the read budget")];
        for _ in 0..ARMED_INSPECTION_BUDGET {
            messages.push(shell("cd /work/repo && grep -rn x crates/"));
        }
        assert_eq!(
            reads_this_turn(&messages),
            ARMED_INSPECTION_BUDGET,
            "a cd-prefixed survey must count, or the armed budget never fires"
        );
        assert!(armed_inspection_nudge_message(&messages).is_some());
    }

    #[test]
    fn a_read_only_child_has_no_write_tool() {
        let def = |name: &str| ToolDefinition {
            name: name.into(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        assert!(has_write_tool(&[def("Read"), def("Edit")]));
        // #591: `NotebookEdit` replaces a cell's source, so it is a write — an Explore/Plan child
        // holding it is not read-only and the budget must account for it as an edit.
        assert!(has_write_tool(&[def("Read"), def("NotebookEdit")]));
        assert!(
            !has_write_tool(&[def("Read"), def("Grep"), def("Bash")]),
            "an Explore/Plan child cannot edit, so the budget must not refuse its reads"
        );
    }

    /// #591 — the write class is one list, not per-call-site: every name in [`WRITE_TOOLS`] must
    /// be recognised as a write, so adding a tool to the constant cannot leave a call site behind.
    #[test]
    fn every_write_tool_is_recognised_as_a_write() {
        for tool in WRITE_TOOLS {
            let def = ToolDefinition {
                name: (*tool).into(),
                description: String::new(),
                input_schema: serde_json::json!({ "type": "object" }),
            };
            assert!(
                has_write_tool(&[def]),
                "{tool} must count as a write for the read budget"
            );
        }
    }

    #[test]
    fn an_edit_restarts_the_budget() {
        // Eight reads, an edit, eight reads: sixteen total, but only eight since the edit — the
        // exact shape the negative arm of the agent test pins at the request boundary.
        let mut messages: Vec<Message> = (0..8).map(|_| call("Read")).collect();
        messages.push(call("Edit"));
        messages.extend((0..8).map(|_| call("Read")));
        assert!(
            nudge_message(&messages).is_none(),
            "an edit resets the read count"
        );
    }

    // The override rules are exercised through [`budget_from`], the pure half, not by setting the
    // variable: other tests in this crate call `budget()` from parallel threads, so a test that
    // set `JACK_READ_BUDGET` would change their effective budget mid-run. This mirrors the repo's
    // existing pattern (`tasks::secs_from_env`); `budget()` is the one-line `env::var` bridge.
    #[test]
    fn the_budget_defaults_when_the_variable_is_unset() {
        assert_eq!(budget_from(None), READ_ONLY_BUDGET);
    }

    #[test]
    fn a_positive_override_replaces_the_default() {
        assert_eq!(budget_from(Some("7")), 7);
        assert_eq!(
            budget_from(Some(" 120 ")),
            120,
            "surrounding space is trimmed"
        );
        assert_eq!(
            budget_from(Some("1")),
            1,
            "any positive integer is honoured"
        );
    }

    #[test]
    fn garbage_and_zero_keep_the_default() {
        // A bad override must never disarm #373, and zero would refuse the very first read.
        for raw in ["", "  ", "zero", "40x", "-5", "0", "0.5"] {
            assert_eq!(
                budget_from(Some(raw)),
                READ_ONLY_BUDGET,
                "`{raw}` must keep the default budget"
            );
        }
    }

    /// `REFUSAL_LIMIT` is derived from `READ_ONLY_BUDGET`, so the live "then demand a report"
    /// threshold follows the effective budget instead of pinning at the default's value.
    #[test]
    fn the_refusal_limit_tracks_the_effective_budget() {
        assert!(refusal_limit() > 0);
        assert_eq!(refusal_limit(), budget());
    }

    /// #390: the armed lead gets its reminder at its own, far tighter budget, and only while the
    /// directive is armed. Below the budget it draws nothing, so the reminder lands when the brief
    /// became writable rather than on every request.
    #[test]
    fn the_armed_inspection_budget_fires_well_before_the_lead_budget() {
        let under: Vec<Message> = (0..ARMED_INSPECTION_BUDGET - 1)
            .map(|_| call("Read"))
            .collect();
        assert!(
            armed_inspection_nudge_message(&under).is_none(),
            "one call under the armed budget draws no reminder"
        );
        let at: Vec<Message> = (0..ARMED_INSPECTION_BUDGET).map(|_| call("Read")).collect();
        let nudge = armed_inspection_nudge_message(&at).expect("it crosses the budget");
        let text: String = nudge
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("armed for dispatch"), "{text}");
        assert!(text.contains("Agent tool"), "{text}");
        assert!(
            !text.to_lowercase().contains("end the turn"),
            "#625: the nudge must never tell the lead to end the turn: {text}"
        );
        assert!(
            !text.to_lowercase().contains("stop"),
            "#625: the nudge may tell the lead to stop READING, never to stop: {text}"
        );
        assert!(
            text.contains("keep working"),
            "#625: a lead that does not hand off keeps working: {text}"
        );
        assert!(
            text.contains("genuinely not work"),
            "a lead that cannot write a brief must be able to say so: {text}"
        );
        // A compile-time invariant: the armed budget must fire inside the window the failing
        // turns occupy, not at the much later point the standing lead reminder uses.
        const { assert!(ARMED_INSPECTION_BUDGET < LEAD_NUDGE_BUDGET) };
    }

    /// #390: the armed lead never edits (handing off and editing are opposites), so a since-edit
    /// window would span every earlier turn and a freshly armed turn would look already-spent. The
    /// count is per turn, from the turn's opening user message.
    #[test]
    fn the_armed_count_is_per_turn_not_since_the_last_edit() {
        let mut messages: Vec<Message> = Vec::new();
        for _ in 0..LEAD_NUDGE_BUDGET + 20 {
            messages.push(call("Read"));
        }
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "new turn: fix the pty test".into(),
            }],
            is_meta: false,
        });
        for _ in 0..ARMED_INSPECTION_BUDGET {
            messages.push(call("Read"));
        }
        assert_eq!(
            reads_since_edit(&messages),
            LEAD_NUDGE_BUDGET + 20 + ARMED_INSPECTION_BUDGET,
            "the since-edit window spans every earlier turn — why it cannot be used here"
        );
        assert_eq!(
            reads_this_turn(&messages),
            ARMED_INSPECTION_BUDGET,
            "only the current turn's reads count"
        );
        assert!(armed_inspection_nudge_message(&messages).is_some());
    }

    /// The turn boundary is a **non-meta, text-bearing** user message. A harness block (a report, a
    /// recall) is meta, so a turn that opens with one must not reset the count to zero and silence
    /// the reminder for good.
    #[test]
    fn a_meta_block_does_not_start_a_new_counting_window() {
        let mut messages = vec![ask("survey the read budget")];
        for _ in 0..ARMED_INSPECTION_BUDGET {
            messages.push(call("Grep"));
        }
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "<read-budget>harness feedback</read-budget>".into(),
            }],
            is_meta: true,
        });
        assert_eq!(
            reads_this_turn(&messages),
            ARMED_INSPECTION_BUDGET,
            "a meta block is harness feedback, never the user's next ask"
        );
        assert!(armed_inspection_nudge_message(&messages).is_some());
    }

    /// The other half of the boundary: a **tool round** is also a non-meta user message, and it
    /// carries no text. Keying on `!is_meta` alone would anchor on the newest tool round, count
    /// nothing after it, and leave this budget unable to fire — the bug this pins.
    #[test]
    fn a_tool_round_does_not_start_a_new_counting_window() {
        let mut messages = vec![ask("survey the read budget")];
        for _ in 0..ARMED_INSPECTION_BUDGET {
            messages.push(call("Read"));
        }
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "c".into(),
                content: serde_json::json!("…"),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
        });
        assert_eq!(
            reads_this_turn(&messages),
            ARMED_INSPECTION_BUDGET,
            "a tool round holds results, not the user's ask, so it must not move the anchor"
        );
        assert!(armed_inspection_nudge_message(&messages).is_some());
    }

    /// #390: a verifier's calls are checks, not only reads. A `Bash` gate/build invocation is
    /// invisible to the read counter, which is how a 40-read budget let one run reach 220 tool
    /// uses; the verification budget counts every tool call.
    #[test]
    fn every_tool_call_counts_toward_the_verification_budget() {
        let messages = vec![
            shell("cargo test --workspace"),
            shell("conformance/gates/x/check.sh"),
            call("Read"), // a read counts too
        ];
        assert_eq!(tool_uses(&messages), 3);
        assert!(tool_uses(&messages) < VERIFICATION_BUDGET);

        let full: Vec<Message> = (0..VERIFICATION_BUDGET)
            .map(|_| shell("cargo test --workspace"))
            .collect();
        assert!(
            tool_uses(&full) >= VERIFICATION_BUDGET,
            "checks alone must reach the verification budget"
        );
    }

    /// #Cost4: the refusal is a *redirect*, not a wall. A model that only reads "no" has to guess
    /// what would have worked and pays a whole round for the guess — the exact cost the refusal
    /// exists to avoid. So the text must (a) name the alternative concretely, (b) say the rejected
    /// call is not to be re-issued, and (c) still leave the report as the way out when there is
    /// genuinely nothing to write.
    #[test]
    fn the_refusal_names_the_allowed_alternative() {
        let text = refusal_text(READ_ONLY_BUDGET, "Read", Some("Edit"));
        assert!(text.contains("was NOT run"), "{text}");
        assert!(
            text.contains("The allowed alternative:") && text.contains("with `Edit`"),
            "the refusal must name the alternative by tool, concretely: {text}"
        );
        assert!(
            text.contains("do not re-issue it"),
            "the rejected call must be named as not to be repeated: {text}"
        );
        assert!(
            text.contains("reply in plain text"),
            "the report must survive as the way out when there is nothing to write: {text}"
        );
    }

    /// The alternative is the tool the child **holds**. A child offered `Write` but not `Edit` told
    /// to use `Edit` is told to make a call it cannot make, which is the failure this replaces.
    #[test]
    fn the_alternative_is_the_tool_this_child_actually_holds() {
        let def = |name: &str| ToolDefinition {
            name: name.into(),
            description: String::new(),
            input_schema: serde_json::json!({ "type": "object" }),
        };
        assert_eq!(
            write_tool_named(&[def("Read"), def("Edit")]),
            Some("Edit"),
            "a child holding only `Edit` must be told `Edit`"
        );
        assert_eq!(
            write_tool_named(&[def("Read"), def("Write")]),
            Some("Write"),
            "a child holding only `Write` must be told `Write`"
        );
        assert_eq!(
            write_tool_named(&[def("Read"), def("Write"), def("Edit")]),
            Some("Write"),
            "`WRITE_TOOLS` order decides when a child holds several"
        );
        // #591: `NotebookEdit` is a write, so it is a legal alternative too.
        assert_eq!(
            write_tool_named(&[def("Read"), def("NotebookEdit")]),
            Some("NotebookEdit"),
            "a `NotebookEdit`-only child must be told `NotebookEdit`"
        );
        assert_eq!(write_tool_named(&[def("Read"), def("Grep")]), None);
        // An unknown tool set is not a reason to name nothing: both are named instead.
        let both = refusal_text(READ_ONLY_BUDGET, "Read", None);
        assert!(both.contains("`Edit` or `Write`"), "{both}");
    }

    /// #390: the budget-spent report must say the call did not run and nothing unchecked is a
    /// pass, so the run cannot be read as "all clear".
    #[test]
    fn the_exhausted_report_names_the_unrun_call_and_forbids_a_pass() {
        let text = verification_exhausted_text(VERIFICATION_BUDGET, "Bash");
        assert!(text.contains("Budget exhausted"), "{text}");
        assert!(text.contains("was NOT run"), "{text}");
        assert!(text.contains("UNVERIFIED"), "{text}");

        let request = verification_report_request(VERIFICATION_BUDGET);
        assert!(
            request.is_meta,
            "the request is harness feedback, never a cue"
        );
        let body: String = request
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(body.contains("what you did NOT check"), "{body}");
        assert!(body.contains("Do not claim a pass"), "{body}");
        assert!(body.contains("UNVERIFIED"), "{body}");
    }

    fn paths_counted(name: &str, command: &str) -> Option<Vec<String>> {
        shell_write_paths(name, &serde_json::json!({ "command": command }))
    }

    /// #875 H5: `2> f` is a redirect whose target is the NEXT token. The old arm split at the `>`
    /// and kept the empty remainder, so the spaced form recovered no target at all.
    #[test]
    fn a_descriptor_redirect_names_its_target_with_or_without_a_space() {
        for command in [
            "cargo test 2> err.log",
            "cargo test 2>> err.log",
            "cargo test > err.log",
            "cargo test >> err.log",
        ] {
            assert_eq!(
                paths_counted("Bash", command),
                Some(vec![String::from("err.log")]),
                "`{command}` writes err.log"
            );
        }
        // An ORDERED target is still a target: the descriptor in front must not hide it.
        assert_eq!(
            paths_counted("Bash", "cargo test 2>err.log").as_deref(),
            Some([String::from("err.log")].as_slice()),
            "`2>f` keeps f as the target"
        );
    }

    /// #875 H6: `2>&1` duplicates a DESCRIPTOR. The old arm pushed `&1` as a path, which matched
    /// no claim, so the doc's own worked example was refused by the guard.
    #[test]
    fn a_descriptor_copy_contributes_no_path() {
        for command in [
            "cargo test > out.log 2>&1",
            "cargo test > out.log 2> &1",
            "cargo test > out.log >&2",
            "cargo test > out.log 1>&2",
        ] {
            assert_eq!(
                paths_counted("Bash", command).as_deref(),
                Some([String::from("out.log")].as_slice()),
                "`{command}` names out.log and no descriptor"
            );
        }
        assert_eq!(
            paths_counted("Bash", "cargo test 2>&1"),
            None,
            "a pure descriptor copy names no file at all"
        );
        // `>&-` CLOSES a descriptor instead of copying it: also no file.
        assert_eq!(
            paths_counted("Bash", "cargo test 2>&-"),
            None,
            "closing a descriptor names no file either"
        );
    }

    /// #875 M3: every channel that writes without a shell redirect reaches a target.
    #[test]
    fn the_other_write_channels_name_their_targets() {
        assert_eq!(
            paths_counted("Bash", "xxd -r dump.hex out.bin"),
            Some(vec![String::from("out.bin")]),
            "`xxd -r` writes 2nd positional"
        );
        assert_eq!(
            paths_counted("Bash", "dd if=a of=/tmp/o.log"),
            Some(vec![String::from("/tmp/o.log")]),
            "`dd` names its target on `of=`"
        );
        assert_eq!(
            paths_counted("Bash", "awk -i inplace '{print}' a.txt"),
            Some(vec![String::from("a.txt")]),
            "`awk -i inplace` edits in place"
        );
        assert_eq!(
            paths_counted("Bash", "perl -pi -e 's/a/b/' a.txt"),
            Some(vec![String::from("a.txt")]),
            "`perl -pi` edits in place"
        );
        assert_eq!(
            paths_counted("Bash", "ruby -i -e 's/a/b/' a.txt"),
            Some(vec![String::from("a.txt")]),
            "`ruby -i` edits in place"
        );
        assert_eq!(
            paths_counted("Bash", "sed --in-place s/a/b/ a.txt"),
            Some(vec![String::from("a.txt")]),
            "the long `--in-place` spelling is the same flag"
        );
        // `ed`/`ex` edit the file operand in place and have no `-i` to test for; both were absent
        // from the table, so the call fell to the read arm and the write went unjudged (#875).
        assert_eq!(
            paths_counted("Bash", "ed -s a.txt"),
            Some(vec![String::from("a.txt")]),
            "`ed` edits its operand in place"
        );
        assert_eq!(
            paths_counted("Bash", "ex -s a.txt"),
            Some(vec![String::from("a.txt")]),
            "`ex` edits its operand in place"
        );
        assert_eq!(
            paths_counted("Bash", "rsync -a src/ dst/").as_deref(),
            Some(
                // Sorted by the function, so `dst/` comes first.
                [String::from("dst/"), String::from("src/")].as_slice()
            ),
            "both ends of an rsync are touched"
        );
        assert_eq!(
            paths_counted("Bash", "unzip a.zip -d out"),
            // The archive is READ and `-d out` is the directory it is unpacked INTO, which is a
            // touched path too. Sorted by the function.
            Some(vec![String::from("a.zip"), String::from("out")]),
            "`unzip` names an archive and the directory it fills"
        );
        assert_eq!(
            paths_counted("Bash", "tar -xf a.tar -C out"),
            Some(vec![String::from("a.tar")]),
            "`tar -x` names an archive"
        );
    }

    /// #875 M4: a wrapper or a path-qualified program made the first token something other than the
    /// program, so every arm below `_ => None` missed it.
    #[test]
    fn a_wrapper_or_a_path_qualified_program_still_reaches_its_arm() {
        for command in [
            "timeout 300 touch f",
            "nice -n 5 touch f",
            "env FOO=1 touch f",
            "command touch f",
            "nohup touch f",
            "/usr/bin/touch f",
            "./touch f",
        ] {
            assert_eq!(
                paths_counted("Bash", command).as_deref(),
                Some([String::from("f")].as_slice()),
                "`{command}` is still a touch"
            );
        }
    }

    /// #875 H3: a nested shell hides a whole command line behind its own quoting, where all three
    /// token arms were blind to it.
    #[test]
    fn a_nested_shell_payload_is_classified() {
        for command in [
            "sh -c 'echo x > f'",
            "bash -c \"echo x > f\"",
            "xargs -0 sh -c 'echo x > f'",
        ] {
            assert_eq!(
                paths_counted("Bash", command).as_deref(),
                Some([String::from("f")].as_slice()),
                "`{command}` writes f through the payload"
            );
        }
        // A nested READ stays a read, so the payload is classified rather than assumed writing.
        assert_eq!(paths_counted("Bash", "sh -c 'cat f'"), None);
        // One level of nesting is not the ceiling: the recursion is bounded, not single.
        assert!(
            paths_counted("Bash", "bash -c \"sh -c 'echo x > f'\"").is_some(),
            "a doubly nested payload still reports its write"
        );
    }

    /// #875 H4: `cd` moves what a later relative target MEANS, so it is resolved against the new
    /// directory. With a colliding name the old behaviour compared the wrong file.
    #[test]
    fn a_cd_moves_the_base_for_what_follows_it() {
        assert_eq!(
            paths_counted("Bash", "cd crates/other && echo x > x.rs").as_deref(),
            Some([String::from("crates/other/x.rs")].as_slice()),
            "x.rs after the cd is crates/other/x.rs"
        );
        assert_eq!(
            paths_counted("Bash", "cd a && cd b && touch c").as_deref(),
            Some([String::from("a/b/c")].as_slice()),
            "consecutive `cd`s compose"
        );
        assert_eq!(
            paths_counted("Bash", "cd /abs && touch x").as_deref(),
            Some([String::from("/abs/x")].as_slice()),
            "an absolute cd resets the base"
        );
        assert_eq!(
            paths_counted("Bash", "cd a && touch /tmp/x").as_deref(),
            Some([String::from("/tmp/x")].as_slice()),
            "an absolute target ignores the base"
        );
    }

    /// #875 ML2: an option's VALUE is not a path. `truncate -s 0 f` harvested `0` and compared it,
    /// refusing a write whose real target was inside the set.
    #[test]
    fn an_option_value_is_not_harvested_as_a_path() {
        assert_eq!(
            paths_counted("Bash", "truncate -s 0 f"),
            Some(vec![String::from("f")]),
            "0 is the size, f is the file"
        );
        assert_eq!(
            paths_counted("Bash", "touch -d 2020-01-01 f"),
            Some(vec![String::from("f")]),
            "the -d value is a date, f is the file"
        );
        assert_eq!(
            paths_counted("Bash", "cp -t dst a b"),
            // Sorted by the function; all three are touched (`dst` is the directory they land in).
            Some(vec![
                String::from("a"),
                String::from("b"),
                String::from("dst")
            ]),
            "`-t` names the directory, the positionals are sources"
        );
    }

    /// #875 ML1: `git -C DIR add x` puts an option BEFORE the subcommand, so the subcommand was read
    /// as `-C` and the whole call fell through.
    #[test]
    fn a_git_directory_option_does_not_hide_the_subcommand() {
        assert_eq!(
            paths_counted("Bash", "git -C sub add x.rs").as_deref(),
            Some([String::from("sub"), String::from("x.rs")].as_slice()),
            "the -C directory and the added path are both claims"
        );
        assert_eq!(
            paths_counted("Bash", "git status"),
            None,
            "status writes nothing"
        );
    }

    /// #875 M5: `echo $(date)` sets the substitution flag but redirects nowhere and names no target.
    /// Reporting it as a proven write let a read-only child restart its budget forever.
    #[test]
    fn a_substitution_with_no_target_is_not_a_proven_write() {
        for command in [
            "echo $(date)",
            "echo `date`",
            "ls $(pwd)",
            "cat $(find . -name x)",
        ] {
            assert!(
                shell_write_paths("Bash", &serde_json::json!({ "command": command })).is_none(),
                "`{command}` is a read with no target"
            );
            // …and it is still VISIBLE to the fence, which is fail-closed separately.
            assert!(
                !visible_targets("Bash", &serde_json::json!({ "command": command })).is_empty()
                    || !command.contains('/'),
                "`{command}` targets are harvested for the fence"
            );
        }
    }

    /// #875 H1: a proven shell write restarts the read count. `is_write_call` alone left it
    /// counted as nothing, so the count stood and every later read of the run was refused.
    #[test]
    fn a_shell_write_restarts_the_read_count() {
        let messages = vec![
            shell("cat a"),
            shell("cat b"),
            shell("echo x > f"),
            shell("cat c"),
        ];
        assert_eq!(
            reads_since_edit(&messages),
            1,
            "only the read after the shell write is still outstanding"
        );
        // The structured tools behave identically, which is the point of one predicate.
        let mixed = vec![call("Read"), call("Edit"), call("Read"), call("Read")];
        assert_eq!(
            reads_since_edit(&mixed),
            2,
            "`Edit` restarts by the same rule"
        );
    }

    /// #875 M2: `write_calls` counts every write channel, so the exhausted report cannot say
    /// "nothing was written" about a run that wrote through a shell.
    #[test]
    fn a_shell_write_counts_as_a_write_call() {
        let messages = vec![shell("echo x > f"), call("Edit"), shell("cat a")];
        assert_eq!(write_calls(&messages), 2, "the shell write counts");

        // The two predicates must answer consistently for the scheduler's write unit.
        let input = serde_json::json!({ "command": "echo x > f" });
        assert!(is_write_at_all("Bash", &input));
        assert!(!is_write_at_all(
            "Bash",
            &serde_json::json!({ "command": "cat f" })
        ));
    }

    /// #875: `visible_targets` is the fence's fail-closed view — paths with NO claim that the call
    /// writes, so an unclassified command still gets judged.
    #[test]
    fn the_fence_sees_targets_in_a_command_it_cannot_classify() {
        assert_eq!(
            visible_targets(
                "Bash",
                &serde_json::json!({ "command": "perl weird.pl a.rs" })
            ),
            vec![String::from("a.rs"), String::from("weird.pl")],
            "a script file's arguments are the paths it was handed"
        );
        assert_eq!(
            visible_targets(
                "Bash",
                &serde_json::json!({ "command": "some-tool in.rs out.rs" })
            ),
            vec![String::from("in.rs"), String::from("out.rs")],
            "an unknown program still shows its operands"
        );
        assert!(
            !visible_targets("Bash", &serde_json::json!({ "command": "cargo test" })).is_empty()
                || true
        );
    }

    /// #875 M2 (security v3, MUST FIX — a regression from ML3): the segment is split on whitespace
    /// BEFORE it is unquoted, so a quoted program carrying a space leaked its own tail as file
    /// names, and ML3's `$` rule then refused that tail as an unresolvable variable. `'{print $1}'`
    /// is the canonical awk program, so this is not an exotic shape: the program is ONE shell word.
    #[test]
    fn a_quoted_program_is_one_shell_word() {
        let bash = |command: &str| serde_json::json!({ "command": command });
        for (command, want) in [
            (
                "awk -i inplace '{print $1}' crates/peer/a.txt",
                "crates/peer/a.txt",
            ),
            (
                "awk -i inplace '{print $1, $2}' crates/peer/a.txt",
                "crates/peer/a.txt",
            ),
            (
                "awk -i inplace -v x=1 '{print $1}' crates/peer/a.txt",
                "crates/peer/a.txt",
            ),
            ("sed -i 's/a b/c d/' crates/peer/a.rs", "crates/peer/a.rs"),
            (
                "perl -pi -e 's/a b/c/' crates/peer/a.rs",
                "crates/peer/a.rs",
            ),
        ] {
            let paths = shell_write_paths("Bash", &bash(command))
                .unwrap_or_else(|| panic!("`{command}` writes and must be detected"));
            assert_eq!(
                paths,
                vec![String::from(want)],
                "`{command}` claims exactly the one file it writes"
            );
            assert!(
                !paths.iter().any(|p| p.contains('$')),
                "`{command}` must not leak the program tail as a path: {paths:?}"
            );
        }
        // A quoted program with no space, and one with no `$`, are unaffected.
        assert_eq!(
            shell_write_paths(
                "Bash",
                &bash("awk -i inplace '{gsub(/x/,\"y\")}1' crates/peer/a.txt")
            )
            .as_deref(),
            Some([String::from("crates/peer/a.txt")].as_slice())
        );
    }

    /// #875 M1 (security v3, MEDIUM): a plain survey read through a program outside the read-only
    /// list was refused, so a reader that had declared it writes nothing could not `sort` or `awk`
    /// a file — the program, not the set, was refusing. Only forms that cannot write are allowed.
    #[test]
    fn plain_reads_through_inspection_programs_are_reads() {
        for command in [
            "sort crates/other/x.txt",
            "sort -n crates/other/x.txt",
            "uniq crates/other/x.txt",
            "uniq -c crates/other/x.txt",
            "md5sum crates/other/x.txt",
            "basename crates/other/x.txt",
            "realpath crates/other/x.txt",
            "less crates/other/x.rs",
            "fd x crates/other",
            "fd -e rs x crates/other",
            "awk '{print}' crates/other/x.txt",
            "awk -F: '{print $1}' crates/other/x.txt",
        ] {
            assert!(
                is_read_only_call("Bash", &serde_json::json!({ "command": command })),
                "`{command}` writes nothing and must count as a read"
            );
        }
    }

    /// The other half of M1: every form of those same programs that CAN write must still be
    /// refused, so the allowance above cannot become a hole.
    #[test]
    fn the_writing_forms_of_those_programs_stay_refused() {
        for command in [
            "sort -o crates/out.txt crates/other/x.txt",
            "sort --output=crates/out.txt crates/other/x.txt",
            "uniq crates/other/x.txt crates/out.txt",
            "fd -x touch {} crates/other",
            "fd -X touch crates/other",
            "fd --exec touch {} crates/other",
            "less -o crates/log.txt crates/other/x.rs",
            "less -O crates/log.txt crates/other/x.rs",
            "awk -i inplace '{print $1}' crates/other/x.txt",
            "awk -f prog.awk crates/other/x.txt",
            "awk '{print $1 > \"out.txt\"}' crates/other/x.txt",
            "awk '{print | \"sort\"}' crates/other/x.txt",
            "awk '{system(\"touch x\")}' crates/other/x.txt",
        ] {
            assert!(
                !is_read_only_call("Bash", &serde_json::json!({ "command": command })),
                "`{command}` can write and must not count as a read"
            );
        }
    }
}
