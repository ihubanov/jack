# Defining "complete": the user-facing gap list (issue #134)

Operator, 2026-10-12: *"We want a working solution... not some demo... Need complete claude-local
functionality."* This doc is the missing definition of "complete". It turns three measurements —
deliberate stubs, declared-pending conformance cases, and one known-absent subsystem — into
**user-facing capability statements**: what a *person* cannot do, not which function returns
`None`. Each gap is classified, and the gaps whose fix depends on the plan §2 ruling are flagged.

This is a **judgement on a set**, not a proof of completeness — see [Non-coverage](#non-coverage).

## The three measurements (re-runnable)

Every count below is produced by the command shown, on this branch's head. Re-run them and you get
the same set.

### 1. Deliberate stubs — **50 sites**

```sh
grep -rnE 'not observed|not implemented|not reproduced|unobserved|not wired|\bHeld\b|not modelled|not modeled' \
  --include=*.rs crates | grep -v '/tests/'
```

Yields **50** matches across 30 files. (Two of the 50 are `#[cfg(test)]` function names that carry
the vocabulary — `jack-tui/src/keymap.rs:127`, `permission_dialog.rs:332` — a grep cannot exclude
in-file test modules; they are marked *test* below and are not gaps themselves.) This grep is a
reconstruction of the supervisor's "50 sites"; it reproduces the stated count exactly.

### 2. Pending conformance cases — **15 of 40**

The runner is authoritative — a manifest may declare several named cases:

```sh
python3 - <<'PY'
import json,glob
tot=pend=0; pl=[]
for f in glob.glob('conformance/**/*.meta.json',recursive=True):
    d=json.load(open(f))
    if d.get('kind')=='cli-cases':
        for n,e in (d.get('cases') or {}).items():
            tot+=1
            if e.get('status')!='active': pend+=1; pl.append(f"{d['name']}:{n}")
    else:
        tot+=1
        if d.get('status')!='active': pend+=1; pl.append(d['name'])
print(f"{tot} cases, {pend} pending"); print(*pl, sep="\n  ")
PY
```

Yields **40 cases, 15 pending**. (`conformance/runner.py --list` lists only the 30 *manifests* — the
`cli-cases` manifests hold the extra 10 cases; that is why a naive `find … -name '*.meta.json'`
miscounts.) The 15 pending: `stream-json`, `stream-json-requires-verbose`,
`stream-json-session-hooks`, `session-resume:resume-malformed-id`,
`session-resume:session-id-already-in-use`, `tools-agents`, `cli-exit-codes:{version-long,
version-short-v, version-short-V, help-long, help-short, unknown-subcommand}`, `cli-help`,
`cli-subcommands-help`, `cli-version`.

### 3. No slash-command dispatch — **0 implementations**

```sh
grep -rn 'slash_commands' --include=*.rs crates | grep -v '/tests/'
```

Three hits, all in `crates/jack-tui/src/stream_json.rs`: the field (`:64`), its initialisation to
`Vec::new()` (`:104`), and a JSON key emit (`:325`). **Nothing ever fills it and nothing consults
it.** There is no dispatch table anywhere in the tree. Typing `/quit` (or `/help`, `/clear`, …)
reaches the model as ordinary prompt text.

## Classification

Class: **(a) genuinely unobserved** — needs an observation run against the reference;
**(b) observed but unimplemented** — the reference captures exist, Jack does not reproduce them;
**(c) deliberate design** — a decision we are keeping.

**§2** marks a gap whose *fix* depends on the operator's proposed inversion of plan §2 for
user-facing behaviour. Under §2-as-written (reproduce only observed behaviour) these are correctly
"held"; under the inversion (a user cannot do the thing ⇒ defect, observed or not) they become
work. **Do not act on the §2 column until the operator rules.**

### The 50 stub sites → capability statements

| file:line | what a person cannot do | class | §2 |
|---|---|---|---|
| `jack-tui/src/keymap.rs:17,39,41,77,124` | **quit or interrupt the TUI** — `Ctrl-C` and `Ctrl-Q` map to `None`; the quit/interrupt key is not bound | a | ✓ |
| `jack-tui/src/keymap.rs:127` | *(test fn)* — `unobserved_bindings_are_held_not_invented` | a | — |
| `jack-cli/src/interactive.rs:314` | a global **read/history key** did not exist | a | ✓ |
| `jack-tui/src/tui.rs:12` | **permission dialogs, the model picker, and the exact diff/status presentation** are not reproduced | a | ✓ |
| `jack-tui/src/permission_dialog.rs:120` | a **generic permission question for an unobserved tool** omits the *allow-always* option | a | ✓ |
| `jack-tui/src/permission_dialog.rs:332` | *(test fn)* — `allow_always_is_absent_for_an_unobserved_tool` | a | — |
| `jack-core/src/team.rs:286,431` | **broadcast a message to a peer team** — `"broadcast is not implemented"`; broadcasts are not handled | a | ✓ |
| `jack-core/src/agents.rs:330` | **run a subagent with reference semantics** — the seam is foreground-only, semantics unobserved | a | ✓ |
| `jack-peer/src/registry.rs:13,111` | **list peers in the reference's order** — ordering is Jack's (name, then pid) | a | — |
| `jack-peer/src/lib.rs:23` | **cross-provider peer exports** (`official` export-log path) | a | — |
| `jack-peer/src/frame.rs:20` | *(design)* a peer frame with an **unobserved status** is tolerated rather than rejected | c | — |
| `jack-cli/src/peer.rs:1` | **held-session peer bootstrap** (socket inbox + registry publish) is a Jack construction | a | — |
| `jack-cli/src/sage.rs:20,104,128` | **SAGE recall/record on the offline path** — the prefetch *query rule* is unobserved; unwired tools return `BROKEN` | a | ✓ |
| `jack-cli/src/main.rs:99,456` | **recall without a live node** — the node RPC is unobserved; recall is *broken* (not empty) | a | ✓ |
| `jack-beast/src/hooks.rs:76,135,181,185,196` | **session-start memory prefetch and the Stop reflection/curator pass** — the prefetch query, reflection logic, and non-Start/Stop events are unobserved (unknown events → `None`) | a | ✓ |
| `jack-beast/src/wire.rs:32,74` | **a recall record's confidence** — the reference tool has no confidence field; not observed | a | ✓ |
| `jack-beast/src/lib.rs:31` | **federation** — banner-described / schema-only, not observed | a | ✓ |
| `jack-beast/src/http.rs:11`, `client.rs:8` | *(design/seam)* the node call is a transport seam; framing not observed | c/a | — |
| `jack-beast/src/response.rs:214` | *(design)* **confidence** is deliberately not modeled | c | — |
| `jack-config/src/lib.rs:13` | *(design)* **config-dir read-through** (`.jack` → `.claude-local` → `.claude`) is Jack's own | c | — |
| `jack-config/src/lib.rs:129` | **settings precedence / merge** — held as uninterpreted JSON, **no merge or precedence applied** | a | ✓ |
| `jack-mcp/src/lib.rs:54` | *(design)* MCP **client-info branding** is Jack's, not `claude-code` | c | — |
| `jack-mcp/src/transports.rs:8` | *(design)* **remote MCP transports** are standard-based, not observed | c | — |
| `jack-hooks/src/lib.rs:33` | *(design)* hooks **fail-open** — plan §5, not observed | c | — |
| `jack-tools/src/webfetch.rs:137` | **get a WebFetch summary** — the prompt→result summarisation step is not reproduced; `result` is the raw body | b | — |
| `jack-tools/src/read.rs:14,87` | **read a PDF's text** — text **extraction** is not reproduced (spec §3 open question); also offset/limit elision | b/a | ✓ |
| `jack-sandbox/src/egress.rs:16,119` | **the exact denylist match rule**, and whether the **override lifts the refusal** | a | — |
| `jack-provider/src/egress.rs:20` | *(same)* the override's actual effect is not reproduced | a | — |
| `jack-provider/src/wire.rs:304,481` | **thinking content is not surfaced** — `thinking_delta`/`signature_delta` are not modeled | c | — |
| `jack-herdr/src/lib.rs:31`, `server.rs:17` | **stream a pane to an external client** — the reference *producer* was not reproduced (no stream socket observed) | a | ✓ |
| `jack-cli/src/turn.rs:124` | *(design)* held framing is only reached via `--output-format stream-json` | c | — |

### The 15 pending conformance cases → capability statements

| case | what a person cannot do | class | §2 |
|---|---|---|---|
| `stream-json`, `stream-json-requires-verbose`, `stream-json-session-hooks` | **consume Jack headlessly in the reference's `--output-format stream-json` vocabulary** — Jack emits its own `UiEvent` shapes (`turn_started`, `assistant_text_delta`, …) instead of `system`/`assistant`/`result` | b | — |
| `cli-version`, `cli-exit-codes:version-long/short-v/short-V` | **parse `jack --version`** the way a tool parses `claude --version` — Jack prints `jack <ver>`, not `claude <ver> <name>` | c | — |
| `cli-help`, `cli-subcommands-help`, `cli-exit-codes:help-long/short/unknown-subcommand` | **parse the help text / exit codes** for parity tooling — `Usage: jack` vs `Usage: claude` | c | — |
| `session-resume:resume-malformed-id`, `session-resume:session-id-already-in-use` | **resume edge cases** (a malformed id, an id already in use) do not match the reference's behaviour | a | ✓ |
| `tools-agents` | **the model-facing agents/tools surface** is not pinned to the reference's | a | ✓ |

The class-**(c)** CLI cases are pending by design: the divergence *is* the branding decision. They
are listed because they block byte-parity tooling, not because Jack is broken.

### The known-absent subsystem

| gap | what a person cannot do | class | §2 |
|---|---|---|---|
| no slash-command dispatch (`stream_json.rs:104`) | **type any slash command** — `/quit`, `/help`, `/clear`, `/model`, … reach the model as text; there is no local dispatch, so none of them *do* anything | a | ✓ |

## What stands between here and a person using Jack — ranked

Ranked by how soon a real user hits it, not by implementation cost.

1. **You cannot leave.** `Ctrl-C` and `Ctrl-Q` are unbound in the TUI (`keymap.rs`). A person who
   starts Jack cannot exit or interrupt it cleanly. *(a, §2)* — this is the single most
   "unusable" gap.
2. **No slash commands exist.** `/quit`, `/help`, `/clear`, `/model` are plain text to the model.
   The reference's primary control surface is absent. *(a, §2)*
3. **`--output-format stream-json` is not the reference vocabulary.** Every script, hook, or pane
   consumer that expects `system`/`assistant`/`result` gets Jack's internal shapes. *(b)*
4. **CLI help/version/exit-code text diverges.** Any tool that parses `claude --help` breaks. *(c,
   by design — item for the operator, not a defect)*
5. **WebFetch hands you the whole page**, not a summary. *(b)*
6. **Read cannot extract a PDF's text.** *(a/b, §2)*
7. **Memory features (SAGE recall/record, session-start prefetch, Stop reflection)** are partial
   and unobserved. *(a, §2)*
8. **Peer/team messaging**: broadcast unimplemented, ordering unobserved. *(a, §2)*
9. **No external pane streaming** (herdr producer not reproduced). *(a, §2)*
10. **Remote MCP** is standard-based, not observed. *(c)*
11. **Permission UX is incomplete** (picker, diff view, allow-always for unobserved tools). *(a/c,
    §2)*
12. **Subagent semantics and the model-facing agents surface** are unobserved. *(a, §2)*
13. **Thinking content is not surfaced.** *(c)*
14. **Egress override effect unexercised** (security surface). *(a)*
15. **Settings precedence/merge** is not applied. *(a, §2)*

**The three that make "a demo, not a tool" true** are #1, #2, #3: you cannot quit, you cannot
command, and nothing that scripts Jack gets the shape it expects.

## The rule change this needs — the operator's call

Plan §2 ("reproduce only observed reference behaviour") is correct for **wire fidelity** — it is
what keeps Jack clean-room and why the conformance suite means anything. It is *also* what produced
a program you cannot type into: the twelve gaps marked **§2 ✓** above are behaviours a user needs
that were never observed, so §2-currently-written says "hold them". The proposal under operator
review: for **user-facing** behaviour, invert it — if a user cannot do the thing, it is a defect
whether or not the reference was observed doing it.

**This doc does not amend plan §2, and #134 does not either.** It flags, per row, which gaps move
from "held" to "work" if the operator inverts §2 for user-facing behaviour. The wire-facing gaps
(#3, and everything in the conformance suite) are **not** affected either way — they stay governed
by observation.

## Non-coverage

A list of known gaps is not a list of all gaps. It covers what the three greps reach: deliberate
stubs, declared-pending cases, and one known-absent subsystem. Behaviour nobody has thought to look
for is not in it.
