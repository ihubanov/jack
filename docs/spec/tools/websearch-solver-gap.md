# Spec: §4's solve step has no solver that can address Google's challenge (#555)

**Area:** `area::tools` · **Issue:** #555 · **Status:** **gap pinned — §4 RULED by the operator
(2026-11-12): ordering unchanged, fallback mandatory** (§4) · **Extends:**
`docs/spec/tools/websearch.md` §11.1 — this page does **not** restate §4, it narrows what §4 step 2
may claim ·
**Evidence:** note **28972** on issue **#559** (the live Jetson observation record) ·
**Neighbours:** `docs/spec/tools/websearch.md` (§4, §4.1–§4.4, §9.2)

> **Clean-room:** Jack behaviour only. No reference source was read. The Jetson facts quoted here are
> observations of the **running product** (#559 note 28972), not of any implementation.

> **Why this page exists.** `websearch.md` §4 orders a solve **before** any engine fallback. §11.1
> already records that the committed manifest has no captcha tool. What §11.1 does **not** record is
> the part that makes §4 step 2 unusable rather than merely unimplemented: the only solver the server
> can expose addresses a challenge type that **is not** the one Google serves. Core is starting #555
> now, so the premise is pinned here before the code is written against it.

---

## 1. What this page decides, and what it deliberately does not

It **does**:

1. record the four observed facts, each with its provenance, separating what was measured **here**
   from what is **quoted** from #559 note 28972 (§2);
2. state the **honest scope of §4 step 2** as a rule core can be held to (§3);
3. record the **operator's ruling on §4** (2026-11-12): ordering unchanged, one solve attempt then a
   **mandatory** fallback, with the solver extension arriving as a separate Squire release (§4);
4. correct, **on this page and with the reason**, the clauses of §4.4 and §9.2 that the facts make
   untrue (§5).

It does **not** edit `docs/spec/tools/websearch.md`. That page is merged and is the contract core
builds against; a correction that lived only in a diff core never reads would be worse than none.
§5 states each correction here so the two pages can be read together, and so the follow-up edit has
a written reason to point at.

---

## 2. The observed facts, with provenance

Each fact is tagged **[here]** if it was measured in this session against the tree, or **[quoted]** if
it comes from #559 note 28972. Quoting is not measuring, and the tags are kept because a reader must
be able to tell which is which.

### 2.1 F1 — the committed manifest declares 33 tools, none captcha-named **[here]**

`crates/jack-cli/builtin/squire-tools.json` parses to **33** tool entries. **Zero** of their `name`
values match `*captcha*`. The substring "captcha" occurs only inside three **descriptions** —
`create_session`, `playwright_navigate`, `playwright_new_tab` — each saying captchas "behave like for
a human user", which describes an ordinary browser and **not** a solver.

Measured by parsing the file and counting name values, not by reading prose:

```
entries: 33
captcha-named: []
desc-mention: create_session
desc-mention: playwright_navigate
desc-mention: playwright_new_tab
```

This is the fact §11.1 of the merged page already states. It is repeated here only so §3's rule has
its own stated basis and does not depend on a reader holding two pages at once.

### 2.2 F2 — the running server exposes a captcha tool only behind `APPIUM_MCP_CAPTCHA=1` **[quoted]**

#559 note 28972 records the host state and the registration result together:

- host state includes `APPIUM_MCP_CAPTCHA=1`;
- *"captcha tool registered: True (with `APPIUM_MCP_CAPTCHA=1`; without it the tool is not
  registered)"*.

**Consequence.** Even the tool that exists is **not** in the committed roster, and it is not on by
default. A contract that says "attempt the solve" describes a tool that is absent unless an
environment variable — not named anywhere in `websearch.md` — is set on the Squire server.

### 2.3 F3 — that solver's challenge-type scope is rotation-dial only **[quoted]**

The same note records that `playwright_captcha_solve` *"solves **one** captcha type —
'rotate-the-disc / radial slider', per its own description — and Google's challenge is reCAPTCHA,
which is not that type."* The note also records a real solve succeeding against a local
rotation-dial fixture: `attempt 1: -89° → 45° (135 moves) — PASSED (token set)`, in 5s.

So the solver is **not** a stub: it works, on its own challenge type. The gap is **capability**, not
existence.

### 2.4 F4 — Google served no captcha in ~40 queries on a headed persistent profile **[quoted]**

Note 28972: *"Google did not serve a captcha to this host at all in ~40 queries (25 in one sustained
run plus the measurement searches). A headed persistent profile on a residential IP was not
challenged."*

