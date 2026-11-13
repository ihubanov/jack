# Spec: `WebSearch` on Squire — the model-facing contract (#555)

**Area:** `area::tools` · **Issue:** #555 · **Status:** **not implemented** — this page is the
contract core builds against, and nothing on it ships today ·
**Contract:** `docs/spec/core/context-window-contract.md` §2.1 (the marked-truncation rule) ·
**Neighbours:** `docs/spec/tools/webfetch.md`, `docs/spec/mcp/builtin-mcp-squire.md`
**Anchor:** every `file:line` below was re-read at `fd90c171` for this page. **Four cites in the
issue brief did not match the tree**; they are corrected in §11 rather than silently resolved.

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

**This has a consequence the issue does not mention** — see §11.4: the shipped template contains a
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

The Google URL carries **`udm=14`**, which restricts the answer to web results. It is required, not
cosmetic: the surface served without it does not apply `site:` (and the other result operators),
while its search box still echoes them, so an operator looks honoured and is not. Measured on real
Chrome 157 with one query and one profile, `site:docs.kernel.org cgroup` returned **0 of 9** results
on the pinned host through the bare URL and **10 of 10** with `udm=14`; `site:docs.kernel.org
memory.max` behaved identically (0/9 without, 10/10 with). The same mistake read as "Google ignores
`site:` in automation" once, and it is not true — dropping `udm=14` breaks operator support on the
primary engine and is how that misreading happens.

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

### 4.0 The reCAPTCHA ruling (operator, 2026-11)

The ordering above is confirmed for reCAPTCHA, with one addition that is part of the contract:

1. **The Squire solver is asked first**, with `provider: auto`, which dispatches to the reCAPTCHA
   solver for a Google widget and to the dial solver otherwise. **1.34.7 is the release that
   contains the reCAPTCHA solver**, so that is the floor Jack requires; `@latest` will only be
   newer. There is **no separate `playwright_captcha_recaptcha` tool** — one tool,
   `playwright_captcha_solve`, with `provider: auto` (or an explicit `v2`/`v3`).
2. **The fallback stays mandatory.** A solve that fails, or a host that has no solver registered
   (`APPIUM_MCP_CAPTCHA` unset, §11.1), falls back to another engine. A failure never means "give up
   on this search".
3. **`provider: auto` fits this tree's unsolved-provider problem**: this side does not know which
   challenge it is looking at, so it never hardcodes one.

**What the solver accepts.** `playwright_captcha_solve` takes `provider` (`auto`/`v2`/`v3`), the
grid `tiles` argument, `vision` and `visionMs` for the grid, and `action`/`enterprise` for v3.
**Audio is not used**: it needs an external transcript script, which would be a dependency Jack does
not ship and a step that leaves the browser doing something a person would not.

**What is proven, and what is not.** The **v2 checkbox was verified live**. The **image grid is
EXPERIMENTAL**, and its record is now measured rather than disputed: from Squire's own run logs the
grid **passed live on Google's demo in 2 of 4 runs**, each pass taking about **50 s**; a failure
takes about **70 s** and ends in `retry_cap` with **no token**. Those runs were **headless**, and
Jack's browser is headed on Xvfb, so **Jack measures its own rate** in the live run rather than
inheriting theirs. A v3 call returns an **unverified token**: a token, never a claimed pass.

### 4.0.1 One solve call, no grid retry (operator ruling, 2026-11)

The policy is exactly one `playwright_captcha_solve` call, with Squire's **own internal round cap**
(`maxAttempts`). Then:

- **A token means the solve succeeded.**
- **No token means go straight to the fallback engine.** The grid is **not retried** from this side.

A retry would spend another ~70 s to learn the same thing and would turn a bounded failure into an
unbounded one. There is consequently **no second chance path in this tree**: the tile-picker seam
that used to answer a `needs_answer` grid once has been **removed**, because the no-retry ruling
supersedes it and nothing in the shipped binary ever wired it (no provider adapter can send an image,
§11.7). The live run records, per challenge, the **solve outcome and its elapsed seconds**, so our
headed rate is a measurement rather than an assumption.

**The earlier "second chance", superseded.** A prior draft retried a `needs_answer` grid once, with
tiles chosen by a vision-capable model under the §10.2 Hunch flag. That is withdrawn by the ruling
above. What remains true is the reason it never shipped: Jack sets no vision endpoint on Squire and
its provider adapters cannot send an image, so a grid returns `needs_answer` and is a solve failure —
which now takes the fallback immediately.

**The vision-endpoint caveat, stated plainly.** A grid challenge is classified by the Squire server
only when *it* has a vision endpoint: `APPIUM_MCP_CAPTCHA_VLM_URL`, or a claude-local hunch config it
can reach. Without one the grid always comes back `needs_answer`, which counts as a solve failure, so
the path always falls back. **Jack does not set or override Squire's environment** — it inherits
Squire as shipped (`@latest`) — so this is a host-side fact an operator provisions, and a host
without it solves the checkbox case and falls back on the grid case.

