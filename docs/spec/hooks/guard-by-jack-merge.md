# Spec: by-jack merge guard — normalise the project reference before matching (#483)

**Area:** `area::hooks` · **Issue:** #483, #486, #495 · **Status:** in-tree guard (not a reference execution)
**Seam:** shipped `PreToolUse(Bash)` hook, `.claude-local/plugins/jack-marketplace/plugins/jack-dev/hooks/guard-by-jack-merge.sh`
**Fixture:** `conformance/fixtures/hooks/guard-by-jack-merge.json`
**Self-test:** `bash guard-by-jack-merge.sh --self-test` — run by the `clean-room-guard-selftest` CI job

> This page records a **Jack-side** guard, not an observation of the reference CLI. It is the
> sibling of `docs/spec/hooks/clean-room-guard.md`: both are `PreToolUse` hard filters, and both
> were found to have a hole they had never been shown to fail on.

---

## 1. The rule this enforces, and why it lives in git

Operator rule: an MR labelled `by-jack` is reviewed and merged by the **supervisor only** — a lane
must not merge it, nor arm auto-merge (`merge_when_pipeline_succeeds`), even on a green pipeline.
The guard denies the GitLab merge API call itself, before it executes.

Until 2026-11-05 that policy existed only as an **untracked** file in the main checkout
(`.claude-local/hooks/guard-by-jack-merge.sh`, `git status` reported `??`), registered in that
checkout's `.claude-local/settings.json`. It had no self-test and no CI job. So the policy that
protects every by-jack MR was invisible to review, absent from every clone, and — as §2 shows —
broken in a way nothing could have noticed.

### 1.1 What the guard deliberately blocks beyond a merge

Measured live 2026-11-05 against MR !1157 (`by-jack`): `curl -X PUT …/projects/13/merge_requests/1157`
— a **metadata update** with no `/merge` suffix — is **denied**. That is the operator rule, not
over-blocking: a lane must not merge a by-jack MR "nor arm auto-merge (merge_when_pipeline_succeeds)",
and MWPS is set by exactly that call. The deny is therefore correct, and the wording names both acts.

Live control set measured the same day, so the boundary is on record rather than assumed:

| command | result |
|---|---|
| `PUT …/projects/16/merge_requests/1/merge` (other project) | allow |
| `PUT …/projects/dreamteam%2Fkipi/merge_requests/1/merge` (encoded, other project) | allow |
| `PUT …/projects/999/merge_requests/5/merge` (nonexistent) | allow |
| `PUT …/projects/dreamteam%2Fjackit/merge_requests/1/merge` (lookalike) | allow |
| `GET …/projects/13/merge_requests/1157/changes` | allow |
| `PUT …/projects/13/merge_requests/1157` (no `/merge`) | **deny** — MWPS, by design |

## 2. The defect: one spelling walked around the guard

The guard resolved the project with `projects/[0-9]+/…`. The same API call spelled with the
**URL-encoded path** does not match that pattern:

| command | project ref | pre-fix result |
|---|---|---|
| `curl -X PUT …/projects/13/merge_requests/1152/merge` | `13` | **DENY** |
| `curl -X PUT …/projects/dreamteam%2Fjack/merge_requests/1152/merge` | `dreamteam%2Fjack` | **ALLOW** (bypass) |

Measured 2026-11-05 against the live guard: the numeric form printed a `permissionDecision: deny`,
the encoded form printed nothing and exited 0. `projects/dreamteam%2Fjack` was confirmed to resolve
to project id **13** through the API (`id: 13`, `path_with_namespace: dreamteam/jack`), so the
bypass addressed the real project and not a lookalike. A guard that a second spelling of the same
call walks around is not a guard.

## 3. The fix: decode, then compare

The reference is percent-decoded and compared against **both** the project id and the project path,
with a `.git` suffix and case tolerated, and any namespace prefix that still names the project
accepted. The label read then uses the **percent-encoded** ref, so every spelling reaches the same
MR rather than a project the API would reject.

Normalisation happens *before* every decision that depends on the project — the fail-closed arms
included. A guard normalising in one branch and not another would just move the hole.

### 3.1 Two defects the first draft shipped, found by adversarial review

