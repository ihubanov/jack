# Spec: library-mode judge provisioning — the shim, the writable managed config, and no local model (#681)

**Area:** `area::dynmem` · **Issue:** #681 · **Context:** #224 (the mode seam and the managed config),
#272 (install wiring), #454 (`HUNCH_MODE` is Hunch's, not Jack's), #511 (endpoint mapping), #516
(bundled interpreter), #562 (provider auto-selection), #679 (a fail-open judge must never end the
turn in error)
**Status:** OBSERVED — the mechanism is a tree-read of Jack's own sources and installer; the
**deployment shape** is the KAI-online container field report of 2026-11-24 (green in CI). Nothing
here was measured on a fresh container from this tree.
**Register:** field report + tree-read. Jack behaviour only.
**Anchor:** the tree that carries `child_command`, `bundled_interpreter`,
`interpreter_in_paths`, `is_zipapp` and `no_interpreter_reason` in
`crates/jack-dynmem/src/judge_child.rs`, beside `managed_config_writable` and
`managed_config_write_reason` from the preceding change — i.e. both §9 hardening items are in.
Every code claim names its file and item; this page deliberately carries no line anchors, because
the cited items are stable symbols while line numbers are not.

> **Why this page exists.** Library mode is the only judge transport that works where there is **no
> local model and no local judge service**. It also has three provisioning preconditions that fail
> *silently* when wrong, because the transport is fail-open by contract: the turn stays green and the
> judge simply never answers. That combination — required configuration whose absence is invisible —
> is what this page pins, so a container deployment can be provisioned once and checked.

---

## 1. What library mode is

`JACK_JUDGE_MODE=library` selects [`JudgeMode::Library`]: one warm **child process** per transport,
spoken to over newline-delimited JSON-RPC on stdin/stdout, spawned on the first judgement and killed
when the transport drops. There is no daemon, no port and no service to keep alive — it dies with the
session.

The other mode, `http` (the default), is one `POST <url>/v1/judge` to a **per-machine judge service**
that defaults to `http://127.0.0.1:8791`. That service needs a local model behind it. A container with
no local model has nothing to serve that endpoint, which is exactly the case library mode exists for:
the child runs Hunch's own logic in-process and calls a **remote** OpenAI-compatible backend.

**`library` is Jack's transport word, not a Hunch judging mode.** The child's own judging mode is a
separate value (`one_token`, `deliberate`, `auto`, …) and lives in the managed config file. Writing
Jack's transport word into that file made the child answer nothing at all (#443); Jack now refuses to
write `library` there and substitutes `one_token`.

