# Darwin liveness: the `/proc` dependency inventory

**Area:** `area::spec` (cross-cutting platform) · **Issue:** #357 (step 3, "`/proc`-free process checks")
**Status:** measured inventory at `a718fda6`; §2 is PROPOSAL. §3.1 carries the first executed darwin census at
`19398e59` (census-branch head, measured before it landed). §3.2 records the **pre-fix control** rows: the first
`test-macos-census` row on a main-branch pipeline is `113092` @ `239be6ba`, and it is red — the same 13 reds as
§3.1 — with a determinism reproduction at `113245` @ `6714d325`. §3.3 records the post-fix **branch** census: 8
of the 13 cured, 5 still red at `eaec8325`/`a5bce9d0`, which is not the gate. §3.4 records the **gate** row —
the harness-port head `114373` @ `47380b40`, and its merged tree on main `115007` @ `061b97b3` (whole-tree
identity) — where the arc reads 13 → 5 → 1 on main, the last red being the declared ETXTBSY divergence, not a
`/proc` red. §3.4 also carries the rung's reproductions at main's next tips, `115051` @`737b9c6e` and
`115679` @`2181e5fe`; the **terminal** rung `115327` @`a4d3f0cf` (`!834`'s head *at run time*, base `737b9c6e`) is the first
`all-suites-green (fail=0 unmeasured=0)` census, reproduced at the moved head `115939` @`8e02f023` — but it is green
because the ETXTBSY divergence became an **assertion**, not because darwin changed; and the census's **eighth** arm
(`sandbox`) at `115159` @`3f6f502f`
and `115635` @`5d1235e5` — green, but a platform-neutral lib arm whose 12 tests predate `!836`, not a darwin
sandbox measurement. `115635` is also the **first darwin trace that carries the ETXTBSY panic message** —
`ExitStatus(unix_wait_status(0))`, i.e. the spawn returned `Ok` and the child exited 0 — which turns §3.1's F4
inference into a measurement: on darwin the test's premise does not hold. **Nature:** a reading of Jack's **own** source,
not reference behaviour — no reference fixture is owed.

**Anchor: every cite on this page is measured at `a718fda6`** (`docs/spec/platform/darwin-liveness.md` has no
earlier rev). `a718fda6` is main's merge commit for !819 (parents `6c4e9f05` + `74150254`). This page is
observation at that rev; §2 is **PROPOSAL**, not observed behaviour.

Post-anchor main advanced to `008513c7` (6 commits): that delta touched four paths
(`crates/jack-core/src/agent.rs`, `crates/jack-core/src/read_ledger.rs`, two provenance pages) and **none of
them is in the `/proc` set below**, so every §1 row was also true at `008513c7`. Main then moved to
`6ca23e2b` (merges of `jack-core/348-disallowed-tools` and `work/308-race-free-port-test`), and that delta
**does** touch a `/proc`-set file — `crates/jack-cli/src/sage_node.rs` — but only inside `mod tests`
(`:1421–1465`: the `#308` port-selection test, which lost its post-selection free-ness re-probe and was
renamed). The `/proc` helpers are byte-identical at `6ca23e2b` (`fn is_alive` :303, `fn proc_starttime`
:310), so every §1 row is also true there; only the unit-test line numbers below `:1465` move (+4). Cites stay
pinned at `a718fda6`; the `:1500`s cites in §3.1 are pinned at `19398e59`. Re-anchor, never reuse numbers
across revs.

**Main then carried the product-side S3 cure, and that is a semantic change, not a line shift.** At
`2c8471c9` — main's `!828` merge, whose first parent `b145aead87` is the `!825` merge — `crates/jack-cli/src/
sage_node.rs` (1624 lines) has a three-way split that does not exist at `239be6ba`, where the file has
**zero** `macos` cfg lines: `fn is_alive` is `#[cfg(any(linux, android))]` `/proc/<pid>` at **:305** and
`#[cfg(not(…))]` `kill(pid, 0)` (with the `pid > i32::MAX` refusal) at **:313**; `fn proc_starttime` is
`/proc/<pid>/stat` at **:329**, `#[cfg(target_os = "macos")]` `PROC_PIDTBSDINFO` at **:345**, and a
`#[cfg(not(any(linux, android, macos)))]` fallback at **:370**. So the `:303` / `:310` cites above are true
at `a718fda6`, `6ca23e2b` **and** `239be6ba`, and **stale at `2c8471c9`** — re-anchor there, never reuse.

**The test harness did not move with the product, and that split is what today's main measures.** At
`2c8471c9` the harness files still probe the filesystem: `sage_node_signal.rs` is blob-identical at
`a5bce9d0` and `2c8471c9` (`9abc9b8e`; `alive()` at :125, `/proc` at :126, precondition asserts at
:177/:253) and `sage_setup.rs` still writes `node_alive_seen` from `/proc/<node_pid>` at :145 (read at
:193). So current main carries **ported product, unported harness**; !831's premise stands at `2c8471c9`,
and none of §1's production rows may be quoted as current without that split.

## §0 Method and non-findings

Search set: `git grep -n '/proc' a718fda6 -- 'crates/**'` → **32 matching lines, 10 files**. Because a helper
can hide the literal, the set was cross-checked by name (`fn .*alive`, `fn .*pid`, `fn .*proc`) and by
alternative mechanisms (`sysinfo`, `procfs`, `sysconf`, `/sys/`, `current_exe`).

Findings that bound the count:

- **No `procfs`/`sysinfo` crate** anywhere in `crates/**/Cargo.toml` — every `/proc` path is a literal inside
  one of the five production helpers below or in tests.
- **No `/sys` read and no `sysconf` call** feeds any predicate.
- `current_exe` appears twice (`crates/jack-dynmem/src/judge_child.rs:103`, `crates/jack-sage/src/wire.rs:643`);
  it is a portable std API, not a `/proc` dependency.
- The sandbox's `/proc/self/{setgroups,uid_map,gid_map}` writes (rows C1–C2) are **namespace setup, not
  liveness**, and are entirely behind `cfg(all(target_os = "linux", feature = "linux-sandbox"))`. They are
  listed so the inventory is complete, and marked out of scope rather than silently dropped.

Counts: **5 production rows (A), 4 test rows (B), 2 Linux-only-gated rows (C)** — plus three **bin-unit** test
rows (**B5**) that this grep-and-name inventory missed and a real darwin run found (§3.1).

## §1 Measured inventory

Every row is a path construction under `crates/**` at `a718fda6`, with the predicate it feeds and what consumes
the answer.

### A. Production

| # | Site | Path built | Predicate | Consumers (what the answer decides) |
|---|---|---|---|---|
| **A1** | `crates/jack-cli/src/sage_node.rs:303` (`fn is_alive`, :304) | `format!("/proc/{pid}")`, `.exists()` | "pid has a procfs entry" | Liveness gate for the node and its attachers: `process_matches` (:320–327); `node_is_jacks` (:571, "is the node on Jack's address Jack's own"); `live_attachers` (:699, drops aged-out claims); `stop`'s stale branch (:777); `stop_locked` (:941, the gate before any `SIGTERM`); `stop_pid`'s disappearance poll (:973 and :980). Unit tests :1510–1511. |
| **A2** | `crates/jack-cli/src/sage_node.rs:310` (`fn proc_starttime`, :311) | `format!("/proc/{pid}/stat")` | field 22 (`starttime`), parsed as token index 19 after the **last** `)` (:313–315) | PID-reuse identity check: `process_matches` (:325) requires live **and** `starttime` equal; `self_attacher` records it (:333); the sentinel's `"starttime"` field is written from it (:1094). A recycled pid must not read as the original node (#218 item 4). |
| **A3** | `crates/jack-cli/src/peer.rs:196` (`fn current_uid`, :197) | `"/proc/self"` metadata, `.uid()`, fallback **0** (:198–199) | "this process's effective uid" | Per-uid socket directory: `PeerInbox::socket_path(default_socket_dir(current_uid()), pid)` (:105) — the `/tmp/jack-<uid>` naming. |
| **A4** | `crates/jack-peer/src/inbox.rs:200` (`fn current_uid`, :201) | `"/proc/self"` metadata, `.uid()`, fallback **`u32::MAX`** (:202–203) | "this process's effective uid" | (a) stale-socket reaping: only sockets owned by our uid are unlinked (:75); (b) the expected uid handed to `authorize_peer` (:154), whose `SO_PEERCRED` body is `#[cfg(target_os = "linux")]` (:226–258) with a non-Linux no-op arm (:258–261). |
| **A5** | `crates/jack-core/src/dynmem.rs:449` (`fn rss_kb`, :450–452) | `"/proc/self/status"`, line `VmRSS:` | resident set size in KiB, or `None` | One diagnostic line: `RESIDENT-STATS … rss_kb=<n\|na>` (:440–442). The function doc already says "Diagnostic only — nothing in the turn path depends on it" (:446–447). |

Note A3/A4: the two `current_uid` fallbacks disagree (0 vs `u32::MAX`) — two different guesses at "unknown uid"
for the same failed read. This matters for §2 because the darwin replacement has no failure path.

### B. Tests (same `crates/**`, they gate CI)

| # | Site | Path built | Predicate | Consequence on darwin |
|---|---|---|---|---|
| **B1** | `crates/jack-cli/tests/sage_later_agent.rs:423` | `format!("/proc/{pid}")`, `.exists()` | `fresh_live = (pid, n) -> n >= 1 && <proc entry exists>` | Feeds `wait_sentinel` (:386–400), which **panics** at its deadline (:397). On darwin the predicate is always false, so the test fails at "timed out waiting for the first run to start its node" **even when the node is up** — the defect class named in the lane brief. |
| **B2** | `crates/jack-cli/tests/sage_node_signal.rs:126` (`fn alive`, :127) | `format!("/proc/{pid}")`, `.exists()` | "process exists" | Guards `sigterm_runs_the_teardown`'s precondition (:177) and drives `wait_gone`'s exit poll (:134). |
| **B3** | `crates/jack-cli/tests/sage_node_signal.rs:184` | `format!("/proc/{pid}/status")` | first `State:` line | **Failure-path diagnostics only** — it enriches the panic message when jack does not exit. Not a verdict. |
| **B4** | `crates/jack-cli/tests/sage_setup.rs:145` | `format!("/proc/{pid}")`, `.exists()` | `node_alive_seen` set by the proc check | Asserted at :192–195: "the sentinel's node pid was never a live process". On darwin the flag stays false and a healthy setup run fails. |

### C. Linux-only, already gated (out of S3 scope — listed for completeness)

| # | Site | Path built | Gate |
|---|---|---|---|
| **C1** | `crates/jack-sandbox/src/linux.rs:196`, `:199`, `:202` via `write_proc` (:238) | `/proc/self/setgroups`, `/proc/self/uid_map`, `/proc/self/gid_map` | Module is `#[cfg(all(target_os = "linux", feature = "linux-sandbox"))]` (`lib.rs:256–258`). Namespace **setup**, not liveness. |
| **C2** | `crates/jack-sandbox/tests/escape_suite.rs:184` | attack string `cat /proc/self/root/etc/shadow` | Whole test file is `#![cfg(all(target_os = "linux", feature = "linux-sandbox"))]` (:20). Not compiled on darwin. |

## §2 Replacement contract — **PROPOSAL**

Nothing in this section is observed on darwin. Each row states the mechanism, whether behaviour is
**PRESERVED** or **DEGRADED**, and names the degradation in words where it is degraded. Where the exact API is
not provable from the sources at hand, the row says **UNRESOLVED** rather than inventing a signature.

### R-A1 — `is_alive` → `kill(pid, 0)`

```rust
// PROPOSAL
fn process_alive(pid: u64) -> bool {
    pid > 0
        && pid <= i32::MAX as u64
        && (unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}
```

**PRESERVED**, including the zombie caveat: an exited-but-unreaped process still accepts signal 0 exactly as it
still owns a `/proc/<pid>` entry, so `wait_gone`'s documented reason for existing (`sage_node_signal.rs:129–133`)
is unchanged. Two details must not be dropped, because they are where a naive translation diverges:
1. **`pid > 0` guard.** `kill(0, 0)` probes the *caller's process group* and returns success, so a malformed
   sentinel with `"pid": 0` would read **alive**; on Linux `/proc/0` does not exist and reads **dead**. Same
   for a `u64` that overflows `pid_t`.
2. **`EPERM` counts as alive.** It means "the process exists but is not ours to signal" (e.g. a root-owned
   node). Treating it as dead would let `stop_locked` skip a live node and let `node_is_jacks` deny a node that
   is genuinely Jack's.

`libc` is already a dependency of both crates (`crates/jack-cli/Cargo.toml:77` and `:88`;
`crates/jack-peer/Cargo.toml:19`), and `libc::kill` is already used at `sage_node.rs:958`, `:978`,
`sage_node_signal.rs:165`. No new dependency.

### R-A2 — `proc_starttime` → `proc_pidinfo` / `sysctl` — **UNRESOLVED (API), contract stated**

Darwin has no `/proc/<pid>/stat`. Two candidate mechanisms, neither asserted here as a working call:

- `proc_pidinfo(pid, PROC_PIDTBSDINFO, …)` → `proc_bsdinfo.pbi_start_tvsec` / `pbi_start_tvusec`.
- `sysctl({CTL_KERN, KERN_PROC, KERN_PROC_PID, pid}, …)` → `kinfo_proc.kp_proc.p_starttime`.

**UNRESOLVED:** which symbol set the pinned `libc` exposes on `macos-arm64`, and under what exact field names.
The deciding measurement is a compile of the darwin arm in a `macos-arm64` build row — a doc read cannot settle
it, and a guessed signature would be worse than this gap.

Platform-independent requirements, whichever is chosen:

1. **Produce and compare with the same function.** The sentinel is written and read on one machine within one
   boot, so the value never needs to be comparable with a Linux `starttime`. Do not normalise across OSes.
2. **Unique per (pid, incarnation).** A recycled pid must yield a different value, which is the whole purpose of
   #218 item 4.
3. **`None` on read failure** keeps `process_matches`' fallback (:326) intact for older
   sentinels.

**DEGRADATION if unattainable:** liveness on darwin collapses to bare `kill(pid, 0)` and the pid-reuse identity
check is lost — a recycled pid could be mistaken for the original node, and `stop_locked` could `SIGTERM` a
stranger. That is the exact defect #218 fixed on Linux, so if S3 ships this way it must be stated in the code
doc, not just in this page.

### R-A3 / R-A4 — `current_uid` → `geteuid()`

```rust
// PROPOSAL
fn current_uid() -> u32 { unsafe { libc::geteuid() } }
```

**PRESERVED.** The literals' own comments say `/proc/self` is "owned by the effective uid", so `geteuid()` is
the same value by construction. There is no std equivalent (no `geteuid` in `std`), and both crates already
depend on `libc`. This also removes the 0 vs `u32::MAX` disagreement in A3/A4, because the replacement has no
failure path.

**Already-existing darwin degradation, not caused by this change:** `authorize_peer`'s uid check is a no-op off
Linux (`inbox.rs:258–261`, stated in its doc :220–224). S3 must not be read as fixing peer authentication on
darwin; that is a separate, already-declared limit.

### R-A5 — `rss_kb` → Mach task info, or an explicit `None`

Candidates (neither asserted): `proc_pidinfo(PROC_PIDTASKINFO).pti_resident_size` (bytes) or
`task_info(mach_task_self(), MACH_TASK_BASIC_INFO)`. **UNRESOLVED** as with R-A2.

**EXPLICIT DEGRADATION available at zero risk:** leave the darwin arm returning `None`. The existing pipeline
already prints `rss_kb=na` (:440), the function doc already admits `None` "where that file does not exist"
(:446–447), and nothing in the turn path reads it. State it in words: **"no RSS on darwin ⇒ dynmem reports
`na`, not `0`."** Owner: core (dynmem), per the lane split.

### R-B1 / R-B2 / R-B4 — tests use the same predicate as production

Replace the three `/proc/{pid}` closures with the `kill(pid, 0)` predicate. One caveat: these are **integration
tests** (`crates/jack-cli/tests/`), which link the crate as an external library, so a `pub(crate)` helper in
`sage_node.rs` is not visible. Either export one helper (`pub fn process_alive`) or keep a one-line copy in a
shared test module — do not let three hand-copied variants drift. **PRESERVED** on darwin.

### R-B3 — `/proc/<pid>/status` state read

Delete it, or print `State: unknown (no procfs on darwin)`. **EXPLICIT DEGRADATION** of a failure-path
diagnostic string only; the test's verdict does not depend on it (:180–196).

### R-C1 / R-C2 — no change

Linux-gated; absent on darwin by construction.

## §3 S3 acceptance condition

S3 is done when **all of §1 is either replaced or explicitly, visibly degraded** in `crates/**`. Concretely:

1. **No reachable `/proc` left.** `git grep -n '/proc' <rev> -- 'crates/**'` returns only rows C1–C2 (both
   `cfg`-gated Linux) and doc comments that say "no procfs on darwin". Any new `format!("/proc…")` outside a
   Linux gate is a regression.
2. **A1 replaced** with the `kill(pid, 0)` helper, carrying the `pid > 0` and `EPERM` details from §2.
3. **A2 either replaced, or degraded with the words from §2 in the code doc** (pid-reuse check lost).
4. **A3/A4 replaced** with `geteuid()`; the two fallbacks deleted.
5. **A5 either replaced, or `None` with `rss_kb=na` documented as the darwin report.**
6. **B1–B4 replaced or degraded**; `sage_later_agent`, `sage_node_signal`, and `sage_setup` must pass on
   darwin, not skip.
7. **Stale comments updated in the same MR** — otherwise the tree still asserts Linux:
   `sage_node.rs:31`, `:302`, `:307`, `:956`; `registry.rs:88–92`; `peer.rs:194–195`; `inbox.rs:198–199`;
   `dynmem.rs:446–447`. A code change that leaves "the cheap liveness probe (Linux)" in place fails this item.
8. **A darwin row that RUNS the tests.** Status: **SUPPLIED.** The row is `test-macos-census`
   (`.gitlab-ci.yml:1691` at `239be6ba`: `stage: test`, `needs: []`, `allow_failure: true`) and it executes
   the `jack-peer` lib, the `jack-core` dynmem filter, the `jack-cli` **bin** unit suite, and all four
   integration targets on `macos-arm64`. It first ran from the census branch (`19398e59`, job `112720`,
   §3.1) and landed with the !821 merge `239be6ba`; the first row to run from a main-branch pipeline is
   `113092` in pipeline `7101` (§3.2), with a determinism reproduction `113245` @ `6714d325` (§3.2). Those
   rows reproduce the **same 13 reds** as §3.1, so at `239be6ba` items 2–7 are uncured: that main tree
   yields the same reds. It is the pre-fix control, not a green. The post-`!825` control at
   `b145aead87` (`114273`, §3.3) reads **5 reds** — the same five harness rows — which moves item 6 but does
   not close it: item 6 wants those four integration targets **passing** on darwin, and they still fail on
   their own `/proc` probes. A green `build-macos` still cannot close S3 either: it executes no test binary.

## §3.1 First executed darwin census — measured at `19398e59`

**Anchor: this section is measured at `19398e59`** (census-branch head of MR !821, which has since merged as
`239be6ba`), *not* at `a718fda6`. Every `file:line` below is a cite at `19398e59` — and that rev predates the
`#308` rename noted at the end of this section, so do not reuse these numbers at main. Run: job **`112720`** `test-macos-census`, pipeline **`7086`**,
runner `fdef-mac-mini` (`macos-arm64`), `status=failed`, `allow_failure=true`, `duration=261.49 s`,
`finished_at=2026-10-28T09:28:47.764Z`, rustc 1.99.1 / Python 3.9.6 (`/usr/bin/python3`).

**Read rule — `fail=` is a flag, never a count.** The verdict line is
`=== CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0) ===`. `fail=1` is set on exactly one branch: a suite
printed a `test result:` line **and** its cargo exited non-zero (`.gitlab-ci.yml:1745–1748` at `239be6ba`).
So it means "at least one suite that actually ran tests did not pass", never "one test failed"; **six** suites
did here. Count reds only from the per-suite `test result:` lines. `unmeasured=<n>` *is* a count, and it is
the number of suites that emitted no `test result:` line at all (a compile error, a missing tool, or a hang) —
those are UNMEASURED, never green and never red.

**Read rule — `some-suite-red` outranks `unmeasured`.** The verdict word is assigned in a fixed order:
`FAIL` is tested before `UNMEASURED` (`.gitlab-ci.yml:1771–1773` at `239be6ba`). A run with both shows
`some-suite-red`, and the unmeasured count survives only in the tuple `(fail=N unmeasured=M)`. Do not read the
verdict word as "no suite was unmeasured".

**Read rule — red with zero `test result:` lines is a COMPILE error.** A census run that is red while
emitting no `test result:` line at all never ran a test binary; it is evidence about the build (a compile
error, in practice), not about behaviour. Do not read it as an assertion failure or as a suite red.

**Fence — a green pipeline is not darwin evidence.** `test-macos-census` carries `allow_failure: true`
(as the `112720` row shows), so pipeline colour can never witness the darwin verdict in either direction:
a failing or skipped census row still leaves the pipeline green. The census row id and its `test result:`
/ `=== CENSUS-SUMMARY` / `=== CENSUS-VERDICT` lines are the only evidence; a green pipeline next to an
absent census row means nothing. If a pipeline contains no `test-macos-census` row for the rev under test,
the §1/§3 census arms are **unmeasured**, and that absence is checkable through the API without spending a
run. Two such pipelines exist for real: `7090`, a `main` push from **before** !821 added the job, and any
`main` pipeline whose merge touched no `*rust-inputs` — since `239be6ba` the main rule is branch **and**
`changes: *rust-inputs` (`.gitlab-ci.yml:1696–1698`), so a docs-only main push legitimately carries no row
and measures nothing about darwin. An MR pipeline carries the row only when the MR touches the `/proc` set or
`.gitlab-ci.yml` (`:1699–1713`), so a docs-only MR pipeline carries none — `7099` did, and its successors do.
The witness is absence-of-row, never absence-of-run. That same pipeline did run two `macos-arm64` rows green,
`build-macos` (`112840`) and `bundle-smoke-macos` (`112841`), which is precisely why green darwin rows are
not census evidence: both measure the build and the bundle, neither executes a test binary, and the arms
S3 is written against are test arms.

**Guard — absence of the row is itself the measurement.** If no pipeline for the rev under test contains a
`test-macos-census` row, the darwin arms are **UNMEASURED regardless of what else that pipeline did**, however
green the rest of its haystack; the absence is checkable through the API without spending a run. The row id and
its `test result:` / `=== CENSUS-VERDICT` lines are the only evidence, and a green pipeline next to an absent
row means nothing (the `allow_failure: true` fence above is why).

A census row that is canceled, including one canceled at creation with `started_at=null`, is not a
measurement. One canceled predecessor is worth naming because its trace still contains measured lines: job
`112498`, pipeline `7078` (`canceled`, `merge_request_event`) @ `2ffef6b7`, `status=canceled`,
`allow_failure=true`, `duration=1035.607834 s`, `started_at=2026-10-28T08:52:27.245Z`,
`finished_at=2026-10-28T09:09:42.853Z`, `failure_reason=None`, `tag_list=[macos-arm64]`. Its trace measured
**four `jack-peer` arms** (`registry.rs:205`, `registry.rs:233`, `inbox.rs:376`, `inbox.rs:436`) before the
cancel — four arms trace-measured at `2ffef6b7`; the row is canceled, therefore **not a measurement**.

A job named `sage-node-darwin` is not that row: it is a Linux `rust`-tagged `GOOS=darwin GOARCH=arm64`
cross-build of `sage-gui`, so its green measures the Go cross-build, not darwin behaviour. Job `112839` on
pipeline `7090` @ `477f2afa` is a terminal `success` (`duration=233.745856 s`,
`started_at=2026-10-28T09:36:18.470Z`, `finished_at=2026-10-28T09:40:12.216Z`) even though **that pipeline is
`canceled`** — a later main push superseded it after the job had already finished and uploaded its artifact.
The job ran; it is still not darwin test evidence.

The executed censuses recorded on this page are `112720` (§3.1, census branch); `113092`, `113245` and
`114119` (§3.2, three main shas, all 13 red); the post-fix branch pair `113511` and `113742` (§3.3, 5 red);
and the post-merge control `114273` @ `b145aead87` (§3.3, 5 red). `112498` is recorded above only as the
four arms its canceled trace measured, and `114219` only as the void attempt superseded by `114273`.

| suite | rc | `test result:` | failing tests (file:line) |
|---|---|---|---|
| peer | 101 | 14 passed, 4 failed (0.01 s) | `registry.rs:205`, `registry.rs:233`, `inbox.rs:376`, `inbox.rs:436` |
| core | 0 | 10 passed, 0 failed (0.02 s; `dynmem` filter, 231 filtered out) | — |
| clilib | 101 | 68 passed, 3 failed (0.39 s) | `sage_node.rs:1510`, `sage_node.rs:1519`, `sage_node.rs:1546` |
| later | 101 | 1 passed, 1 failed (60.15 s) | `sage_later_agent.rs:397` |
| signal | 101 | 0 passed, 2 failed (25.22 s) | `sage_node_signal.rs:119` (×2) |
| setup | 101 | 1 passed, 1 failed (60.06 s) | `sage_setup.rs:160` |
| wipe | 101 | 4 passed, 2 failed (85.55 s) | `sage_wipe_empties.rs:689`, `sage_wipe_empties.rs:217` |

**13 failing tests across 6 suites.** Four root-cause families:

- **F1 — `/proc` pid liveness (5 tests).** `registry.rs:205` (`assert!(pid_is_running(std::process::id()))`),
  `registry.rs:233`, and the three bin-unit tests **B5** below. One cause: `/proc/<pid>` does not exist on
  darwin, so every liveness probe reads dead, including the process's own pid. This is the A1 row.
- **F2 — uid / `SO_PEERCRED` (2 tests).** `inbox.rs:376` (`PeerInbox::bind … .expect("a stale socket owned by
  this uid is reused")` — `current_uid` is dead, so a stale socket cannot be recognised as owned) and
  `inbox.rs:436` (the wrong-uid connection **is answered** because the non-Linux `authorize_peer` arm is a
  no-op). This is the **already-declared darwin limit**, not a new defect (R-A3/R-A4 note).
- **F3 — spawn-and-wait deadline (5 tests).** `sage_later_agent.rs:397`, `sage_node_signal.rs:119` ×2,
  `sage_setup.rs:160`, `sage_wipe_empties.rs:217`. All five are **deadline panics**, not assertion panics.
  Consistent with the §1 B-rows, but **not proof of them** — a real spawn failure looks identical from the
  trace. The discriminating experiment is the R-B1/R-B2/R-B4 replacement: whatever remains after the `/proc`
  closures are gone was never a `/proc` defect.
- **F4 — ETXTBSY contract (1 test).** `sage_wipe_empties.rs:689`: `.expect_err("exec while a write handle is
  open must fail with ETXTBSY")` fires, i.e. the **exec succeeded** — macOS 15.5 did not return `ETXTBSY` for
  an exec with the file open for writing. The assertion *after* it (`raw_os_error() == ETXTBSY`) never runs.
  This is a **separate contract**: it needs its own ruling (a `cfg` gate to Linux, or a darwin-shaped
  assertion), not a liveness fix. §3.4's `115635` supplies the payload this inference lacked —
  `ExitStatus(unix_wait_status(0))`, the child ran to completion — so read "the exec succeeded" as measured.

**Site corrections this run makes to §1** (the inventory was derived by reading source; the run is the gate):

| §1 row | §1 predicted site | Measured site | Reading |
|---|---|---|---|
| B1 | `sage_later_agent.rs:423` → panic `:397` | `:397` | **matches** |
| B2 | `sage_node_signal.rs:126`/`:134` | `:119` | different hop — the failure is `wait_for_attacher`'s "jack never attached its node", upstream of the `alive`/`wait_gone` poll the row names |
| B4 | asserted at `sage_setup.rs:192–195` | `:160` | the test never reaches that assertion — **setup itself does not complete** within `SETUP_DEADLINE` (60 s); a stronger and different symptom than "the node pid never read alive" |

**B5 — the bin-unit rows §1 missed.** `cargo test -p jack-cli --bin jack` compiles `src/main.rs` with
`cfg(test)`, so the module's own unit tests read `/proc` through the A1 helper. The grep-and-name inventory in
§0 did not list them (the literals are in the helper, and `live_attachers…` does not match `fn .*alive`). All
three red at `19398e59`:

| # | Site | Assertion |
|---|---|---|
| **B5a** | `crates/jack-cli/src/sage_node.rs:1510` (`this_process_is_alive_and_an_unused_pid_is_not`) | `assert!(is_alive(me), "our own pid must read as alive")` |
| **B5b** | `crates/jack-cli/src/sage_node.rs:1519` (`a_mismatched_start_time_is_not_the_same_process`) | `proc_starttime(me).expect("our own start time is readable")` — panics on the `None` from `/proc/<pid>/stat` |
| **B5c** | `crates/jack-cli/src/sage_node.rs:1546` (`live_attachers_drops_dead_claims_and_keeps_live_ones`) | `assert_eq!(live, vec![me], …)` — the self-attacher is read dead, so it ages itself out |

Before this run the suite was **unmeasurable by construction**: `cargo test -p jack-cli --lib` exits with
`error: no library targets found in package jack-cli` (the package declares `[[bin]] name = "jack"`, no
`[lib]`). The row now measures because the job targets `--bin jack`. Recorded 2026-10-28.

**A5 does not move.** The `core` row is green, but it is still the `contains("rss_kb=")` assertion: the trace
never prints the value, and `rss_kb()` reads `/proc/self/status`, so a green dynmem row is **emitted, not
measured**. A5 stays ABSENT until a `macos-arm64` arm asserts `rss_kb().is_some()` (R-A5, core lane).

**The `#308` ephemeral-port flake did not fire.** `sage_node::tests::selected_ports_are_free_distinct_and_dynamic`
(`sage_node.rs:1430` at `19398e59`) ran inside the bin suite and **passed** on darwin at `19398e59`. That test
has since been **renamed** by the `#308` merge (`6ca23e2b`) to
`sage_node::tests::selected_ports_are_distinct_and_dynamic` (`:1441` at `6ca23e2b`), and the free-ness re-probe
was deleted. So this darwin pass measures the pre-`#308` shape: the renamed test has not run on a darwin row, and
a cite to the old name at any rev at or after `6ca23e2b` names a test that no longer exists.

## §3.2 First main-run darwin census — measured at `239be6ba`

**Anchor: this section is measured at `239be6ba`** (main's merge commit for !821), *not* at `a718fda6` or
`19398e59`. Every figure below is a field read from the job API or a line read from its trace at this sha. Run:
job **`113092`** `test-macos-census`, pipeline **`7101`** (`ref: main`, pipeline `status=success`), runner
`fdef-mac-mini` (`macos-arm64`), job `status=failed`, `allow_failure=true`, `duration=235.824312 s`,
`started_at=2026-10-28T10:00:08.390Z`, `finished_at=2026-10-28T10:04:04.214Z`, `failure_reason=script_failure`.
Verdict line: `=== CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0) ===`.

**This is main's pre-fix CONTROL, not a regression and not a green.** It reproduces §3.1's red set exactly:
**seven suites measured, six red and `core` green, 13 failing tests, `unmeasured=0`** — every suite compiled
and ran on a `main` tree. The fix !821 carries is what must move this number; this page records the number it
must move.

**It is also a pre-product-cure census, and that limit must be stated with the row.** `239be6ba` carries the
`!821` patch but not the collateral `!825` product port; the `macos` split in `sage_node.rs` lands later and
is on main at `2c8471c9` (anchor paragraph above). So `113092` measures **unported product and unported
harness**. A census on any pipeline at or after `2c8471c9` measures **ported product with unported harness** —
a different question, and the older row must not stand in for the newer. Its expected shape is §3.3's
`b145aead87` control, which already sat on that product state; write that as the expectation such a row
would test, not as a measured result.

| suite | rc | `test result:` | failing tests (names — rev-stable) |
|---|---|---|---|
| peer | 101 | 14 passed, 4 failed | `registry::tests::liveness_is_pid_based`, `registry::tests::list_peers_keeps_a_running_pid_and_drops_a_dead_one`, `inbox::tests::bind_replaces_a_stale_socket`, `inbox::tests::a_connection_from_another_uid_is_refused` |
| core | 0 | 10 passed, 0 failed (231 filtered) | — |
| clilib | 101 | 71 passed, 3 failed | `sage_node::tests::this_process_is_alive_and_an_unused_pid_is_not`, `sage_node::tests::a_mismatched_start_time_is_not_the_same_process`, `sage_node::tests::live_attachers_drops_dead_claims_and_keeps_live_ones` |
| later | 101 | 1 passed, 1 failed (60.04 s) | `later_session_joins_the_same_identity_and_board_without_setup_rerun` |
| signal | 101 | 0 passed, 2 failed (25.22 s) | `sigkill_leaves_the_node_for_the_next_attacher`, `sigterm_runs_the_teardown` |
| setup | 101 | 1 passed, 1 failed (60.12 s) | `fresh_setup_completes_with_zero_questions` |
| wipe | 101 | 4 passed, 2 failed (61.98 s) | `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy`, `wipe_empties_the_brain_and_a_board_read_returns_nothing` |

Three readings this row fixes, each measured rather than inferred:

- **The `signal` suite was measured at `19398e59` too.** §3.1's table already carries
  `signal | 101 | 0 passed; 2 failed (25.22 s)`, and job `112720`'s trace prints all seven
  `=== CENSUS-SUMMARY` lines (`peer … wipe`). So this row does **not** move a suite count from six to seven.
  The stable axes across both runs are **7 measured / 6 red / 13 failing / `unmeasured=0`**.
- **A `clilib` pass count is not portable across revs.** It reads `71 passed; 3 failed` here vs
  `68 passed; 3 failed` at `19398e59`, with the same three red names. Quote pass counts per run.
- **The `(124/137 = 1200s HANG bound fired; 127 = cargo missing)` suffix is a static legend**, printed on
  every `=== CENSUS-SUMMARY` line including `core rc=0`. It is not a count of 124 or 137 suites; do not quote
  it as one.

Every red here falls in the same four root-cause families as §3.1 (F1 `/proc` liveness, F2 uid /
`SO_PEERCRED` — the already-declared darwin limit, F3 spawn-and-wait deadlines, F4 the ETXTBSY contract).
This row does not re-open or re-classify them; it establishes that main's tree produces the same set.

**Reproduction at `6714d325` — and what it actually proves.** A second main-branch row, job **`113245`**,
pipeline **`7110`** (`ref: main`, `source: push`, sha `6714d325`), `status=failed`, `allow_failure=true`,
`duration=235.018936 s`, `started_at=2026-10-28T10:51:10.208Z`, `finished_at=2026-10-28T10:55:05.227Z`,
`failure_reason=script_failure`, `tag_list=['macos-arm64']`, verdict `some-suite-red (fail=1
unmeasured=0)`. Its per-suite counts and its 13 test names are **identical** to the table above (`peer` 14/4,
`core` 10/0, `clilib` 71/3, `later` 1/1, `signal` 0/2, `setup` 1/1, `wipe` 4/2).

The **job row** is the evidence here, not the pipeline: pipeline `7110` later terminated `canceled`
(`finished_at=2026-10-28T11:17:37.024Z`), 22 minutes after this row had already terminalised `failed` on its
own clock. A canceled pipeline's later-stage rows are `skipped`, i.e. unmeasured — they carry no verdict for
`6714d325`, so nothing about the pipeline's own fate enters this row.

The honest strength of that: the two rows are `10` commits apart on `main`, but **every red-bearing file is
blob-identical** at both shas — `crates/jack-peer/src/registry.rs`, `crates/jack-peer/src/inbox.rs`,
`crates/jack-cli/src/sage_node.rs`, `crates/jack-core/src/dynmem.rs` are all `SAME`. The only change in the
census-target trees between them is `crates/jack-cli/tests/tui_pty.rs` (+332 lines, the `#351` selection
gates), which no census suite runs. So this is a **determinism** witness — the same code measured twice, on
two independent machine runs, yields the same red set — **not** a robustness witness that the reds survive
changes to their own files. Say the former, not the latter.

**A third main row at `1e6613c9` — the same 13 reds, one green added.** Job **`114119`**, pipeline `7139`,
`ref: main`, `tag_list=['macos-arm64']`, `started_at=2026-10-28T12:12:52.759Z`, verdict
`some-suite-red (fail=1 unmeasured=0)` printed at `12:16:39.678Z`, `finished_at=2026-10-28T12:16:42.103Z`,
`status=canceled`, `duration=235.479 s`. All thirteen red names are the same set, suite for suite (`peer`
14/4, `clilib` 71/3, `later` 1/1, `signal` 0/2, `setup` 1/1, `wipe` 4/2), and exactly one count moved:
`core` reads **11/0** where `239be6ba` and `6714d325` read 10/0. `dynmem.rs` is not blob-identical at this
sha, and the reason is measured: !823 landed `rss_kb_declares_absence_where_no_source_exists`
(`#[cfg(not(target_os = "linux"))]`), which compiles and runs on darwin and joins the `core` filter. Same
reds on a **differing** tree, plus one green: this row is the one that shows the red set does not track the
`core` count.

**Its `status` field says `canceled`; its trace says the census ran and failed, and the trace is the
measurement.** The script ran all seven suites, printed the verdict at `12:16:39.678Z`, and then exited 1 —
the runner's own line `ERROR: Job failed: exit status 1` is in the trace at `12:16:41.719Z`, followed by the
`upload_artifacts_on_failure` and cleanup sections. Only after that did main advance and take pipeline `7139`
down, so the job's final status field reads `canceled` (`finished_at=2026-10-28T12:16:42.103Z`) over a run
that had already graded. A status-only read calls this a void row; `unmeasured=0` is the row's own word, and
the seven `=== CENSUS-SUMMARY` lines are in `/jobs/114119/trace`. **This row is not a union witness** — the
tree it measured predates `!825`'s merge — and it is not used as one here; it is a main-tree row. It is the
mirror of the `6714d325` case above: there the job graded and the pipeline was canceled 22 minutes later,
here a supersession overwrote a graded job's status 0.4 s after it exited. In both directions, a pipeline's
fate and a row's measurement are two clocks.

**Phase label, so this row is never read as current main: `1e6613c9` is the last pre-`!825` main tree, and
`114119` is its census.** Its post-phase partner is `114273` @ `b145aead87` (§3.3), whose first parent is
this very sha — 13 red → 5 red across that one merge. Read the thirteen above as "before the fix", never as
"what main runs now". This row's `wipe` cell matters for the same reason: it reads 4 passed / 2 failed, and
the second of those (`wipe_empties_the_brain_and_a_board_read_returns_nothing`) is a **product-side** red
that `!825` cured, not the declared ETXTBSY divergence. Only
`an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` is that divergence, and it is the only
`wipe` red left at `b145aead87`.

Two field readings worth quoting, because both are easy to misread:

- **The platform witness is the tag, not the name.** `tag_list=['macos-arm64']` is what establishes this ran
  on Apple silicon; the job *name* `test-macos-census` would carry no such evidence on its own (cf. the
  `sage-node-darwin` job, which runs a `GOOS=darwin` cross-build on a Linux runner).
- **A pipeline's colour cannot witness this row.** `allow_failure: true` means the row is red while its
  pipeline may be green, and vice versa. Here the row terminalised `failed` at `10:55:05.227Z` while pipeline
  `7110` was still `running`; the pipeline then ended `canceled` at `11:17:37.024Z`, 22 minutes later — a
  status that grades nothing about this row in either direction. Grade darwin from the job trace, never from
  pipeline status.

**The ~235 s is those rows' runtime, not a terminality test.** Three terminal pre-fix red runs, three pipelines,
three shas: `112693` 235.219 s, `113092` 235.824 s, `113245` 235.019 s (this one with `queued_duration=316.27 s`).
A complete census can also finish much faster: `116078` @`96858c972f` terminalised in **130.626 s** with every
summary, the verdict line and the runner's own exit line present, because its tree is green on six suites and
spends 93.09 s in `wipe`, not in the 60 s setup deadline. Its seven arms are one divergence and six greens:
the single `wipe` red is the ETXTBSY assertion at `sage_wipe_empties.rs:689:10`, and that tree predates
`!834` — `an_open_write_handle_does_not_stop_the_spawn_on_darwin` is absent (`grep -c` = 0 at `96858c97`) — so
this row says nothing about whether `!834`'s darwin arm passes, only that the divergence is still red there.
A `failed` row with `allow_failure=true` always invites "was it cut off?", and **duration cannot answer
that** — only the trace can. Count the
`=== CENSUS-SUMMARY` lines (one per arm the tree defines), read the `=== CENSUS-VERDICT` line, and require the
runner's exit line. A truncated trace is missing one of those three, whatever its duration.

The same three checks also keep a **branch** row apart from a **main** row. `116127` @`8af8970f` and `116180`
@`cf7962ee` — two heads of the same bundle branch — each terminalised `failed` in **77.99 s** and **77.96 s**,
seven arms, `wipe rc=101`, the same `sage_wipe_empties.rs:689:10` panic as every pre-`!834` tree, verdict
`some-suite-red (fail=1 unmeasured=0)`. Read as a pair they are the shortest complete *reds* on this page, so a
short duration is not a sign of truncation any more than a long one (the 235 s rows above) is a sign of
completeness. Both trees are cut at `737b9c6e` (`merge-base(cf7962ee, main) = 737b9c6e`) and neither `!834`'s
nor `!837`'s head is a descendant of either, so **no census on that branch can witness the eight-arm union
until it rebases** — its `sandbox` cell is `—` and its `wipe` cell is `5/1` by construction, not by finding.

## §3.3 Post-fix branch census and the post-merge control — 8 of 13 cured, 5 still red (not the gate)

**Anchor: this section is measured at `eaec8325` and `a5bce9d0`** — two successive heads of MR `!825`
(`refs/merge-requests/825/head`), read at `2026-10-28T11:22Z` — **and at `b145aead87`**, `!825`'s merge
commit, for the control row near the end of the section. Each row declares its own sha; do not carry one
row's anchor onto another. The two branch rows are both `status=failed`, `allow_failure=true`,
`tag_list=['macos-arm64']`, verdict `some-suite-red (fail=1 unmeasured=0)` — 7 suites measured, every one
printing a `test result:` line:

| job | sha | pipeline | duration | `started_at` → `finished_at` |
|---|---|---|---|---|
| `113511` | `eaec8325` | `7119` | 133.129937 s | `11:10:16.469Z` → `11:12:29.599Z` |
| `113742` | `a5bce9d0` | `7126` | 131.738827 s | `11:19:19.010Z` → `11:21:30.749Z` |

Both rows carry the **same five reds**, with the same per-suite counts: `peer` 18/0 (was 14/4), `core`
10/0, `clilib` 74/0 (was 71/3), `later` 1/1, `signal` 0/2, `setup` 1/1, `wipe` 5/1 (was 4/2).
Against the 13 at `239be6ba` (§3.2) the fix cures **8**: all four `peer` reds (both `/proc` liveness
pairs, `bind_replaces_a_stale_socket`, `a_connection_from_another_uid_is_refused`), all three `clilib`
`sage_node` reds, and `wipe_empties_the_brain_and_a_board_read_returns_nothing`. Each suite keeps its
**total** (`peer` 18, `clilib` 74, `wipe` 6): the fix moved assertions from red to green; it neither
added nor removed tests.

**The five survivors are not all the same failures they were.** The four integration test files are
blob-identical at `239be6ba` and `eaec8325` (`sage_setup.rs` `b7b66b97`, `sage_node_signal.rs`
`9abc9b8e`, `sage_later_agent.rs` `be92a479`, `sage_wipe_empties.rs` `98cb0b7f`) — and identical again
at `19398e59`, where the `:160` and `:119` sites were measured — so panic lines are comparable across
the rows:

| suite | at `239be6ba` | at `eaec8325`/`a5bce9d0` | reading |
|---|---|---|---|
| `later` | `:397:13`, 60.04 s | `:397:13`, 60.16 s | **unchanged** — still the 60 s wait for the node |
| `signal` | both tests `:119:13`, 25.22 s | `sigterm` `:177:5`, `sigkill` `:253:5`, 1.12 s | same names, **different failures** — no longer waiting for an attacher |
| `setup` | `:160:13`, 60.12 s | `:192:5`, 2.57 s | same name, **different failure** — the 60 s `SETUP_DEADLINE` panic is gone: setup exited `0` with empty stdin held open, so the exit-status assertion at `:180` and the sentinel assertion at `:187` both passed before execution reached `:192`, which is the node-liveness precondition (`node_alive_seen`, whose only writer is the `:145` `/proc/{node_pid}` probe); the assertions after it were never evaluated |
| `wipe` | ETXTBSY `:689:10`, 61.98 s | ETXTBSY `:689:10`, 41.43 s | **same failure and same site**; the other `wipe` red (`:217:13`) is cured, and the suite lost ~20 s with it |

So "5 red" undercounts the movement: two of the five are **re-symptomed**, and their shorter suite
times are the evidence. A row that quotes only the name set would call `setup` "still failing after the
fix" when it has moved from a deadline panic to a `/proc` liveness precondition — a different finding
that merely shares the test name, and not a regression of the zero-question contract the test exists to
assert.

**Four of the five survivors read `/proc` — the harness port, not the product.** At `a5bce9d0` each of
them panics at a site whose only input is a `/proc` path probe, so the red is a precondition failing on
a machine that has no `/proc`, not a behaviour the fix was meant to change:

| suite | panic site | the probe the assertion reads |
|---|---|---|
| `later` | `sage_later_agent.rs:397:13` | `:423` `fresh_live` = `n >= 1 && Path::new("/proc/{pid}").exists()` — the predicate `wait_sentinel` polls, so it runs to `RUN_DEADLINE` (the 60 s) and panics in the loop |
| `signal` / `sigterm` | `sage_node_signal.rs:177:5` | `:126` `alive(pid)` = `Path::new("/proc/{pid}").exists()` — the "node must be up first" precondition |
| `signal` / `sigkill` | `sage_node_signal.rs:253:5` | the same `alive()` precondition, same message |
| `setup` | `sage_setup.rs:192:5` | `:145` — the only writer of `node_alive_seen`, which this assertion reads, is `Path::new("/proc/{node_pid}").exists()` |

`wipe` is the one exception: `sage_wipe_empties.rs` contains no `/proc` at all (no match at this rev),
and its `:689:10` is the ETXTBSY spawn failure — a divergence of its own, not this gap. So the remaining
S3 work is the **harness** port: the patch cured the eight product-side reds (§3.2's four `peer`, three
`clilib` and the second `wipe`), while the four test files that measure that behaviour are
blob-identical across all three censuses and still probe the filesystem for liveness. Whether porting
the harness belongs to S3 is a scoping decision for #357; what this census establishes is only where
the four remaining `/proc` reds sit.

**The honest strength is the determinism witness, not a robustness one.** `eaec8325` → `a5bce9d0` moves
three files — `docs/provenance/peer.md`, its fragment, and the `ops/publish-voice-allow.txt` pin — none
of them code or CI. Every red-bearing source file and the census script in `.gitlab-ci.yml` are
blob-identical at both shas, so these are the same measurement run twice: it licenses "5 reds reproduce",
not "the reds survive changes to their own files".

**These two branch rows are not the S3 gate.** Both were taken on `refs/merge-requests/825/head` while
`!825` was unmerged, so neither sits on a main-branch pipeline. A red 13 → 5 does not flip the "no darwin
green" declaration; it measures how much of the fix has landed. (The post-merge control below does sit on a
main-branch pipeline, and it does not flip the declaration either — the reason is given with the row.)

**The gate is narrower than "a census row exists on main", and the distinction is load-bearing.** Such a
row already exists: `113092` at `239be6ba` (§3.2) is the first `test-macos-census` row on a main-branch
pipeline. So the question is not whether main has ever run the census — it has — but what the row on
**`!825`'s merge commit** shows, because that is the first main tree carrying the product pair. That row
must sit on the pipeline whose `ref` and `sha` *are* the merge commit, and it must be graded off `/jobs/:id`,
never off a pipeline listing. A reader who takes `113092` as that row's witness is reading the pre-fix
census: same numbers, wrong sha, and it would license a "the fix landed" claim on a tree that never
contained the fix.

**The row on the merge sha is a CONTROL, not the cure's witness — and it has now graded: 13 red → 5 red
across exactly one merge.** `!825` merged as `b145aead87` (2026-10-28T12:16:31Z; parents `1e6613c9` +
`a5bce9d0`), so the `test-macos-census` row on the pipeline whose `sha` **is** `b145aead87` measures the
**product pair on a main tree with the harness port still unlanded** — the four harness files above are on
main **unported** (they still read `/proc` at `2c8471c9`; see the anchor paragraph), and no merge of the
product pair can change them. That row is job **`114273`**, pipeline **`7143`**
(`ref: main`, `sha: b145aead871d67ed7af03d11dcf6af8cd787b4e`, pipeline `status=canceled`),
`status=failed`, `allow_failure=true`, `tag_list=['macos-arm64']`, `duration=137.954898 s`,
`created_at=2026-10-28T12:26:28.385Z`, `started_at=12:28:17.635Z`, `finished_at=12:30:35.589Z`,
`failure_reason=script_failure`. The job object's own `sha` field is `null`; the sha witness is the trace's
checkout line, `Checking out b145aead as detached HEAD (ref is main)`. Verdict
`=== CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0) ===` at `12:30:31.313Z`, then
`ERROR: Job failed: exit status 1` at `12:30:35.200Z` — seven `=== CENSUS-SUMMARY` lines and a complete run,
not a truncation.

Its first attempt in the same pipeline, `114219`, is a void row and stays one: `status=canceled`,
`duration=132.621006 s`, `started_at=12:24:14.714Z`, `finished_at=12:26:27.335Z`, `failure_reason=None`, no
verdict line. `114273` was created one second later as its retry and graded.

| suite | rc | `test result:` | failing test — panic site (the same site at `eaec8325`, `a5bce9d0` and `b145aead87`; the `was` counts are the `1e6613c9` values) |
|---|---|---|---|
| peer | 0 | 18 passed, 0 failed | — (was 14/4) |
| core | 0 | 11 passed, 0 failed (231 filtered) | — |
| clilib | 0 | 74 passed, 0 failed | — (was 71/3) |
| later | 101 | 1 passed, 1 failed (60.17 s) | `later_session_joins_the_same_identity_and_board_without_setup_rerun` — `sage_later_agent.rs:397:13` |
| signal | 101 | 0 passed, 2 failed (1.05 s) | `sigkill_leaves_the_node_for_the_next_attacher` — `sage_node_signal.rs:253:5`; `sigterm_runs_the_teardown` — `sage_node_signal.rs:177:5` |
| setup | 101 | 1 passed, 1 failed (2.59 s) | `fresh_setup_completes_with_zero_questions` — `sage_setup.rs:192:5` |
| wipe | 101 | 5 passed, 1 failed (42.15 s) | `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` — `sage_wipe_empties.rs:689:10` (was 4/2) |

**The two rows bracket exactly one merge, and the invariant that makes this a control is the tree delta.**
The pre-fix partner is not a lookalike: `b145aead87`'s first parent **is** `1e6613c9`, the sha §3.2's third
main row (`114119`) measured on pipeline `7139`. The interval is **one commit on the first-parent line** —
`git rev-list --count --first-parent 1e6613c9..b145aead87` = `1` — but **seven commits by plain
`rev-list --count`**: the merge plus `!825`'s six own branch commits. So "one commit in the interval" would
be false as written; the bracket is the tree, not the count. `git diff --stat 1e6613c9 b145aead87` is
exactly `!825`'s seven files (+142/−23), and those seven paths are the **only** content difference between
the two measured revs, so the eight that moved red→green moved **because of them**; the five that stayed
red sit in the four harness files `!825` did not touch (the harness table earlier in this section). **The
set is `peer` 4 · `clilib` 3 · `later` 1 · `signal` 2 · `setup` 1 · `wipe` 2 = 13; the eight cured are
`peer` 4 + `clilib` 3 + `wipe`'s second red.** Do not write "`wipe` was
always the declared divergence": `wipe` went 4/2 → 5/1, and
`wipe_empties_the_brain_and_a_board_read_returns_nothing` was a product-side red `!825` cured. Only
`an_open_write_handle_…` is the divergence, before and after.

The five survivors are the same five failures, at the same panic sites and in the same time band as the
`a5bce9d0` row above (`later` 60.17 s vs 60.16 s, `signal` 1.05 s vs 1.12 s, `setup` 2.59 s vs 2.57 s,
`wipe` 42.15 s vs 41.43 s). **Label that comparison as corroboration, not as the control.** `a5bce9d0` sat
**27 files** behind `b145aead87` (`git diff --stat a5bce9d0 b145aead87` = 27 files, +1882/−208), so the
time-match straddles main's advance; it shows only that the survivors are **insensitive to that advance**
— worth having, but not a controlled pair, and a reader who takes it as the control has been handed a
coincidental match. The controlled pair is `1e6613c9` → `b145aead87` above, one tree delta of seven files;
and it is a determinism witness, not a robustness one (the rule stated earlier in this section applies
unchanged). This row grades the control; it does not say the cure works, and it does not flip the "no
darwin green" declaration.

**Grade it on the five red names, never on suite totals** — this row is exactly the case §3.3's grading key
warns about. `core` reads **11/0** here (its `1e6613c9` value, from !823's darwin-arm `dynmem` test),
not `239be6ba`'s 10/0. A grader demanding identical per-suite counts would reject a correct row; one
accepting `core` 11/0 with *different* reds would accept a wrong one.

Grade the row off `/jobs/114273` and its trace, never as "pipeline `7143` measured": that pipeline's own
outcome is `canceled`, and it says nothing about the row in either direction — the same two-clocks reading
§3.2 makes of `114119`.

The S3 gate proper is a `test-macos-census` row on the **harness-port MR's head**. That row now exists and
is graded in §3.4.

What a shape match can look like is reasoned from the objects, not assumed. The merged tree is **not** the
tested tree — `b145aead87:crates` = `f79a4d4e`, `a5bce9d0:crates` = `223157b3` — because the head sat on
`6714d325` and main advanced **27 paths** past it. What licenses reading the branch census as a predictor is
**non-overlap, not identity**: the merge's increment against its first parent is exactly `!825`'s own 7 files
(+142/−23), and those 7 paths meet main's 27-path advance in **zero** places. That is the claim; "the tested
tree is the merged tree" is not, and this page does not make it.

**`!828` advanced main past the control sha by exactly one docs file, and the witness has to be named twice:
the crates tree and the file list.** `!828` merged as `2c8471c9` (2026-10-28T12:25:48.829Z); its parents are
`b145aead87` (first, the control sha) and `597c3d6a6f33` (the MR head). The head sat **behind** main —
`597c3d6a6f33:crates` = `45216fa3` — so a crates-identity pairing against the head or its base is
**unachievable** on a clean merge, not merely unmeasured. Against the **first parent** the witness holds:
`2c8471c9:crates` = `b145aead87:crates` = the crates tree `f79a4d4e`. That identity alone is satisfiable by a
merge that changed nothing anywhere, so it is paired with the increment —
`git diff --stat b145aead87 2c8471c9` = **one file**, `docs/spec/platform/darwin-liveness.md` (+99/−11) — and
a "no `crates` delta" row without the file list would be indistinguishable from an empty merge.

The matching post-merge pipeline is `7146` (`ref: main`, `sha: 2c8471c9`, `source: push`, `success`,
382 s): **11 rows — ten `lint` plus one `.post` `gate-verdict`, zero test rows**. That is the `changes:` rule
at `.gitlab-ci.yml:1696–1698` doing its job, read off the row set rather than asserted from the rule.
`publish-surface` (`114268`) is green af=False; `m8-gate-staleness` (`114271`) is the usual INDETERMINATE
af=True red. So main's **code** at `2c8471c9` is the code `114273` measured and the control row continues to
describe it; what moved on main is one docs file.

Because the union is not the tested tree, grade any merge-sha census on the **five red test names**, not on
suite totals. §3.2's `1e6613c9` row already measured why: `core` reads `11/0` there against `10/0` at
`239be6ba`, because !823's darwin-arm `dynmem` test is in that filter. So `core` 11/0 with the same five reds
is the match — a grader requiring identical per-suite counts would reject a correct row, and one accepting
`core` 11/0 with *different* reds would accept a wrong one.

## §3.4 The harness-port census — the S3 gate row: 13 → 5 → 1, 1 again on main, then 0 by assertion

**Anchor: this section is measured at `47380b40`** (`jack-tools/357-s3-darwin-harness`, MR `!831`), read at
`2026-10-28T12:40Z`. The `test-macos-census` row is job **`114373`**, pipeline **`7150`**
(`ref: refs/merge-requests/831/head`): `status=failed`, `allow_failure=true`, `tag_list=['macos-arm64']`,
`duration=77.054064 s`, `created_at=12:37:59.624Z`, `started_at=12:38:05.893Z`,
`finished_at=12:39:22.947Z`, `failure_reason=script_failure`. The job object's own `sha` is `null`; the sha
witness is the trace's checkout line, `Checking out 47380b40 as detached HEAD (ref is
refs/merge-requests/831/head)`. Verdict `=== CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0) ===` at
`12:39:18.905Z`, then `ERROR: Job failed: exit status 1` — seven `=== CENSUS-SUMMARY` lines, a complete run.
That read was taken while `!831` was still **Draft**, i.e. as a head measurement; the merge and the
main-branch row it licenses are below, and they are a separate job at a separate sha.

The ladder, each column its own anchor. Each cell is `rc` · `passed`/`failed` (from the suite's
`test result:` line) with the suite time where the 60 s deadlines make it evidence:

| suite | `114119` @`1e6613c9` pre-`!825` | `114273` @`b145aead87` control | `114373` @`47380b40` harness head | `115007` @`061b97b3` merged, main | `115051` @`737b9c6e` main, +`!827` | `115679` @`2181e5fe` main, +`!836` | `115327` @`a4d3f0cf` `!834` head (run-time) | `115635` @`5d1235e5` `!837` head |
|---|---|---|---|---|---|---|---|---|
| `peer` | 101 · 14/4 | 0 · 18/0 | 0 · 18/0 | 0 · 18/0 | 0 · 18/0 | 0 · 18/0 | 0 · 18/0 | 0 · 18/0 |
| `core` | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) | 0 · 11/0 (231 filtered) |
| `clilib` | 101 · 71/3 | 0 · 74/0 | 0 · 74/0 | 0 · 74/0 | 0 · 74/0 | 0 · 74/0 | 0 · 74/0 | 0 · 74/0 |
| `sandbox` | — | — | — | — | — | — | — | **0 · 12/0** † |
| `later` | 101 · 1/1 · 60.10 s | 101 · 1/1 · 60.17 s | **0 · 2/0 · 2.08 s** | 0 · 2/0 · 2.38 s | 0 · 2/0 · 3.78 s | 0 · 2/0 · 2.19 s | 0 · 2/0 · 2.47 s | 0 · 2/0 · 2.29 s |
| `signal` | 101 · 0/2 · 25.23 s | 101 · 0/2 · 1.05 s | **0 · 2/0 · 4.01 s** | 0 · 2/0 · 4.47 s | 0 · 2/0 · 5.18 s | 0 · 2/0 · 4.33 s | 0 · 2/0 · 4.43 s | 0 · 2/0 · 4.71 s |
| `setup` | 101 · 1/1 · 60.12 s | 101 · 1/1 · 2.59 s | **0 · 2/0 · 2.45 s** | 0 · 2/0 · 2.84 s | 0 · 2/0 · 2.87 s | 0 · 2/0 · 2.79 s | 0 · 2/0 · 2.89 s | 0 · 2/0 · 2.58 s |
| `wipe` | 101 · 4/2 · 62.67 s | 101 · 5/1 · 42.15 s | 101 · 5/1 · 42.38 s | 101 · 5/1 · 42.54 s | 101 · 5/1 · 77.10 s | 101 · 5/1 · 41.85 s | **0 · 6/0 · 66.93 s** ‡ | 101 · 5/1 · 41.68 s |
| **reds** | **13** | **5** | **1** | **1** | **1** | **1** | **0** | **1** |

‡ **`wipe`'s six at `a4d3f0cf` are not the same six.** The Linux arm is `#[cfg]`-excluded on darwin and a
darwin arm replaces it, so the total is flat while one of its members changes identity — see the terminal-rung
paragraph below.