The first version of this fix passed its own self-test and was still wrong. Both defects are
recorded here because they are the failure modes of "normalise the ref", not incidental slips.

**`rstrip('.git')` widens the guard to other projects.** `rstrip` takes a character *set*, not a
suffix, so it strips any trailing run of `{., g, i, t}`: `dreamteam/jackit` → `dreamteam/jack`,
and likewise `jackt`, `jackiiii`, `jack.t`. The guard then treated an unrelated project as Jack and
read **project 13's MR of the same number** — a false deny on another team's MR, which is exactly
the widening this issue was told not to introduce. The fix is an explicit `endswith('.git')` check
so only that suffix is removed.

**`--request=PUT` walked around the mutation detector.** The write-verb test required whitespace
after `--request`, so the `=` form matched nothing and the guard exited before parsing. Same class
as #483 itself: one spelling of the same call, outside the guard. `-X=PUT`, `--request=PUT` and
the space forms are all matched now.

**Quoting inside the ref** (`projects/dreamteam%2F"jack"/…`) also slipped through, because the
guard matched the literal characters while the shell removes the quotes and requests the Jack
project. Quote characters are stripped from the ref before decoding.

### 3.2 The root cause behind all of those: matching raw shell text

The three defects above are one mistake wearing different clothes. The shell normalises a command
before curl ever sees it — it removes quotes and consumes backslashes. A guard that matches the raw
text is therefore comparing something curl will never receive:

| written | what curl receives | pre-fix result |
|---|---|---|
| `-X"PUT"` | `-X PUT` | **ALLOW** — no write verb matched, guard exited before parsing |
| `projects/dreamteam%2F\jack` | `projects/dreamteam%2Fjack` | **ALLOW** — decoded to a non-Jack path |
| `…/merge_requests/merge` (encoded) | unpinnable MR id | **ALLOW** — the fail-closed arm grepped raw text |

Each is one character away from the real call, which is the same shape as the issue itself.

The fix is to normalise **once**, up front: quotes are removed and `\X` becomes `X` for the whole
command, and every subsequent match and parse runs on that normalised copy. The fail-closed arm
shares the same decode through `refs_jack`, so it cannot drift from the main path — the earlier
version had a raw literal grep there while the spec claimed normalisation preceded every decision.

