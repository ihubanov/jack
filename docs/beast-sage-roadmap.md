# Extension roadmap — beast / beast-sage (issue #138)

**Area:** `area::beast` · **Issue:** #138 · **Status:** roadmap (a plan, not an implementation)
**Authority:** operator ruling 2026-10-12 — *beast/beast-sage is **CORE*** (`docs/operator-decisions.md`,
commit `758b236`; closes the open question at `JACK_REWRITE_PLAN.md:375`).
**Companion:** `docs/definition-of-complete.md` (#134) — the *user-facing* gap list this roadmap
cross-references rather than duplicates.

This is the one area of Jack with **no reference to reimplement**. It is original work built over
Claude Code, so plan §2 ("reproduce only *observed* reference behaviour") does **not** constrain it:
there is nothing to observe, and "we did not observe it" is not available as a reason to leave any
part of it unimplemented. Every beast/SAGE gap below is therefore **unblocked by the ruling**; the
rest of #134's gaps still wait on the operator's separate §2 decision for user-facing behaviour.

---

## What exists today (the ground truth this roadmap ranks against)

`jack-beast` is the SAGE **client** seam (1,983 lines, M7 closed 12/12). It reproduces the *observed*
client contract (`docs/spec/beast/sage-client.md`): recall, record staging, fitness, curator fetch,
and the hook lifecycle — plus the one wire that was actually captured, the **recall** RPC
(`crates/jack-beast/src/wire.rs`, `HttpSageTransport`, #108). What is *not* there is the behaviour a
person would experience: a session that starts warm, memory injected into a turn, a fact that commits,
a board that reconciles itself. This roadmap is about closing that loop.

### How this gap list was derived (re-run it — you get the same set)

```sh
# The beast/SAGE stub-vocabulary sites (comments that name an OPEN / not-observed behaviour):
grep -rnE 'not observed|not implemented|not reproduced|unobserved|not wired|\bHeld\b|not modelled|not modeled|\bOPEN\b' \
  --include='*.rs' crates/jack-beast crates/jack-cli/src/sage.rs | grep -v '/tests/'
# -> 35 sites across 8 files, by file:
#      hooks.rs 10 · response.rs 7 · client.rs 6 · request.rs 4
#      wire.rs 3 · jack-cli/src/sage.rs 3 · http.rs 1 · lib.rs 1

# The hook dispatch is implemented but has NO caller in the CLI/core (the #116 zero-coverage):
grep -rn 'session_start\|\.curate(\|\.dispatch(' --include='*.rs' crates/jack-cli crates/jack-core
# -> NO OUTPUT (exit 1). The entry points are reached only inside jack-beast itself
#    (session_start <- hooks.rs:198 dispatch; curate <- hooks.rs:169 stop). No jack-cli/jack-core caller.

# The declared zero-coverage, verbatim, in the M7 gate:
grep -n 'SessionStart' conformance/gates/m7-crown-jewels/gate.py   # -> :238 (non-coverage list)
```

The line references below are against this branch's head; the first grep is the reproducible source
of the "OPEN / not observed" set, and the second is the reproducible proof that the hook wiring is
**implemented but uncalled** (it returns nothing, which is the point — not "some call sites").

> **Two honesty calls (recorded, not papered over).**
> 1. The issue lists `client.rs:8` as "the node call is left as a `SageTransport` seam rather than a
>    decided behaviour." That is **now only half true**: the *recall* wire is decided and implemented
>    (`wire.rs`, #108) — the seam is no longer undecided for recall. It **remains** undecided for
>    `sage_reflect` / `sage_turn` / `sage_backlog` / `sage_task`, which still ride the seam with no
>    wire. This roadmap treats the *residual* seam as the gap (R3/R4).
> 2. The line numbers in the issue are approximate (`hooks.rs:76,135,185,196`); the current head has
>    the same sites at `:76, :134/:135, :184/:185, :196`. Cited as they are on head, not as quoted.

---

## The ranked roadmap

Ranked by **how soon the absence is felt and how much it unblocks** — a working memory loop first,
fidelity next, the banner-only feature bundle last. Each item states the **user-facing capability**
(what a person can then do), **today**, **cost**, and **depends on**. Every item here was previously
*held by §2*; under the ruling, none are held.

### Tier A — close the memory loop (the point of the crown jewel)

#### R1. A session starts **warm** — `SessionStart` memory prefetch
- **Capability:** opening a session, relevant committed memory is already loaded and injected; the
  session does not start cold every time.
- **Today:** `BeastSage::session_start` renders the observed header and is **implemented but has no
  caller**; the prefetch **query** is marked OPEN and every caller must supply one
  (`hooks.rs:76`, `:184/:185`, `:196`). The M7 gate declares this **ZERO coverage** (#116).
- **Cost:** decide the **query-selection rule** (now a design question, not a blocked one); add the
  `SessionStart` dispatch wiring in `jack-cli`/`jack-core`; register the hook.
- **Depends on:** a `SessionStart` event source (`jack-hooks`, exists); the query rule (R1 is its own
  decision).
- **#134:** its row `jack-beast/src/hooks.rs:76,135,181,185,196` and the top-level ranking item 7
  ("memory features are partial and unobserved"); the M7 non-coverage entry `#116`.

#### R2. Memory is injected **mid-turn** — `UserPromptSubmit` recall
- **Capability:** while working, a prompt brings back related memory into context (or nothing, if the
  store is cold) without the user asking.
- **Today:** `dispatch` handles `USER_PROMPT_SUBMIT` and renders `None` for a cold store
  (`hooks.rs:200–209`), but has **no caller**. (A recall *is* reachable today through the hidden
  `jack --sage-recall` surface, `jack-cli/src/sage.rs:248` calling `mid_turn_recall` directly — but
  that is not memory injected into a turn, and it is not a model-facing path.)
- **Cost:** wire the dispatch into the live turn; keep the empty-vs-broken contract (already in the
  types).
- **Depends on:** R1's caller wiring (same hook bus); the recall wire (landed, #108).
- **#134:** `jack-cli/src/sage.rs:20,104,128`; `jack-beast/src/hooks.rs` rows.

#### R3. A turn's **reflection + board reconcile** happen at `Stop`
- **Capability:** finishing a task, Jack records a two-sided fitness reflection (what worked / what
  did not) and reconciles its own kanban — without the user doing it.
- **Today:** `BeastSage::stop` submits `sage_reflect` then a curator fetch; the `Stop` dispatch exists
  (`hooks.rs:156–174`, `:210–221`) but is uncalled. The `dos`/`donts` **types** and the `sage_reflect`
  **response shape** are OPEN (`request.rs:135`, `hooks.rs:36`).
- **Cost:** decide `dos`/`donts` shape and the reflect response; decide a wire for `sage_reflect`
  (the residual `client.rs:8` seam); wire the `Stop` caller.
- **Depends on:** R4's residual-wire decision for the non-recall tools; the curator decision logic (R7).
- **#134:** `jack-beast/src/hooks.rs:76,135,181,185,196`.

#### R4. A recorded fact **actually commits** and is recallable next session
- **Capability:** `remember_fact` today *stages*; the user expects the fact to persist and come back.
- **Today:** only the **staging** shape is observed/implemented (`response.rs:211–238`); the
  **commit trigger** ("what the turn verifying means") is OPEN (`hooks.rs:14`) and the **committed
  response** is deliberately unmodeled (`response.rs:213`). The commit confidence is a **held choice**
  of `0.8` (`wire.rs:74`).
- **Cost:** decide the commit trigger; obtain the committed response (a **safe** observation, or a
  design decision under the ruling); replace the held `0.8` with a grounded confidence model.
- **Depends on:** R3 (reflect is the "verified turn" signal in the observed contract).
- **#134:** `jack-beast/src/response.rs` row (`:214`); `wire.rs:32,74`.

> **Naming note.** The residual `SageTransport` seam (`client.rs:8`) is decided **only** for recall
> (#108). R3/R4 are where the remaining wire decisions for `reflect`/`turn`/`backlog`/`task` are
> actually forced; it is not a separate item because a seam with no consumer decided is not a
> capability.

### Tier B — fidelity of the recall result

#### R5. Recall results are **ranked and labelled** the way the store means them
- **Capability:** the memories handed back are in the node's intended order, and the "why" of a
  filtered result is honest rather than synthesised.
- **Today:** rank is **array position only** — the ordering rule is unobserved (`wire.rs:36`); the
  `recall_mode` enum, the exact `filter_note` wording, and the full `status`/`source_kind`
  enumerations are OPEN and **synthesised client-side** (`response.rs:17`, `:76`, `:241`;
  `wire.rs:322`).
- **Cost:** decide (or safely observe) the ordering rule and the enum vocabularies; replace the
  synthesised note with the node's own where it exists.
- **Depends on:** nothing structural — a fidelity pass over the landed recall wire.
- **#134:** `jack-beast/src/wire.rs:32,74`.

#### R6. Recall reaches **across nodes** — federation
- **Capability:** a query can pull memories from connected SAGEs, not just the local one.
- **Today:** `scope`/`federated`/`federate_chains` are typed (`request.rs:66–73`) but **not sent**;
  federation is banner-described/schema-only, not observed (`lib.rs:31`; `wire.rs:34`).
- **Cost:** exercise or decide the federated wire; it is a multi-node behaviour with no capture.
- **Depends on:** a second SAGE node to test against.
- **#134:** `jack-beast/src/lib.rs:31`.

### Tier C — the banner-only feature bundle (large, orthogonal)

#### R7. The **curator sub-agent decides**, not just fetches
- **Capability:** the board reconciles itself — tasks move `planned → in_progress → done` based on
  what the turn actually did.
- **Today:** only the `sage_backlog` fetch is reproduced; the sub-agent's **decision logic** is
  banner-described, not observed (`hooks.rs:134–135`; `sage-client.md` §5).
- **Cost:** design the reconcile decisions (now a design question); call `sage_task`.
- **Depends on:** R3's `Stop` wiring.

#### R8. **Capability telemetry + ratchet**
- **Capability:** per-capability fitness scores, "start-higher / beat-baseline" — the loop that makes
  the layer improve over time.
- **Today:** per-task `reflect` submission exists; the **aggregate/ratchet computation** is not
  reproduced (`sage-client.md` §4; banner `BEAST_SAGE_TELEMETRY`).
- **Cost:** large — a scoring model over the fitness journal.
- **Depends on:** R3 (a wired reflection is the journal this aggregates); a scoring-model design.

#### R9. **Verification agents / cross-model judge / parallel workers / thinking**
- **Capability:** the verification overlay, Stop gate, judge, up-to-5 parallel workers, and thinking
  mode the banner advertises.
- **Today:** banner-described only (`beast-sage-bridges.md` §1; toggles `BEAST_SAGE_JUDGE`,
  `BEAST_SAGE_MAX_PARALLEL_AGENTS`, `BEAST_SAGE_THINK`); the master switch `--no-beast-sage` has no
  Jack equivalent.
- **Cost:** very large, and largely orthogonal to the memory loop; a separate milestone if pursued.
- **Depends on:** little in tiers A/B — orthogonal. Each feature needs its own semantics decided.

#### R10. **Vision / document bridges**
- **Capability:** a PDF read yields extracted text; an image is captioned for a text-only model.
- **Today:** the **document bridge** was observed (`beast-sage-bridges.md` §3) but is not implemented
  in the beast path; the **vision bridge** toggle/default are pinned but the `hunch` caption protocol
  is **not captured** (§4; `BEAST_SAGE_VISION_OFF`).
- **Cost:** the document half is a straightforward re-application of an observed behavior; the vision
  half needs the hunch protocol captured first.
- **Depends on:** vision half — a hunch-endpoint capture.

---

## Cross-reference to #134 (coordinate, do not duplicate)

#134 enumerates *all* held/unobserved stubs across the tree into a definition of "complete". The
beast/SAGE rows **belong to this roadmap**; #134 should point here for their plan, and this page
should point there for the overall user-facing ranking. The distinguishing fact:

| | #134's other rows | The beast/SAGE rows |
|---|---|---|
| Why they were held | plan §2 — "only observed behaviour" | no reference exists at all |
| Status under the 2026-10-12 ruling | **still wait** on the operator's §2 decision | **unblocked** — "not observed" is not a reason |
| Who owns the plan | #134 (the gap list) | this page (#138) |

So the beast entries move out of #134's "waiting on §2" column the moment that doc is read next to
this one; they are the one set #134 can mark *work*, not *held*.

---

## Non-coverage

A roadmap is a **plan, not a capability**. Nothing here makes any item work; the ranking is a
judgement the operator may overrule. It covers the gaps reachable by the greps above (held/OPEN
vocabulary in `jack-beast` + `jack-cli/src/sage.rs`, and the uncalled hook dispatch); behaviour
nobody has thought to look for is not in it. It does **not** amend plan §2: it relies on the
operator's ruling that §2 does not apply to beast-sage, and it leaves §2-as-written untouched for
every other area.
