# Spec: Built-in MCP servers — Squire, SAGE, and the code explorer (`jackdaw`)

**Area:** `area::mcp` (with `area::beast`, `area::core`) · **Issue:** #157 · **Status:** spec —
**blocked on #155** for the mechanism
**Authority:** operator request, 2026-10-13 —

> *"We also need to have the code-explorer/sage/squire as built-in mcps/plugins same we have in
> claude-local... and these are developed/added by us not official claude, so we can use freely!"*

The premise — *ours, so we can use freely* — holds for **two of the three** and **fails for the
third**. This page records the measured ownership/licence check and the ruling that follows.

> **Clean-room note.** Every ownership/licence claim here was established by reading **package
> metadata and local config** (outside the observed CLI tree) or Jack's **own** source — no reference
> source read. The observed CLI tree is discussed, never read and never quoted.

---

## 1. What "built-in" means — and the blocking dependency

A **built-in MCP** is a server **bundled with Jack at install**, pinned, and present **without the
user wiring it up** — it appears in the session's init message (`mcp_servers` / `plugins`).

> **Observed first (2026-10-19):** the observed CLI ships **no built-in MCP server** at all — its
> init `mcp_servers` is `[]` with an empty config and equals whatever the user configures. The
> roster and its exposure/refusal behavior are pinned in `docs/spec/mcp/builtin-mcp-roster.md`
> (fixture `mcp/157-builtin-mcp-roster.json`).

**Blocked: the registry mechanism does not exist.** Jack installs and discovers nothing at runtime:
the `plugin` subtree and its `marketplace` group **exist as names** and every leaf refuses by name
(`crates/jack-cli/src/plugin_cmd.rs` — presence + refusal, never discovery), so there is no registry
to list, enable or disable (`#155`). The `--plugin-dir` flag, however, **does** exist as a
session-scoped *load* input — read at `092d8671`, the roots reach a session
(`crates/jack-cli/src/main.rs:1347`), the argument-valid `agents` arm (`:916`), and five dump
surfaces (`:1157`, `:1160`, `:1163`, `:1166`, `:1182`), while any acting subcommand passed the flag
refuses (`:930-931`). Naming is no longer absent; discovery still is. The init message also still
leaves its **six capability lists** `None` (`crates/jack-tui/src/stream_json.rs`, `SessionInit::new`:
`tools`, `mcp_servers`, `slash_commands`, `agents`, `skills`, `plugins` are all `Option<Vec<_>>`),
so a client cannot tell *"nothing configured"* from *"not implemented"*.

**#155 (jack-architect) owns the scope ruling** for how built-ins are discovered, installed and
loaded. This page specifies **what** the three built-ins are and their constraints; **how** they
attach is #155. Implementation of anything below waits on #155.

---

## 2. The three built-ins

### 2.1 Squire — **bundle it** (ours; Apache-2.0)

Measured from the package itself:

| field | value |
|---|---|
| name | `@sniffski/squire` |
| version | `1.29.0` |
| author | `ihubanov` |
| license | **Apache-2.0** (a `LICENSE` file is present) |
| repository | `github.com/ihubanov/appium-mcp` |

Unambiguously the operator's own work under a permissive licence → shipping it with Jack is clean.
**Ship it as a built-in.**

**NOTICE obligation (Apache-2.0 §4(d)):** if the bundled Squire distribution carries a `NOTICE`, Jack's
distribution must reproduce its content. Add Squire to Jack's `NOTICE` with its copyright line and a
pointer to its licence text.

### 2.2 SAGE — **built-in, not hand-wired** (this is **#147**)

SAGE is already **#147** ("bundle Jack's own SAGE — its own brain, pinned, attached by its own
sessions"). This request adds **one requirement**, folded into #147 rather than duplicated here:

> **SAGE must be a built-in** — bundled at install, pinned — **not an MCP the user wires up by hand.**

(#147 carries the node lifecycle, data root, attach-or-start and identity; this page does not restate
them.)

### 2.3 `jackdaw` — **ours, written by us** (replaces code-explorer)

A code explorer over **Jack's own source**: symbol search, call graphs, and "where is this
implemented", scoped to Jack's `crates/`. Rooted at **Jack's repo**. Its refusal behaviour is §4.

> **The name is ruled: `jackdaw`** (operator, `docs/operator-decisions.md`). A jackdaw is the corvid
> that collects and caches — the name carries *"jack"* without being a compound, and *"gathers and
> retrieves"* is the function, so the name holds up against the tool. **Fixed here so implementers
> don't invent identifiers:**
> - **crate** — **`crates/jackdaw`**, package name `jackdaw` (chosen over `jack-jackdaw`: the operator's
>   point is that the name carries *jack* without being a compound, so the `jack-*` crate prefix is
>   not forced here); **binary** — `jackdaw`;
> - **built-in / MCP server id** — `jackdaw` (this is the id that must appear in the init message
>   `mcp_servers`/`plugins`);
> - **its own root config** — env var **`JACKDAW_ROOT`** (its own variable; never the third party's,
>   and never the observed CLI tree).

---