Because normalisation is applied to everything, the risk moves to **over**-denial: an escape that
means something else could make a permitted command look like a mutation. That was checked as a
separate direction — six allowed commands containing quotes and backslashes (`git\ status`,
`echo "PUT merging docs"`, a `grep` for `merge_requests`, GETs, another project's merge) all stay
allowed.

### 3.3 Draft 3 normalised the text but was still not shell-faithful

Draft 3 applied `normalize()` to the whole command and passed 25 cases — then a third adversarial
pass found four more ways in. Two were **newly introduced by normalising**, which is the lesson:
making the guard read shell text faithfully requires modelling *all* of the shell, not one rule.

| call | why it was allowed | fix |
|---|---|---|
| `curl -d '' …/merge_requests/1152/merge` | curl sends **POST** as soon as a body flag appears; the guard only looked for an explicit verb | `looks_write()` treats `-d`/`-F`/`--data`/`--form`/`--json`/`--upload-file` as a write |
| `…/merge%5Frequests/1152/merge` | the gate matched the literal word `merge_requests`; GitLab routes the encoded form identically | structure is decided on the **decoded** command (two rounds, since `%252F` is a valid `/`) |
| `glab api --method PUT projects/13/…` | `--method` is glab's verb spelling and the path has **no leading slash** | `--method`/`--verb` accepted; the `/projects/` boundary may be start-of-string or whitespace |
| `projects/dreamteam/$'\x6a'ack/…` | bash expands ANSI-C escapes (`\x6a`→`j`) *before* curl runs; `normalize` turned it into `x6a`, inventing a stranger's project | `normalize()` resolves `$'…'` with bash's own `\x`/`\u`/`\n` rules |
| `projects/$P/…`, `projects/$(…)` | the ref is computed, so no static read can know it | refuse (fail-closed) — allowing a mutation *because* it could not be read is the bypass |

The `%5F` and `$'\x…'` rows are the dangerous shape: each makes a **real** mutation look like a
different project, so the guard would not merely miss a deny — it would read the wrong MR's labels.

### 3.4 The self-test could pass without the label rule ever being reached

A third-pass finding that is not a bypass but makes every earlier green meaningless: the guard has
fail-closed arms that deny just as loudly when the API cannot be read. A **broken stub** therefore
satisfied all 15 deny expectations for free (`could not read labels … (API error)`), and `check()`
printed the label URL only on failure — so the defect was invisible.

The test now requires each deny to name a real decision arm — the label rule, an unpinnable MR id,
or a computed ref — and never the could-not-read fallback. Verified by breaking the stub on purpose:
22 cases go red instead of passing.

### 3.5 A fourth pass found shapes the normalisation still did not model

Draft 4's `-X PUT` was correct only for the spellings it happened to test. Four more shell facts
were unmodelled, and all but one allowed a real merge:

| call | why it was allowed | fix |
|---|---|---|
| `curl -X \<newline> PUT …/merge` | bash joins a **line continuation** before word splitting; left in, the verb test saw `-X` then a newline | `normalize()` removes `\\\n` |
| `M=PUT; curl -X $M …/merge` | the verb is a **shell variable**; `normalize` never expanded it | `verb_computed()` → fail closed, same rule as a computed ref |
| `curl -X PUT <other-URL> <jack-URL>` | only the **first** URL was analysed; curl acts on every one | every `merge_requests/<iid>` in the command is collected |
| `glab mr merge 1152 --yes` | no `/projects/` URL at all — glab resolves the project from `-R` or the git remote | its own arm: deny unless an explicit non-Jack `-R` |
| `# curl -X PUT …/merge` | a **comment** was analysed as code (false deny, plus a real label read) | `normalize()` strips a `#` that starts a word |

Two consequences worth stating plainly. `glab mr merge` is a *real* merge shape in this tree
(`crates/jack-core/src/dispatch.rs:1403` calls it one), so leaving it open would have left the most
natural bypass in place. And the four unmodelled shapes were all in the **allow** direction, so a
"the tests are green" reading of draft 4 was wrong four times over — which is the reason this page
records what was *not* pinned rather than only what was.

**One gate is provably redundant, and this is recorded rather than hidden.** Disabling the
`is_merge` early exit changes no outcome, because `looks_write` is already derived from the same
decoded analysis. It is kept as a cheap short-circuit, not claimed to be pinned by a test.

## 4. What is allowed, and what is deliberately not widened

Read-only GETs remain allowed in every spelling (`curl …/projects/dreamteam%2Fjack/merge_requests/1152`),
because the guard's purpose is to stop a MUTATION, not to stop information. A merge call against a
different project is also allowed: this guard protects the Jack project, and widening it to every
project would break unrelated work for no security gain. A project whose name merely *shares a
prefix* with the Jack project (`jackit`, `jackt`, `jackiiii`, `jack.t`) is a different project and is
allowed — §3.1 is how that was got wrong. #483 notes that the guard denies *every* MR PUT/POST
(undraft, pipeline run) rather than only merges; that breadth is unchanged here, by the
supervisor's instruction not to widen what the guard blocks.

## 5. The self-test, and the failures it must catch

`--self-test` runs the **real script** with a stubbed `curl` and a throwaway `HOME`, so no network
and no real token are used. One hundred twenty-two cases as of #496: 70 deny, 52 allow (it was
eighty-four as of #485, 51 deny). The conformance fixture is
**generated from the guard's own case list** (`JACK_GUARD_DUMP`), so the fixture and the test cannot
drift apart — hand-copying them had already produced a 32-vs-36 mismatch.

The stub answers labels from the URL's **project** (project 13 / `dreamteam%2Fjack` answers
`by-jack`, every other project answers `bug`), not from the MR number. That detail is what makes
the lookalike cases load-bearing: an earlier stub returned the same labels for every URL, so the
`jackit` case passed even when normalisation collapsed it onto `jack` — the test was green and the
widening was live.

A check that has only ever been seen to pass is a claim, not a gate, so the cases were
negative-controlled by mutating the guard in place:

| mutant | expected | observed |
|---|---|---|
| set `norm="$cmd"` (no normalisation at all) | the quote, backslash and encoded cases fail | 6 FAIL |
| make the label rule inert | every label deny fails | 24 FAIL |
| keep backslash-newline in `normalize()` | the split-verb case fails | 1 FAIL |
| stop stripping comments | the commented-out case fails | 1 FAIL |
| disable the `glab mr merge` arm | the four glab deny cases fail | 4 FAIL |
| disable the computed-verb refusal | the two `$M` cases fail | 2 FAIL |
| disable the co-targeted-Jack-MR check | the two-URL case fails | 1 FAIL |
| break the stub so every label read errors | deny cases deny via the fallback, not the rule | see §3.4 |

Every arm now has at least one case that goes red when it is removed. The `is_merge` early exit is
deliberately absent: disabling it produces 0 failures because `looks_write` carries the same decoded
analysis, so it is recorded as redundant rather than given a case that would pass either way.

The `is_merge` early exit is **not** in this table: disabling it produces 0 failures because
`looks_write` already carries the same decoded analysis. That is stated here rather than papered
over with a case that would pass either way.

## 6. Verified against the live API, and what a lane token cannot see

Each of these was run with the real credential against the real instance:

| command | result |
|---|---|
| `PUT …/projects/13/merge_requests/1152/merge` | DENY (`MR !1152 is labelled by-jack`) |
| `PUT …/projects/dreamteam%2Fjack/merge_requests/1152/merge` | DENY — and the reason names MR !1152's real labels, so the encoded ref reaches the same MR |
| `-X"PUT"` / backslash-ref variants | DENY |
| `PUT …/projects/dreamteam%2Fjackit/merge_requests/7/merge` | ALLOW — a different project |
| `GET …/projects/dreamteam%2Fjack/merge_requests/1152` | allow |

**Undetermined by observation:** the lane token is refused `GET /projects/:id` (403), so the numeric
id of `dreamteam/jack` could not be read back directly. That the encoded path *is* the same project
is therefore established by the MR its label read returns, not by re-reading the id — which is also
why the guard compares against **both** the id and the path.

## 7. #485: three routes that never spell a REST merge URL

#483 normalised the project reference, so every *spelling* of the same REST merge was covered. It
said nothing about a merge that never names `/projects/<jack>/merge_requests/<iid>/merge` at all.
Three such routes were filed as #485. **One of the three was already closed** — measured, not
assumed — and that is recorded first because an issue that names a gap is not evidence the gap is
still open.

### 7.1 Measurement first: what was actually still open at `323be07a`

The base guard was copied into its own directory (so `HERE` still resolved to a real script — a
copy run from elsewhere invokes a nonexistent `$HERE/guard-by-jack-merge.sh` and every case fails
with empty output, which is a broken probe and not a finding) and five probe cases were added to
its own `check()` harness, with the stub and the label read it already relies on:

| probe case (expect **deny**) | result at `323be07a` |
|---|---|
| `…/%70rojects/13/merge_requests/1152/merge` | **ok** — already DENIED |
| `…/%70rojects/dreamteam%2Fjack/merge_requests/1152/merge` | **ok** — already DENIED |
| `…/%70%72%6Fjects/dreamteam%2Fjack/…/merge` | **ok** — already DENIED |
| `curl -K /tmp/jack-merge.cfg` (no URL on argv) | **FAIL: allow** — a real gap |
| GraphQL `mergeRequestAccept` against the Jack project | **FAIL: allow** — a real gap |

So `%70rojects` was **already closed** by #483's two-round percent-decode: decoding the endpoint
words is the same operation that decoded the project ref, and the base guard's own self-test simply
never pinned that spelling. The `%70rojects` cases added here are therefore **contract pins, not gap
closures** — they hold a relied-upon behaviour where it is relied on, rather than leaving it to be
inferred from a neighbouring case. The issue text was stale on this point.

### 7.2 The two real gaps, and the honest limit on one of them

**GraphQL `mergeRequestAccept`** merges an MR through `/api/graphql` and spells neither
`/merge_requests` nor `/merge`, so every REST-shaped arm was blind to it. It is detected by
endpoint + mutation name and then **scoped the same way the REST arms are**: a named project is
decoded and compared against id and path, a **computed** project (`$P`) fails closed, and a mutation
naming **no** project also fails closed — it is still a merge, and the guard cannot tell whose.
Two word-boundary details are load-bearing, and both are pinned by allow cases: the endpoint match
is a `graphql` *segment* (so `/graphqlfoo` stays out), and the mutation match is word-bounded (so
the **read** query `mergeRequestAcceptancePolicy` stays out). A substring test would deny both; the
false deny is the worse bug, so the match is narrower than it could be.