**Mode parsing is fail-safe to HTTP.** Only an explicit `library` (trimmed, case-insensitive) selects
the library transport. A typo, an empty value, or any other word resolves to `http`, so an unreadable
mode never silently disables the judge. Jack reads **only** `JACK_JUDGE_MODE` for this; Hunch's own
`HUNCH_MODE` is never consulted (#454), because a co-located deployment may export it for its own
Hunch use.

## 2. The four provisioning facts

Field report, KAI-online container integration (2026-11-24), working configuration:

| # | Fact | Why |
|---|---|---|
| 1 | `JACK_JUDGE_MODE=library` | the only transport with no local service behind it |
| 2 | `JACK_JUDGE_CHILD` may name **either** bundle member: the `jack-hunch` shim or `lib/jack/hunch.pyz`. The shim is the normal choice | a non-executable `.pyz` child is run through the bundled interpreter, then a host `python3` — the shim's own precedence (#681). The shim is still preferred: it resolves the prefix from `$0`, so a child spawned *through* the shim keeps working even when the running `jack` is not the one beside it |
| 3 | `JACK_JUDGE_MANAGED_CONFIG` names an **agent-writable** file, e.g. `$JACK_CONFIG_DIR/judge-managed.json` | Jack **rewrites** that file on every spawn with plain `std::fs::write`. A root-owned file under the install prefix fails with `EACCES` |
| 4 | `JACK_JUDGE_URL` unset | it is the HTTP transport's endpoint and has no meaning in library mode; the child's backend comes from the managed config |

And the accuracy dial that goes with fact 4: **reasoning off, mode `one_token`**, against a reasoning
backend. A reasoning model's first token is reasoning, not the verdict, so a constrained single-token
read returns nothing usable.

## 3. The environment surface

Paths and switches only — **behaviour never rides the environment** (#224's trap: an env-only
configuration silently falls back to a low-accuracy single-token mode, and the judge looks like it is
working while being much worse).

| Variable | Mode | Meaning |
|---|---|---|
| `JACK_JUDGE_MODE` | both | `library` selects the child; anything else is `http` |
| `JACK_JUDGE_CHILD` | library | path to the child: an executable (`<prefix>/bin/jack-hunch`, the normal choice) or a zipapp (`<prefix>/lib/jack/hunch.pyz`, run through an interpreter) |
| `JACK_JUDGE_MANAGED_CONFIG` | library | path to the JSON file the child is launched with as `--config <path>`; must be writable |
| `JACK_JUDGE_MANIFEST` | library | optional provision manifest carrying the release `ref`; Jack reads it and never resolves a release over the network |
| `JACK_JUDGE_MODEL` | library | optional override; unset means the session's own configured model is written instead |
| `JACK_JUDGE_URL` | http | the judge service base URL; defaults to `http://127.0.0.1:8791` |
| `JACK_JUDGE_API_KEY` | http | a `Bearer` token, only needed beyond localhost |
| `JACK_JUDGE_PROVIDER_AUTO` | library | **default off**; when on, a probe measures what the backend can actually do and selects the judging mode from that measurement |

**Install defaults.** When the environment names nothing, the provision falls back to the layout
`install.sh` creates — `<exe_dir>/jack-hunch` and `<exe_dir>/../etc/jack/judge-managed.json` — and a
candidate is adopted **only when the file exists**. A tree with no bundled judge therefore keeps the
HTTP default instead of naming a phantom child; an explicit path always wins.

**Endpoint fallback.** A fresh install's managed config names no endpoint, and the child does not
discover the agent's provider itself. The spawn therefore maps Jack's own gateway onto Hunch's
explicit backend names — `JACK_BASE_URL` → `HUNCH_BACKEND_URL`, `JACK_API_KEY` → `HUNCH_BACKEND_KEY`
— but **only for names that are missing**. Precedence, highest first: (1) the managed config file's
`base_url`/`url`/`api_key`, which the zipapp passes to Hunch explicitly; (2) an explicit
`HUNCH_BACKEND_*` already in the inherited environment; (3) Jack's own `JACK_BASE_URL`/`JACK_API_KEY`.

`HUNCH_MODE` is scrubbed from the child's environment before the spawn. The zipapp assigns `HUNCH_MODE`
from the managed config *after* applying the environment, so the file governs and an unrelated export
can never leak in.

## 4. The managed config file

The child is launched as `<child> --config <managed-config>`. Jack reads the file, edits it, and
writes it back as pretty JSON. The ownership split is the contract:

| Key | Owner | What Jack does on each spawn |
|---|---|---|
| `model` | Jack | writes `JACK_JUDGE_MODEL`, else the session's configured model; **removes** a stale value when it has neither, so the child's own default applies |
| `ref` | Jack | writes the manifest's locked release ref when one resolves; leaves the file's existing value alone when it does not |
| `mode` | Jack | always leaves a valid **judging** mode in place: a measured mode wins, then a valid value provisioning wrote, and otherwise `one_token`. `library` and blank are refused |
| `base_url` / `url`, `api_key`, `effort`, `reasoning` | provisioning | **never touched** — preserved verbatim |

That last row is why the file must be **agent-writable**, not merely readable: Jack's write is a full
`std::fs::write` of the reconstructed object, so a read-only file (or one owned by another user, as a
root-owned file under the install prefix is) fails at the write, not at the read.

The bundled zipapp's accepted keys are `model`, optional `ref`, `base_url`/`url`, `api_key`, `mode`,
`effort` and `reasoning`; `reasoning` defaults to `off` when the file does not name it. Name it
explicitly anyway — a default in the child is not a pin in the deployment.

**`install.sh` writes `{}`, and never replaces.** A full bundle creates
`<prefix>/etc/jack/judge-managed.json` containing `{}` beside `<prefix>/bin/jack-hunch`, so the
exe-relative default resolves on a stock install. An existing file is the user's and is kept: install
invents no model and no ref, because behaviour is filled at spawn.

## 5. What goes wrong, and what a deployment sees

Every failure below is **fail-open**: the transport returns no verdict, the tier is a quiet no-op, and
the turn ends normally (#679). Nothing surfaces in the model's output — which is the whole risk.

| Provisioning state | Mechanism | What the operator sees |
|---|---|---|
| `JACK_JUDGE_CHILD` unset, or names no existing file | `JudgeProvision::is_available` requires both files to be present, so the library branch is absent | **nothing** — no judging at all |
| `JACK_JUDGE_CHILD` names `hunch.pyz`, and neither interpreter exists | a `.pyz` child needs the bundled runtime (or a host `python3`); with neither, the spawn is refused rather than handed to `execve` | the debug sink records `spawn: no-interpreter: …`, naming the file, the missing interpreter and the knob; `spawn_failure` carries the same cause, so the startup smoke reports it instead of a bare timeout |
| managed config missing or not a file | `is_available` is false | **nothing** — no judging |
| managed config not writable | the spawn's config write fails | the debug sink records `spawn: config-write failed: Permission denied (os error 13)`; at startup the session also prints `Hunch judge UNAVAILABLE — … got no calibrated verdict within 20000 ms`, which names neither the cause nor the path |
| mode misspelled, or set to anything but `library` | mode resolves to `http` | one `POST` to `JACK_JUDGE_URL` (default `127.0.0.1:8791`); with nothing there, no judging |
| `JACK_JUDGE_URL` set in library mode | the HTTP transport owns it; the child never reads it | no effect on the child, and no judging change |
| `mode` absent, or left as `library` | Jack writes `one_token` | the child answers a single constrained token — correct |
| reasoning on against a reasoning backend | the first token is reasoning, not the verdict | answers read as absent or unsure; the judge "works" and decides nothing |

**The child's stderr is discarded** (`Stdio::null()`), so a deployment cannot read the child's own
explanation. The debug sink is the only surface: `spawn: <cause>` and `spawn: config-write failed:
<cause>`. A provisioning check that does not read the debug sink is checking nothing.

**Startup vs first judgement.** The spawn happens lazily, on the first judgement — but a session
**does** make one judgement at startup: `SessionJudge::resolve` runs `startup_smoke` for the library
arm, a single real round-trip under a 20 s budget (crates/jack-dynmem/src/thread_judge.rs:448-474,
called from `resolve`). A dead or mis-provisioned child therefore fails that smoke, and the CLI
prints `jack: Hunch judge UNAVAILABLE — the startup smoke asked one known yes/no and got no
calibrated verdict within 20000 ms` on the pre-screen stderr (crates/jack-cli/src/turn.rs:2717,
interactive.rs:1279 → `hunch_unavailable_notice`).

That line is loud but **generic**, and it stays generic: `startup_smoke` judges a `Some`/`None`
verdict and never reads `spawn_failure()`, so a child that could not start and one that started and
stayed silent produce the same `JudgeHealth::Unavailable("… got no calibrated verdict …")` — and
`resolve` keeps the **smoke's** health even when the transport has recorded a specific cause. The
unwritable-managed-config arm is the exception, and only because it short-circuits the smoke: its
reason is built directly from the probe, so §9's first item really does put its cause on the startup
line. A spawn refusal does not — `<cause>` reaches the debug sink as `verdict: FAILED to have a
child: <cause>` and stops there.

So: the operator-facing startup line names the *symptom*, the debug sink carries the *cause*, and
only the write probe collapses the two. A deployment diagnosing a zipapp that will not run must read
the sink.

## 6. Provisioning example — a container with no local model

The judge is the bundle's own Hunch child, reaching a remote OpenAI-compatible backend. No local
model, no judge service, no port.

```sh
# The bundle is installed at $PREFIX (its own jack-hunch shim + hunch.pyz + bundled interpreter).
export JACK_JUDGE_MODE=library
export JACK_JUDGE_CHILD="$PREFIX/bin/jack-hunch"          # the SHIM; lib/jack/hunch.pyz also works (#681)
export JACK_CONFIG_DIR="${JACK_CONFIG_DIR:-$HOME/.jack}"  # must be writable by the agent's UID
export JACK_JUDGE_MANAGED_CONFIG="$JACK_CONFIG_DIR/judge-managed.json"
unset JACK_JUDGE_URL JACK_JUDGE_API_KEY                    # HTTP transport only

# Optional: force the model, else the session's own model is written at spawn.
# export JACK_JUDGE_MODEL="<judge model on your backend>"
```

Provision the managed config **once**, as the user the agent runs as, before the first turn:

```sh
install -m 0644 /dev/null "$JACK_JUDGE_MANAGED_CONFIG"
cat > "$JACK_JUDGE_MANAGED_CONFIG" <<'JSON'
{
  "base_url": "https://gateway.internal/v1",
  "api_key": "<backend key>",
  "mode": "one_token",
  "reasoning": "off"
}
JSON
chmod 0600 "$JACK_JUDGE_MANAGED_CONFIG"
```

Notes a container deployment gets wrong:

* **Writability, not readability.** The file must be writable by the **agent's** UID. A file baked
  into the image as root under `/opt/jack/etc/jack/` is the classic `EACCES`: Jack rewrites it on
  every spawn. Put it under the config home, or `chown` it to the runtime user.
* **`reasoning: "off"` and `mode: "one_token"`.** Together they force one immediate constrained
  verdict token. With reasoning on, a reasoning backend spends its first token thinking and the
  constrained read comes back empty.
* **The endpoint lives in the file, not in `JACK_JUDGE_URL`.** `base_url` (or `url`) is what the child
  reads. Jack's own `JACK_BASE_URL`/`JACK_API_KEY` are only a fallback for missing
  `HUNCH_BACKEND_*` names.
* **`model` is Jack's key.** Omit it and the session's model is written at spawn; set
  `JACK_JUDGE_MODEL` to pin a different judge model. Do not hand-write a `model` you do not want
  rewritten.
* **`ref` is Jack's key too.** Supply `JACK_JUDGE_MANIFEST` if the deployment has a release lock; Jack
  records the resolved ref and never resolves one over the network.

**What provisioning must not do.** Do not make the managed config read-only, and do not set
`JACK_JUDGE_MODE` to a substring or a near-miss — it will fall back to `http` against a service the
container does not run. Pointing `JACK_JUDGE_CHILD` at `lib/jack/hunch.pyz` now works (#681), but
prefer the shim: it resolves its own prefix from `$0`, so it keeps working when the running `jack` is
not the one installed beside the bundle.

## 7. Checking a deployment

Three checks, cheapest first:

1. **The child runs** — `"$PREFIX/bin/jack-hunch" --version` with no `python3` on `PATH`. The shim
   resolves the bundled interpreter (`<prefix>/lib/jack/python/bin/python3`) itself and needs no host
   Python (#516).
2. **The judge answers** — `"$PREFIX/bin/jack-hunch" --selftest` must exit 0 **and print an answer**.
   An exit code alone is not the check: the failure this catches is a child that starts and answers
   nothing.
3. **The turn judged** — run one turn with the debug sink on and confirm the child spawns and answers
   (no `spawn:` failure line, and at least one verdict at the backend). This is the only check that
   covers the managed config's `base_url` and `reasoning`.

`ops/bundle-health-check.sh` performs (1) and runs (2) against an installed prefix, preferring the
bundled interpreter — but its `check_judge` asserts the **exit code only**, not that anything was
printed. The stronger form of (2), where a silent child is the failure, is
`ops/m8_clean_container_gate.py` ("`jack-hunch --selftest` printed nothing: an available judge
answers"). `ops/bundle-session-smoke.sh` performs (3) through the shipped binary.

Check (2)'s two halves are therefore worth running by hand in a container: `--selftest` exiting 0
proves the child started, and a non-empty answer proves it reached a model.

## 8. The fail-open floor, restated

Library mode is fail-open on **every** path: no provisioned child, an unavailable pair, an unwritable
managed config, a child path no interpreter can run, a spawn error, a write or read error, a timeout,
malformed JSON, an id mismatch, or a JSON-RPC `error` all yield no verdict. That is deliberate
(#679) — the judge advises the tier, and a judge problem must never end a turn in error.

The cost is the one this page's §5 table prices: **a provisioning mistake is indistinguishable from a
judge that declined to act.** The deployment check in §7 exists because the contract cannot make the
distinction for you.

Two related switches keep their defaults: `JACK_JUDGE_PROVIDER_AUTO` is **off**, so the spawn's
environment is what §3 describes and the judging mode is whatever the file says; and a probe-measured
mode, when the flag is on, is written into the managed file because the zipapp overwrites an
inherited `HUNCH_MODE` from the file.

## 9. What the tree now does about the two failures (delivered)

Both hardening items from the field report are **in the tree**; the §5 table is a description of
what runs today, not a wish list.

| Item | What runs now | Loudness |
|---|---|---|
| An unwritable managed config | `managed_config_writable` probes the file for write at **session resolution**, before the startup smoke, and never truncates, creates or alters a byte; `managed_config_write_reason` builds the message | `JudgeHealth::Unavailable` with the path, the OS error and the knob, printed by the existing `Hunch judge UNAVAILABLE` notice — not the lazy spawn-time line nothing read |
| A `.pyz` child | `child_command` applies the `jack-hunch` shim's own precedence (directly executable → bundled interpreter → host `python3`); `no_interpreter_reason` names the file, the missing interpreter and the knob when neither exists | the cause is recorded via `record_spawn_attempt` and reaches the debug sink as `spawn: <cause>`, then again as `verdict: FAILED to have a child: <cause>`. The pre-screen startup line does **not** change — see §5 |

The interpreter is located from the **running binary's** directory, not from the child path
(`bundled_interpreter`, anchored on `std::env::current_exe()`). That is the same anchor
`JudgeProvision::with_exe_defaults` already uses to find the child at all, so there is one notion of
where the install is. Deriving it from the child path would break exactly the case this change
exists for: `<prefix>/lib/jack/hunch.pyz`'s own parent is `<prefix>/lib/jack`, and
`../lib/jack/python/bin/python3` from there does not exist.

Zipapp detection is by **`.pyz` extension**, consulted only *after* the executable test has already
declined to run the path directly. The trade-off: reading the archive's `PK` magic would survive a
rename, but a zipapp is a zip *with a `__main__.py`*, so the magic alone accepts plain archives that
cannot run — the honest strong test reads the central directory, which is real work on every spawn
for a case the bundle never produces. "Not executable" is never used on its own: it is also what a
`chmod` mistake looks like, and guessing there would turn a loud `EACCES` into a silent interpreter
hunt.

Both remain **additive**: a directly executable child produces the same `Command`, argv, `HUNCH_MODE`
scrub, `child_env` provider vector and stdio wiring as before — asserted by
`a_directly_executable_child_is_executed_exactly_as_before` — and the fail-open floor of §8 is
unchanged. The startup error is a diagnostic; a child no interpreter can run is a recorded cause,
not a new way for a turn to fail.

## 10. Not covered

* No fresh container was built from this tree; the §2 facts are the field report's, and §3-§5 are a
  source read, not a run. §9's two items are asserted by unit tests over the discovery and launch
  rules, not by a spawn against a real installed prefix on this machine.
* The accuracy of `one_token` against any particular reasoning backend is not measured here. The
  claim is about **which token** is read, not about how good the verdict is.
* `JACK_JUDGE_PROVIDER_AUTO`'s probe and its selection are #562's subject; this page only states that
  the flag is off by default and that the measured mode travels through the managed file.
* SAGE's own memory gate is a **different** judge with a different owner — see
  `docs/spec/sage/sage-memory-gate.md`. Library mode never serves that gate.
