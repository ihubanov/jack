# Darwin liveness: the `/proc` dependency inventory

**Area:** `area::spec` (cross-cutting platform) · **Issue:** #357 (step 3, "`/proc`-free process checks")
**Status:** measured inventory at `a718fda6`; §2 is PROPOSAL; §3.1 now carries a **first executed darwin
census** at `19398e59` (census-branch head, not yet on main). **Nature:** a reading of Jack's **own** source,
not reference behaviour — no reference fixture is owed.

**Anchor: every cite on this page is measured at `a718fda6`** (`docs/spec/platform/darwin-liveness.md` has no
earlier rev). `a718fda6` is main's merge commit for !819 (parents `6c4e9f05` + `74150254`). This page is
observation at that rev; §2 is **PROPOSAL**, not observed behaviour.

Post-anchor main has advanced to `008513c7` (6 commits). The delta touches four paths
(`crates/jack-core/src/agent.rs`, `crates/jack-core/src/read_ledger.rs`, two provenance pages) and **none of
them is in the `/proc` set below**, so every §1 row is also true at `008513c7`. Cites stay pinned at `a718fda6`.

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
8. **A darwin row that RUNS the tests.** Status: **SUPPLIED on the census branch at `19398e59`** (job
   `112720`, §3.1) — the row exists and executes all four integration targets plus the `jack-cli` bin unit
   suite on `macos-arm64`. **It is not yet on main** (the job lives in MR !821, Draft), so items 2–7 remain
   **UNOBSERVED on main** until that MR lands and a `macos-arm64` row runs from `main`. A green `build-macos`
   still cannot close S3 by itself.

## §3.1 First executed darwin census — measured at `19398e59`

**Anchor: this section is measured at `19398e59`** (census-branch head of MR !821), *not* at `a718fda6`. Every
`file:line` below is a cite at `19398e59`. Run: job **`112720`** `test-macos-census`, pipeline **`7086`**,
runner `fdef-mac-mini` (`macos-arm64`), `status=failed`, `allow_failure=true`, `duration=261.49 s`,
`finished_at=2026-10-28T09:28:47.764Z`, rustc 1.99.1 / Python 3.9.6 (`/usr/bin/python3`).

**Read rule — `fail=` is a flag, never a count.** The verdict line is
`=== CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0) ===`. `fail=1` means *at least one* suite reported
test failures; **six** suites did. Count reds only from the per-suite `test result:` lines. `unmeasured=<n>`
*is* a count, and it is the number of suites that emitted no `test result:` line at all (a compile error, a
missing tool, or a hang) — those are UNMEASURED, never green and never red.

**Read rule — red with zero `test result:` lines is a COMPILE error.** A census run that is red while
emitting no `test result:` line at all never ran a test binary; it is evidence about the build (a compile
error, in practice), not about behaviour. Do not read it as an assertion failure or as a suite red.

**Fence — a green pipeline is not darwin evidence.** `test-macos-census` carries `allow_failure: true`
(as the `112720` row shows), so pipeline colour can never witness the darwin verdict in either direction:
a failing or skipped census row still leaves the pipeline green. The census row id and its `test result:`
/ `=== CENSUS-SUMMARY` / `=== CENSUS-VERDICT` lines are the only evidence; a green pipeline next to an
absent census row means nothing. If a pipeline contains no `test-macos-census` row for the rev under test
— pipeline `7090`, a `main` push, has none — the §1/§3 census arms are **unmeasured**, and that absence is
checkable through the API without spending a run. That same pipeline did run two `macos-arm64` rows green,
`build-macos` (`112840`) and `bundle-smoke-macos` (`112841`), which is precisely why green darwin rows are
not census evidence: both measure the build and the bundle, neither executes a test binary, and the arms
S3 is written against are test arms. A census row that is canceled, including one canceled
at creation with `started_at=null`, is not a measurement. A job named `sage-node-darwin` is not that row:
it is a Linux `golang` cross-build of `sage-gui` on the `rust` runner tag (job `112839` in `7090`, green),
so its green measures the Go cross-build, not darwin behaviour. The only executed census recorded on this
page is `112720`; its canceled predecessors are not evidence.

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
  assertion), not a liveness fix.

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
(`sage_node.rs:1430`) ran inside the bin suite and **passed** on darwin at `19398e59`.

## §4 What this page does not establish

- §1 and §2 do **not** measure darwin — they are a Linux-side reading of source at `a718fda6`, and the darwin
  arms in §2 are proposals. §3.1 is the exception: it is an executed `macos-arm64` census, at a different
  anchor (`19398e59`) and a different status (census-branch head, not main). Read every cite at the anchor
  named in its own section.
- It does **not** settle the R-A2 / R-A5 API choice; those are `UNRESOLVED` on purpose.
- It does **not** claim `registry.rs`'s open question (the *reference tool's* exact liveness predicate, held) is
  answered; that is a reference-behaviour question, orthogonal to the darwin port.
- It does **not** cover non-crates surfaces (installer, `ops/**`, CI). Those are the S5 / S1 lanes.