The live endpoint is **`/api/graphql`, not `/api/v4/graphql`** — confirmed against the instance,
which answers `Invalid JSON format` at the former and 404 under the API version prefix. The cases
use the served path, and the first draft of the cases used the wrong one.

**`curl -K <file>` / `--config`** is the arm where the honest answer is not "closed". curl reads the
URL **and** the method from the file; neither appears on the command line, so no static read can
match them. The guard **does not read that file** — opening an arbitrary path named by a
model-authored command is neither safe nor this hook's job, and a file it never reads cannot be
verified. What *is* decidable is the **effective target**: curl applies `-K` at the position it
appears, so a URL that **follows** the last config flag wins and is classified exactly as it would
be without the flag, while a URL that **precedes** it can be overridden by the file. The call is
therefore refused when **no URL follows the last** `-K`/`--config` (including when there is no URL
at all).

**This is the one arm not scoped to the Jack project, and it is stated rather than hidden:** the
file that would name the project is exactly what the guard refuses to read. It fires only on a curl
whose target is unreadable. That is safe in this tree because **every in-tree `-K` call passes its
URL on argv, after the flag** — `ops/ci-watch.py`, `ops/jack_ops.py`, `ops/arm-eligible-mrs.sh`,
`tasks/standup.sh`, `tasks/ci-watch.sh` and `/tmp/jack-fleet/glapi` all do — so the fleet's own
credential shape stays allowed, and two allow cases pin exactly that (`curl -sk -K <cfg> <URL>`).
Two limits remain, and **neither is closable without reading the file**: a config that carries its
own `url =` is a *second* transfer alongside a trailing argv URL, which this arm cannot see; and a
config supplied through a **computed** argv (`O="-K f"; curl $O`) names neither the flag nor the
project to any static read. Both are on record here rather than assumed away.

### 7.3 What the new arms must NOT catch

Adding two broad arms is how a guard gets a false deny, which is a worse failure than the gap: it
stops work that is legitimate. Each of these is a self-test **allow** case, so a broad match cannot
pass unnoticed:

| shape that must stay ALLOWED | why a naive rule denies it |
|---|---|
| `query { mergeRequestAcceptancePolicy { … } }` | contains the mutation name as a prefix |
| `curl -X POST …/api/graphqlfoo -d '<merge mutation>'` | path merely contains `graphql` |
| `cat /tmp/curl` | a path that ends in `curl`, not a curl invocation |
| `echo "curl -K /tmp/c.cfg"` | a quoted mention, not a call |
| `curl -dK x …/projects/16/…/merge` | `-dK` puts `K` in the **body**; `-K` is the config flag |
| project **130**, `dreamteam/jackit` | share a prefix with the Jack project and MR, not the project |
| `curl -sk -K <cfg> <URL>` (GET) | the fleet's own shape: URL on argv **after** the flag |

The flag test is deliberately narrow for this: `-K` is `--config` while `-k` is `--insecure`, and a
clustered `-sK f` is `-s -K f` only when the earlier letters are themselves argless — so `-dK`/`-oK`,
where `K` is a **value**, cannot masquerade as the flag. A nested `bash -c 'curl -K …'` *is* judged
(the shell removes the quotes, so it arrives as `bash -c curl -K …`), with an exact `<shell> -c curl`
pattern so `grep -c 'curl -K …'` — a search for the words — stays allowed.

### 7.4 Verification, and one thing not verified

Live: `GET /%70rojects/13/merge_requests/1152` returns MR 1152's real labels, so the fully-encoded
segment is a **real** route and not a curiosity. The degenerate spellings `/%252570rojects/…` and
`/projects/%70/…` both answer **404** live, so they are not routes and no case is built on them.