† **`sandbox` is an eighth arm, not a darwin measurement, and its 12 is a pre-`!836` count.** Only `!837`
adds the suite; `115635`'s tree is `737b9c6e` + `!837`, so `!836`'s darwin-gated test — which would make the
count 13 — is not in it. See the eighth-arm paragraphs below.

**The arc is 13 red → 5 red → 1 red → 0, and the merged main tree reproduces the 1.** The three `/proc`-derived suites flip their `rc` from 101 to 0, and
`later` drops 60.17 s → 2.08 s because the 60 s deadline no longer fires. Every suite keeps its **total**
(`later` 2, `signal` 2, `setup` 2, `wipe` 6), and every one of them reports **`0 filtered out`** — `core`'s
231 is the workspace-wide binary filter, not a skip of its own tests — so the port moved assertions from
red to green: it neither added nor skipped a test. `core` stays 11/0, not
`239be6ba`'s 10/0 — §3.3's grading rule, because !823's darwin-arm `dynmem` test is in that filter.

**The merged tree *is* the tested tree, so the main-branch row is the same measurement, not a lookalike.**
`!831` merged at `2026-10-28T13:20:58Z` as `061b97b3` (parents `2c8471c9` — main — and `47380b40`, the MR
head); its increment against the first parent is six files (+41/−6): `crates/jack-cli/tests/common/mod.rs`
(+27), `sage_later_agent.rs` (2), `sage_node_signal.rs` (13), `sage_setup.rs` (2), `docs/provenance/ci.md`
(2) and the provenance fragment (1). What licenses the transfer — rather than assuming it — is the tree
comparison §3.3 declines to infer: `47380b40^{tree}` == `061b97b3^{tree}` = `d8b24f09`, whole-tree identity,
so the tested tree **is** the merged tree. The post-merge `push` pipeline `7166` ran the census as job
**`115007`**: `ref: main`, `status=failed`, `allow_failure=true`, `tag_list=['macos-arm64']`,
`duration=77.762426 s`, `created_at=13:21:01.517Z`, `started_at=13:21:08.034Z`,
`finished_at=13:22:25.797Z`, `failure_reason=script_failure`. The job object's `sha` is `null`; `commit.id`
= `061b97b3a726e5e216d3b47b7fae10ac77e6a998` and the trace's checkout line reads `Checking out 061b97b3 as
detached HEAD (ref is main)`. Verdict `=== CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0) ===` at
`13:22:21.828Z`, `ERROR: Job failed: exit status 1` at `13:22:25.340Z` — seven `=== CENSUS-SUMMARY` lines, a
complete run, with the same single red at the same panic site.

**The 1-red rung reproduces at main's next tip, and that reproduction is a negative finding.** `main` advanced
one merge to `737b9c6e` (two parents `061b97b3` + `3685426b`; `Merge branch 'jack-core/227-model-namespaced-vectors'
into 'main'`; merged `13:27:15.716Z`) — a core-side change with no darwin arm in it. Its `push` pipeline `7167`
ran the census as job **`115051`**: `ref=main`, `status=failed`, `allow_failure=true`,
`tag_list=['macos-arm64']`, `duration=125.453284 s`, `created_at=13:27:21.284Z`,
`finished_at=13:29:41.518Z`; seven `=== CENSUS-SUMMARY` lines, verdict
`some-suite-red (fail=1 unmeasured=0)` at `13:29:37.660Z`, `ERROR: Job failed: exit status 1` four seconds
later. Every suite holds its count, and `core` prints **`test result: ok. 11 passed; 0 failed; … 231 filtered
out`** — the same line `115007` printed — so the change to `crates/jack-core` neither added nor moved a
measured cell in the core arm. Read this column as a **reproduction with a control built in**, not as a second
cure: the rung is 1 red before !827 and 1 red after it, and the one red is the same test at the same panic
site (`sage_wipe_empties.rs:689:10`). Its `wipe` suite time is 77.10 s against 42.54 s at `061b97b3` for that
identical single failure — **suite time is not a discriminator here**; the failure's identity is its panic
site and its name, not its duration.

**`!836` merged onto main and the census row at that merge measures none of it.** `main` advanced again to
`2181e5fe` (parents `737b9c6e` + `8e5d335d`; `Merge branch 'jack-core/357-macos-sandbox-posture' into 'main'`,
MR `!836`, merged `2026-10-28T14:16:23.979Z`) — a **code** change, not a docs one: the increment against the
first parent is `crates/jack-sandbox/src/lib.rs` +59 plus two provenance fragments, and the 59 lines add
`confines_nothing_reason()` plus a `#[cfg(target_os = "macos")]` test. Its `push` pipeline `7185` ran the census
as job **`115679`**: `ref: main`, `status=failed`, `allow_failure=true`, `tag_list=['macos-arm64']`,
`duration=76.029779 s`, `created_at=14:16:26.290Z`, `started_at=14:16:37.254Z`,
`finished_at=14:17:53.283Z`, `failure_reason=script_failure`; `commit.id` =
`2181e5fef90aed3aeb020385bdaa0c27a7fd06c1`. Seven `=== CENSUS-SUMMARY` lines, verdict
`some-suite-red (fail=1 unmeasured=0)` at `14:17:52Z`. Every one of the seven cells holds its `115007` value —
`core` still `11/0 (231 filtered)`, `wipe` still `5/1` at `sage_wipe_empties.rs:689:10` in 41.85 s — so the
third main-tip reproduction says the same thing the second did. **But the row has no `sandbox` suite**, so
`!836`'s new darwin-gated test is neither compiled nor run by any cell of the census that watched its merge:
the Seatbelt *posture* landed with `!836`, and its *measurement* needs `!837` as well. Note the ordering that
makes this a trap — the job was created 2.3 s after the merge commit, so "a census row at the merge" is not "a
census row that tests what the merge added".

