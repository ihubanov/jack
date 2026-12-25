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
            if is_write_call(name) {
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
        .filter(|block| matches!(block, ContentBlock::ToolUse { name, .. } if is_write_call(name)))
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
        // read over them. The descriptor test is `jack-perm`'s, so a closed descriptor's residue
        // (`2>&-x` leaves `-x`) is dropped by the same shape rule that allowed it (#877).
        .filter(|segment| {
            !segment.is_empty()
                && !segment.starts_with('>')
                && !jack_perm::is_descriptor_word(segment)
        })
        .all(segment_is_read_only)
}

fn segment_is_read_only(segment: &str) -> bool {
    let tokens: Vec<String> = segment
        .split_whitespace()
        .map(unquote)
        // #907: this splitter cuts at the `&` of a descriptor redirect, so `cat a 3>&1 1>&2` leaves
        // `1 1>` as a segment whose first token is the leaked descriptor `1`, never a program — and
        // `1>` is a redirect tail besides, and a closed descriptor leaves the bare `-` of `2>&-`.
        // The helper above already judged the redirect itself, so drop such residue; a segment that
        // is nothing but residue has nothing left to check. The descriptor shape is `jack-perm`'s,
        // so a close's residue (`2>&-x` leaves `-x`) is dropped by the same rule that allowed it —
        // but only in FIRST position, where residue lands, since a later `-la` is a real flag.
        .enumerate()
        .filter(|(i, token)| {
            !token.is_empty()
                && !token.contains('>')
                && !(token.bytes().all(|b| b.is_ascii_digit())
                    || (*i == 0 && jack_perm::is_descriptor_word(token)))
        })
        .map(|(_, token)| token)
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
}