The self-test was 84 cases (51 deny, 33 allow), all `ok`, exit 0, at #485; §8 records the count after
#486. The fixture is regenerated from the guard's own dump and replayed against it with 0
mismatches. Mutation testing is **incomplete**: only
M1 (disable the GraphQL arm → 5 FAIL) finished. M2 (disable the `-K` arm) timed out and M3/M4 never
ran, so **the `-K` arm's load-bearing-ness is established by its allow/deny case pairs and the
pre-change probe above, not by a completed mutant.** The final on-disk file was re-tested after that
interrupted run (84 green) rather than assumed to have been restored correctly.

## 8. #486: creating an MR was refused — a create is a write, not a merge

**The defect.** A lane became unable to open an MR at all. `POST …/projects/13/merge_requests` (no
id after the word) is a **create**: it names no existing MR and can merge nothing. The guard's
pinning step resolves an MR id before it can look at that MR's labels, so a collection POST resolved
**no id** and every arm that needs one fell into the fail-closed `could not resolve the MR id` branch.
Fail-closed was correct for a merge it could not attribute; it was wrong for a call that is not a
merge. Measured on the tracked copy at `97a1c33f`: `curl -X POST …/projects/13/merge_requests -d
'{"source_branch":"x","target_branch":"main"}'` → **deny**, message `could not resolve the MR id`.

**The split.** `merge_requests` appears in the command in exactly two shapes, and the shape decides
the path:

| shape | example | judged by |
|---|---|---|
| **collection** — nothing after the word but a query string or the end | `…/merge_requests`, `…/merge_requests?per_page=1` | the create arm |
| **member** — an id, `/merge`, `/merge_trains` or a computed segment follows | `…/merge_requests/1152`, `…/merge_requests/merge`, `…/merge_requests/$IID` | every arm above, unchanged |

A command is a create **only when every** `merge_requests` occurrence in it is collection-shaped:
one member occurrence anywhere keeps the whole command on the merge path, so
`POST …/merge_requests -d … …/merge_requests/1152/merge` is still a merge attempt and is denied.
`merge_trains` is excluded outright — an arming call there is never a create.

**What a create may not carry.** Creating is allowed because it merges nothing; *arming auto-merge
on the MR it creates* is the supervisor's act alone, and the guard keeps it that way. A collection
write is denied when it carries the auto-merge field in **any** spelling — `merge_when_pipeline_succeeds`,
`mergeWhenPipelineSucceeds`, `merge%5Fwhen_pipeline_succeeds` (the command text is decoded twice and
lowercased before matching), or in a query string — or when its body comes from a **file**
(`-d @f`, `--json @f`, `-F x=@f`), whose contents cannot be checked. `-d @f` is not hypothetical:
`ops/` and every lane's own tooling pass JSON bodies that way.

**What must stay allowed.** Creating on the Jack project (inline body, implied POST via `-d`, `--json`,
query string), creating on another project, and *reads* that merely name the field
(`GET …?with_merge_when_pipeline_succeeds=true`, `grep -rn merge_when_pipeline_succeeds ops/`) are
self-test **allow** cases. The `mwps` match is therefore only ever consulted on the create path —
never as a bare word match over the command — which is why the `grep` case is not a false deny.

**Verification.** Self-test is now **99 cases — 59 deny, 40 allow** — all `ok`, exit 0 (measured
`97a1c33f` + this diff). The fixture is regenerated from the guard's own `JACK_GUARD_DUMP` case list
(so fixture and test cannot drift) and the existing case names are preserved by command, leaving a
121-line insertion and only the `note` line rewritten. Mutation testing is again **not done** for
this arm: its load-bearing-ness rests on the paired allow/deny cases above — remove the create arm
and 7 allow cases flip to deny; remove the mwps/body-file vetoes and 8 deny cases flip to allow.

## 9. #495: a write was judged against words in OTHER commands on the line

**The defect.** The guard parsed the whole Bash command as one blob. Two decisions then read text that
another command in the same line had contributed:

- the project ref for a `projects/<ref>/merge_requests` URL ran to the next `/merge_requests` **anywhere**
  in the command, so a later segment (`; echo see …/merge_requests`) was folded into the earlier URL's
  ref; and
- every bare `merge_requests` occurrence counted as an occurrence of the create/member endpoint, so
  `; echo merge_requests` or `; cfg=$(mktemp)` in an unrelated segment could flip an `/issues` POST onto
  the merge path (or into the computed-ref refusal).

