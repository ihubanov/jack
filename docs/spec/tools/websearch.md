# Spec: `WebSearch` on Squire — the model-facing contract (#555)

**Area:** `area::tools` · **Issue:** #555 · **Status:** **not implemented** — this page is the
contract core builds against, and nothing on it ships today ·
**Contract:** `docs/spec/core/context-window-contract.md` §2.1 (the marked-truncation rule) ·
**Neighbours:** `docs/spec/tools/webfetch.md`, `docs/spec/mcp/builtin-mcp-squire.md`
**Anchor:** every `file:line` below was re-read at `fd90c171` for this page. **Four cites in the
issue brief did not match the tree**; they are corrected in §10 rather than silently resolved.

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was
> launched. This page pins what Jack must do, in Jack's own terms.

> **Scope.** This is a **backend replacement under an existing model-facing surface**, not a new
> tool. The name, the captured `input_schema`, the domain filters and the rendered result list are
> preserved (§2). What changes is what answers the query: a real browser on the Jetson instead of a
> SearXNG JSON API.

---

## 1. What the tool is for, and the one intent that decides everything below

**Jack runs the searches a person would run, in place of that person — not bulk querying.**

Every rule on this page follows from that sentence, and it is the tie-breaker when a detail is
ambiguous. Google is primary because that is the engine a person uses. The rate limit is a human
pace because a person does not issue queries in a burst. The profile is persistent because a person's
browser remembers where they have been. A fallback engine is the last resort because a person who
hits a captcha tries to solve it before giving up on the site.

If a future change makes Jack's traffic distinguishable from a person's, it contradicts this page
regardless of which other clause it satisfies.

---

## 2. The model-facing surface — preserved, and it must not silently change

#316 defined this surface; #555 replaces the backend under it. All of the following are
**unchanged** by the backend swap, and a diff that alters any of them is a contract break even if
the new backend works.

### 2.1 Name and schema

The tool name is **`WebSearch`**. Its `input_schema` is the captured entry: required `query`
(`string`, `minLength: 2`), optional `allowed_domains` (`array` of `string`), optional
`blocked_domains` (`array` of `string`), `additionalProperties: false`. The live schema is declared
at `crates/jack-tools/src/websearch.rs:287-307` and asserted against the capture
(`schema_pins_the_captured_shape`, `:436`).

Registration stays at `crates/jack-tools/src/lib.rs:535`
(`set.register(Arc::new(WebSearch::with_env(env)))`), beside `WebFetch` at `:534`.

### 2.2 Description scaffold

The description is the `{{current_month_year}}` template — `WEBSEARCH_TEMPLATE`
(`crates/jack-tools/src/description.rs:158-159`), rendered by `websearch()` (`:234-236`) from
`month_year_now()` (`:255`). The rendered value is asserted against the capture with the rest of the
`TEMPLATES` set (`ops/tool-descriptions-gate.py:41`).

**This has a consequence the issue does not mention** — see §10.4: the shipped template contains a
SearXNG-specific bullet that the byte-compare pins. Retiring SearXNG therefore cannot leave that
bullet in place, and cannot simply delete it either without moving the capture. The required
resolution is stated there.

### 2.3 The result list

One entry per result, numbered, each carrying **title**, **URL** and (when present) **snippet** —
rendered by `render()` (`websearch.rs:228-275`). The two existing shapes are preserved:

- hits present: `{n} result(s) for \`{query}\`:` then `\n{i}. {title}\n   {url}\n   {snippet}\n`
  (`:267-272`)
- no hits: `No results for \`{query}\`{filters}.` with the domain-filter clause, the retry clause
  and the unresponsive-engine clause appended (`:253-264`)

A successful call also carries `data` with `query`, `count` and `results[{title,url,snippet}]`
(`:353-365`). `data` is transcript metadata; **the model reads `content`**, and every marker this
page requires appears in `content`.

---

## 3. Google is primary; the fallback set is last resort

A query is submitted to **Google**, through the browser, as a person would. Google is the default and
primary engine. A configured rule may change this for locale or region; nothing else may.

The fallback set is **Bing, Brave, DuckDuckGo** — in that order, chosen deterministically so a run is
reproducible. To add a fourth engine is a new decision, not a silent extension.

**Fallback is the last resort, not the reflex.** It is reached only under §4's ordering. A run that
changes engine before a solve has been attempted is a defect, and §4.3 pins the record that makes
that visible rather than a matter of review opinion.