**What the browser host actually runs (measured 2026-11-12, not assumed).** The Jetson's Squire is
**1.34.5**, launched as `squire --httpStream --port=8477` with `APPIUM_MCP_CAPTCHA=1` and **no**
`APPIUM_MCP_CAPTCHA_VLM_URL` and no Hunch config. Its tool roster answers **68** tools and *does*
register `playwright_captcha_solve`, so the solver is present — but 1.34.5's only solver is the
**rotation dial** (`dial` 41 references, zero for `recaptcha`), and it has no `provider` parameter.
Asked to solve `https://www.google.com/recaptcha/api2/demo`, it returned an **empty reply with no
error**: no challenge it recognises. So on this host a Google reCAPTCHA is a recorded solve failure
and §4's mandatory fallback is what runs — which is the contract working, not a defect. The
reCAPTCHA solver and the `provider` switch arrived in **1.34.6**, and **1.34.7** is the first release
that carries both, verified in that release's own package.

**Resolved (operator, 2026-11-13; raised again 2026-11-14): the floor is 1.34.13.** It was 1.34.7,
then 1.34.9 (the release that registers the captcha tools by default rather than behind
`APPIUM_MCP_CAPTCHA=1`), and is now **1.34.13**, which adds the one thing the two earlier floors
could not offer: a DataDome hard block arrives as a **typed error** (`datadome_hard_block: …`,
`create-session.js:737`) thrown *before* the session returns, instead of arriving as a page that
merely looks empty. That distinction is what lets the tool read a block as an **engine-level**
block and fall back to the next engine, rather than reporting an unreachable browser and giving up
the search. 1.34.13 also prefers installed Google Chrome, then a distro Chromium, then bundled
Chromium (`create-session.js:518`), and `channel: 'chrome'` pins real Chrome.

`bundled_squire::SOLVER_FLOOR` enforces the floor at launch. An operator who pins anything below
1.34.13 is refused, with a message naming the release and the `JACK_SQUIRE_VERSION` setting. That
is intended, not a gap: the floor is checked so a pin below it fails loudly at start rather than
costing a mandatory engine fallback on every reCAPTCHA page.

**The `Browser:` line is asserted, not just logged.** A Chrome-for-Testing fallback means the host
has neither Google Chrome nor a distro Chromium, and a browser sites treat as automation produces
results that look fine and are not. The session reply's `Browser:` line is read and a CfT launch is
refused with what to install, because #555's first measurements were wrong precisely because that
fallback was invisible behind a log line.

**That makes the host paragraph above a warning, not just a record (re-measured 2026-11-12).** The
long-running test server on the Jetson at `:8477` is the **1.34.5** install described above, and
1.34.5 is now **below the floor**, so a `JACK_SQUIRE_VERSION` pin pointed at it is refused at launch,
and an unpinned run against it exercises a build with no `provider` switch and no reCAPTCHA solver.
The `@latest` instance on `:18400` is **1.34.7** and reports **70** tools of which three are
`playwright_captcha_solve`, `playwright_captcha_recaptcha` and `playwright_captcha_turnstile`, with
`APPIUM_MCP_CAPTCHA=1` in its environment. So a §9.2 live acceptance run must target `:18400`, not
`:8477`, or it measures the old host and reads a solver failure as a product defect.

**The vision endpoint: absent on this host, and it is a host fact (§11.7).** Checked on the same run
— the Squire processes carry no `APPIUM_MCP_CAPTCHA_VLM_URL` (nor any `..._VLM_*`) and no
claude-local hunch config is present anywhere Jack can read. Jack does not set or override Squire's
environment, so this is an operator-side provisioning gap, not a Jack change: on this host the
reCAPTCHA **checkbox** case can be solved, and an **image-grid** case returns `needs_answer`, which
§4 counts as a solve failure and sends straight to the mandatory fallback engine. Stated here because
the ruling's reCAPTCHA path cannot be accepted end-to-end on the grid case until a vision endpoint
reachable from the Jetson exists.

Two consequences a reader must not have to infer:

- `provider: "auto"` is sent unconditionally. On 1.34.5 the tool's zod object is **not** `.strict()`,
  so the key is stripped rather than rejected — the call is compatible in both directions, and no
  version sniffing is needed.
- The empty reply is classified as **`Failed`**, naming it (`"the solver returned an empty reply …
  it found no challenge it knows how to solve (a dial-only solver on a reCAPTCHA page does exactly
  this)"`), never as a pass and never as `absent` — the tool *is* registered; it just cannot answer
  this challenge kind. That distinction is what makes the fallback look deliberate in the record.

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
| `reason` | `operator-violation` | **optional** — emitted only when it applies. Why the attempt was abandoned. |

The line is matchable by a **named constant prefix**, following the tree's standing precedent
(`RESIDENT_EVICTED_TAG`, `crates/jack-dynmem/src/resident.rs:89`, matched by a test rather than by
parsing prose): the prefix is `jack:websearch ` and the body is space-separated `key=value` in the
table's order. The exact spelling of each value is core's choice **only** for values not listed above;
`engine`, `challenge`, `solve` and `fallback` values are fixed exactly as tabled, because §4.4
asserts on them.

`reason=` is **emitted only when it has a value**, so an ordinary attempt's line stays byte-identical
to the one §4.4 asserts on. A field appended to every line would change the shape this section pins;
a field that appears only when it applies does not. The one value defined is
`operator-violation`: the engine returned results and **not one** satisfied the query's own
`site:`/`-site:`, so it ignored them (see §4.5).

### 4.3 The invariant a reviewer and a test both check