Measured on the tracked copy at `faa75222` (byte-identical to the installed live guard) with a
throwaway `HOME` — all three are **harmless issue creation** and all three were **denied**:

| command (abridged) | base verdict | reason |
|---|---|---|
| `curl -X POST --data-binary @f $API/projects/13/issues; echo see $API/projects/13/merge_requests` | **deny** | `this merge_requests create reads its body from a file (@FILE)` |
| `curl -X POST --data-binary @f $API/projects/13/issues; X=$(mktemp); echo merge_requests` | **deny** | same body-file create veto |
| `curl -X POST --data-binary @f $API/projects/13/issues; cfg=$(mktemp); echo see /merge_requests/9` | **deny** | `the project reference … is computed` |

A bare later word alone (`; echo merge_requests`, no path) was already allowed — the two falsifying
shapes are a later **URL** and a later **computed segment**.

**The rule.** Every occurrence is now classified from its **own shell token**, never by scanning
forward: a `projects/…` token ends at whitespace or an unquoted separator, the project ref is the part
before the endpoint word, and the create/member tail is the part after it. A later command therefore
cannot contribute to an earlier URL, and a bare word that is not part of a URL is not an occurrence.

**What must still deny.** The split must not launder a real merge: a merge in its own segment
(`…/issues; curl -X PUT …/merge_requests/1152/merge -d merge_when_pipeline_succeeds=true`) is denied,
and so is a URL handed to curl through a variable assigned in the same command
(`U=…/merge_requests/1152/merge; curl -X PUT $U`) — the computed-ref arm still fires because the token
it judges carries `$U`.

**Verification.** Self-test is now **105 cases — 61 deny, 44 allow** — all `ok`, exit 0 (measured
`faa75222` + this diff, stubbed `curl`, throwaway `HOME`). The six new cases replay the measured rows
above: four `allow` (the fixed false denies) and two `deny` (no laundering). The other 99 cases are
unchanged and still pass. The fixture is regenerated from the guard's own `JACK_GUARD_DUMP` list with
existing names preserved by command (49-line insertion; only the `note` line rewritten). Mutation
testing was not run for this arm; its load-bearing-ness rests on the paired cases and on the
before/after measurement in the table above.

## 10. #496: a heredoc or JSON payload that merely QUOTED the spelling was refused

**The defect.** `segments()` split the command into shell commands but printed them with no
information about **which characters were quoted**, and `normalize()` then deleted every quote. Both
steps threw away the only distinction that matters here: whether a run of characters is a COMMAND the
shell will execute or DATA it will only copy. The words `glab`, `mr` and `merge` therefore matched
inside a JSON body, inside an `echo` argument, and inside a documentation heredoc — text no shell can
run.

Measured against the tracked guard at `297e0da8` (a copy of `origin/main`) with a throwaway `HOME` and
a stubbed `curl` — seven shapes below: the first six are **data**, and all seven were **denied**:

| command (abridged) | base verdict | reason |
|---|---|---|
| `cat > /tmp/n495.json <<'EOF'` … `{"body":"… glab mr merge."}` … `EOF` | **deny** | `glab mr merge/approve targets the Jack project` |
| the same heredoc whose body quotes `curl -X PUT …/projects/13/merge_requests/1152/merge` | **deny** | `MR !1152 is labelled by-jack` |
| `echo 'probes still deny glab mr merge 1152'` | **deny** | `glab mr merge/approve` |
| `printf '%s\n' '{"body":"glab mr merge"}'` | **deny** | `glab mr merge/approve` |
| `grep -rn 'glab mr merge' docs/spec/` | **deny** | `glab mr merge/approve` |
| a documentation heredoc quoting both spellings | **deny** | `glab mr merge/approve` |
| `git commit -m "$(cat <<'EOF'` … `glab mr merge 1152` … `EOF` `)"` | **deny** | `glab mr merge/approve` |

The last row is the one that bit this MR itself: the guard denied the commit that documented it. Its
`<<` sits inside a command substitution, where the first cut of the #496 parser never looked, so the
message body was analysed as live commands — the same defect wearing a new coat, found by the guard
refusing its own author.

This is not cosmetic. The guard's own spec page, its fixture, and every close note have to contain
these literal spellings, so a lane writing that documentation through a shell heredoc was refused by
its own guard and had to route around it — the same "deny that fires on prose teaches agents to dodge
the guard" failure as #481 and #495.