## 3. Ruling held: `code-explorer` is **NOT** bundled

The server configured in the observed CLI today is a **third party's**, and this is the one that would do
real damage. Three independent reasons, measured:

| | |
|---|---|
| **(a) Not ours** | `claude-code-explorer-mcp` @ `1.1.0`, whose repository is a **third party's** (not `ihubanov/*`; owner handle recorded in **#157**, deliberately not repeated in this shipped page — see §6). The premise *"developed by us"* does not hold. |
| **(b) No licence** | `license: None` and no `LICENSE` file. Unlicensed third-party code **cannot be redistributed at all**, let alone bundled into a repo we are about to show testers. |
| **(c) Its purpose is serving the observed CLI's source** | its configured `CLAUDE_CODE_SRC_ROOT` is set to the **reference tree's `src`** directory. Its whole job is indexing the one tree this project is built not to use. |

And the collision that makes (c) fatal: the **clean-room guard** (`clean-room-guard.sh`) sets its
`REF` to that **same reference tree** and **denies** reads under it, with a CI self-test proving the
deny fires on both normalized and unnormalized paths. **Bundling the explorer would ship, inside Jack,
a tool whose job is to defeat Jack's own clean-room guard** — built from unlicensed code, into a repo
about to reach testers. That is the one mistake that undoes the reason the rewrite exists (legal /
open-source freedom).

**Ruling: do not fork, vendor, copy or adapt the unlicensed package. Write our own explorer —
`jackdaw`.** A gate
asserts the ruling mechanically: a grep for the third-party repo owner's handle (**recorded in #157**,
not repeated in this shipped page) over the shipped tree must return **zero**.

> **Why this page does not spell the handle.** `docs/` ships (it is not in `ops/publish-exclude.txt`),
> so a literal occurrence of the handle here would make #157's own gate — *grep the tree for that
> handle → zero* — fail on the very page that states it. The handle lives in #157 (GitLab, unshipped);
> the grep target is not lost, only kept off the publish surface.

---

## 4. jackdaw's refusal behaviour (the security-critical part)

The hard constraint is **what makes it safe to build our own**: its root is Jack's tree, and it must
**refuse** any root that resolves inside the observed CLI tree.

**Required behaviour:**

1. **Root** — comes from config, `JACKDAW_ROOT` (or a `--root` flag). The default is Jack's repo.
2. **Resolve, then check** — before serving anything, **canonicalize** the configured root (resolve
   `..`, follow symlinks) and compare it to the observed CLI tree, **also canonicalized**. If the root
   **is** or is **inside** the observed CLI tree → **refuse**, loudly, with a non-zero exit / explicit
   error. Never serve.
3. **Why canonicalize both sides** — the clean-room guard's own history is the cautionary tale: it
   was once **inert** because it compared a literal `startswith` against an **unnormalized** path
   containing `..`, so no real path ever matched. The refusal here must not repeat that: test the
   `..`-spelling and the **symlinked** spelling, not only the tidy path.

**Test (required):**

- a root configured to point **inside the observed CLI tree** → **refusal** (paste it);
- a root = **Jack's tree** → **serves** (the positive control);
- the refusal fires on a **`..` spelling and a symlink** that resolve inside the observed CLI tree — the
  normalized **and** unnormalized cases, both — so one env var cannot turn our own tool into the
  third-party one.

> **Why this is a gate, not a nicety:** without the refusal, `jackdaw` is one misplaced `JACKDAW_ROOT`
> away from being exactly the tool §3 rejects.

---

## 5. Every other plugin needs the same ownership-and-licence check

The operator's premise — *"these are developed by us"* — was checked for **these three only**.
**`ai-colleague` and the official marketplace have NOT been checked.** Before anyone assumes a
observed-CLI plugin is ours, run the same three checks: (i) **repo owner** (`ihubanov/*` vs a third
party); (ii) **licence** — the `license` field **and** a `LICENSE` file present (a missing licence is
an automatic **no**); (iii) **purpose** — does it serve the observed CLI's source? Any plugin failing (i)
or (ii), or matching (iii), is **not** a bundle candidate.

---

## 6. Gate (from #157)

- `jack --output-format stream-json` shows all three in the init message's `mcp_servers`/`plugins` —
  **non-empty** (fixes the hardcoded `[]`; #155);
- **Squire driven end-to-end** through Jack (one real tool call), not merely listed;
- **`jackdaw` refuses** a root inside the observed CLI tree — paste the refusal;
- `ops/publish-gate.sh` **green** on the export with all three bundled, and a grep for the
  third-party repo owner's handle (**recorded in #157**, not repeated here) over the shipped tree →
  **zero**;
- `NOTICE` carries **Squire's Apache-2.0** attribution.

---

## 7. Non-coverage

- **Blocked on #155** — it does not decide how built-ins are discovered, installed or updated; that
  is #155's plugin milestone.
- It does not re-open whether the captured reference corpus ships (`#106` / `#112`).
- It says nothing about the *other* observed-CLI plugins beyond *"they need the same check"* (§5).
- It does not restate #147's SAGE node lifecycle — only that SAGE is a **built-in**.