> An attempt with `fallback=yes` is legal **only if** some earlier attempt in the same call carries
> `solve=attempted` (whatever its outcome), `challenge=hard-block`, or
> `reason=operator-violation`.

That is the whole of "fallback is the exception path". It is a statement about the record, which is
why it is testable without a live Google.

The third clause is deliberately narrow: it admits exactly one abandonment that is neither a solve
attempt nor a block, and only where the record **names** it. Without it, moving off Google because
Google ignored an operator would emit a `fallback=yes` with nothing legalising it, and the only
alternatives would be to report `fallback=no` — false by §4.2's own definition of the field — or to
stop escalating. Its being absent from the record is what keeps the first two clauses exclusive.

### 4.4 The observation

- **Present:** for a call that reached a captcha and solved it, a record containing at least one line
  with `engine=google`, `challenge=captcha`, `solve=attempted`, `fallback=no`.
- **Present:** for a call where solving was made to fail, that line, **followed by** a line with
  `fallback=yes` and a different `engine`.
- **ABSENT:** any line with `fallback=yes` and `engine!=google` where **no earlier line in the same
  call** has `solve=attempted`, `challenge=hard-block`, or `reason=operator-violation`. This is the
  inversion §4 forbids, and it is the assertion that fails when someone "simplifies" the ordering.
- **ABSENT:** an engine change reported to the model as though it were the result of the search.

§4.4's first two arms need a real captcha and therefore a live run (§9.2). The **third** arm is a
pure function of the record list and must be a unit test — including the third clause, whose absence
would make the escalation in §4.5 illegal.

### 4.5 The operator ruling — ignored operators, and the escalation it earns

Measured on the live browser (Squire on the Jetson, the run recorded at `results/fixed-0928` in the
A/B evidence, asking `site:github.com rust async`):

| engine | what came back | verdict |
|---|---|---|
| Google | nothing on `github.com`, while the search box echoed the operator verbatim | **ignored** |
| Bing | "One last step / Please solve the challenge" | **unmeasurable** — a bot challenge |
| Brave | 28 of 40 result links on `github.com`, against **0 of 40** on the bare query | **honoured** |
| DuckDuckGo | every external link `github.com`/`gist.github.com`, flipping the same way | **honoured** |

Brave's 0-of-40 on the bare query is what makes this a restriction rather than a coincidence of
ranking, and Brave prints its own "Only showing results from …" chip. Bing is absent from this table's
verdicts deliberately: it served a challenge rather than a results page, so it has no measured answer
to give, and an engine is not credited on the grounds that its failure was uninformative.

The ruling, from those measurements:

1. **Derive the constraints read-only.** When the query carries `site:`/`-site:` — whether written by
   the model or passed as `allowed_domains`/`blocked_domains` — derive a constraint set from the
   operator text. The model's query is **passed through intact**; parsing it to filter results is not
   editing it. Filtering results against what was asked for is honouring the query, not rewriting it.
2. **Filter the results against them.** A result that violates a stated constraint is dropped, and
   **the count is stated** to the model — a silently dropped result would let it believe the engine
   obeyed.
3. **Escalate when nothing survives.** If a `site:`-bearing query returns results and **not one**
   satisfies it, that engine ignored the operator. Move to the next engine that honours operators,
   **in §3's relative order** (Brave, then DuckDuckGo), record the abandonment as
   `reason=operator-violation`, and say so in the result.
4. **An empty page is a different finding.** If the engine returned **no** results, the operator was
   not ignored — there was nothing to violate. Only a non-empty page can be an operator violation,
   and the two must never be reported as each other (§6.1, §6.2).

**ABSENT:** a result list that reports "No results" for a page that returned results which the
query's own operators rejected. **ABSENT:** an operator the model wrote being silently stripped from
the query or silently dropped from the results.

`filetype:` and date bounds **do not trigger the escalation**, and the tool derives **only**
`site:`/`-site:` into its post-filter (`Constraints::from_query`): no row above carries a measured
verdict on whether an engine honours `filetype:`, and escalating on an unmeasured operator would
spend a second engine's request on a guess. `filetype:` is a fact about a URL's extension, so it is
*mechanically checkable* and the A/B instrument does check it (§10.6) — but a date bound is not
checkable from a URL at all, so both are carried into the relevance question rather than turned into
a tool-side filter that would have to guess. Widening the tool's filter to `filetype:` is a
follow-up, not a claim this page makes.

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
   is a live defect in today's tool and §11.5 pins it: `filter_hits` caps at `MAX_RESULTS` with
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

## 7. The browser is bundled with Jack — a remote host is optional

> **Spec deviation (operator ruling, 2026-11).** This section previously said the browser, its
> display and its profile live on the **Jetson**, and that the laptop only sends requests. That is
> wrong for the product and is superseded here. The default is a Squire that **Jack starts itself**,
> on the machine Jack runs on, needing no tunnel, no second host and no configuration. A remote
> Squire is an **option**, selected by the setting in §7.2, and our Jetson is only the live test host
> that exercises that optional path. The rules below about naming an unreachable endpoint all still
> apply — to the remote case.

**Default (no setting):** Jack starts its own bundled Squire on a free loopback port and speaks MCP
to it. The browser, its private display and its profile all live on this machine, and nothing has to
be configured for a search to work.

**Remote (setting present):** Jack dials the named endpoint instead, and never starts a local one.

