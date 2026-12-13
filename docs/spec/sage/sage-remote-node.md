# Spec: the opt-in remote managed SAGE node — ownership, lifecycle, and the arm64 build

**Area:** `area::beast` (with `area::config`, `area::ci`) · **Issue:** #7 · **Status:** spec — a
contract for jack-core/jack-sage and CI to implement against. §1 records the shipped identity
primitive and the genuine gaps; §3.5, §3.7, §4, §5.3 and the whole of §6 are the unimplemented
contract.
**Authority:** operator want, 2026-11-25 — run Jack's node **and** judge on another owned host so
the laptop gets its CPU and RAM back without losing recall speed.
**Bounded by:** #207 (`sage-ownership.md`). This page may add evidence; it may not soften that rule.

> **Addresses in this page are documentation-range only** (`192.0.2.0/24`, `198.51.100.0/24`,
> `203.0.113.0/24`). Host names are roles (`fleet-host`), not the operator's real ones.

---

## 1. What already exists, and what is actually missing

An earlier slice (#691) landed the **identity primitive** and is the foundation here:

| piece | where | state |
|---|---|---|
| `RemotePin` record (`sage-remote.json` in Jack's config home) | `crates/jack-sage/src/remote.rs` | shipped |
| `probe()` — learn a key, do **not** trust it | same | shipped |
| `verify()` → named `RemoteVerdict` | same | shipped |
| `tls_config_for()` — the pin installed as the **rustls verifier**, so it gates every data handshake, not just the attach | same, `http.rs` | shipped |
| `jack sage remote add\|remove\|list` | `crates/jack-cli/src/sage.rs` | shipped |
| the own/foreign seam in the ownership check | `sage_node.rs::admission_refusal`, `remote_verdict` | shipped |
| `build-arm64` + `bundle-smoke-arm64` — **recipe only, the lane is retired** | `.gitlab-ci.yml` (dormant) | not running |
| installer arch pick by `uname -m`, failing loudly on no match | `install.sh::host_slug` | shipped, but unproven until a `linux-arm64` tarball is published |

So the *pin* is not the design work, and (§6) neither is the build. The missing pieces, and what
this page is for:

1. **What the pin is allowed to mean.** #207's three-condition test (`sage-ownership.md` §2.2) is
   written for a **local** node with a local sentinel. A remote has no local sentinel and never
   will. Left unstated, the pin becomes a second, weaker definition of "provably Jack's own" — which
   is exactly how an ownership rule rots. §3 pins down what a pin proves and what it does not.
2. **Failure policy — not implemented.** §4 is the largest gap. Verified on `main`: a remote refusal
   lands in `TransportMode::Refused` (`sage.rs:1386-1390`) and stops there. A refused *remote* is
   currently as memoryless as a refused local node — there is no fallback to `sage_node::ensure()`,
   no `recall_source` marker, and R6–R9 have no code behind them.
3. **Lifecycle on the far host — not implemented.** `SageRemoteCommand` is `Add | Remove | List`
   only (`main.rs:1349`): no `start`/`stop`/`status` (§5.3), and nothing provisions or supervises a
   remote unit. `RerankTarget::Remote::stop()` is a no-op by design (`sage_node.rs:823-825`).
4. **Second factor — not implemented.** `RemoteVerdict` has no `Stale` variant and no
   `second_factor` marker (`crates/jack-sage/src/remote.rs`), so §3.7 is entirely outstanding.
5. **The arm64 build** — a recipe existed in the **retired** GitLab lane and is reusable, but nothing
   runs it now; §6.2 is the requirement to port it into the GitHub workflows.

## 2. The two rules this must satisfy at once

**R1 (#207).** A configured brain is never **silently** swapped. The refusal must be loud and name
the address. An empty answer is not evidence of origin.

**R2 (operator).** Recall keeps working. A remote failure must not cost the session its memory, and
must not hang a turn.

They compose in one sentence, and the rest of this page serves it:

> The remote **URL** is admitted only on proof, and refused without it — but the session is never
> left **memoryless** by that refusal, and every fallback is **named**, on the pane and out of band
> when unattended.

The word doing the work is *memoryless*. R1 forbids the brain being **silently** local; it never
required the brain to be **absent**.

## 3. Ownership — what a pinned key proves

### 3.1 The primitive

`sha256(SubjectPublicKeyInfo)` of the node's leaf certificate, pinned at provisioning and required on
every attach. SPKI and not the certificate, so a re-issue keeping the key still verifies; the key and
not the chain, so a rogue CA cannot mint it.

TLS already supplies the challenge-response: the server's `CertificateVerify` signs a **freshly
generated** server random, so a recorded handshake proves nothing against a new one. `verify()` uses
that, and `tls_config_for()` installs the same verifier on the **data** channel — a pre-flight check
that then handed plaintext to an `https://` node would be theatre.

### 3.2 The record

`sage-remote.json` in Jack's own config home, beside `settings.json`: `{url, pin_sha256,
spki_der_hex, added_at}`. One record, one node — the opt-in names a single remote brain, so a
multi-entry file would hold state nothing selects between. A repository must not be able to add a
brain, so it never lives in a project directory.

### 3.3 Provisioning is TOFU **plus a human**

`jack sage remote add --url https://fleet-host:45245` learns the key, **prints** `key (spki
sha256): …`, and writes nothing until `--yes`. That is the difference between the pin and TOFU
forever: an unconfirmed learned key is silently-inherited authority.

Re-keying is a new identity, and the CLI already says so — if the origin already had a different
key, it warns explicitly rather than following along.

### 3.4 The check

`verify()` runs on **every attach**, over a successful fresh handshake, before any data call. A
non-`Pinned` verdict refuses the URL. The verifier stays installed for the life of the transport, so
a mid-session re-handshake is checked too.

### 3.5 The verdicts

The existing `RemoteVerdict` is the taxonomy and each variant is its own operator sentence: `NoPin`,
`AddrMismatch`, `WrongKey`, `Replayed`, `Unreachable`, `BadRecord`, `NotTls`.

`AddrMismatch` is load-bearing and must not be collapsed into `WrongKey`: a pin names an *address*
as well as a key, so presenting the correct key at a **different** origin is still a different
claim.

Two refinements:

- **Add `Stale`** for "the remote's own sentinel records a pid that is not alive". Distinguishing it
  from `WrongKey` matters: `WrongKey` says *someone else owns that port now*, `Stale` says *nothing
  is serving this, start it*.
- **Never** report a remote refusal with the local sentinel sentence. For a remote there is no local
  sentinel, so the local message would be false.

### 3.6 What is proven, and what is not

| row | outcome |
|---|---|
| URL configured, no pin | refused `NoPin` |
| valid pin, wrong key presented | refused `WrongKey`, naming both hashes |
| valid pin, correct key at another origin | refused `AddrMismatch` |
| valid pin, fresh handshake fails with the right key | refused `Replayed` — identity proven, freshness not |
| `http://` remote | refused `NotTls`: plaintext carries no proof |
| on-path attacker, rogue CA | pin holds — the pin is the key, not the chain |
| recorded handshake replayed | refused: the server random is fresh |
| **stolen key on a live attacker node** | **admitted** — pin alone cannot tell them apart. Mitigated only by §3.7. |
| someone with write access to Jack's config home re-pins | admitted. Stated, not solved. |

### 3.7 The second factor: the remote's own sentinel

Covering the stolen-key row needs evidence that the process is *Jack's own*, not merely that it holds
the key. The remote Jack writes `<its config home>/sage/jack-node.json` when it starts the node — the
same sentinel the local path uses. The attach **fetches it** and requires that its `addr` and `pid`
agree with what answers; a mismatch is refused.

This is the local rule reused, not a new one: for a remote node the sentinel is simply **remote
data** instead of local data, and it is fetchable only over the already-pinned channel.

If the hop cannot be read (a node build without the route), the verdict falls back to pin-only and
**says so** — `Pinned { second_factor: false }` — rather than implying a strength it did not have.

## 4. Failure policy — closed URL, open recall

### 4.1 The classification

The decision turns on **one** question: has this transport ever been admitted this session?

- **Before the first admission** — a pin mismatch of any kind. The URL is treated as **wrong** and is
  not retried blindly all session; one bounded retry at the next attach only.
- **After a successful admission** — now it is a *transport* failure (peer died, network blipped),
  not an ownership failure. The pin stands; re-attach is retried under a bounded backoff.

Conflating these is the classic bug: after a genuine `WrongKey`, retrying forever hammers the
stranger's node; before any success, a transient `Unreachable` would otherwise condemn a good pin.

### 4.2 What fail-open does

On any refusal or failure, the session gets recall from the **local** node via `sage_node::ensure()`,
and the substitution is recorded on the session as `recall_source = local_after_remote_failure`.

Fail-open **is**:

- bounded — the remote probe is `PROBE_TIMEOUT` (5 s) and the fallback starts in that turn;
- named — a visible degraded-mode line naming the verdict, on the pane;
- out of band when unattended — the #169 notice, because a sleeping operator is not reading a pane;
- sticky for the session — once local has taken over, the session stays local, so a flapping remote
  cannot cause per-turn brain switching;
- **not** sticky across sessions — the next session tries the remote again.

Fail-open is **not**:

- a silent swap (R1);
- a retry storm against a node that failed ownership;
- permission to use a *foreign* node: `Unreachable` and `WrongKey` both fall back to the local node,
  never to "whatever answered".

### 4.3 Degraded rows

| situation | recall | named as |
|---|---|---|
| pin mismatch / `WrongKey` | local | `remote refused: wrong key` + both hashes |
| `AddrMismatch` | local | `remote refused: pin is for <other>` |
| `Unreachable` before admission | local | `remote unreachable` + detail |
| transport dies mid-session | local, after bounded retry | `remote lost mid-session` |
| remote down **and** local cannot start | `keyword_only`, then one loud line | `recall degraded to keyword_only` |
| `JACK_SAGE_URL` unset | local, unchanged | — |

### 4.4 A hard floor

If both remote and local fail, recall degrades to `keyword_only` — never to silence and never to an
error the turn trips over. This is the same floor #920/#603 established, reused deliberately: an
empty recall that *says* it is empty beats a failed call.

## 5. Lifecycle on the remote host

### 5.1 The process owner is the service manager, not a lane

A lane-spawned node dies with the lane, and the point of this feature is that no laptop lane owns the
node. So the remote node is a **systemd user unit** on the far host (`jack-sage-node.service`),
started once at provisioning and enabled at boot.

The unit runs `sage-gui serve` in a **dedicated scope with its own `MemoryMax`** — never a lane's,
never the default. `MemoryMax=8G`, `MemorySwapMax=0`, matching the local #241 shape.

### 5.2 #241's ranking still holds, and this is why

#241 put the node at `oom_score_adj` 200 and raised every other scope member to 1000, so a cap that
runs out spends the judge and not the brain. It applies that ranking from the **node's own readiness
signal** (`demote_from_sentinel`), and again on attach.

That matters here: the hooks are **agnostic to the spawner**. They fire off the node's readiness and
each attacher's claim, so a systemd-started node gets the same ranking a lane-started one got, without
this feature re-implementing it. The unit must therefore **not** pass
`--property=OOMScoreAdjust` — systemd rejects that property (§#241), and passing it would look like
the ranking was configured while the real mechanism sat elsewhere.

### 5.3 Verbs

`jack sage remote start|stop|status` drive `systemctl --user` on the far host over SSH, each with a
timeout and a non-zero exit on failure:

- `start` — idempotent; prints the pid and the port set;
- `stop` — stops the unit only. It must **not** stop anything else;
- `status` — unit state, pid alive, the sentinel's pid agreeing, and `verify()` of the pin.

Absent `start`/`stop`, an operator can use `systemctl --user` directly; the verbs are a convenience,
not a requirement of the contract.

### 5.4 What must not be touched

The live local node (`~/.sage-beast`), the far host's *other* services, and any node the operator
started by hand. The unit owns only its own scope.

## 6. The arm64 build — a known recipe in a lane that no longer runs

> **This section is stale in one direction and still open in another.** A `build-arm64` and a
> `bundle-smoke-arm64` existed in the retired GitLab lane, so the *recipe* is known — but nothing
> currently proves an arm64 bundle builds or runs (§6.1). §6.2 is the whole requirement: port both
> into the GitHub workflows. The original text is kept because its reasoning still governs.

The premise at the time was that the bundle shipped two platform shapes and neither fit:

| job | artifact | runs in a Linux arm64 container? |
|---|---|---|
| `build` | `jack-*-linux-x64.tar.gz` (x86_64 musl) | only by emulation |
| `build-macos` | `jack-*-macos-arm64.tar.gz` (darwin) | no — wrong kernel |

An arm64 Linux host therefore ran the x86 binary under emulation, and the whole point was to stop
spending the host's CPU.

### 6.1 What exists, and why nothing proves it today

Both jobs exist in `.gitlab-ci.yml` — but **GitLab is retired** (the `gitlab` remote is
`DISABLED-gitlab-is-retired`), so neither job runs anywhere now. The recipe is known; it is not
evidence.

- `build-arm64` targets `aarch64-unknown-linux-musl` **natively**, the same musl-static shape as the
  x86 artifact, and refuses to build when `bundle.lock` names no `PYTHON_RUNTIME_ARM64_URL`/`SHA256`
  — an arm64 bundle without an arm64 interpreter being the defect the job exists to prevent. The
  arm64 interpreter pins are still on `main` in `bundle.lock` and are reusable as-is.
- `bundle-smoke-arm64` is the acceptance: it installs that tarball on the same architecture and runs
  the judge through the **bundle's own** pinned interpreter, under `env -i` with a PATH carrying no
  `python3`. A wrong-arch interpreter goes red there rather than on a fleet host.

`install.sh::host_slug` already picks by `uname -m`, maps `aarch64|arm64` → `linux-arm64`, and
`die`s on no match. The mapping is correct and needs no change — but see R11: it is a branch that
never runs until some release actually publishes a `linux-arm64` tarball.

### 6.2 The requirement — both jobs, in the GitHub workflows

This is the whole of the remaining work, and it is two jobs plus one slug, not one build:

- **`pr-gate.yml`** gains `bundle-smoke-arm64` (and, if the x86 twin exists, its
  `bundle-session-smoke` counterpart), so the tarball is proven to install and run on arm64 on every
  MR rather than only at release time;
- **`release.yml`** gains `build-arm64` and produces `jack-v<ver>-g<sha>-linux-arm64.tar.gz`;
- the publish step's loop becomes `for slug in linux-x64 linux-arm64 macos-arm64`, keeping the same
  fail-loudly-on-missing shape the other two already have;
- the `release` job's `needs:` gains both new jobs, so a missing arm64 tarball refuses a partial
  release instead of publishing an x86-only one.

**Runners.** No workflow names an arm runner label today, so this needs one. The public repo gets
GitHub-hosted `ubuntu-24.04-arm` runners for free — use that rather than the self-hosted
`[self-hosted, linux, ARM64]` the retired GitLab lane used, so no fleet capacity is spent and
nothing depends on the internal-only runner. Gates elsewhere in `pr-gate.yml` that assert "exactly
one artifact per platform", and the `changes` filter's platform patterns, may need a third arm or
they will red on the new artifact rather than the new compile.

## 7. Latency budget and the measurement plan

No loopback recall latency is recorded on any page I could find, so the budget is stated **relative**
and the baseline is the first thing the plan measures.

**Budget.** Recall runs per turn, so the added cost is what matters. On a wired LAN, TLS 1.3 adds one
RTT plus negligible CPU:

- added **p50 ≤ 5 ms**, added **p95 ≤ 20 ms**, added max ≤ 100 ms;
- the **cold attach** (handshake + `verify()`) is once per session and is measured as its own arm
  rather than folded into recall;
- anything above the p95 budget is a spec failure, not a tuning knob — the operator asked not to
  *lose* recall speed.

**Plan.** One script under `bench/`, run from the laptop through the real `jack-sage` client (not
`curl` — the pin verifier is part of the cost):

1. fixed corpus + fixed query set, seeded;
2. `n=40` per arm, arms **alternated** to cancel drift;
3. record the client's own p50/p95/max and byte counts;
4. three arms: loopback, remote, remote-cold-attach;
5. the same run repeats with the judge loading concurrently, since the judge's growth is what #241
   exists for and an idle-host number would be flattering.

Reported as a table with the seed and the load average, so it is reproducible.

## 8. Acceptance tests

Each names the failure it guards. Rows marked **live** need a reachable node on the build host; the
rest are hermetic.

| id | assertion | guards | status |
|---|---|---|---|
| **R1** | a pin for `https://192.0.2.10:1` with a nil key refuses `WrongKey` and names both hashes | the wrong node being adopted | **satisfied** — `a_wrong_pinned_key_is_refused` |
| **R2** | a valid key presented at `192.0.2.11` is `AddrMismatch`, not `Pinned` | pin reuse across origins | **satisfied** — `an_address_mismatch_is_refused_without_dialling` |
| **R3** | `http://192.0.2.10:45245` is `NotTls` | proof-free plaintext | **satisfied** — `a_plaintext_url_is_refused_before_any_pin_lookup` |
| **R4** | a replayed transcript is `Replayed`, not `Unreachable` | the distinction #691 exists to draw | partial — arm exists, no replay fixture |
| **R5** | **live:** the sentinel's pid is dead → `Stale`, and the node is treated as not running | a zombie pid reading as alive | **outstanding** — no `Stale` variant |
| **R6** | remote refusal falls back to the local node **in the same turn**, within the probe timeout | the turn hanging | **outstanding** |
| **R7** | the fallback is present on the pane **and** in the unattended notice | a silent swap | **outstanding** |
| **R8** | after a fallback the session stays local for its life, even once the remote recovers | per-turn brain switching | **outstanding** |
| **R9** | remote **and** local unavailable → `keyword_only`, one line, no error | silence | **outstanding** |
| **R10** | the remote node's `oom_score_adj` is 200 and the judge's is 1000 **when systemd started the node**, not a lane | #241 being lost on the new spawner | untested — hooks are spawner-agnostic (`demote_from_sentinel`, `sage_node.rs:9330`), no unit exists to test |
| **R11** | `uname -m` on arm64 and an x86-only artifact present → the installer fails loudly | a non-executable bundle | mapping correct (`install.sh::host_slug` `die`s on no match), but a **dead branch** until a `linux-arm64` tarball is published — satisfied only once §6.2 lands |
| **R12** | `jack sage remote status` exits non-zero when the pin does not verify | a green status over a refused node | **outstanding** — no `status` verb |

R6–R8 are the ones that make "fail-open" true rather than claimed; R10 is the one that would
otherwise fail silently months later. R1–R3 need no implementation work — they are here so a
regression has somewhere to live. R11 is not in that group: its installer mapping is correct, but it
only becomes a live assertion once §6.2 publishes a `linux-arm64` tarball.

## 9. Out of scope

- multi-node failover (one remote, one pin);
- failover **between** remotes;
- remote *judge-only* with the node still local (a different feature, and it does not free the
  laptop);
- the encrypted transport's own confidentiality — that is TLS, not this page;
- entitlement: the pin says *which node*, never *may this caller write*. That stays SAGE's per-agent
  auth.

## 10. Open questions for the implementer

1. Does the node expose a read-only route the sentinel hop (§3.7) can use without a new one? If not,
   add one — but a new route is a node-version dependency and must degrade to `second_factor:
   false`, never to a refusal.
2. `JACK_SAGE_ON_REMOTE_FAILURE=local|keyword_only|refuse` — does the operator want `refuse` at all,
   given it is the only arm that costs memory? Default `local`.
3. Retention of `empty_escapes`-style counters across a fallback: should a remote failure reset the
   per-session degradation budget, or count against it?