---

## 4. The captcha ordering — fixed, and it must not be inverted

On a captcha served by Google, the order is:

1. **Google is queried first**, always.
2. On a captcha, **Squire's captcha solving is attempted first** — the solve is the first responder,
   not the fallback.
3. **Only if the solve fails, or Google hard-blocks** (a block page that is not a solvable
   challenge), another engine in the §3 set is tried.

A captcha is **not** by itself a reason to change engines. Concretely: receiving a captcha is not an
error the tool reports to the model, and it is not an engine change. It is a challenge to be solved.

**A fallback that fires before a solve attempt is a bug.** So is a solve attempt that is skipped
because a challenge was classified as a hard block without evidence that it was.

### 4.1 The hard-block distinction

"Hard block" is a **rendered page that is not a solvable challenge** — the block is the answer, there
is nothing to solve. "Captcha" is an **interactive challenge with a verify path**. The two are
distinguished by what the page is, not by "the first attempt did not return results". A classifier
that treats every non-result as a hard block collapses §4.2 into §4.3 and inverts the ordering
silently, which §4.4 makes a failing observation.

### 4.2 The solve record — what makes a solve distinguishable from luck

Done-when (3) tests on a record line, so the record is part of the contract, not diagnostics.

Every search attempt emits **one record line per engine attempt**, carrying at minimum:

| Field | Values | Why |
|---|---|---|
| `engine` | `google`, `bing`, `brave`, `duckduckgo` | which engine this attempt used |
| `challenge` | `none`, `captcha`, `hard-block` | what the page was |
| `solve` | `not-needed`, `attempted`, `failed` | whether the solver ran, and how it ended |
| `fallback` | `no`, `yes` | whether this attempt is a fallback from an earlier engine |

The line is matchable by a **named constant prefix**, following the tree's standing precedent
(`RESIDENT_EVICTED_TAG`, `crates/jack-dynmem/src/resident.rs:89`, matched by a test rather than by
parsing prose): the prefix is `jack:websearch ` and the body is space-separated `key=value` in the
table's order. The exact spelling of each value is core's choice **only** for values not listed above;
`engine`, `challenge`, `solve` and `fallback` values are fixed exactly as tabled, because §4.4
asserts on them.

### 4.3 The invariant a reviewer and a test both check

> An attempt with `fallback=yes` is legal **only if** some earlier attempt in the same call carries
> `solve=attempted` (whatever its outcome) or `challenge=hard-block`.

That is the whole of "fallback is the exception path". It is a statement about the record, which is
why it is testable without a live Google.

### 4.4 The observation

- **Present:** for a call that reached a captcha and solved it, a record containing at least one line
  with `engine=google`, `challenge=captcha`, `solve=attempted`, `fallback=no`.
- **Present:** for a call where solving was made to fail, that line, **followed by** a line with
  `fallback=yes` and a different `engine`.
- **ABSENT:** any line with `fallback=yes` and `engine!=google` where **no earlier line in the same
  call** has `solve=attempted` or `challenge=hard-block`. This is the inversion §4 forbids, and it is
  the assertion that fails when someone "simplifies" the ordering.
- **ABSENT:** an engine change reported to the model as though it were the result of the search.

§4.4's first two arms need a real captcha and therefore a live run (§9.2). The **third** arm is a
pure function of the record list and must be a unit test.

---

## 5. Human pace — the rate limit, and the refusal text

A **queries-per-minute cap per engine, set to a human pace**, is enforced **in the tool**, not left
to the agent's judgement. It exists to keep Jack's behaviour indistinguishable from a person
searching — which is also what keeps the browser unblocked. It is not politeness.

A burst over the cap is **refused by the tool**, and the refusal is **visible to the model** as a
tool error. Required content of the refusal:

1. **which engine** hit the cap;
2. **how long to wait**, as a concrete number of seconds, not "try again later";
3. the cap that was hit, so the model can plan queries within it.

The pinned shape, with the three fields required in this order:

```
WebSearch: <engine> rate limit — at most <N> queries/minute (human pace). Retry in <S>s.
```

**ABSENT:** a silent queue, a sleep-and-proceed inside the tool, a retry that spends the wait
invisibly, or a partial result set presented as complete because some queries were refused. A
refusal is an `Outcome::error` carrying the three fields; it is never an empty list.