**A local browser that will not start fails just as loudly as an unreachable one** — naming what is
missing (`npx`/Node, `Xvfb` and its package, a free port, a child that exited). It never degrades to
an empty list, and it never silently falls back to a remote host the operator did not name.

When the configured remote endpoint is unreachable, the tool **names the failure**:

1. the **endpoint it tried**, in full;
2. the **setting that changes it**, named verbatim;
3. the transport error, so "refused", "timed out" and "DNS" are distinguishable.

This preserves the shape #316 already established for SearXNG, which is the model to copy:
`websearch.rs:379-383` names the base URL *and* `SETTING`, and `:386-391` does the same for a non-2xx
answer.

**ABSENT:** an empty result list, `No results for …`, or a partial set, on an unreachable host or a
browser that will not start. Either is a failure, and §6.1's second case is the form it takes.

### 7.1 The display is private, and never the operator's screen

This is an operator ruling, and it holds **even on a machine that has a display**:

- **Linux:** always a **private Xvfb that Jack starts**, on a display number chosen by probing for a
  free socket. **Never `$DISPLAY` and never `:0`** — a developer laptop has `DISPLAY=:0`, and using
  it would open the window on the screen the operator is looking at.
- **macOS and Windows:** no Xvfb exists, so the browser is **headed**, and its window is to be
  placed **off-screen** (negative coordinates) and **never focused**.
  **This half is not implemented yet** — Squire's `create_session` accepts no window position, so
  nothing applies the placement and a macOS/Windows host currently runs headed and visible. It is
  stated here as the intended behaviour, not a claim about the code; see `browser_display.rs`'s
  "Known gap" note. On those hosts there is no `--headless` fallback either.
- **Never `--headless`** (old or new), and **never a spoofed header** (§8.2).
- **Xvfb missing on Linux is a loud failure**, naming the package (`xvfb`, with `apt`/`dnf`/`pacman`
  forms). There is **no fallback** to a visible window and none to headless.

### 7.2 The setting names a remote Squire endpoint

`JACK_SQUIRE_ENDPOINT` names a Squire to use **instead of** the bundled one. Unset or empty means
"start our own", which is the default and the only path that needs no configuration.

Naming a config key is user-facing and hard to change once documented, so the *name* stays flagged
for the operator rather than fixed silently. What **is** pinned: the setting exists, it names a
remote Squire endpoint, unset means bundled, and **the failure text of §7 names it verbatim** — a
failure message that names a stale or wrong key is the exact defect this section prevents.

### 7.3 The live check: the page must see no headless signs

The launch arguments cannot prove the browser is invisible-and-headed — a headed browser on the
wrong display, or one that quietly fell back to headless, looks identical from outside. So the page
is asked what it sees, **before an engine is spent**, and the search is **refused** if it can tell:

| signal | required |
| --- | --- |
| `navigator.webdriver` | `false` |
| `navigator.userAgent` | contains no `HeadlessChrome` |
| `navigator.plugins.length` | `> 0` |
| `navigator.languages.length` | `> 0` |
| `window.outerWidth/outerHeight` | non-zero, and not the 800×600 headless default |

**A check that cannot be performed is not a pass.** A probe that fails or returns something
unparseable refuses the search with that reason; it never reads as a clean browser. The refusal is
its own outcome, is never retried on another engine (the browser would be the same), and never
becomes an empty list.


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
headed browser on a private display is the point, because headless Chrome is what engines detect.
The profile lives in Jack's own home directory, one per Jack installation (§7).

### 8.2 Headed, one profile, no disguise

`headless` stays **false**. There is **no header spoofing, no user-agent rewriting, no "pretend to be
a browser"** — it is a browser. This is not a stylistic preference: §1's intent is that a person's
traffic and Jack's are not distinguishable, and a spoofed user-agent is precisely the signal that
distinguishes automation.

"Never visible" and "never headless" are **not in tension** and are both satisfied by §7.1: the
browser is genuinely headed, and the display it runs on is one the operator cannot see. Making it
invisible by going headless would trade one forbidden property for the other.

---

## 9. Observations, and what cannot be observed without a live run

### 9.1 What a test writes from this page alone

| Observation | Kind |
|---|---|
| §4.3's record invariant: no `fallback=yes` without a prior `solve=attempted`, `challenge=hard-block`, or `reason=operator-violation` | **unit** — a function of the record list |
| §4.5's escalation: a non-empty page that violates every stated `site:` moves to the next honouring engine, and an empty page does not (§4.5) | **unit** — a fake host serving a fixed page per engine |
| The rate refusal carries engine, cap and wait seconds, and is an error not an empty list (§5) | **unit** |
| A capped result list carries `showing N of M results` (§6.1) | **unit** |
| A failed load carries status+engine+URL and is not `No results` (§6.1) | **unit** |
| An unreachable endpoint names the endpoint and the setting, and returns no list (§7) | **unit** |
| The name, schema, description scaffold and result shape are unchanged from the capture (§2) | **gate** — `ops/tool-descriptions-gate.py` and the fixture |
| A profile's cookie jar contains no operator-authenticated session (§8) | **integration** — needs a profile, not a model |
| §10.4's page-opened count, over a list of *(question, URL, extracted?, screenshotted?)* | **unit** — pure arithmetic, no browser |
| §10.4: a screenshot-only visit adds 1; a screenshot on a counted page adds 0 (§10.4) | **unit** |
| §10.1: with no Hunch verdict, the cap, retries and marks are still produced and the search succeeds | **unit** — a function of the record list |
| §10.2: the picker is off unless its flag is set | **unit** — config resolution |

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