**The terminal rung is green, and it is green for a reason that is not a product cure.** `!834`
(`spec/357-darwin-etxtbsy`, head `a4d3f0cf`, base `737b9c6e`) touches **tests only** — three files:
`crates/jack-cli/tests/sage_wipe_empties.rs` (+53) and two provenance fragments. Its MR pipeline `7173` ran the
census as job **`115327`** (`ref=refs/merge-requests/834/head`, `status=success`, `allow_failure=true`,
`tag_list=['macos-arm64']`, `duration=105.274972 s`; the trace opens at `13:40:23.048636Z` and its
`section_end: step_script` is `13:42:06.939007Z`). Seven `=== CENSUS-SUMMARY` lines, verdict
`=== CENSUS-VERDICT all-suites-green (fail=0 unmeasured=0) ===` at `13:42:03.866944Z`. **Seven**, not eight:
`a4d3f0cf`'s base is `737b9c6e`, which predates `!837`'s `sandbox` arm, so this row says nothing about
sandboxing. Every suite's *total* is its value at `737b9c6e` (peer 18, core 11, clilib 74, later 2, signal 2,
setup 2, wipe 6) and every one prints a real `test result:` line — the run is measured, not an empty pass.

**`!834`'s head moved to `8e02f023` and re-ran green, and the run is still seven suites.** `8e02f023`'s only
parent is `a4d3f0cf`; its increment is a comment block (+10 lines in `crates/jack-cli/tests/sage_wipe_empties.rs`
naming the two non-witnessing controls) plus one provenance row, so the executable test set is the one `115327`
measured. Its pipeline `7196` ran the census as job **`115939`**: `ref=refs/merge-requests/834/head`,
`status=success`, `allow_failure=true`, `failure_reason=null`, `tag_list=['macos-arm64']`,
`duration=76.457711 s`, `created_at=14:30:23.859Z`, `started_at=14:31:23.121Z`, `finished_at=14:32:39.579Z`.
The job object's `sha` is `null`; `commit.id` = `8e02f023f4c0cd1f2f1323d13008cfab78ef0924` and the trace's
checkout line reads `Checking out 8e02f023 as detached HEAD (ref is refs/merge-requests/834/head)`. Seven
`=== CENSUS-SUMMARY` lines, every one `rc=0` — `peer 18/0`, `core 11/0 (231 filtered out)`, `clilib 74/0`,
`later 2/0` (2.09 s), `signal 2/0` (4.18 s), `setup 2/0` (2.67 s), `wipe 6/0` (42.13 s) — verdict
`=== CENSUS-VERDICT all-suites-green (fail=0 unmeasured=0) ===` at `14:32:35.480237Z`, and the job exits 0, so
there is no `ERROR: Job failed` line. `wipe`'s six are the same six by name, including
`an_open_write_handle_does_not_stop_the_spawn_on_darwin ... ok`. **Seven, not eight**: this tree carries no
`sandbox` arm, so the row says nothing about sandboxing, and the **eight-arm union** (`!834` ∪ `!837`) is still
**UNMEASURED**. The row that closes it is **defined by content, not by merge order**: the first census on a tree
carrying both `!834`'s `an_open_write_handle_does_not_stop_the_spawn_on_darwin` and `!837`'s eighth `sandbox`
arm. **It must also be a row on a `push` pipeline at a merge commit, not an MR-pipeline row** — every MR head
in this race is cut at `737b9c6e`, so an MR row can carry at most one side of the union and cannot witness it
(`116180` @`cf7962ee` is the worked case: seven arms, `wipe 5/1`, neither `!834`'s nor `!837`'s head in its
history). The distinction is load-bearing because both are armed and racing: if `!837` lands first, the main push
after it carries eight arms and still reads `wipe` 5/1 — a tree that looks like the union row and is not it.
The condition is cheap to check because the path sets are disjoint (`!834`: `sage_wipe_empties.rs` + two
provenance pages; `!837`: `.gitlab-ci.yml` only), so a **plain merge** of either side produces the union tree —
no rebase required. Read every `!834`-head cite on this page as the **run-time** head named beside it, never as
"the current head".

