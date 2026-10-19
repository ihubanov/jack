# Spec: SAGE setup and governance — the OBSERVED first run

**Area:** `area::beast` (with `area::config`) · **Issue:** #148 · **Status:** observation
**Nature:** **observed behavior** of the running clean-room oracle (`claude-local`), the companion
to the **design** page `sage-setup.md`. The design page states Jack's own setup/onboarding contract;
this page records what the oracle **actually does** when its SAGE brain is wired, so the design can
be built against a measured baseline instead of an assumption.
**Oracle:** a **controlled first run** of claude-local with `--beast-sage`, `HOME` and
`CLAUDE_CONFIG_DIR` moved to scratch dirs, driven headless (`-p`); plus the on-disk state the run
produced. No oracle source was read — every claim is an observation (§5.1 records the exact command).
**Observed against:** claude-local, `--version` = `1.0.0-local (Claude Code)`, captured 2026-10-19.
`reference.lock` pins the oracle at commit `77c0428` (2026-10-04); the running binary's version
string no longer embeds the commit, so the pin is the last recorded one and the capture is
"running oracle as of 2026-10-19".

> Addresses in this page are documentation-safe (`127.0.0.1`). Home paths are written as `~`.
> Fixtures: `conformance/fixtures/sage/`.

**Companion pages:** `sage-setup.md` (Jack's setup/onboarding **design** — this page is the observed
half it is built against), `sage-ownership.md` (the name/ownership check the setup relies on),
`sage-client.md` (the tool surface an onboarded agent then uses).

---

## 1. The first run asks **zero** questions

Started against a **fresh `HOME` and a fresh config dir**, `--beast-sage -p "…"` came up and ran to
completion with **no prompt**: the process never read stdin (stdin was closed and it never blocked),
and stderr carried only the launcher's own banner. **Observation:** exit 0,
`{"type":"result","subtype":"success", …, "result":"ok"}` on stdout; banner on stderr
(`fixtures/sage/first-run-banner.txt`, `fixtures/sage/first-run-session-log.txt`).

**Consequence for Jack (`sage-setup.md` §2):** the common case is genuinely **zero-question** — the
oracle asks nothing before the brain is wired. Whatever Jack asks must stay at zero.

---

## 2. What the first run writes

Two roots are written, and they are **different roots**:

### 2.1 The config home — agent definitions

All of the following appeared under `$HOME/.claude-local/agents/` after the run (verbatim names):

```
beast-bool-judge.md
beast-sage-belief-auditor.md
beast-sage-critic.md
beast-sage-curator.md
beast-sage-feedback-critic.md
beast-sage-verifier.md
beast-sage-worker-1.md … beast-sage-worker-5.md
```

Each is a sub-agent definition (frontmatter + prompt). The five `beast-sage-worker-N.md` files are
the **later-agent onboarding vehicle** (§4). **Observation:** listings of
`$HOME/.claude-local/agents/` after the run. Fixture:
`fixtures/sage/distinct-identity-worker-1.md`.

> **Note (a divergence from `config-resolution.md`).** With **both** `HOME=<scratch>` and
> `CLAUDE_CONFIG_DIR=<scratch>/cfgA` set on the **launcher** path, the config home landed at
> `$HOME/.claude-local/` and `cfgA/` stayed **empty** — the env override was not honoured here. This
> is recorded as observed; the direct-entrypoint path (`node dist/cli.mjs`) is what the
> `config-home-layout.txt` fixture exercises, and the two paths differ.

### 2.2 The SAGE data root — `~/.sage-beast`

The brain's data root is `~/.sage-beast/` (the `SAGE_HOME` the worker definitions name, §4). Observed
top-level layout (`fixtures/sage/sage-data-root.txt`):

| entry | role (observed) |
|---|---|
| `agent.key` | the primary agent identity private seed (32 B, mode 600) |
| `beast-agent.key` | a second identity seed (present) |
| `team/worker-1.key … worker-5.key` | **per-worker distinct identity seeds** (32 B each) |
| `agents/` | a per-identity record directory (hundreds of entries) |
| `.autostarted`, `node.pid`, `sage.pid`, `version.txt` | node lifecycle markers |
| `.sessions/`, `.sessions.lock` | session markers |
| `config.yaml`, `p2p.key`, `certs/`, `mcp-tokens/` | node config, P2P key, TLS certs, MCP tokens |
| `.fitness/`, `.telemetry/`, `.nevercompact/`, `data/`, `run/`, `runtime/` | node/beast state |

**Observation:** `ls` of `~/.sage-beast/` and `~/.sage-beast/team/`.

**Consequence for Jack:** the oracle already separates a **config home** (agent definitions) from a
**brain data root** (identities + node state). This is the same split `sage-setup.md` §2.1 asks
Jack to state ("where the data lives").

### 2.3 The agent identity is host-global, not per-HOME

The fresh `HOME` run minted **no** `~/.sage-beast` under the scratch home: the single `agent.key`
lives at the **real user home** and its mtime was **unchanged** by the run. The run authenticated
against the node using that host-level identity. **Observation:** the scratch home had no
`.sage-beast`; `~/.sage-beast/agent.key` kept its pre-run mtime; the run still made signed SAGE
requests (node.log shows the traffic, §3).