## 10. Hunch picks; code counts

The judgement/arithmetic split #555 §7 requires, and the contraction its done-when (10) and (11)
measure.

### 10.1 The division, and why it is load-bearing

| | Who | Decisions |
|---|---|---|
| **Picks** | Hunch | which results to open; whether the evidence answers the question or needs another query; which query variant to run next |
| **Counts** | code, deterministically | the §5 rate cap and its wait; retries; the §6 truncation and omission marks |

**A judgement model must never be the thing deciding whether a cap was hit, whether a retry is
allowed, or whether a page was truncated.** Those are mechanical facts, and they are auditable only
because they are computed. A model that estimates "about four pages" has not measured anything, and
one that decides for itself whether it is under the rate cap has removed the cap.

The converse is why Hunch is here at all: "is this the right page", "is this enough", "what next"
have no closed-form answer, and code that guesses produces either a rigid script or a confident
wrong answer.

**Degradation is defined, not incidental.** If Hunch is unavailable — none provisioned, the child
absent, or the judge returning no verdict — **the counting still happens and the tool still
works**; only the picking degrades, to the plain path of §10.2. A Hunch-less search that returns
results is a **success**, not an error, and must not be reported as one.

### 10.2 The plain path is what ships

Every Hunch integration in Jack, this one included:

1. **Behind a flag, off by default.** The plain path is the behaviour unless the flag is set; a Hunch
   regression must not be able to silently change what the model sees.
2. **Kept only on an A/B win** (§10.5) — measured on the three numbers, not judged by feel.
3. **Removed if it loses.** The flag and the code come out together; a flag left on with no measured
   win is a permanent cost with no benefit.

This does **not** say a provisioned judge turns the picker on. Hunch being present in an install
carries no implication here: this flag is the search integration's own, and it defaults off even
where the judge is fully provisioned.

### 10.3 Vision — Hunch may look, when the configured model can see

Text extraction stays the default: it is cheap, auditable, and enough for most pages. Some decisions
cannot be made from extracted text, and forcing them through it produces confident nonsense. For
those, Hunch may take a **page screenshot** and decide from the image:

- **Is this the right page?** A consent interstitial, a paywall, a cookie wall, a "before you
  continue" gate or an error page can extract to text that reads like content. A screenshot
  distinguishes "this is the article" from "this is the wall in front of it" — the difference
  between a correct answer and a plausible invented one.
- **Charts and tables**, which extract to a column of loose numbers with no axis, units or structure.
- **Image-only content** — infographics, text in images.
- **Image search results** — whether an image result is what the query meant is a visual question the
  surrounding text cannot answer.

Four rules keep this a capability rather than a licence to screenshot everything:

1. **Capability is detected from the configured main model, never hardcoded.** A hardcoded model name
   rots the moment the operator changes the gateway's model, and silently claims a capability that is
   not there. **That detection does not exist today** — §11.7 records it as a conflict rather than
   this page inventing a mechanism.
2. **Text-only is a normal path, not an error.** A main model that cannot see images must still
   search successfully; it simply cannot use this half of Hunch. An error or a degraded-warning here
   is a bug, not the fallback.
3. **Screenshots decide; they do not read.** Bulk page text still comes from extraction.
   Screenshotting every page multiplies cost — which the pages-opened axis of §10.5 exists to catch.
4. **Every screenshot is charged to the same human-pace budget as a page open** (§5), so a vision
   picker cannot quietly become a screenshot crawler.

### 10.4 The unit the A/B counts

The A/B is not reproducible unless "a page opened" is a defined unit, and the vision path makes the
ambiguity concrete: *is a screenshot a page opened?*

**One page opened = one distinct resolved page URL, for one question, from which text was extracted
*or* on which a screenshot was taken.**

Four rules make that reproducible:

- **A screenshot-only visit counts.** If Hunch looks at a page it never extracted, that is still a
  page opened. Otherwise a vision picker could screenshot fifty pages and report zero — precisely the
  evasion this axis exists to detect.
- **A screenshot on an already-counted page adds zero to this axis.** It was already paid for. It is
  still charged to the §5 pace budget (§10.3 rule 4), so it is not free — it is simply not a second
  open.
- **Deduplicate across query variants and retries**, resolving redirects to the final URL first. The
  axis measures the breadth of fan-out (§3), not HTTP traffic; one URL reached by two variants is one
  page.
- **Engine and result-list pages are not counted.** They are the query, not a result the search
  opened. Counting them would let a fan-out that issues more variants pose as opening more pages.

The count is therefore pure arithmetic over a list of *(question, resolved URL, extracted?,
screenshotted?)* — which makes it **unit-testable with no live run** (§9.1).

### 10.5 The A/B contract

The same question set is answered twice — once on the plain path, once with Hunch picking — and three
numbers are recorded for each:

1. **answer quality** — how many claims carried a URL (§3: a claim with no URL does not ship);
2. **pages opened per question** — the unit of §10.4;
3. **queries issued.**

Hunch stays only if it wins on (1) **without materially more** (2). A picker that opens more pages for
a worse answer is a loss, and measuring both is the point: closing that trade is the goal, not a side
effect of measuring it.