**What the green says, exactly.** `a4d3f0cf` (a) gates the Linux arm
`an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` behind
`#[cfg(any(target_os = "linux", target_os = "android"))]` and (b) adds
`#[cfg(target_os = "macos")] fn an_open_write_handle_does_not_stop_the_spawn_on_darwin`, which asserts the
spawn **succeeds** with the write handle still held. The trace confirms both directions: `test
an_open_write_handle_does_not_stop_the_spawn_on_darwin ... ok` is present, and
`an_open_write_handle_makes_the_spawn_fail…` is **absent as a result line** — it is not compiled on darwin. Read
this cell as **"the census now measures what darwin does"**, never "darwin gained Linux's ETXTBSY semantics".
The product did not change; a declared divergence became an assertion.

**Name `wipe`'s six; the count alone over-reads them.** They are
`an_open_write_handle_does_not_stop_the_spawn_on_darwin` — the **plant**, the only member that measures
darwin's semantics — `reinstalling_the_executable_never_makes_a_concurrent_spawn_fail` (`:508`) and
`installing_the_executable_in_process_never_poisons_a_concurrent_spawn` (`:587`), both **outside** the `cfg`,
both still run on darwin, and both **vacuous as race controls there**: their `busy == 0` is true by absence,
because darwin never raises `ETXTBSY`, so zero is guaranteed whether or not a write fd reaches the inode; and
`reinstalling_the_executable_changes_the_destination_inode`,
`wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering` and
`wipe_empties_the_brain_and_a_board_read_returns_nothing`, which carry no ETXTBSY weight at all. So the six are
**one measurement, a vacuous pair, and three ordinary arms** — not six load-bearing controls.