**The rule.** `segments()` now classifies as it splits and emits `<full><TAB><command-only>` per
segment. DATA, never judged:

- the body of a **quoted** heredoc (`<<'EOF'`, `<<"EOF'`, `<<\EOF`) — the shell expands nothing
  inside it, so it is a file's bytes and not a program. This holds at any nesting depth: bash reads
  the body at the next newline even when the `<<` sits inside a `$( … )`, which is exactly how a
  lane passes a multi-line commit message (`git commit -m "$(cat <<'EOF' … EOF)"`). A quoted
  argument of a writer that does not execute its input (`echo`, `printf`, `cat`, `tee`, `logger`,
  `grep`, `rg`) is data the same way — except its `$( … )` and backtick spans, which DO run whatever
  the quoting around them, and which are kept.

COMMAND, still judged: an **unquoted** heredoc body (`<<EOF`, which the shell expands) — including
one inside a substitution; and the whole of any segment whose command word is an executor (`bash`,
`sh`, `zsh`, `dash`, `ksh`, `eval`, `xargs`, `source`, `.`), so a writer piped into a shell is that
shell's input, not data.

The FULL view survives for one purpose: `cross_var_url` looks for an assigned Jack merge URL and must
see text a writer merely quotes — narrowing it there would be a bypass, not a fix. `analyse()` runs on
the command-only view, so a quoted URL in a payload no longer resolves a project and an MR for the
label arm to judge.

**What must still deny.** The classification must not launder a real merge, so each new allow is paired
with a control that keeps the same spelling denied the moment something executes it: the heredoc fed
to a real `curl -d @-`, the heredoc read by `bash <<'EOF'`, `bash -c 'glab mr merge …'`,
`eval 'glab mr merge …'`, `echo '…' | bash`, `echo "$(glab mr merge …)"`, an **unquoted** heredoc
inside a `git commit -m "$( … )"`, and a real merge on the line **after** the terminator (which also
proves the body is read only up to its delimiter).

**Honest limits, stated rather than hidden.** (a) An UNQUOTED heredoc (`<<EOF`) still denies, because
the shell expands it; quoting the delimiter costs a lane one character and is what the issue's own
shape already does — pinned by two cases, plain and inside a substitution. (b) A quoted mention in a
NON-writer argument (`awk '…'`) still denies: deciding whether a program executes its argument needs
per-tool knowledge the guard does not carry, so the writer set above is exactly that boundary. (c) Only
COMMAND POSITION is recognised (a segment's first word, after `VAR=…` and `sudo`/`env`-style
prefixes); a real invocation buried inside a writer's argument is not re-analysed.

**A case that cannot fail is not a case.** The first version of the `$()` commit cases put `#496` in
the heredoc body, and `#` starts a comment in the analysed text — so the deny words were stripped
before they could prove anything, and the case stayed `allow` under a mutant that disabled the whole
heredoc-in-substitution path. The body now avoids `#`. Measured the hard way: mutation testing caught
it, reading the case did not.

**Verification.** Self-test is now **122 cases — 70 deny, 52 allow**, all `ok`, exit 0, with the
fixture regenerated from the same run's `JACK_GUARD_DUMP` list (120 pre-existing case names preserved
by command; only the `note` line rewritten). Run on the Jetson, **not** on the operator's laptop, with
a stubbed `curl` and a throwaway `HOME`. The new cases replay the measured rows above.

Mutation controls, run the same way:
- removing the classification (judge every segment in full; treat a quoted heredoc body like an
  unquoted one) turns **six** new `allow` cases red — `heredoc quoting glab merge`,
  `heredoc quoting merge URL`, `doc heredoc, both spells`, `echo quoting glab merge`,
  `printf quoting merge URL`, `grep for the glab words` — and leaves every `deny` control green;
- removing only the heredoc-in-substitution handling turns `commit msg heredoc in $()` red and
  nothing else, which is what shows that case is load-bearing rather than decorative.

`heredoc quoting mwps word` stays `allow` under the first mutant because a `cat` heredoc carries no
`merge_requests` at all; it pins the reader table, not the classification, and is not counted as a
witness. Restoring the code returned the suite to green in every run.