**The vision case is part of the same A/B, and its absence is recorded rather than skipped.** At
least one question must be answerable only from an image — a rendered chart, a table that extracts as
loose numbers, or an image result judged visually — with the screenshot kept as evidence. Three
requirements, all observable:

- the run **logs which channel it chose and why**, so a text-only fallback is visible as a *decision
  taken from the configured model*, never a silent downgrade;
- the same question is re-run with a **text-only** model and must still search successfully through
  the text-only path (§10.3 rule 2);
- the **text-only baseline is measured on that same question**, so the record states what the
  screenshot actually bought.

**If the text-only path answers it equally well, the screenshot was cost with no gain — that is
recorded as the result**, not passed by default and not omitted.

An A/B reported as "looked better" without those three numbers has not been measured.

### 10.6 Precision@5, and the relevance question the judge is actually asked

A fourth number is recorded per arm: **precision@5** — of the five results the arm was shown, how
many help answer the question. It is judged by **Hunch, never by the model that wrote the query**
(a model scoring its own query reports what it hoped for), and each result gets its own `yesno`
check.

Two rules make the number mean something, and both were violated in the first implementation:

1. **The check must carry the result.** A `yesno` check sees only its own question. Building the
   candidate text into a separate `items` map and sending the generic question instead makes every
   check in a call byte-identical, so the judge scores the *question*, not the results. Measured on
   the recorded operator rows: the old judge returned 5-of-5 on every one of five questions —
   uniform by construction. **The candidate's URL and snippet belong in the question.**
2. **The check must carry the query's constraints.** A result on the wrong domain can be topically
   perfect, so a judge told only "does this help answer the question" answers topicality while the
   row is filed under operators. The constraints the query states — `site:`, `-site:`,
   `filetype:`, a date bound — are put into the question, and a result breaking any of them is
   judged **not relevant** even when on topic.

**Their absence is not "unjudged".** A result the judge had no verdict for counts as `None`, is
excluded from the ratio, and is never scored as irrelevant; an arm with no verdicts reports `None`
rather than 0.0 or 1.0.

**The mechanical cross-check is the ground truth on operator rows.** Where the query pins a domain,
an exclusion or a filetype, whether a URL satisfies it is a fact, so it is checked independently of
the judge and reported beside it. It is checked even where Hunch gave no opinion, because
correlating the two would let the cross-check only ever confirm the judge on the rows it already
spoke about. A **date bound is not mechanically checkable** from a URL — it is a fact about a page —
so it never manufactures a verdict, and the rows that pin only a date report no mechanical number
rather than a guessed one.

**Re-measured after the fix**, on the same recorded top-5s (`results/fixed-0928`, 5 operator
questions, both arms shown the identical list):

| | relevant | ratio over shown | domain-pinned rows (15) |
|---|---|---|---|
| old judge (candidate built, never sent) | 15 | 15/25 = 0.60 | 5/15 |
| **new judge (result + constraints)** | **3–4** | **3/25 = 0.12** to **4/25 = 0.16** | **0/15** |
| mechanical cross-check | 5 | 5/20 checked | **0/15** |

The mechanical ratio is over **20**, not 25, because the unconstrained question contributes no
verdict. Its 5 hits are all from the one `-site:` exclusion row (5/5 — an exclusion is satisfied by
absence, which is why that operator never failed); the three `site:`/`filetype:` rows are **0/15**
together. So the mechanical `5` and the pinned `0/15` are one dataset cut two ways, not a
disagreement.

Two things to read correctly here. The **old** number is exactly stable across runs (15, three
times) because its checks are byte-identical: the same question gets the same answer, and a
per-question 5/5 is a coin landing the same way five times. The **new** number varies by one verdict
between runs (3, 4, 3) — it is a real judgement of five different results, so it has real variance,
and reporting a single value would overstate its precision. The range is what is claimed.

The mechanical column is over the **20** rows with a mechanical verdict, not all 25: the
unconstrained question pins nothing, so it gets no verdict and is not silently counted as a pass.

The new judge now **agrees with the mechanical check on the pinned rows — 0 of 15**, where the old
one claimed 5 of 15 relevant. The old 0.60 was the judge's prior on the question text; the 0.12 is
a verdict about the results. Neither number is engine precision: the underlying failure is that
Google did not restrict on the operator (§4.5), which is why these rows are reported as the trigger
for the escalation rather than as a quality score.


---

## 11. Conflicts between #555 and the tree at `fd90c171`

Recorded rather than resolved, per the brief. Each is a place where implementing the issue as written
would either fail or silently contradict something shipped.

### 11.1 The solver exists in Squire 1.34.6 but not in the shipped manifest

#555 §2 specifies "ask **Squire's built-in captcha solving** to solve it" as step 2, and done-when
(3) tests on it.

**The solver exists.** Squire 1.34.6 registers `playwright_captcha_solve` (plus
`playwright_captcha_answer`), and it solves both dial and Google reCAPTCHA challenges
(`captcha.js:622`, `captcha-recaptcha.js:801`). It is **opt-in on the server**: the captcha tools
appear only when `APPIUM_MCP_CAPTCHA=1` is set, which is why an unregistered solver is read as "this
host cannot solve a captcha" and takes §4's fallback rather than failing the search.