**Two count deltas belong to main's advance and to `!825`, not to `!834`.** `clilib`'s *total* grew 71 → 74
between `19398e59` (68p/3f = 71) and `239be6ba` (71p/3f = 74), which is the same +3 the §3.3 delta records;
`!825` then flipped its three reds green with the total **flat at 74** — the same "no test added, no test
skipped" shape as `wipe`. `core`'s 11 here and at `061b97b3` (not `239be6ba`'s 10) is `!823`'s darwin-arm
`dynmem` test inside the workspace filter, per §3.3's grading rule. Neither +3 nor +1 is an arm this MR added.

**And `115327` is a measurement, not a gate verdict.** The census row is `allow_failure=true`, and it went
green while every sibling row in `7173` was still `pending`/`created` — no `fmt-clippy`, no `test`, no `build`
had run. A green census licenses nothing about that MR's build or its mergeability; it is the same discipline
as the `7155` paragraph above, read in the opposite direction.

**The eighth arm exists and is green, and it is not a darwin measurement of sandboxing.** `!837`
(`ci/357-census-sandbox`, head `3f6f502f`) adds `run sandbox -p jack-sandbox --lib --no-fail-fast` and
`crates/jack-sandbox/**/*` to the MR `changes:` set, because before it **no job on any pipeline compiled
that crate** — `build-macos` runs `release.sh`, a plain build. Its own MR pipeline `7169` ran the census as
job **`115159`** (`ref=refs/merge-requests/837/head`, `status=failed`, `allow_failure=true`,
`duration=76.008651 s`, `created_at=13:32:26.179Z`, `finished_at=13:33:49.813Z`): **eight**
`=== CENSUS-SUMMARY` lines, with `sandbox` fourth, `rc=0`, `test result: ok. 12 passed; 0 failed; … 0
filtered out; finished in 0.00s`. Every historical arm holds at that head — `core` 11/0 (231 filtered),
`wipe` 5/1 at `sage_wipe_empties.rs:689:10` in 41.96 s — so the edit moves no existing cell. **But read the
new cell as compile-and-neutral-logic, not as sandboxing on darwin.** The crate contains no `macos`
reference at all (`git grep -c macos -- 'crates/jack-sandbox/**'` = 0, read at `3f6f502f`); the 12 are
`egress.rs` 8 + `lib.rs` 4; `linux.rs`'s 6 sit behind `#[cfg(all(target_os = "linux", feature =
"linux-sandbox"))]` at `lib.rs:275` (**at `3f6f502f`; it is `:256` at this page's `a718fda6` anchor** — the
`/proc`-set files did not move, this crate's `lib.rs` did) and correctly do not compile on darwin; and
`tests/escape_suite.rs` (the M2 escape gate against `LinuxSandbox`) is a `--test` target that `--lib` never
builds. This closes a **harness** hole and leaves the darwin sandbox finding **UNMEASURED**: `3f6f502f`
carries main `737b9c6e` plus `!837` only, so its `jack-sandbox` test set is main's — 12 tests, none
darwin-gated.

**`!837`'s current head reproduces that cell, and the 12 is a measured pre-`!836` count.** Job **`115635`**
(`ref=refs/merge-requests/837/head`, head `5d1235e5`, pipeline `7184`, `status=failed`, `allow_failure=true`,
`duration=77.526555 s`, sampled `14:16:20Z`) is the first eight-arm census on a branch that also carries the
harness fix: `sandbox` fourth, `rc=0`, `test result: ok. 12 passed; 0 failed; … 0 filtered out`. That the 12 is
`737b9c6e`'s count rather than a post-`!836` one is a **content check, not an inference**:
`crates/jack-sandbox/src/lib.rs` at `5d1235e5` is 12101 bytes and contains neither `confines_nothing_reason`
nor `darwin_report_names_seatbelt_and_the_surviving_egress_guard`; the same file at `2181e5fe` is 14739 bytes
and contains both (the same 12101 bytes as at `3f6f502f`). `!836` adds **two** lib tests but only one is
darwin-gated — `report_outside_macos_stays_generic` carries `#[cfg(not(target_os = "macos"))]` — so the darwin
count at `2181e5fe` is **13 = `egress.rs` 8 + `lib.rs` 5** (its six `#[test]`s less the non-macOS one), against
`737b9c6e`'s **12 = 8 + 4**. An eight-arm census whose `sandbox` cell reads **13** is therefore the one that
measures the Seatbelt arm, and the condition is again content, not merge order: the first census whose tree
carries both `!837`'s `.gitlab-ci.yml` arm and `!836`'s `crates/jack-sandbox/src/lib.rs`. Those path sets are
disjoint, so any `!837` merge onto a post-`2181e5fe` main yields that tree by plain merge. Neither row in hand
is that cell, and no cell on this page says anything about a macOS sandbox backend. Read `115635` as
**prediction-conditional** — a branch head whose base `737b9c6e` predates `!836`, never main state.