The model must be able to act on the refusal — that is why the wait is stated — but the tool is what
enforces it. An agent that ignores the stated wait still gets refused.

**No bulk scraping.** A reader opens the result it was given; it does not crawl the site, follow
every link, or enumerate an archive. That is the same intent as §1 and is enforced at the same
layer as the cap.

---

## 6. Truncation is marked in the text the model reads — and a failure is never an empty page

This is `§2.1` of `docs/spec/core/context-window-contract.md` applied to this tool. **This page does
not restate that rule**; it names the two places here where it applies, and the marker shapes.

**Status of the #544 pages at this anchor — stated because it changes what can be cited:**

- The **rule** is on `main`: `docs/spec/core/context-window-contract.md` §2.1 ("Huge tool output
  spills, and the cut is marked — #544").
- The **mechanism page** (`docs/spec/core/tool-output-spill.md`) is **not on `main`**. It exists only
  on the open `!1331` branch. So this page cites the contract, and does not pretend a mechanism page
  is available to core yet.

### 6.1 The two cases must be distinguished, and neither may look like the other

**Truncated** — the page or the result list was cut, and the cut is stated **in the model-visible
text**, with counts:

- a result list cut by the cap: `showing 8 of 23 results; 15 more results omitted`
- a page read that could not take the whole page: `showing lines 1-2000 of 33417`

**Failed to load** — the page did not arrive, and that is **named as a failure** carrying **status,
engine and URL**:

```
WebSearch: page did not load — <status> from <engine> at <url>.
```

**ABSENT, both ways:**

1. **A truncated page or list with no marker** — the model reads a cut result as a complete one. This
   is a live defect in today's tool and §10.5 pins it: `filter_hits` caps at `MAX_RESULTS` with
   `.take()` (`websearch.rs:215`) and marks nothing.
2. **A failed load rendered as an empty page** — never `No results for …`, never an empty result
   list, never a blank body. An empty page and a broken fetch are different facts and the model must
   be able to tell them apart.

### 6.2 Where the cap numbers come from

The result cap is the existing `MAX_RESULTS = 8` (`websearch.rs:33`), applied in `filter_hits()`
(`:211-217`). It is a real bound and it stays; what changes is that it **marks its cut** (§6.1,
case 1). The page-read bound is the browser reader's, and whichever it is, its totals come from the
page, not from a constant.

A marker's counts must be **true of the thing that was cut**: "showing 8 of 23" requires knowing
there were 23. A marker that cannot know its total must not invent one — it says what it does know
(§6.1's failed-load form, or a marker naming the bound it hit without a total).

---

## 7. The Jetson host is remote — an unreachable host is named, never empty

The browser, its Xvfb display and its profile live on the **Jetson**. The laptop sends requests and
receives extracted text. Nothing about the browser runs on the laptop.

When the Jetson (or the Squire endpoint) is unreachable, the tool **names the failure**:

1. the **endpoint it tried**, in full;
2. the **setting that changes it**, named verbatim;
3. the transport error, so "refused", "timed out" and "DNS" are distinguishable.

This preserves the shape #316 already established for SearXNG, which is the model to copy:
`websearch.rs:379-383` names the base URL *and* `SETTING`, and `:386-391` does the same for a non-2xx
answer. The only thing that changes is the setting and the endpoint.

**ABSENT:** an empty result list, `No results for …`, or a partial set, on an unreachable host. An
unreachable host is a failure, and §6.1's second case is the form it takes.

### 7.1 The setting name is one naming decision this page leaves open

The issue retires `JACK_SEARCH_URL` and its `http://localhost:8484` default
(`websearch.rs:27-30`). The replacement must name the **Squire endpoint on the Jetson**.

**`JACK_SQUIRE_ENDPOINT` is proposed here, not decided.** Naming a config key is user-facing and
hard to change once documented, so it is flagged for the operator rather than fixed silently. What
*is* pinned: a setting exists, it names the Squire endpoint, and **the failure text of §7 names it
verbatim** — a failure message that names a stale or wrong key is the exact defect this section
prevents. Core must not ship this section with the key left implicit.

---

## 8. The profile is Jack's search identity, not the operator's

The browser runs with **one persistent profile**, so cookies, sessions and history accumulate across
searches. That persistence is a requirement (§8.1), and it is also the risk this section bounds.

**The operator's personal logins must never be written into that profile.** A cookie, token or
credential that would sign in as the operator must not be stored in it. The profile is Jack's search
identity.

This is a prohibition on the profile's **contents**, and it is not satisfied by "the user did not log
in there". A profile that inherits a session because the browser was pointed at the operator's own
profile directory is the same violation. The profile is created and owned for this purpose, and a
sign-in state found in it is a defect.

**Observation.** The profile's cookie jar is inspectable as data: after a run, no entry in it
authenticates as the operator. What "authenticates as the operator" means in practice is a set of
domains the operator is known to be signed into, and the assertion is that **none of those domains
appears with an authenticated session** — not that the jar is empty, since Jack's own search identity
legitimately accumulates cookies.

### 8.1 What persistence IS required to do

The profile survives a full stop and start of the browser: cookies and history are present on both
sides of a restart. That is done-when (2) and (f), and it is the reason `headless` stays `false` — a
headed browser on a virtual display is the point, because headless Chrome is what engines detect.

### 8.2 Headed, one profile, no disguise

`headless` stays **false**. There is **no header spoofing, no user-agent rewriting, no "pretend to be
a browser"** — it is a browser. This is not a stylistic preference: §1's intent is that a person's
traffic and Jack's are not distinguishable, and a spoofed user-agent is precisely the signal that
distinguishes automation.

---

## 9. Observations, and what cannot be observed without a live run

### 9.1 What a test writes from this page alone

| Observation | Kind |
|---|---|
| §4.3's record invariant: no `fallback=yes` without a prior `solve=attempted` or `challenge=hard-block` | **unit** — a function of the record list |
| The rate refusal carries engine, cap and wait seconds, and is an error not an empty list (§5) | **unit** |
| A capped result list carries `showing N of M results` (§6.1) | **unit** |
| A failed load carries status+engine+URL and is not `No results` (§6.1) | **unit** |
| An unreachable endpoint names the endpoint and the setting, and returns no list (§7) | **unit** |
| The name, schema, description scaffold and result shape are unchanged from the capture (§2) | **gate** — `ops/tool-descriptions-gate.py` and the fixture |
| A profile's cookie jar contains no operator-authenticated session (§8) | **integration** — needs a profile, not a model |

### 9.2 What cannot be observed without a live run

Two of this page's clauses need a real captcha and a real engine, and **no stub can stand in for
them**:

- the **solve actually succeeding** (§4) — a fake solver proves the ordering, not the solve;
- a **real page truncating at a real length** (§6) with its true totals.

The record invariant (§4.3) is deliberately written so the *ordering* is testable offline — that is
why it is a rule about the record rather than about the browser. What remains live-only is stated
plainly rather than implied to be covered: **which** is why #555's done-when (9) makes the live
Jetson run the acceptance gate and why this page does not claim CI can substitute for it.

---

## 10. Conflicts between #555 and the tree at `fd90c171`

Recorded rather than resolved, per the brief. Each is a place where implementing the issue as written
would either fail or silently contradict something shipped.

### 10.1 There is no captcha-solving tool in the Squire manifest

#555 §2 specifies "ask **Squire's built-in captcha solving** to solve it" as step 2, and done-when
(3) tests on it. The shipped manifest
(`crates/jack-cli/builtin/squire-tools.json`, **33** tools) contains **no captcha tool**. The word
"captcha" appears only in *descriptions* — `create_session`, `playwright_navigate` and
`playwright_new_tab` each say captchas "behave like for a human user", which describes an ordinary
browser, not a solver.

**Consequence for core:** step 2 of §4 has no tool to call today. Either the solver arrives as a new
Squire tool (and this page's §4.2 record is where its outcome is reported), or the ordering cannot be
implemented as written. This page pins the **ordering and the record** so that whichever happens, the
inversion stays detectable — but it does not claim a solver exists. That is a dependency on
`area::tools` outside this page.

### 10.2 The shipped manifest tells the model to use SearXNG, and never Google

`playwright_new_tab`'s description reads, verbatim:

> Use this for: web search (always via http://localhost:8484/search?q=…, **never google.com
> directly**), opening a specific site the user mentioned …

That is the **opposite** of §3, and it ships today as part of the roster the model reads. Retiring
SearXNG therefore includes correcting this description — a manifest edit, not only a backend swap.
#555 does not list it. Flagged because a Google-first implementation that leaves this text in place
has the model reading two contradictory instructions.

### 10.3 `playwright_get_page_source` does not exist

The brief cites `playwright_get_page_source` for extraction. The 33-tool manifest has
**`appium_get_page_source`** (index 13) — the `playwright_*` family is 17 tools and has no
`*_get_page_source`. Extraction through Playwright is `playwright_evaluate` (index 21), which does
exist, or the Appium counterpart. Core should not code against a name that is not in the roster.

### 10.4 Retiring SearXNG changes a byte-pinned model-facing description

The rendered `WebSearch` description is byte-compared against the capture
(`ops/tool-descriptions-gate.py:41`, `TEMPLATES` includes `WebSearch`), and
`crates/jack-tools/src/descriptions/WebSearch.txt:22` is a model-facing bullet naming the retired
backend:

> `- Search runs against the configured SearXNG instance (JACK_SEARCH_URL, default http://localhost:8484)`

Two obligations collide: #555's "no SearXNG dependency" and the capture pin. **The resolution this
page requires:** the bullet changes to describe the new backend, and the capture entry for
`WebSearch` moves with it in the same change — with the divergence declared the way the gate's own
`CAPTURE_ENV` comments declare theirs, not by quietly loosening the byte compare. A gate relaxed to
let a stale sentence through is worse than the sentence.

### 10.5 The cap that ships today is already a #544 violation

`filter_hits()` truncates with `.take(MAX_RESULTS)` (`websearch.rs:215`) and `render()` marks
nothing. So `WebSearch` today returns at most 8 hits and **says nothing about the ones it dropped** —
exactly §2.1's forbidden shape, and exactly §6.1 case 1. This is not new work introduced by the
backend swap; it is inherited, and §6.1 requires it fixed as part of this tool's contract rather than
carried forward.

### 10.6 `!1322` is not #544

The brief describes `!1322` as "#544 in progress". At this anchor `!1322` is the **#546**
image-paste-budget branch (`jack-spec/546-image-paste-budget`) and is **closed**; the #544 mechanism
page is not on it. The #544 mechanism page lives on the open `!1331` branch
(`jack-spec/rules-544-549`). Corrected so core does not go looking for a rule in the wrong branch.

---

## 11. Status ledger at the anchor `fd90c171`

| Clause | State today | Evidence |
|---|---|---|
| §2 surface preserved | **implemented** — and pinned by the capture gate | `lib.rs:535`, `websearch.rs:287-307`, `description.rs:158-159`, `ops/tool-descriptions-gate.py:41` |
| §3 Google-first | **absent** — SearXNG is the only backend | `websearch.rs:1-30`, `:27-30` |
| §4 solve-then-fallback ordering | **absent** — no solver, no record line | no captcha tool in the 33-tool manifest (§10.1) |
| §5 human-pace cap | **absent** — no rate limit anywhere in the tool | `call()` `websearch.rs:309-366` has no pacing |
| §6 truncation marked | **absent, and violated** — the cap is silent | `.take(MAX_RESULTS)` `websearch.rs:215` |
| §6.1 failed-load named | **absent** — a non-2xx is an error, but a page reader is a new path | `:386-391` is the SearXNG analogue to copy |
| §7 unreachable host named | **implemented for SearXNG**, needs re-pointing | `:379-383`, `:386-391` |
| §7.1 the endpoint setting | **`JACK_SEARCH_URL` today; replacement name open** (§7.1) | `:27-30` |
| §8 profile / no operator logins | **absent** — no browser profile exists yet | — |
| §8.1 persistence, §8.2 headed | **absent** | — |

**No conformance fixture pins the current behaviour, deliberately.** A fixture recording today's
SearXNG shapes would encode the very defects §6.1 and §10.5 name as expected output. The fixture that
should exist is the one for §2's preserved surface, which already does (`tools.json`).

## 12. Excluded by ruling

- **Compaction, collapse and snip are not recovery paths here.** H-04 is WONT. Where this page cuts
  something, it cuts with a marker (§6) and never by summarising silently.
- **Bulk querying / crawling** (§1, §5) — excluded as a behaviour, not merely discouraged.
- **Header or user-agent spoofing** (§8.2) — excluded.
- **Storing the operator's credentials in the Jack profile** (§8) — excluded.
- **A SearXNG fallback.** #555 is explicit: a build with no SearXNG anywhere must still search. So
  SearXNG is retired, not demoted to a fourth engine.
