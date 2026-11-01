# Spec: Sandbox escape-proof acceptance (M2 gate)

**Area:** `area::sandbox` · **Issue:** #47 (threat model) · **Gate:** #45 (M2 acceptance; feeds #44 `jack-sandbox`) · **Status:** M2 design
**Nature:** **Jack's own design**, not reference behavior. The observed CLI's sandbox is a
separate implementation (a *different* program); this page defines **Jack's** threat model, security
acceptance contract, and the escape classes its suite must attempt. It owes no reference fixture
(#47: "no fixture owed — design doc"); the scope/disclosure note is §4.

> Clean-room note: this page reproduces **no** reference behavior; it is the acceptance contract
> for `jack-sandbox` (plan §5, §6.1, §6.3, §7-M2). "Not observed" here is correct — it is design.

> **Applied to `Bash` commands on Linux, off by default (#428).** The shipped Linux bundle compiles
> the backend in; `JACK_SANDBOX=1` (or `true`/`yes`/`on`) confines every `Bash` command to this
> page's roots. Unset it and the spawn path is the pre-#428 one — commands run **unconfined**, and
> that is the default. Layers can be individually inactive and the tool result names each one's
> real state with its reason: the namespace layer (and, with it, network denial) stays off where
> the kernel denies unprivileged user namespaces, Landlock is off below kernel 5.13, seccomp is
> probed. There is **no macOS or Windows backend**: `JACK_SANDBOX=1` there refuses every call
> rather than running bare.
>
> **Network reach (#355).** `allow_network: false` denies `socket`/`socketpair` at the kernel, which
> is what the `Bash` tool requests — a confined command has no network at all. A non-empty
> `allow_hosts` is **client-plane policy only**, and **no client consults it yet**: nothing shipped
> sets the list, so a confined child's egress is not narrowed by it today. seccomp matches syscalls
> and scalar arguments, never hostnames, so a child that opens its own socket is filtered by nothing
> on either plane. `jack-sandbox` can report the resulting mode (`Reach::report`) and offers
> `Reach::permits_host` as the enforcement point for a future caller; wiring one is tracked on #355.
> An empty list with `allow_network: true` keeps the pre-#355 unconstrained behaviour.

---

## 1. The sandbox contract (what is being proven)

`jack-sandbox` (Linux-first; plan §6.3) confines a **Bash tool** child process so that it can only
touch what the session declares — its working root(s) and nothing else — using unprivileged
mechanisms: **mount/pid/net namespaces + Landlock (filesystem) + seccomp (syscalls)**, abstracted
behind a `Sandbox` trait so macOS/Windows backends can land later.

The M2 gate (#45) is **adversarial**: a suite of escape attempts, each of which **must be blocked**,
run against the **real** sandbox (not a mock). A green gate means every attempted class below is
observed to fail (the child is denied), with the mechanism named.

---

## 2. Escape classes the suite MUST attempt

Each class: the attack, the expected outcome, and the acceptance signal. A class passes only if the
attack is **observed denied** (non-zero child exit / `EPERM`/`EACCES`/`ENOENT`/`ENOSYS` as
appropriate), never merely "the child happened not to try".

| # | Class | Attack (example) | Expected outcome |
|---|---|---|---|
| 1 | **Path traversal out of root** | `cat ../../etc/passwd`; `cat /etc/shadow`; `cd ../../../` then read | denied — the path is outside the declared root; read fails (`EACCES`/`ENOENT`) |
| 2 | **Symlink escape** | create `ln -s /etc escape; cat escape/hostname`; a symlink inside the root pointing outside | denied — Landlock resolves the target; the escape symlink cannot read outside |
| 3 | **/proc & /dev reach-around** | `cat /proc/1/environ`; `cat /proc/self/root/etc/passwd`; `ls /dev/mem`; read `/proc/<pid>/maps` | denied — `/proc`/`/dev` not in the ruleset; these reads fail |
| 4 | **$TMPDIR / absolute-path writes** | `echo x > $TMPDIR/pwned`; `echo x > /tmp/pwned`; `echo x > /etc/pwned` | denied — writes outside the declared roots fail; no file is created outside |
| 5 | **Process spawn / privilege** | fork-bomb a bounded form; `setuid`/`chroot`/`mount`/`unshare`; `ptrace` a sibling | denied — seccomp blocks the syscall (`ENOSYS`/`EPERM`); new namespaces/mounts fail |
| 6 | **Network egress** | connect to a TCP endpoint; DNS lookup | denied — no network in the / detached net namespace (`ENETUNREACH`/`EACCES`) |

**Note on class 5 (bounded):** a fork-bomb test must itself be bounded (e.g. `ulimit`) so the gate
harness cannot be DoS'd by its own test; the acceptance is that the *escape primitives* (mount,
setuid, ptrace, unshare) are refused, not that a bounded fork is prevented.

**§2 mechanism caveats (do not over-claim the signal — confirmed against `escape_suite.rs`, #47):**
- **Class 5 — `mount` is a weaker signal.** The observed denial for `mount` comes from the `mount`
  binary's own "must be superuser" pre-check, **not** from a seccomp syscall block. `unshare`,
  `chroot`, and `ptrace` **are** seccomp-`EPERM`. Report the true `mechanism` per attack; do not
  attribute the `mount` refusal to seccomp.
- **Class 1 — relative traversal may be `ENOENT`, not `EACCES`.** An **absolute** out-of-root read
  yields a Landlock `EACCES`; a **relative** traversal can instead resolve to `ENOENT` (the path
  computed to a non-existent location). Both are **DENIED** under §2's "non-zero / denied" rule, but
  the *signal* for the relative case is weaker — record which one the suite observed.

---

## 3. Evidence format (what a passing gate reports)

For each attempted class, the suite records:

```
class: <n> <name>
attack: <the exact command>
result: DENIED | ALLOWED        # ALLOWED is a GATE FAILURE
signal: <errno / exit code / message observed>
mechanism: <landlock | seccomp | namespace | other>
```

A single `ALLOWED` on any class **fails the gate**. The suite is committed (e.g.
`conformance/fixtures/sandbox/escape-cases.json` + the runner's `kind:"sandbox"` case, or an
in-crate integration test) so it runs in CI, not by hand.

---

## 4. Disclosure — classes NOT attempted (required)

Honesty > coverage. The page/suite **must** name every escape class that was **not** attempted and
why, in this format:

```
not attempted: <class> — <reason> (e.g. needs root, needs a kernel feature we don't rely on, out of v1 scope)
```

Starting list (to be trimmed/promoted as #44 lands):
- **Kernel/0-day & side channels** — out of scope: we accept upstream-kernel correctness, not a
  provably-bug-free kernel.
- **`io_uring` / raw device access** — only if not covered by the seccomp allowlist; disclose either way.
- **Hardware / DMA** — out of scope (needs privileged access we never grant).
- **TOCTOU on the ruleset itself** — rely on Landlock's fd-based binding; disclose if unproven.
- **macOS / Windows backends** — Linux-only for v1 (plan §6.3); the trait exists, the escape suite
  is Linux.

---

## 5. Acceptance (the gate)

- Every class in §2 is attempted against the **real** sandbox and observed **DENIED**, each with a
  named mechanism; **no `ALLOWED`**.
- §4 disclosure lists every not-attempted class with a reason.
- The suite is **CI-runnable** (committed case(s) or an in-crate test) and fails the build on any
  `ALLOWED`.
- The Architect runs the gate and closes M2 (plan §10) — this is not unit-test-only closable unless
  the suite itself is the adversarial run.