**The cell's oracle is narrow even when it exists.** `darwin_report_names_seatbelt_and_the_surviving_egress_guard`
asserts that `NoopSandbox::availability()`'s reason string contains `Seatbelt` and `egress` and that
`mechanisms().all_active()` is false. That is a **reporting** assertion about the no-op backend, not a
measurement of confinement — `!836`'s own comment says Jack has no Seatbelt backend and that nothing in the
product spawn path consumes `Sandbox` today. Write it as "the macOS posture is named correctly", never as
"darwin sandboxing is measured".

**The ETXTBSY divergence now has a payload, and it is not "the test fails".** `115635` is the first darwin
trace that carries the panic message, because `5d1235e5` also fixes the census harness's panic capture (Rust
≥1.73 prints the message on the line *after* the panic location). Trace lines `:139`/`:140` read:

```
:139 panicked at crates/jack-cli/tests/sage_wipe_empties.rs:689:10:
:140 exec while a write handle is open must fail with ETXTBSY: ExitStatus(unix_wait_status(0))
```

`unix_wait_status(0)` is exit status 0 — the spawn returned `Ok` and the child ran to completion. So on darwin
the *premise* does not hold: an exec with the inode open for writing is not refused. That is the measurement
§3.1's F4 inferred from `expect_err` firing. Write the divergence as **"the target does not enforce ETXTBSY,
so the Linux arm can never reach its assertion here"**, never as "fails with a different error".