**The shipped manifest has not caught up.** `crates/jack-cli/builtin/squire-tools.json` is a
**1.31.6** capture (`ops/squire-roster-capture.py`), **33** tools, and it contains **no** captcha
tool; the word "captcha" appears there only in *descriptions*. So the model is never offered the
solver, even on a host where it is registered.

**Consequence.** The search tool calls the solver through its own host seam (§4), not through the
model's roster, so step 2 works today without a manifest edit. Regenerating the roster to 1.34.6 —
`python3 ops/squire-roster-capture.py --version 1.34.6 --out crates/jack-cli/builtin/squire-tools.json`
— is the fix that also lets the model see the solver, and it is a manifest change this page does not
make. Flagged rather than assumed, and tracked outside this page.

### 11.2 The shipped manifest tells the model to use SearXNG, and never Google

`playwright_new_tab`'s description reads, verbatim:

> Use this for: web search (always via http://localhost:8484/search?q=…, **never google.com
> directly**), opening a specific site the user mentioned …

That is the **opposite** of §3, and it ships today as part of the roster the model reads. Retiring
SearXNG therefore includes correcting this description — a manifest edit, not only a backend swap.
#555 does not list it. Flagged because a Google-first implementation that leaves this text in place
has the model reading two contradictory instructions.

### 11.3 `playwright_get_page_source` does not exist

The brief cites `playwright_get_page_source` for extraction. The 33-tool manifest has
**`appium_get_page_source`** (index 13) — the `playwright_*` family is 17 tools and has no
`*_get_page_source`. Extraction through Playwright is `playwright_evaluate` (index 21), which does
exist, or the Appium counterpart. Core should not code against a name that is not in the roster.

### 11.4 Retiring SearXNG changes a byte-pinned model-facing description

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

### 11.5 The cap that ships today is already a #544 violation

`filter_hits()` truncates with `.take(MAX_RESULTS)` (`websearch.rs:215`) and `render()` marks
nothing. So `WebSearch` today returns at most 8 hits and **says nothing about the ones it dropped** —
exactly §2.1's forbidden shape, and exactly §6.1 case 1. This is not new work introduced by the
backend swap; it is inherited, and §6.1 requires it fixed as part of this tool's contract rather than
carried forward.

### 11.6 `!1322` is not #544

The brief describes `!1322` as "#544 in progress". At this anchor `!1322` is the **#546**
image-paste-budget branch (`jack-spec/546-image-paste-budget`) and is **closed**; the #544 mechanism
page is not on it. The #544 mechanism page lives on the open `!1331` branch
(`jack-spec/rules-544-549`). Corrected so core does not go looking for a rule in the wrong branch.

### 11.7 There is no mechanism to ask the configured model whether it sees images

§10.3 rule 1 requires capability detection "from the configured main model, never hardcoded". **No
such mechanism exists in the tree at `fd90c171`**, and this page does not invent one — it specifies
what the mechanism must do and records the gap.

What was searched, and what was found:

| Probe | Result |
|---|---|
| `supports_vision`, `supports_images`, `can_see_images`, `vision_capable`, `model_capabilities`, `input_modalities`, `modalities` | **0 files** across `crates` |
| an HTTP `/models` capability call in `jack-core` / `jack-config` | **none** |
| `crates/jack-tools/src/description.rs` `DescriptionEnv::vision` (`:86`, `:135-141`) | **not this** — it is the #431 *operator bridge* rendering flag (whether to render the capture's vision-on `Read` bullet), not a query to any model |
| Squire manifest | **no page-screenshot tool** — only `appium_screenshot` / `appium_element_screenshot`; the 17 `playwright_*` tools contain no `playwright_screenshot` (§11.3's family, same gap) |
| `crates/jack-dynmem/src/judge.rs` | the judge request carries **no image field at all** — no `image`, `vision`, `multimodal` or content-part handling |

**What the mechanism must do** (required shape, unimplemented):

1. **Ask the configured model, not a table.** The answer must come from whatever `JACK_MODEL` names,
   so changing the gateway's model changes the answer without a code change.
2. **Answer a three-way question, not a boolean**: *sees images* / *does not* / *cannot be determined*.
   The third case must exist and must take the text-only path — a probe that fails must not be read
   as "yes". A capability silently assumed is exactly the failure §10.3 rule 1 forbids.
3. **Be resolvable once per session, not per query**, so a fan-out does not re-ask and so the logged
   decision (§10.5) is one decision rather than many.
4. **Log the decision and its basis** (§10.5 requires the choice be visible as a decision).

**The dependency, stated plainly:** until this lands, "vision capability detected" cannot be
implemented as written, and done-when (11)'s "proven, not assumed" is **unmeetable**. A hardcoded
yes would claim a capability that may be absent; a hardcoded no silently disables the feature. The
honest state is: **the vision half of §10.3 is blocked on this mechanism**, and the text-only path is
the only path that can ship today.

Similarly, the **screenshot tool itself does not exist**: §10.3 requires a page screenshot for Hunch
to look at, and the roster offers only Appium's screen/element capture on a mobile session. That is a
second `area::tools` dependency outside this page, recorded here so core does not assume it.

### 11.8 A grid's tile indices are not its array positions

Squire's `playwright_captcha_solve` takes `tiles: number[]` — "tile indices (0-based, row-major) to
press" — and hands them to the page **verbatim**. Its own vision path does *not* pass positions
either: it maps a position `k` back through `challenge.tiles[k].index` before sending
(`captcha-recaptcha.js:568-573`), because the capture skips a tile it cannot measure
(`if (!b) continue`) so an emitted index can skip a value.

Any caller feeding a selection back therefore has to carry the **emitted `index`**, not the offset in
the reply array. Passing `0..len` would press the wrong squares whenever a tile was skipped. This
matters to anyone who reintroduces a tile-feeding path: the solver takes indices, and it takes them
verbatim.

**The picker seam has been removed.** It used to be `TilePicker` plus `parse_grid_challenge`, a
test-only `with_picker`, and a `retry_grid` that answered a `needs_answer` grid once. §4.0.1's
no-retry ruling supersedes it, and it was never wired in production — no Jack provider adapter can
send an image to a model (§11.7), so nothing could implement it. Carrying a tested-but-unreachable
seam would leave a reader to wonder why a retry exists that the contract forbids, so the code and its
tests are gone rather than left disabled. The tile-index rule above is kept because it is a fact
about Squire's API, not about the removed code.

---

## 12. Status ledger at the anchor `fd90c171`

| Clause | State today | Evidence |
|---|---|---|
| §2 surface preserved | **implemented** — and pinned by the capture gate | `lib.rs:535`, `websearch.rs:287-307`, `description.rs:158-159`, `ops/tool-descriptions-gate.py:41` |
| §3 Google-first | **absent** — SearXNG is the only backend | `websearch.rs:1-30`, `:27-30` |
| §4 solve-then-fallback ordering | **implemented** — the solver is called first (`provider: auto`, rounds capped 1–4) and only a failure falls back; the record line is not yet emitted | `SquireHost::solve` `websearch.rs`; §4.0, §11.1 |
| §5 human-pace cap | **absent** — no rate limit anywhere in the tool | `call()` `websearch.rs:309-366` has no pacing |
| §6 truncation marked | **absent, and violated** — the cap is silent | `.take(MAX_RESULTS)` `websearch.rs:215` |
| §6.1 failed-load named | **absent** — a non-2xx is an error, but a page reader is a new path | `:386-391` is the SearXNG analogue to copy |
| §7 unreachable host named | **implemented for SearXNG**, needs re-pointing | `:379-383`, `:386-391` |
| §7.1 the endpoint setting | **`JACK_SEARCH_URL` today; replacement name open** (§7.1) | `:27-30` |
| §8 profile / no operator logins | **absent** — no browser profile exists yet | — |
| §8.1 persistence, §8.2 headed | **absent** | — |
| §10.1 Hunch picks / code counts | **absent** — no picker in the search tool; the judge itself is provisioned separately | `crates/jack-dynmem/src/judge.rs`; no search-side caller |
| §10.2 flag, off by default | **implemented** — `JACK_WEBSEARCH_HUNCH_PICK`, off unless `1`/`true`/`yes`/`on` | `search_pick.rs` (`SEARCH_PICK_KEYS`) owns the flag; the search tool no longer reads it (§4.0.1 removed the picker) |
| §10.3 vision detection from the configured model | **absent, and blocked** — and now blocked a second way | §11.7: no probe; §11.8: no adapter can send an image, and the tile-picker seam is removed |
| §10.3 page screenshot tool | **absent** | §11.7 — only `appium_screenshot` / `appium_element_screenshot` |
| §10.3 screenshots charged to the §5 pace budget | **absent** — depends on §5, which is also absent | — |
| §10.4 the page-opened unit | **defined here, not implemented** | this page; unit-testable without a browser (§9.1) |
| §10.5 A/B recorded on the issue | **RUN — no measured difference** — arm A (plain) 0.852 answer quality at 2.27 pages/question; arm B (Hunch) 0.714 at 1.86 pages/question; paired mean gap +0.034, t=0.70, 2 wins / 2 losses / 18 ties, sign test p=1.0. 44/44 rows, **0 failed opens**, 105 page opens, **0 google redirects among them**, 98% landing on a path deeper than the origin (median body 4.6k chars). The gap is inside the noise at n=22, so neither a win nor a loss is established and this does **not** satisfy done-when (10)/(11) on its own. Vision sub-case **not** run (§10.3 has no probe in the product; the instrument's own vision probe passes, but no image-only question was asked). Instrument: `conformance/ab/websearch-555/run_ab.py`, run `results/twoarm4` on the Jetson with Jack's own bundled Hunch child | #555 done-when (10), (11) |

**No conformance fixture pins the current behaviour, deliberately.** A fixture recording today's
SearXNG shapes would encode the very defects §6.1 and §11.5 name as expected output. The fixture that
should exist is the one for §2's preserved surface, which already does (`tools.json`).

## 13. Excluded by ruling

- **Compaction, collapse and snip are not recovery paths here.** H-04 is WONT. Where this page cuts
  something, it cuts with a marker (§6) and never by summarising silently.
- **Bulk querying / crawling** (§1, §5) — excluded as a behaviour, not merely discouraged.
- **Header or user-agent spoofing** (§8.2) — excluded.
- **Storing the operator's credentials in the Jack profile** (§8) — excluded.
- **A SearXNG fallback.** #555 is explicit: a build with no SearXNG anywhere must still search. So
  SearXNG is retired, not demoted to a fourth engine.