**Consequence for Jack:** a plain orchestrator session **reuses** the host identity — it does not mint
a new one per config dir. Distinct identities come from the **agent definitions** (§4), which is the
failure mode the issue names ("sessions sharing one identity … look identical until you look
closely").

---

## 3. Governance defaults the first run establishes

| decision (issue wording) | observed default | observation |
|---|---|---|
| who can read/write the brain | **this machine only** — the node answers on loopback only: `SAGE memory wired → http://127.0.0.1:8099` | launcher banner wiring line (`first-run-banner.txt`) |
| whether anything leaves the machine | **local recall only** — the SessionStart path recalled domains `beast-sage.v2.recipes` and `beast-sage.v2.tools` with `recall_mode=semantic_only`, `semantic_degraded=false`, and `catalog: synced null` (no federation engaged) | `[recipe-wire]` lines (`first-run-session-log.txt`) |
| where the data lives | **`~/.sage-beast/`** (§2.2), named as `SAGE_HOME` by every agent it writes | §2.2 |

The SessionStart recall is a real round-trip to the local node — `node.log` recorded
`POST /v1/embed` then `POST /v1/memory/query` from the run. The two domains it recalls by default are
`beast-sage.v2.recipes` (`memN=0`) and `beast-sage.v2.tools` (`memN=25`).

**Observation:** launcher stderr + `~/.sage-beast/node.log` (request lines), captured this run.

**Not established by observation:** the **wipe** command (issue's third default). No wipe was
exercised, so this page does **not** claim what wiping does — see §5.

---

## 4. Onboarding an agent added later — a distinct identity per agent

The onboarding vehicle is the **worker definition** written at setup. Each
`beast-sage-worker-N.md` declares its **own** SAGE identity and its **own** MCP connection:

```
mcpServers:
  - w1sage:
      command: …/vendor/sage/bin/sage-gui
      args: ["mcp"]
      env:
        SAGE_HOME: ~/.sage-beast
        SAGE_API_URL: http://127.0.0.1:8099
        SAGE_PROVIDER: beast-sage
        SAGE_IDENTITY_PATH: ~/.sage-beast/team/worker-1.key
```

The five workers declare `worker-1.key … worker-5.key` respectively — **distinct key paths**, which is
exactly the property `sage-setup.md` §3.1 calls a bug to violate. The definition's own prompt states
the contract verbatim:

> *"that connection is YOUR distinct identity on the board … Your SAGE tools sign as **you** (a
> distinct on-board agent), so the board shows *which* worker did *what*. The `sage-team` domain is
> shared: any worker can read and write it, no ownership."*

**Observation:** the generated `beast-sage-worker-{1..5}.md` (fixture
`distinct-identity-worker-1.md`) and the on-disk `~/.sage-beast/team/worker-{1..5}.key`
(`fixtures/sage/sage-data-root.txt`).

**Consequence for Jack:** the observed onboarding shape is *"an agent = its own identity path + its
own tool connection"*, added by **writing a definition**, with no manual key copy or config edit by
the user. That is the same "one command / automatic, no key copying" shape `sage-setup.md` §3
requires.

---

## 5. Not observed / limits (honesty)

- **The wipe flow** — never exercised. This page states where the data lives (§2.2); it makes **no
  claim** that a wipe empties the brain.
- **A later agent actually spawned and registered end-to-end** — the setup **writes** the per-worker
  definitions (§4), but this run did not spawn a worker; no new entry appeared under
  `~/.sage-beast/agents/` during the run. The *registration* step is inferred from the definition's
  contract, not directly observed end-to-end.
- **First-ever-machine identity minting** — this host already had a node (`sage-gui serve` on
  `127.0.0.1:8099`) and a host identity, so the run **attached**; a truly first-ever start (no node,
  no key) was not reproduced here. The node-lifecycle/`jack sage stop` behavior is #147/#207/#218,
  not this page.
- **Federation / egress beyond loopback** — the defaults show local recall only (§3); a federated
  run was not exercised, so "nothing leaves the machine" is observed as **the default taken**, not as
  every code path.
- **Interactive (non-`-p`) first run** — only the headless path was driven; interactive adds the
  permission/confirm gates, not SAGE setup. SAGE setup itself asked nothing.

### 5.1 The exact observation command

```
SP=<scratch>
env HOME="$SP/homeA" CLAUDE_CONFIG_DIR="$SP/cfgA" \
    CLAUDE_LOCAL_NO_AUTO_UPDATE=1 BEAST_SAGE_VISION_OFF=1 CLAUDE_CODE_UDS_INBOX=0 \
  /tmp/jack-fleet/probe-run \
    <jack-dev>/tasks/probe-reference.sh \
      --beast-sage -p "Reply with exactly the word: ok" --output-format json
```

`probe-run` is the fleet interlock (one oracle run at a time). Exit 0; stdout = the JSON result;
stderr = the banner captured in `fixtures/sage/first-run-session-log.txt`.