**Corollary: no red from a pre-`5d1235e5` trace has a known payload.** The harness truncated the message, so
on `112720`, `113092`, `113742`, `114659`, `115007`, `115051` and `115679` the message line is **ABSENT
(harness)** — not empty, and not "there was no message". The two independent observations of the one site are
`114659` @`572524da6f` (`wipe` 42.03 s; the panic line is followed immediately by `test result: FAILED`) and
`115635` @`5d1235e5` (`wipe` 41.68 s), and only the second carries the payload; cite them as a pair, and do not
read the earlier silence as a different symptom.

**Read `fail=1` as a label, not a count — it is an assignment** (`.gitlab-ci.yml:1747`,
`[ "$rc" -eq 0 ] || FAIL=1`, against the real counter `UNMEASURED=$((UNMEASURED+1))` at `:1750`, merged into
the verdict at `:1771–1775`). Here `FAIL=1` and one red suite coincide; at `19398e59` the same label rode six
red suites. Counts come from the per-suite `CENSUS-SUMMARY` lines, never from the verdict brackets — and the
`(124/137 = 1200s HANG bound fired; 127 = cargo missing)` text on every summary line is the `rc` legend
printed at `:1740`, which also appears on suites that finished in 0.01 s. Neither string is an event.

**At `114373` the one remaining red is the declared divergence, and the port leaves it exactly where it was.**
(This paragraph is scoped to that column; the later `115327` column is green only because `!834` turned the
divergence into an assertion — the divergence itself is not cured there either.) `wipe` prints `test result:
FAILED. 5 passed; 1 failed` in 42.38 s and the single failure is
`an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy`, panic at
`crates/jack-cli/tests/sage_wipe_empties.rs:689:10` — the ETXTBSY divergence §3.1 and §3.2 already name as
product-side, not a `/proc` red. So the harness port cures **all four** `/proc` reds and leaves the
divergence exactly where it was.

**Cause split — the five control reds were ONE gap plus one divergence, not five species.** Four of §3.3's
five control reds were a single `/proc` harness gap (`later` at `:423`, both `signal` at `:126`, `setup` at
`:145`), cured by routing all three files through one `common::pid_alive` helper —
`crates/jack-cli/tests/common/mod.rs`, selected `#[cfg]` procfs vs `kill(pid, 0)`, with the
`pid > i32::MAX as u64` refusal so a high pid cannot arrive as a negative `pid_t` — on a fix whose own
comment says nothing is delivered: `kill(pid, 0)` only asks whether signalling is permitted. The fifth red
was the ETXTBSY divergence, untouched. Read the "5" as **one harness defect plus one declared divergence**.

**A red on `fresh_setup_completes_with_zero_questions` does not measure the zero-question contract.** At
`a5bce9d0` and `b145aead87` that test panics at `sage_setup.rs:192` (`node_alive_seen`), a liveness
precondition whose only writer is the `:145` `/proc/{node_pid}` probe; the assertions the test exists to
make (`:180` exit status, `:187` sentinel) had already passed before control reached it. So on darwin a red
there means the zero-question contract is **UNMEASURED**, never **violated** — the difference between a
harness red and a product verdict. At `47380b40` the test passes (`setup` 2/0), the first time on darwin
that contract is actually measured rather than shadowed by a liveness precondition.

**What this section does and does not establish.** It measures the harness-port **head** (`47380b40`) and
then the **merged tree on main** (`061b97b3`) — the same tree by whole-tree identity, two jobs, one
`macos-arm64` runner, one day. It shows the liveness arm of S3 is cured there, and it makes `115007` the
first main-branch census row to read **one** red rather than five or thirteen. It does not close the ETXTBSY
divergence, does not measure `macos-x86_64`, and does not by itself flip the page's "no darwin green"
declaration — that is a ruling for the S3 lane, not this page.

## §3.5 First standing main-branch darwin green — fifteen executed rows, `58e04b7e` → `9a099810`

**The page's "no darwin green on main" declaration is superseded here; the ETXTBSY divergence is not.** Fifteen
push pipelines on `ref: main`, each carrying an **executed** `test-macos-census` row on `macos-arm64`, all
print the same verdict line:

```
=== CENSUS-VERDICT all-suites-green (fail=0 unmeasured=0) ===
```