This is a fact about **one host at one time**, and it is not evidence that Google will not serve a
captcha in general — it is evidence that the §4 ordering cannot be exercised against Google on this
host even in principle, because the challenge never appeared.

**What these four facts mean together.** §4 step 2 names an actor (Squire's captcha solving) that
today is (a) absent from the committed roster, (b) off unless an unnamed env var is set, and (c)
capable of exactly one challenge type that is **not** the challenge Google produces. Meanwhile the
challenge itself never appeared to the only host that has been measured.

---

## 3. The honest scope of §4 step 2

This is the section core must be able to implement and a reviewer must be able to hold it to.

### 3.1 The invariant and the record are NOT weakened

Both stay exactly as merged, and this page must not be read as relaxing either:

- **§4.2's four fields** — `engine`, `challenge`, `solve`, `fallback`, under the `jack:websearch `
  prefix — are unchanged. No field is added, removed, or made optional.
- **§4.3's invariant** is unchanged and remains a **pure function of the record list**, testable
  offline: an attempt with `fallback=yes` is legal **only if** an earlier attempt in the same call
  carries `solve=attempted` (whatever its outcome) **or** `challenge=hard-block`.

The correctness of §4.3 in the presence of the gap is worth stating plainly, because it is the reason
the gap does **not** force a redesign: the invariant already admits **a solve that was attempted and
failed**. `solve=attempted` is a statement that the solver **ran**, and its outcome is recorded
separately as failure. A solver that cannot address the challenge type produces exactly that
sequence — `solve=attempted` … `solve=failed` … `fallback=yes` — and §4.3 permits it. Nothing in §4.3
needs to change.

### 3.2 What DOES change: the meaning of an attempt, and what the operator is told

**(a) An attempt is not a solve.** `solve=attempted` must be recorded whenever the solver was
invoked, whether or not it could succeed. The record must carry the **outcome** as `solve=failed`
when it could not — never a silent skip, and never an outcome inferred from the engine change.

**(b) A capability gap must not be reclassified as a hard block.** §4.1 defines a hard block as *"a
rendered page that is not a solvable challenge"*. A reCAPTCHA **is** an interactive challenge with a
verify path, so it is `challenge=captcha`, **not** `challenge=hard-block`. Recording it as a hard
block because the available solver cannot address it would collapse §4.2 into §4.3 and invert the
ordering — the exact failure §4.1 names as a bug.

**(c) The operator/model is never told a solve happened that did not.** When the solve fails and a
fallback follows, the model receives the **fallback engine's** results, and the challenge is not
presented as solved. Nor is an engine change reported as though it were the result of the search —
that is §4.4's existing ABSENT arm, and it is unchanged.

### 3.3 The rule, in implementable order

1. Classify the page by **what it is** (§4.1). A Google challenge page is `challenge=captcha`.
2. On `captcha`, invoke the solver and record `solve=attempted`.
3. Record the outcome: `solve=failed` when the solver cannot address the challenge type. Do **not**
   infer the outcome from what happened next.
4. Only after (2)–(3) may a fallback attempt appear, with `fallback=yes`.
5. Report the search outcome to the model; never a claim that the challenge was solved when it was
   not, and never a bare engine change.

### 3.4 A limit of §4.3 that the gap exposes — stated, not papered over

§4.3's invariant is necessary but, in the presence of the gap, **not sufficient**. Consider a core
that classifies a reCAPTCHA as `challenge=hard-block` in order to skip the solve entirely. The record
then reads `fallback=yes` preceded by `challenge=hard-block`, and **§4.3 passes** — the invariant is
satisfied. The ordering has still been inverted, and §4.3 cannot see it, because the misconduct is a
**misclassification** and the invariant reasons only over already-classified fields.

This page does not repair that by strengthening §4.3 (which would change a merged, testable clause);
it names the missing protection so the operator and core both know it is missing:

> **ABSENT, and not currently caught:** a reCAPTCHA page recorded as `challenge=hard-block`. The
> defence is §4.1's classification rule, which is testable **only** against a saved challenge page —
> a fixture of a real reCAPTCHA response, run through the classifier, asserting
> `challenge=captcha`. Without that fixture the rule is prose, and §4.3 will pass on a record that
> violates it.

That fixture is the concrete follow-up this page recommends, and it does not require a live Google:
a saved challenge page is an input file.

---

## 4. The decision — RULED BY THE OPERATOR (2026-11-12)

**Ruling.** §4's ordering stands exactly as merged. On a Google reCAPTCHA Jack **tries Squire's solver
first** and **falls back to another engine when solving fails — the fallback is mandatory.** Squire's
solver is being extended to cover reCAPTCHA by the `squire-dev` session, shipped as a **separate
Squire release**; **until that ships, the reCAPTCHA path simply falls back.**

This takes Branch A, with Branch B's behaviour (a solve that fails, then a fallback) as the **interim
state** rather than as an amendment. **#555 done-when (3) is therefore not amended** — it stays as
written and becomes satisfiable when the Squire release lands.

### 4.1 The rule core must implement, now

All of it is implementable today; none of it waits on the Squire release:

1. Query Google first (§4).
2. On a reCAPTCHA, classify it `challenge=captcha` — **never `hard-block`** (§4.1: a page with a
   verify path is not a hard block, and a capability gap is not evidence about the page).
3. **Invoke the solver** and record `solve=attempted` — whether or not the solver can address the
   challenge type. The attempt is made, not skipped on a prediction.
4. Record the outcome honestly. Until the Squire release covers reCAPTCHA that outcome is
   `solve=failed`; the record must **not** infer the outcome from what happens next.
5. **Fall back.** After a failed solve, try another engine in the §3 set with `fallback=yes`. The
   fallback is **mandatory** — not conditional on a retry, and not a runtime judgement call.
6. Report the fallback engine's results, saying the search fell back. Never report a solve that did
   not happen, and never report an engine change as the result of the search.

**When the Squire release ships, nothing in this list changes.** Step 4 starts producing succeeded
`solve` outcomes, §4.4's first arm becomes reachable, and the step-5 fallback stops firing for
reCAPTCHA — the ordering and the record are untouched. That is why core implements against this list
now.

### 4.2 Why the fallback is mandatory rather than opportunistic

An opportunistic fallback ("fall back if the solve looks like it will fail") is the inversion §4
forbids: it makes the fallback decision from a **prediction about the solver** instead of from the
solver's **recorded outcome**. Mandatory means `solve=failed` is the only thing that can decide the
fallback. It also means a Jack that cannot yet solve reCAPTCHA still answers — the capability gap
costs the Google result, not the search.

### 4.3 The two branches as they stood before the ruling

Neither is open now; recorded so the ruling can be read against its alternatives rather than taken on
faith.

**Branch A — a solver capability covering reCAPTCHA arrives.** Squire gains a solver that addresses
Google's reCAPTCHA challenge type, not only rotation-dials. §4.4's first arm becomes reachable as
written — a line with `engine=google`, `challenge=captcha`, `solve=attempted`, `fallback=no` — and §4
as merged becomes implementable **as written**, with no amendment to #555. `solve=failed` remains the
honest outcome when a solve is attempted and does not converge. Cost: core's step 2 depends on a
Squire-side capability it does not own.

**Branch B — #555 done-when (3) amended to the challenge types that can actually be solved.** The
acceptance criterion would stop asserting that a **Google** captcha is solved and assert the ordering
on a challenge the shipped solver addresses (rotation-dial); on a type the solver cannot address,
`solve=attempted → solve=failed` then a fallback. Consequence: the Google path becomes
unsolved-on-captcha **by policy**, a real capability loss.

| | Branch A (**RULED**) | Branch B (not taken) |
|---|---|---|
| §4 as written | implementable unchanged | needs a done-when (3) amendment |
| Google captcha | solved once the Squire release lands; **falls back until then** | never solved; always falls back |
| Who is blocked | nobody — core implements §4.1's rule now | nobody |
| §9.2 "solve actually succeeding" | live-only, observable on a host once the release lands | live-only, never observable for Google |
| Honest cost | a dependency on a separate Squire release | a capability Jack documents as permanently absent |

**The ruling takes Branch A** and absorbs Branch B's behaviour as the interim state, so the product
gain (a solved Google captcha) is pursued while the gap costs only a fallback until the release.
§4.2, §4.3 and §4.4's ABSENT arm are unchanged under either branch.

---

## 5. Corrections — clauses the facts make untrue, corrected here with the reason

### 5.1 §4.4, first arm — unreachable today

§4.4 states as **Present**: *"for a call that reached a captcha and solved it, a record containing at
least one line with `engine=google`, `challenge=captcha`, `solve=attempted`, `fallback=no`."*

**Corrected:** this arm is **not observable today**, on two independent grounds — the only solver
cannot address Google's challenge type (F3), and Google served no captcha to the measured host at all
in ~40 queries (F4). It remains the **correct assertion** for when a capable solver exists (Branch A);
it is left in `websearch.md` as a requirement and is marked here as **unmeetable at this build**
rather than deleted. Deleting it would remove the thing Branch A must satisfy.

### 5.2 §4.4, second arm — reachable today, and it is the important one

§4.4's second arm — *"for a call where solving was made to fail, that line, followed by a line with
`fallback=yes` and a different `engine`"* — is **more** reachable under the gap, not less, because
every Google captcha is a solve that fails. It should be exercised first for that reason.

### 5.3 §4.4, third arm (the ABSENT inversion) — UNAFFECTED

Stated explicitly, because a reviewer will check this page did not touch it. §4.4's third bullet and
§4.3's invariant are **unaffected** by F1–F4 and remain **pure functions of the record list**, unit-
testable offline. A failed solve still satisfies `solve=attempted`, so `fallback=yes` behind it
remains legal exactly as written. §3.4 above records the one inversion this arm **cannot** catch
(misclassifying a captcha as a hard block); that is an addition to the page's knowledge, not a change
to the arm.

### 5.4 §9.2 — "the solve actually succeeding" is capability-blocked, not merely live-only

§9.2 lists two clauses that need a live run and that "no stub can stand in for": the solve actually
succeeding, and a real page truncating at a real length.

**Corrected for the solve clause:** it is not merely *live-only* — it is **capability-blocked**. No
amount of live running produces a successful solve of a Google challenge with the solver measured in
F3. The reason §9.2 gives ("a fake solver proves the ordering, not the solve") is still correct and
unchanged; what is added is that liveness is not the only barrier. The truncation clause is
unaffected.

---

## 6. What is UNMEASURED here

- **F2, F3 and F4 are quoted, not re-measured.** I did not run the Jetson this session. They are
  observations recorded in #559 note 28972, which is a live-run record, and are cited as such.
- **No reCAPTCHA was ever served and none was solved.** Nothing on this page claims otherwise. The
  statement that the solver "cannot address" reCAPTCHA rests on its **declared** challenge-type scope
  (F3), not on an observed failed attempt against a real Google challenge.
- **The classifier behaviour in §3.4 is a rule, not a measured result** — no saved challenge-page
  fixture exists yet, which is exactly why §3.4 recommends one.
- **Whether Google *would* serve a captcha** to a different host, IP class or query volume is not
  measured. F4 is about one node.

---

## 7. Status ledger at `3f6730e9`

| Clause | State | Basis |
|---|---|---|
| §2 F1 — manifest has no captcha tool | **measured** — 33 tools, 0 captcha-named | `crates/jack-cli/builtin/squire-tools.json`; `websearch.md:474-487` |
| §2 F2 — server tool behind `APPIUM_MCP_CAPTCHA=1` | **quoted** | #559 note 28972 |
| §2 F3 — solver scope is rotation-dial only | **quoted** | #559 note 28972 |
| §2 F4 — no captcha in ~40 queries | **quoted**, one host | #559 note 28972 |
| §3.1 §4.2 / §4.3 unchanged | **not weakened** — this page adds nothing to them | this page |
| §3.4 hard-block misclassification | **unguarded** — no challenge-page fixture exists | this page |
| §4 the operator decision | **RULED 2026-11-12** — Branch A; solve attempt then **mandatory** fallback until the Squire release lands | this page |
| §5.1 §4.4 first arm | **unmeetable at this build** | F3, F4 |
| §5.3 §4.4 third arm | **unaffected**, still a unit test | `websearch.md:146-158` |
| §5.4 §9.2 solve clause | **capability-blocked**, not only live-only | F3 |

---

## 8. What core should do with this page

1. **Implement §4.1's rule now** — it is the ruled behaviour, not a provisional order. Classify, attempt,
   record the outcome, then **fall back mandatorily** on failure.
2. **Do not implement §4 step 2 against the committed roster as if a solver is there.** F1/F2 mean it
   is not: a call site against a non-registered tool is the defect §11.1 predicts.
3. **Keep §4.2's fields and §4.3's invariant exactly.** The gap does not license relaxing either.
4. **Add the challenge-page fixture §3.4 recommends**, so the classification rule is a test rather
   than prose.
5. **Claim done-when (3) only once the Squire release lands.** It is unamended and stays written as
   is; until the release, the reCAPTCHA path records `solve=failed` and falls back.