| job | pipeline | tested sha | verdict printed (UTC) | row duration |
| --- | --- | --- | --- | --- |
| `116497` | `7224` | `58e04b7e` | `2026-10-28T16:08:57.483Z` | 77.62 s |
| `116706` | `7231` | `2e43bb9d` | `2026-10-28T16:48:57.877Z` | 76.23 s |
| `116984` | `7239` | `bbf930b0` | `2026-10-28T17:16:54.303Z` | 140.91 s |
| `117708` | `7258` | `08484cb4` | `2026-10-28T19:03:17.227Z` | 253.33 s |
| `119179` | `7311` | `9d848e10` | `2026-10-28T20:52:47.749Z` | 82.13 s |
| `119341` | `7319` | `91c8fa39` | `2026-10-28T21:24:31.793Z` | 77.76 s |
| `119653` | `7335` | `51de6282` | `2026-10-28T22:53:21.476Z` | 76.30 s |
| `119773` | `7341` | `b3d0f723` | `2026-10-28T23:29:15.574Z` | 78.25 s |
| `119897` | `7347` | `78bd4767` | `2026-10-29T00:02:21.873Z` | 82.64 s |
| `120415` | `7368` | `52d02c69` | `2026-10-29T01:26:02.814Z` | 78.10 s |
| `120696` | `7379` | `8474e0f6` | `2026-10-29T02:19:11.441Z` | 77.52 s |
| `120907` | `7387` | `d79885e2` | `2026-10-29T02:36:23.313Z` | 75.93 s |
| `121162` | `7399` | `c2d09542` | `2026-10-29T03:33:04.956Z` | 87.10 s |
| `121656` | `7428` | `3ada8bba` | `2026-10-29T11:12:34.327Z` | 77.27 s |
| `121766` | `7431` | `9a099810` | `2026-10-29T11:16:51.986Z` | 91.06 s |

The **first** of the fifteen is `116497` at `58e04b7e`; the row immediately before it is the last red,
`115679` at `2181e5fe` (pipeline `7185`), which printed `some-suite-red (fail=1 unmeasured=0)` at
`2026-10-28T14:17:49.112Z`. The darwin census ladder is therefore 13 → 5 → 1 → 0, and its 0 lands at
`58e04b7e`. All fifteen: `allow_failure: true`, `ref: main`, `runner.description = fdef-mac-mini macos-arm64 shell`
(the field carries the runner name, its tag list and its executor), `runner.tags = ['macos-arm64']`. Read them as **fifteen independent executions**, not one row re-anchored: their trees differ
(`58e04b7e^{tree}` = `1b246469`, `2e43bb9d^{tree}` = `6a65373a`, `bbf930b0^{tree}` = `5b1dcac9`,
`08484cb4^{tree}` = `8f070474`, `9d848e10^{tree}` = `850f1a8c`, `91c8fa39^{tree}` = `b9136171`,
`51de6282^{tree}` = `aada24e7`, `b3d0f723^{tree}` = `e710756b`, `78bd4767^{tree}` = `9325901f`,
`52d02c69^{tree}` = `ce1f1d35`, `8474e0f6^{tree}` = `3abdb361`, `d79885e2^{tree}` = `963da218`,
`c2d09542^{tree}` = `ffe87347`, `3ada8bba^{tree}` = `401592bf`, `9a099810^{tree}` = `ab87489f`); the
licence axes move under them — all four (`crates`, `conformance`, `ops`, `.gitlab-ci.yml`) differ between the
last red (`2181e5fe`) and `d79885e2`, the `crates` axis moves again at `c2d09542` (`#373`, `!875`) and again
at `9a099810` (`#227`) — which is why each row is counted as its own execution rather than a re-run of its
predecessor.

**Per-suite, identical in all fifteen runs** (measured each one separately; the seven suites are the
harness's fixed order — `peer`, `core`, `clilib`, `later`, `signal`, `setup`, `wipe`):

| suite | passed | failed | ignored | filtered out | wall clock |
| --- | --- | --- | --- | --- | --- |
| `peer` | 18 | 0 | 0 | 0 | 0.00–0.01 s |
| `core` | 11 | 0 | 0 | 231→241 | 0.01–0.05 s |
| `clilib` | 74 | 0 | 0 | 0 | 0.38–0.79 s |
| `later` | 2 | 0 | 0 | 0 | 1.63–3.36 s |
| `signal` | 2 | 0 | 0 | 0 | 3.81–5.23 s |
| `setup` | 2 | 0 | 0 | 0 | 2.36–2.92 s |
| `wipe` | 6 | 0 | 0 | 0 | 40.71–96.46 s |

**115 passed, 0 failed, 0 ignored, `unmeasured=0` in every row.** Two read rules that the trace makes
necessary: every suite prints its `test result:` line **twice** in sequence (harness echo) — count each suite
once, or the total doubles to 230; and `core`'s filter width is the census's own test filter, not a skip that
hides a failure (the other six suites filter 0).

**The one cell that moves is `core`'s filter width, and the `115` total never does.** The selected `core`
tests stay 11 in all fifteen rows, but the filter widens as `core` grows: `231` for the first five
(`58e04b7e`, `2e43bb9d`, `bbf930b0`, `08484cb4`, `9d848e10`), `233` for the next three (`91c8fa39`,
`51de6282`, `b3d0f723`), `234` for the next four (`78bd4767`, `52d02c69`, `8474e0f6`, `d79885e2`), and `241`
for the last three (`c2d09542`, `3ada8bba`, `9a099810`). Read the `core filtered` cell off each row's own
trace; do not carry one row's width to another.

**A green row inside a failed or canceled pipeline is the fence working, not a contradiction.** Pipelines
`7258` (`08484cb4`), `7335` (`51de6282`) and `7379` (`8474e0f6`) are **`failed`** overall, and `7231`
(`2e43bb9d`), `7319` (`91c8fa39`) and `7341` (`b3d0f723`) are **`canceled`**, yet each carries a green census
row — which is exactly why this page counts rows and never pipeline status words: `test-macos-census` carries
`allow_failure: true`, so no pipeline is gated by it in either direction, and the census can record a darwin
break but cannot red a pipeline.

**The first green is a superseded assertion, not the same assertion repaired — the divergence stands.** The
red before the run, `115679` at `2181e5fe`, is `wipe`'s
`an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy`, failing at
`crates/jack-cli/tests/sage_wipe_empties.rs:689`. In `116497` at `58e04b7e` that test name is **absent** from
`wipe`; the suite instead carries `an_open_write_handle_does_not_stop_the_spawn_on_darwin`, which passes. So
`58e04b7e` is the first row where `wipe` reads 6/6, but the assertion that was red was replaced, not repaired:
the ETXTBSY divergence §3.1/§3.3/§3.4 describe is still there and still product-side. (The Linux
`test`-stage red `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` in
`crates/jack-cli/tests/embed_tier_wiring.rs` is a *different* test with the same name; `121763` at `9a099810`
is the first executed proof that one passes — that witness belongs to the #227 row, not this census.)

**The newest anchor is measured by its own row; the earlier four-axis licence is kept only as history.**
`9a099810` (`#227`) carries `121766` on its own push pipeline `7431`, so no transfer argument is needed at the
tip. The licence was written for an earlier tip: `8f07d2ac` was main when the three-row form of this section
was first written, and its push pipeline `7391` carries **no macOS row at all** (change-filtered after a
docs-only diff). So `120907`'s green was carried across by four-axis identity — `8f07d2ac`'s first parent is
`d79885e2`, plus the docs-only `!883`, and these four axes are identical between the two:

```
crates          873b722ef68a4f3ee7dfe7fb12eea1f82d74088e
conformance     27d3dcd45964e121415bc02f80bd28f70779c648
ops             7b3ae28bd15d045198d3097dadc10e6c85f98919
.gitlab-ci.yml  0c1b974ada47c85ae61f1fdaac890449021a7c6c
```

That was the honest reading while the tip had no row of its own; rows at both `d79885e2` and `8f07d2ac`'s
neighbours retire the need for it. Keep the rule, not the gap: a sha with no row of its own is UNMEASURED at
that sha, and the four-axis licence is how to bridge one when no better row exists — but prefer the row.

**Canceled rows in the same window are UNMEASURED, and there are eight of them.** `116451` (pipeline `7223`,
`8166609c`), `118899` (`7295`, `de1af776`), `119106` (`7309`, `e9122857`), `120184` (`7360`, `6c46c1aa`),
`120229` (`7361`, `fc2971ed`), `120277` (`7362`, `5285db13`), `120859` (`7386`, `cd17d2a2`) and `121721`
(`7430`, `200df479`) all read `canceled`. A canceled census row is not a red and not a green; it measures
nothing.

**What this section does and does not establish.** It establishes that the seven-suite darwin census is
**green in all fifteen executed rows on main** — eight canceled rows in the same span measure nothing —
one `macos-arm64` runner image, over roughly nineteen hours, and it retires the sentence in §4 that read
"no main-branch row yet supplies a green one". It does **not** cure ETXTBSY, for the reason given above: the
first green replaces the failing assertion rather than repairing it, and the divergence §3.1/§3.3/§3.4
describe is still there and still product-side. It does **not** measure the `sandbox` suite — none of the
fifteen runs contains one, so `darwin_report_names_seatbelt_and_the_surviving_egress_guard` remains
UNMEASURED (§4). It says nothing about `macos-x86_64`, and it changes no gate, because the row is
`allow_failure: true` — the census can record a darwin break but cannot red a pipeline.

## §4 What this page does not establish

- §1 and §2 do **not** measure darwin — they are a Linux-side reading of source at `a718fda6`, and the darwin
  arms in §2 are proposals. The exceptions are §3.1, §3.2, §3.3, §3.4 and §3.5: executed `macos-arm64`
  censuses, each at its own anchor (`19398e59` for the census-branch run; `239be6ba`, `6714d325`, `1e6613c9`,
  `737b9c6e`, `2181e5fe` and the fifteen §3.5 anchors `58e04b7e` … `9a099810` for the main runs; `eaec8325`/`a5bce9d0` for the
  post-fix branch pair;
  `b145aead87` for the post-merge control; `47380b40` for the harness-port head and `061b97b3` for the same
  tree merged on main; `a4d3f0cf` for the `!834` head at run time and `5d1235e5` for the `!837` head) and its
  own job.
  Read every cite at the anchor named in its own section.
- §3.1–§3.5 measure **one macOS runner image on one day**. They do not establish that the reds
  reproduce beyond the blob-identity comparisons made in each section, and they establish nothing about
  `macos-x86_64` or any other Apple host.
- §3.3 is a **pre-merge branch** measurement, and §3.3's `b145aead87` row is a **control**, not the gate:
  it measures the product pair on a main tree whose harness port is still unlanded, so its 5 reds are the
  expected result, not a regression and not the cure's witness. The S3 gate row is §3.4's `114373` at
  `47380b40`, the **harness-port MR's head**, and it reads **1 red**; the merged tree `061b97b3` reads the
  same 1 red at `115007` (§3.4), so the row no longer has to be read off a branch ref. That residual red is
  the declared ETXTBSY divergence, not a `/proc` red. Whether a one-red row closes S3, and whether the §3
  item-8 row is also required, is a ruling for the S3 lane. **That bullet is now superseded on its last
  clause:** a main-branch row does supply a green one — fifteen executed rows (§3.5), the first `116497`
  @`58e04b7e`, the last `121766` @`9a099810`, all `all-suites-green (fail=0 unmeasured=0)` over the
  seven-suite census, with eight interleaved canceled rows measuring nothing. The earlier main rows stand as written: `113092` at `239be6ba` reads 13, `114273` at
  `b145aead87` reads 5, and `115007` @`061b97b3`, `115051` @`737b9c6e` and `115679` @`2181e5fe` all read 1.
- It does **not** measure the macOS sandbox posture, including after `!836` merged at `2181e5fe`: no census
  row has yet run a `sandbox` suite on a tree that carries `!836`, so
  `darwin_report_names_seatbelt_and_the_surviving_egress_guard` is UNMEASURED, and its oracle is a reporting
  assertion on `NoopSandbox` in any case.
- It does **not** settle the R-A2 / R-A5 API choice; those are `UNRESOLVED` on purpose.
- It does **not** claim `registry.rs`'s open question (the *reference tool's* exact liveness predicate, held) is
  answered; that is a reference-behaviour question, orthogonal to the darwin port.
- It does **not** cover non-crates surfaces (installer, `ops/**`, CI). Those are the S5 / S1 lanes.
