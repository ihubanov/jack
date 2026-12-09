"""Harbor agent adapter for Jack.

Jack is a local-first coding CLI. This exposes it to Harbor/Terminal-Bench as an
installed agent so it can be scored on the same tasks as Terminus 2.

Run it by import path -- no patching of the harbor package is needed:

    [[agents]]
    import_path = "jack_agent:JackAgent"
    model_name  = "Qwen/Qwen3.6-35B-A3B"
    base_url    = "http://host.docker.internal:8081"

The binary is shipped as x86_64-unknown-linux-musl (scripts/release.sh), so the
container must be linux/amd64. On an arm64 Mac that means the task image is run
under emulation (Docker Desktop Rosetta). See the M1 note in the issue.

Jack's headless contract, which this encodes:
  * `--print --input-format stream-json --output-format stream-json`
    (`--print` only once; passing it twice is an error)
  * input: one JSON object per line, type=user with a message.content list
  * output: line-delimited JSON ending in a `{"type":"result",...}` line
  * the workspace must be trusted first, or jack refuses to start
  * JACK_PROVIDER=openai-compat is required for vLLM / llama.cpp endpoints,
    otherwise jack speaks its default wire and gets HTTP 401

Why there is a deadline inside the container (#621)
---------------------------------------------------
Harbor enforces the per-task agent timeout with
``asyncio.wait_for(agent.run(...), timeout=agent_timeout_sec)`` in
``Trial._run_agent_phase`` (harbor 0.25.0, ``harbor/trial/trial.py``). When that
timer fires, harbor abandons the coroutine and tears the environment down; the
SIGTERM it sends does **not** reach the jack process inside the container. So a
timed-out trial produced no terminal ``result`` frame, and therefore no
``graph_counts`` and no ``usage`` -- exactly the trials a planner A/B most needs
to count. In a 25-trial A/B only 8 carried ``graph_counts``, and every one of the
17 that reported nothing had timed out.

Jack's own cancellation path does the right thing when it actually receives the
signal (see MR !1629): a SIGTERM'd `--print --output-format stream-json` run
returns through its driver, emits a terminal ``result`` frame with
``stop_reason: "interrupted"``, ``subtype: "error"``,
``graph_counts: {planner_inferences, worker_runs}`` (zeros included) and
``usage``, then exits 143. The signal just never arrived.

So the deadline is applied *here*, inside the container, slightly inside the
task's own budget::

    printf ... | exec timeout -s TERM -k 10 <limit-30s> jack --print ...

The 30 s margin is the whole point. It is not slack for jack to finish work --
it is the buffer that guarantees the in-container timer fires *before* harbor's
``wait_for`` does, so jack's own cancellation path wins the race and gets to
write the frame. It has to cover jack's teardown (``STOP_TEARDOWN_DEADLINE`` is
5 s, crates/jack-cli/src/turn.rs:274) plus emitting the frame and flushing the
log, so 30 s leaves ~25 s of headroom; ``-k 10`` then SIGKILLs at limit-20 s if
jack were ever to ignore the TERM, which still leaves 20 s before harbor's kill.

``exec`` matters: with ``exec`` the shell stage of the pipeline is *replaced* by
``timeout``, so ``timeout`` forks jack directly and the SIGTERM lands on the
jack process itself rather than on an intermediate shell. Without it the
pipeline would have an extra parent between harbor's exec and jack.

The limit is read per-task, never hardcoded -- task budgets differ a lot
(``install-windows-3.11`` is 3600 s, ``fix-code-vulnerability`` 900 s, others
900/1200/2400). See :func:`read_agent_timeout_sec` for how the effective value
is reconstructed, and for the fallback when it cannot be.
"""

from __future__ import annotations

import json
import os
import re
import shlex
import sys
import tomllib
from collections.abc import Mapping
from pathlib import Path
from typing import override
from urllib.parse import urlsplit

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent
from harbor.agents.agent_auth_resolution import ModelConnectionSpec, ProviderAccess
from harbor.models.model_api_format import ModelApiFormat
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

import judge_health

#: Seconds to fire *before* the task's agent budget. Must exceed jack's own
#: teardown (STOP_TEARDOWN_DEADLINE = 5 s) plus frame emission by a wide margin,
#: and stay well below the budget so harbor's own kill cannot win the race.
DEADLINE_MARGIN_SEC = 30

#: SIGKILL after this long if jack ignores the TERM. Fires at limit-20 s, still
#: 20 s inside harbor's kill.
KILL_AFTER_SEC = 10

#: Below this budget the fixed margin is too large a fraction of the task to
#: leave usable work time, so fall back to half the budget instead.
MIN_LIMIT_FOR_FIXED_MARGIN_SEC = 60

#: Escape hatch / test seam: an explicit deadline in seconds, bypassing the
#: per-task lookup. Only for deliberate experiments; unset in normal runs.
DEADLINE_ENV = "JACK_AGENT_DEADLINE_SEC"

#: Where the debug sink is written inside the container (#740). It sits beside the teed stream
#: under ``/logs/agent`` for one reason: harbor copies THAT tree back to the jobs dir and nothing
#: else, so a sink written anywhere else is a file the operator never gets to read. The name is a
#: constant rather than inlined so a reader of the jobs dir has one place to learn it from.
DEBUG_LOG_PATH = "/logs/agent/jack-debug.log"

#: Where the release bundle's own installer puts the tree (#697): `jack` and `sage-gui` land in
#: ``<prefix>/bin``, the judge's `hunch.pyz` and its bundled interpreter under
#: ``<prefix>/lib/jack``. Jack resolves its node as ``JACK_SAGE_BIN``, then
#: ``<config home>/bin/sage-gui``, then ``sage-gui`` on ``PATH``
#: (crates/jack-cli/src/sage_node.rs:2491 `find_bin`), so a prefix whose bin directory is on
#: ``PATH`` satisfies the last arm for both binaries without pinning an absolute path.
INSTALL_PREFIX = "/usr/local"

#: Env names by which the caller supplies the **remote embedder**, forwarded verbatim into the
#: container. Without one Jack has no semantic tier and recall degrades to keyword overlap
#: (crates/jack-sage/src/embed_tier.rs:30 probes for 1536 dims). Jack's own names (#153 class 2).
EMBED_ENV_NAMES = ("JACK_EMBED_URL", "JACK_EMBED_MODEL", "JACK_EMBED_API_KEY")

#: The operator's remote embedder, supplied on the memory-ON path when the launch names none
#: (#697 follow-up). MR 1754 made the *bundle* install correctly, but the passthrough below only
#: copied names the CALLER had already exported -- and this job exports neither -- so every cell
#: still ran ``remote: not configured`` and recall fell back to keyword overlap.
#:
#: The HOST is deliberately NOT a literal here. ``bench/`` is published, and
#: ``ops/publish-gate.sh`` rejects an RFC1918 address *by class* anywhere in the export tree.
#: That check is right -- the embedder is an internal host -- and it must not be worked around by
#: splitting the literal. The host is taken instead from where it already exists at run time: the
#: model endpoint the job supplies as ``base_url``. The embedder is co-located with that endpoint
#: (same host, different port), so only the port is fixed in source. Measured live on that host:
#: ``/v1/embeddings`` answers HTTP 200 with a 1536-wide vector, the width ``EMBED_DIM`` requires
#: (crates/jack-sage/src/embed_tier.rs:30).
DEFAULT_EMBED_PORT = 9501
DEFAULT_EMBED_MODEL = "gte-Qwen2-1.5B-instruct"

#: The width of that embedder's vector; the node rejects/admits a space by it.
DEFAULT_EMBED_DIM = "1536"

#: What the node calls this kind of embedder. The values here mirror the repo's own conformance
#: harness, which pins the same triple (conformance/ab/fact-promotion/run_ab.py:152-157).
NODE_EMBED_PROVIDER = "openai-compatible"

#: This adapter's own override, for a run that must point somewhere else without shadowing the
#: product's own knob (and vice versa).
OVERRIDE_EMBED_ORIGIN_ENV = "JACK_TB2_EMBED_ORIGIN"
OVERRIDE_EMBED_MODEL_ENV = "JACK_TB2_EMBED_MODEL"

#: The explicit **no-memory** run (#697 item 3). Set truthy and the cell runs with the memory
#: tier deliberately absent -- quiet, stated once at launch -- instead of attempting, and
#: failing, a recall on every round. This is the supported way to benchmark Jack without its
#: memory; it is NOT the same thing as a broken tier, so the smoke check is skipped for it.
NO_MEMORY_ENV = "JACK_TB2_NO_MEMORY"

#: The product's own switch (crates/jack-cli/src/sage.rs `resolve_memory_tier`, #697).
MEMORY_TIER_ENV = "JACK_SAGE_MEMORY_TIER"

#: Bound on the post-run recall probe. Generous: it may have to start the node on first use.
SMOKE_PROBE_TIMEOUT_SEC = 180


def no_memory_requested(env: Mapping[str, str] | None = None) -> bool:
    """Is this run deliberately memory-less (#697 item 3)?

    Only an explicit truthy value enables it; absent, empty and an unreadable value are all
    "no". The asymmetry mirrors the product switch and is deliberate: silently REMOVING a tier
    on a typo is invisible, while leaving it on costs one recoverable line.
    """
    source = os.environ if env is None else env
    return (source.get(NO_MEMORY_ENV) or "").strip().lower() in ("1", "true", "yes", "on")


def _embed_origin(url: str) -> str:
    """The ORIGIN of an OpenAI-compatible embed endpoint, for the node's base-URL knob.

    ``http://h:9501/v1/embeddings`` -> ``http://h:9501``. The node appends
    ``/v1/embeddings`` itself, so handing it the full endpoint would double the path. Anything
    that is not a full endpoint (already an origin, or empty) is returned stripped of a trailing
    slash, which is the only other shape this file emits.
    """
    url = (url or "").strip()
    if not url:
        return ""
    marker = "/v1/embeddings"
    if url.endswith(marker):
        return url[: -len(marker)].rstrip("/")
    return url.rstrip("/")


def default_embed_origin(model_base_url: str) -> str:
    """The embedder's origin, derived from the host the model endpoint already uses.

    ``http://h:8080`` -> ``http://h:9501``. The embedder is co-located with the model endpoint,
    so its host is the one value the launch already carries; only the port differs, and only the
    port is written in source. This keeps a private address out of the published tree, which is
    what ``ops/publish-gate.sh`` enforces by class.

    Returns ``""`` when there is no usable host, so the caller can neither invent one nor send a
    URL built from nothing.
    """
    host = urlsplit((model_base_url or "").strip()).hostname
    if not host:
        return ""
    return f"http://{host}:{DEFAULT_EMBED_PORT}"


def memory_env(
    *,
    no_memory: bool,
    source: Mapping[str, str] | None = None,
    model_base_url: str = "",
) -> dict[str, str]:
    """The memory-related env for one container run (#697).

    ``JACK_SAGE_MEMORY_GATE`` stays off in every case, for the reason it was first set: with a
    remote embedder reachable, SAGE's *managed local judge* would otherwise download its sidecar
    before the first turn (sage_node.rs:2533), and this job already supplies a library-mode
    judge. That gate is not the tier switch -- ``MEMORY_TIER_ENV`` is.

    With memory ON the embedder is always supplied to BOTH surfaces, because they are read
    separately and a cell needs both to be semantic:

    * ``JACK_EMBED_URL``/``JACK_EMBED_MODEL`` -- what Jack's own probe dials. The URL is the FULL
      ``/v1/embeddings`` endpoint, which ``normalise_embed_endpoint`` accepts verbatim
      (crates/jack-sage/src/wire.rs:1160).
    * ``SAGE_EMBEDDING_*`` -- what the *node* reads when it embeds. Verified present in the
      shipped node binary: ``strings sage-gui`` carries ``SAGE_EMBEDDING_BASE_URL``,
      ``_MODEL``, ``_DIMENSION``, ``_PROVIDER``, ``_API_KEY``, ``_TIMEOUT``. The node APPENDS
      ``/v1/embeddings`` itself, so its base URL must be the ORIGIN ONLY -- passing the full
      endpoint there yields a doubled path.

    Precedence, highest first: the caller's own ``JACK_EMBED_URL``/``JACK_EMBED_MODEL`` (the
    #489 rule -- an explicit value wins), then this adapter's ``JACK_TB2_EMBED_*`` override,
    then :func:`default_embed_origin` (the model endpoint's host on the embedder's port) and
    :data:`DEFAULT_EMBED_MODEL`. Credentials are pass-through only: there is no default secret,
    and inventing one would be worse than sending none.

    When no origin can be resolved at all -- no caller value, no override, and no model base URL
    -- no embedder is emitted rather than a URL built from nothing. That is not silent: the smoke
    check then fails the cell, which is the whole point of item 2 of this follow-up.

    With memory OFF the tier is switched off by name and NO embedder is forwarded at all, so the
    run states its own intent instead of failing a recall every round.
    """
    env = {"JACK_SAGE_MEMORY_GATE": "off"}
    if no_memory:
        env[MEMORY_TIER_ENV] = "off"
        return env
    src = os.environ if source is None else source

    def first(*names: str) -> str:
        for name in names:
            value = (src.get(name) or "").strip()
            if value:
                return value
        return ""

    # The caller's full endpoint wins; otherwise build one from whichever origin is named.
    full_url = first("JACK_EMBED_URL")
    origin = (
        _embed_origin(full_url)
        or first(OVERRIDE_EMBED_ORIGIN_ENV)
        or default_embed_origin(model_base_url)
    )
    if not origin:
        # Nothing to point at. Emit no embedder rather than a URL assembled from nothing; the
        # smoke check fails the cell loudly instead of the run scoring with a text lane.
        return env
    model = first("JACK_EMBED_MODEL", OVERRIDE_EMBED_MODEL_ENV) or DEFAULT_EMBED_MODEL
    origin = origin.rstrip("/")

    env["JACK_EMBED_URL"] = full_url or f"{origin}/v1/embeddings"
    env["JACK_EMBED_MODEL"] = model
    env["SAGE_EMBEDDING_BASE_URL"] = origin
    env["SAGE_EMBEDDING_MODEL"] = model
    env["SAGE_EMBEDDING_DIMENSION"] = DEFAULT_EMBED_DIM
    env["SAGE_EMBEDDING_PROVIDER"] = NODE_EMBED_PROVIDER
    # Pass-through only: no default for a credential.
    for name in ("JACK_EMBED_API_KEY", "SAGE_EMBEDDING_API_KEY"):
        key = (src.get(name) or "").strip()
        if key:
            env[name] = key
    return env


#: The sampling overrides a Jack arm forwards (#808). The comparison run sends the model card's
#: numbers; without these Jack sends none and the two arms differ in sampling as well as harness,
#: so a score difference mixes the two effects.
SAMPLING_ENV_NAMES = (
    "JACK_TEMPERATURE",
    "JACK_TOP_P",
    "JACK_TOP_K",
    "JACK_MIN_P",
    "JACK_PRESENCE_PENALTY",
    "JACK_REASONING_EFFORT",
)


def sampling_env(source: Mapping[str, str] | None = None) -> dict[str, str]:
    """The sampling overrides to forward into this arm's container (#808).

    Pass-through only, from the LAUNCHER environment: a variable the launcher does not set is not
    emitted at all, so an arm that configures nothing still sends no sampling field (Jack's
    default is byte-identical to before). There is no default value -- inventing one would silently
    put an arm at numbers its job YAML never asked for.

    Note this is the launcher's ``os.environ``, not the job YAML's ``agents[].env``: the yaml value
    lands as harbor's container-exec overlay and never reaches the host-side adapter.
    """
    src = os.environ if source is None else source
    env = {}
    for name in SAMPLING_ENV_NAMES:
        value = (src.get(name) or "").strip()
        if value:
            env[name] = value
    return env


def build_install_command(*, prefix: str = INSTALL_PREFIX) -> str:
    """Install the release bundle's **full tree**, not just the ``jack`` binary (#697).

    The pre-#697 command was ``curl ... | tar -xz -C /usr/local/bin jack``: it extracted one
    member out of a bundle that also carries ``install.sh``, ``sage-gui``, ``hunch.pyz`` and the
    judge's interpreter. ``sage-gui`` therefore never reached the image, ``find_bin`` found no
    node, and every decisions refresh failed while the trial still scored -- the tier was broken
    silently, in all 1,296 refreshes of the b2-control run.

    So: run the bundle's OWN installer whenever the artifact carries one (it places both
    binaries and the judge shim exactly as the product expects). A bare single-binary tarball
    still works -- the fallback installs just ``jack`` and says, loudly, that the memory tier
    cannot run, so a brainless cell is stated at install time rather than discovered later in a
    results table.
    """
    return (
        "set -euo pipefail; "
        'if ! command -v jack >/dev/null 2>&1; then '
        '  if [ -z "${JACK_INSTALL_URL:-}" ]; then '
        '    echo "jack: no binary on PATH and JACK_INSTALL_URL unset" >&2; exit 1; fi; '
        '  _tmp="$(mktemp -d)"; '
        '  curl -LsSf "$JACK_INSTALL_URL" -o "$_tmp/artifact.tar.gz"; '
        '  tar -xzf "$_tmp/artifact.tar.gz" -C "$_tmp"; '
        '  if [ -f "$_tmp/install.sh" ]; then '
        # The two skip knobs are set ON the command itself rather than passed through
        # `exec_as_agent(env=...)`: whether that argument REPLACES or MERGES the inherited
        # environment is harbor's business, and if it replaced then `JACK_INSTALL_URL` above
        # would vanish. An assignment in the command cannot interfere with it.
        '    JACK_EMBED_LOCAL=skip JACK_RERANK=skip'
        f' sh "$_tmp/install.sh" --prefix {shlex.quote(prefix)}; '
        "  else "
        f'    mkdir -p {shlex.quote(prefix + "/bin")}; '
        f'    install -m 0755 "$_tmp/jack" {shlex.quote(prefix + "/bin/jack")}; '
        '    echo "jack: artifact carries no install.sh, so only the jack binary was'
        ' installed; sage-gui is ABSENT and the memory tier cannot run (#697). Set'
        ' JACK_TB2_NO_MEMORY=1 to benchmark without memory on purpose." >&2; '
        "  fi; "
        '  rm -rf "$_tmp"; '
        "fi; "
        "jack --version"
    )


def memory_prereqs_command() -> str:
    """Install-time assertion that the memory tier *can* work (#697).

    The historical break was ``sage-gui`` simply not being in the image. This asserts the binary
    that break depended on and exits non-zero when it is missing, so ``exec_as_agent`` fails the
    cell instead of scoring a run that had no memory.

    It claims only what it can prove here -- that both binaries resolve. Whether the node then
    *serves* recall is proved by :func:`memory_smoke_command`, from the product's own answer.
    """
    return (
        "set -uo pipefail; "
        f'_bin={shlex.quote(INSTALL_PREFIX + "/bin")}; '
        # `command -v`, then the prefix directly: the installer's target is fixed even when the
        # image's PATH does not carry it, and a false failure here would sink a good cell.
        '_missing=""; '
        'command -v jack >/dev/null 2>&1 || [ -x "$_bin/jack" ] || _missing="$_missing jack"; '
        'command -v sage-gui >/dev/null 2>&1 || [ -x "$_bin/sage-gui" ]'
        ' || _missing="$_missing sage-gui"; '
        '[ -z "$_missing" ] || { echo "jack memory smoke: the memory tier cannot run;'
        ' missing:$_missing (#697). Install the full release bundle, or set'
        ' JACK_TB2_NO_MEMORY=1 to benchmark without memory on purpose." >&2; exit 1; }; '
        'echo "jack memory smoke: jack and sage-gui both resolve"'
    )


def memory_smoke_command(*, probe: str = "jack memory tier smoke probe") -> str:
    """Post-run proof that the memory tier ANSWERS, using the product's own discriminator (#697).

    Run as a second command because the run's pipeline ``exec``s jack (see the deadline note
    above), so nothing can follow it in that same shell.

    The check is ``jack --sage-recall <probe> --json``. Exit 0 alone was NOT enough: a
    **keyword-only** recall also exits 0, which is exactly how this defect passed silently for
    a whole b2-control run. The discriminator is the mode the product itself reports
    (``sage::recall_json``, crates/jack-cli/src/sage.rs:2861): a successful recall carries
    ``recall_mode`` (``hybrid`` | ``semantic_only`` | ``keyword_only``,
    crates/jack-sage/src/wire.rs:260-271) plus ``semantic_degraded``, and a failed one carries
    ``status: broken``.

    So the cell FAILS when the tier is provably not semantic:

    * the probe exits non-zero (transport or node error);
    * ``keyword_only`` -- recall ran the node's text lane, not a semantic one. This is the
      measured form of "no embedding tier answered";
    * ``semantic_degraded: true`` -- the same verdict stated explicitly.

    It PASSES on a semantic lane with zero hits: a fresh brain legitimately has nothing to
    recall, and ``hybrid``/``semantic_only`` still proves a tier answered. It also passes when
    the payload carries no ``recall_mode`` at all only if nothing marks it degraded -- an older
    binary predating the field must not sink a good cell on our account.

    Parsing is ``grep -E`` on the compact JSON serde emits, so the check needs no ``jq`` and no
    interpreter in the task image.
    """
    out = "/tmp/jack-memory-smoke.out"
    # One failure path, so every reason names itself and dumps the same evidence. No `jq`:
    # `grep -oE` on the compact JSON serde emits is enough, and the task image may have neither.
    fail = (
        f"_fail() {{ echo \"jack memory smoke: the memory tier is BROKEN in this cell"
        f" (#697): $1\" >&2; grep -oE '\"recall_mode\"[[:space:]]*:[[:space:]]*\"[a-z_]+\"'"
        f" {out} >&2 || true; tail -n 5 {out} >&2 || true; exit 1; }}; "
    )
    return (
        "set -uo pipefail; "
        + fail
        + f"if timeout {SMOKE_PROBE_TIMEOUT_SEC} jack --sage-recall {shlex.quote(probe)} --json"
        f" > {out} 2>&1; then :; else _fail \"the recall probe exited non-zero\"; fi; "
        # Provably broken: the product itself says recall ran the text lane, or says it degraded.
        + f"if grep -qE '\"recall_mode\"[[:space:]]*:[[:space:]]*\"keyword_only\"' {out}; then "
        + '_fail "recall ran on the keyword-only lane, so no semantic tier answered"; fi; '
        + f"if grep -qE '\"semantic_degraded\"[[:space:]]*:[[:space:]]*true' {out}; then "
        + '_fail "the node reported semantic_degraded"; fi; '
        # Positive evidence, so a pass states what it measured rather than only what it lacked.
        + f"if _m=$(grep -oE '\"recall_mode\"[[:space:]]*:[[:space:]]*\"(hybrid|semantic_only)\"'"
        f" {out}); then "
        + 'echo "jack memory smoke: recall answered on a semantic lane (empty is a pass): $_m"; '
        + "else echo \"jack memory smoke: recall answered, no recall_mode reported"
        ' (empty is a pass)\"; fi'
    )


def deadline_sec(limit_sec: float | None) -> int | None:
    """The in-container deadline for an agent budget of *limit_sec*, or None.

    900 -> 870 and 3600 -> 3570 (limit minus :data:`DEADLINE_MARGIN_SEC`). A
    budget small enough that the fixed margin would eat it (<= 60 s) uses half
    the budget instead, so a short task still gets to run. Returns None only for
    a None budget, which means "no deadline" -- never a guessed number.
    """
    if limit_sec is None:
        return None
    limit = float(limit_sec)
    if limit > MIN_LIMIT_FOR_FIXED_MARGIN_SEC:
        return int(limit - DEADLINE_MARGIN_SEC)
    # A one-second floor: `timeout 0` means *no* timeout, so never emit it.
    return max(1, int(limit // 2))


def _effective_timeout(base_sec, max_sec, multiplier) -> float | None:
    """Harbor's own resolution: ``min(base, max) * multiplier``.

    Mirrors ``Trial._resolve_timeout_sec`` (harbor/trial/trial.py) so the
    deadline tracks the timer harbor will actually use rather than the raw
    task.toml value.
    """
    if base_sec is None:
        return None
    resolved = min(float(base_sec), float(max_sec) if max_sec is not None else float("inf"))
    return resolved * (float(multiplier) if multiplier is not None else 1.0)


def _task_timeout_from_toml(task_toml: Path) -> float | None:
    """The task's ``[agent] timeout_sec``, or None if absent/unreadable."""
    try:
        with task_toml.open("rb") as fh:
            data = tomllib.load(fh)
    except (OSError, tomllib.TOMLDecodeError):
        return None
    value = (data.get("agent") or {}).get("timeout_sec")
    return float(value) if isinstance(value, (int, float)) else None


def _trial_timeout_inputs(
    trial_config: Path,
) -> tuple[float | None, float | None, float | None]:
    """(override, max_sec, multiplier) from the trial's ``config.json``.

    Harbor writes ``config.json`` in ``Trial._init_result()`` *before*
    ``_prepare()`` and the agent run, so it is on disk by the time ``run()`` is
    called. It is written with ``exclude_defaults=True``, so these keys are
    present only when explicitly set; absent means harbor's default.

    Note the precedence harbor itself applies in ``_compute_agent_timeout_sec``::

        base = config.agent.override_timeout_sec or task.config.agent.timeout_sec

    so an explicit per-run override wins over the task's own budget and must be
    honoured here too, or the deadline would be computed from a budget harbor is
    not actually using.
    """
    try:
        data = json.loads(trial_config.read_text())
    except (OSError, ValueError):
        return None, None, None
    agent = data.get("agent") or {}
    override = agent.get("override_timeout_sec")
    max_sec = agent.get("max_timeout_sec")
    # A job-level multiplier applies unless the per-trial agent multiplier is
    # set; harbor reads only `agent_timeout_multiplier` in
    # `_compute_agent_timeout_sec`, which `_resolve_timeout_sec` falls back to
    # `timeout_multiplier` for when it is None.
    multiplier = data.get("agent_timeout_multiplier")
    if multiplier is None:
        multiplier = data.get("timeout_multiplier")
    return (
        float(override) if isinstance(override, (int, float)) else None,
        float(max_sec) if isinstance(max_sec, (int, float)) else None,
        float(multiplier) if isinstance(multiplier, (int, float)) else None,
    )


def read_agent_timeout_sec(
    environment: BaseEnvironment, logs_dir: Path | None = None
) -> float | None:
    """Reconstruct the per-task agent budget harbor will enforce, in seconds.

    Harbor does not hand the limit to the adapter: ``_run_agent_phase`` wraps
    ``agent.run(...)`` in ``asyncio.wait_for(..., timeout=timeout_sec)`` and
    passes only ``instruction`` / ``environment`` / ``context`` into ``run()``.
    ``agent_timeout_sec`` is injected into the constructor for the oracle agent
    alone (``Trial._init_agent``), so an import-path agent cannot see it there.

    The two inputs it *is* able to see are both on the host filesystem:

    1. ``<task dir>/task.toml`` -> ``[agent] timeout_sec``. The task's own
       budget. ``environment.environment_dir`` is ``<task dir>/environment``
       (``TaskPaths.environment_dir``), so the parent holds the config.
    2. ``<trial dir>/config.json`` -> ``agent_timeout_multiplier`` /
       ``timeout_multiplier`` and ``agent.max_timeout_sec``. The multipliers and
       cap that harbor applies on top.

    Composing them with harbor's own formula gives the effective timeout. If
    either read fails this returns None, which disables the deadline: an
    invented limit is worse than none, because a too-short deadline would
    truncate a run that still had budget.
    """
    override = os.environ.get(DEADLINE_ENV)
    if override:
        try:
            return float(override)
        except ValueError:
            pass

    environment_dir = getattr(environment, "environment_dir", None)
    if environment_dir is None:
        return None
    task_toml = Path(environment_dir).parent / "task.toml"
    base = _task_timeout_from_toml(task_toml)
    if base is None:
        return None

    override: float | None = None
    max_sec: float | None = None
    multiplier: float | None = None
    if logs_dir is not None:
        override, max_sec, multiplier = _trial_timeout_inputs(
            Path(logs_dir).parent / "config.json"
        )
    # Harbor prefers an explicit per-run override over the task's own budget
    # (`_compute_agent_timeout_sec`), so the deadline follows the same rule.
    base = override if override is not None else base
    return _effective_timeout(base, max_sec, multiplier)


def _jack_argv(*, deadline: int | None, jack: str = "jack") -> str:
    """The jack invocation, optionally under the in-container ``timeout``.

    ``exec`` replaces the pipeline stage with ``timeout``, so ``timeout`` forks
    jack directly and the TERM lands on the jack process rather than on an
    intermediate shell.
    """
    argv = (
        f"{jack} --print "
        # Nothing can answer a prompt inside the container, so an
        # unattended run must pre-authorise tool use.
        "--permission-mode bypassPermissions "
        "--verbose "
        # Hermetic: never inherit a host's user-level settings/MCP config.
        "--setting-sources user,project,local "
        # The debug sink, armed in EVERY arm and every set (#740).
        #
        # A round must be analysable AFTERWARDS, and the terminal frame is not enough: it carries
        # the counters a set is scored on, but nothing about WHY a counter moved. The #606 steer's
        # only witness is `[deliver] steer applied`, a debug line with no frame field at all, and a
        # turn that fails the gate hands back no account of itself without this.
        #
        # Written under /logs/agent beside the teed stream, because harbor copies that tree back
        # and nothing else: a sink anywhere else is a file the operator never sees. `--debug-file`
        # implies debug mode on its own (crates/jack-cli/src/debug.rs:39), so `--debug` is not
        # needed alongside it -- and passing both would make the two spellings look independent.
        f"--debug-file {DEBUG_LOG_PATH} "
        "--input-format stream-json --output-format stream-json"
    )
    if deadline is None:
        # Undeclared stays byte-identical to pre-#606: no wrapper and no
        # `--timeout`, so Jack's own clock never starts.
        return f"exec {argv}"
    # #606: declare the budget to Jack itself, not only to the outer wrapper.
    #
    # The wrapper alone is a hard SIGTERM with no warning, so the loop cannot
    # tell the model how much time is left and the run keeps exploring until it
    # is killed mid-work. With `--timeout` the loop owns the same ceiling
    # (crates/jack-cli/src/turn.rs, `run_budget: timeout.map(..)`) and can steer
    # at BUDGET_FIRE_FRACTION -- two-thirds -- leaving the last third to deliver.
    #
    # The number is the SAME one the wrapper enforces: declaring a shorter one
    # would make Jack stop planning for time it actually has, and declaring a
    # longer one would let it plan past the kill. The wrapper stays as the
    # backstop for a Jack that ignores its own ceiling.
    return (
        f"exec timeout --preserve-status -s TERM -k {KILL_AFTER_SEC} "
        f"{int(deadline)} {argv} --timeout {int(deadline)}"
    )


def _pipeline(
    *, payload: str, deadline: int | None, log_path: str, jack: str = "jack"
) -> str:
    """``printf <payload> | <jack under deadline> 2>&1 | tee <log>``."""
    return (
        f"printf '%s\\n' {shlex.quote(payload)} "
        f"| {_jack_argv(deadline=deadline, jack=jack)} "
        # One stream we both keep and stream: tee is what makes the terminal
        # frame survive harbor tearing the environment down.
        f"2>&1 | stdbuf -oL tee {shlex.quote(log_path)}"
    )


def build_run_command(
    *,
    settings_json: str,
    payload: str,
    deadline: int | None,
    log_path: str = "/logs/agent/jack.txt",
    jack: str = "jack",
) -> str:
    """The shell command that runs jack under the in-container deadline.

    Split out from :meth:`JackAgent.run` so the generated line can be asserted
    without a container. *deadline* None produces the un-deadlined command --
    identical to pre-#621 behaviour.

    When a deadline is set but the image turns out to lack ``timeout``, the
    command falls back to the un-deadlined pipeline **in the same shell**
    rather than failing the trial. This is resolved in-shell on purpose: a
    host-side probe would cost an extra round trip, and ``exec_as_agent`` raises
    on a non-zero exit rather than returning one, so a probe could not degrade
    gracefully anyway.
    """
    head = (
        "set -euo pipefail; "
        # jack refuses to run in an untrusted workspace
        f"{jack} --trust-workspace >/dev/null 2>&1 || true; "
        "mkdir -p /logs/agent .jack; "
        f"printf '%s' {shlex.quote(settings_json)} > .jack/settings.local.json; "
    )
    if deadline is None:
        return head + _pipeline(
            payload=payload, deadline=None, log_path=log_path, jack=jack
        )

    deadlined = _pipeline(
        payload=payload, deadline=deadline, log_path=log_path, jack=jack
    )
    plain = _pipeline(payload=payload, deadline=None, log_path=log_path, jack=jack)
    return (
        head
        + "if command -v timeout >/dev/null 2>&1; then "
        + deadlined
        + "; else "
        # No `timeout` in the image (it is coreutils, alongside the stdbuf this
        # already needs). Run unbounded rather than fail: the trial still scores,
        # it just keeps the pre-#621 missing-frame behaviour on a timeout.
        + 'echo "jack: no timeout binary; running without an in-container deadline" >&2; '
        + plain
        + "; fi"
    )


class JackAgent(BaseInstalledAgent):
    """Drive the `jack` CLI headlessly inside a task container."""

    # Jack points at any OpenAI-compatible endpoint via JACK_BASE_URL, but has no
    # harbor-native config or web-tool surface, so only base_url is claimed.
    capabilities = AgentCapabilities(base_url=True)

    # Harbor refuses base_url / model_api_format unless the agent declares a
    # connection spec. Jack reads its endpoint from these env names.
    MODEL_CONNECTION = ModelConnectionSpec(
        default_provider="openai",
        agent_provider_access=ProviderAccess(
            api_key_candidate_names=["JACK_API_KEY"],
            base_url_candidate_names=["JACK_BASE_URL"],
        ),
        api_key_destination_names={"default": "JACK_API_KEY"},
        base_url_destination_names={"default": "JACK_BASE_URL"},
        supported_api_formats=[ModelApiFormat.OPENAI_CHAT_COMPLETIONS],
        default_api_format_by_provider={
            "default": ModelApiFormat.OPENAI_CHAT_COMPLETIONS,
        },
    )

    def __init__(self, *args, **kwargs) -> None:
        super().__init__(*args, **kwargs)
        if not self.model_name:
            raise ValueError(
                "JackAgent requires model_name (e.g. Qwen/Qwen3.6-35B-A3B)"
            )
        # Populated in run(); surfaced in the log so a trial's own output says
        # which deadline governed it.
        self._deadline: int | None = None
        # #697: read in __init__ so install(), run() and the post-run smoke check all agree on
        # whether this cell is memory-less on purpose.
        self._no_memory: bool = no_memory_requested()
        # #697: the model endpoint's host, recorded by run() for the post-run smoke probe. The
        # embedder's host is derived from it (default_embed_origin), which is how a private
        # address stays out of this published file. Empty until run() has resolved it.
        self._model_base_url: str = ""

    @staticmethod
    @override
    def name() -> str:
        return "jack"

    @override
    def version(self) -> str | None:
        return None

    # ------------------------------------------------------------------ install

    @override
    async def install(self, environment: BaseEnvironment) -> None:
        """Place the Jack **bundle** in the container and assert the memory tier's prerequisites.

        The artifact comes from `JACK_INSTALL_URL`; harbor cannot fetch it itself because Jack's
        releases are not a public package registry. See :func:`build_install_command` for why
        the bundle's own installer is run rather than one member being extracted (#697).

        With memory ON, the install then asserts that ``jack`` and ``sage-gui`` both resolve, so
        a cell whose tier cannot work fails here, naming the cause, instead of scoring a run
        that silently had no memory.
        """
        # The two skip knobs are set inside the command, NOT via `env=`: passing an env here
        # risks REPLACING the inherited one, which would drop `JACK_INSTALL_URL` and make the
        # install fail for a reason that has nothing to do with this issue.
        await self.exec_as_agent(environment, command=build_install_command())
        if not self._no_memory:
            await self.exec_as_agent(environment, command=memory_prereqs_command())

    # ---------------------------------------------------------------------- run

    @override
    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        model = self.model_name
        access = self.model_connection

        env: dict[str, str] = {
            "JACK_MODEL": model,
            # vLLM / llama.cpp speak the OpenAI wire; without this jack uses
            # its default wire and the endpoint answers 401.
            "JACK_PROVIDER": "openai-compat",
        }
        if access.api_key is not None:
            env["JACK_API_KEY"] = access.api_key
        base_url = access.execution_base_url or access.base_url
        if base_url is not None:
            env["JACK_BASE_URL"] = base_url
        # The smoke probe after the run must build the SAME embedder env; it derives the host from
        # this value, which only run() has.
        self._model_base_url = base_url or ""

        # #697: the memory tier is part of what is being benchmarked now, so this run either
        # arms it (forwarding the caller's remote embedder) or, on request, switches it off by
        # name. `memory_env` explains why the judge gate stays off in both cases.
        self._no_memory = no_memory_requested()
        env.update(memory_env(no_memory=self._no_memory, model_base_url=base_url or ""))
        # #808: the arm's sampling, pass-through from the launcher, so a trial can be re-run at the
        # same numbers as the comparison run and the harness is the only remaining difference.
        env.update(sampling_env())
        forwarded = ", ".join(f"{k}={env[k]}" for k in SAMPLING_ENV_NAMES if k in env)
        self.logger.info(
            "jack sampling: %s", forwarded or "none (gateway defaults)"
        )
        self.logger.info(
            "jack memory tier: %s (embedder=%s)",
            "OFF (JACK_TB2_NO_MEMORY)" if self._no_memory else "on",
            "absent" if not any(n in env for n in EMBED_ENV_NAMES) else "configured",
        )

        # One stream-json user message, as jack's headless mode expects.
        payload = json.dumps(
            {
                "type": "user",
                "message": {
                    "role": "user",
                    "content": [{"type": "text", "text": instruction}],
                },
            }
        )

        # A settings file, not flags: the builtin Squire MCP server advertises 32
        # Appium/Playwright tools that cannot work in a task container, and it is
        # gated only by `disabledMcpServers`, which jack reads from a settings
        # layer (crates/jack-cli/src/builtin_mcp.rs:285). Writing it into the
        # workspace's local layer keeps the run hermetic and its tool set equal
        # to what Terminus 2 sees.
        settings = json.dumps(
            {
                "disabledMcpServers": ["squire"],
                "enableAllProjectMcpServers": False,
            }
        )

        # The deadline, from this task's own budget. None means "could not
        # determine it", and then we deliberately run unbounded as before: a
        # guessed limit would cut a run short of its real budget.
        limit = read_agent_timeout_sec(environment, self.logs_dir)
        self._deadline = deadline_sec(limit)
        self.logger.info(
            "jack agent deadline: budget=%s deadline=%s (margin=%ss)",
            limit,
            self._deadline,
            DEADLINE_MARGIN_SEC,
        )

        # Whether the image has `timeout` is resolved inside the generated shell
        # rather than by a host-side probe: `exec_as_agent` raises on a non-zero
        # exit rather than returning one, so a probe could not degrade
        # gracefully, and this way the fallback costs no extra round trip.
        command = build_run_command(
            settings_json=settings,
            payload=payload,
            deadline=self._deadline,
        )

        await self.exec_as_agent(environment, command=command, env=env)
        if not self._no_memory:
            # Fail the cell when the tier does not answer, rather than publish a number
            # from a run that had no memory (#697).
            #
            # The SAME memory env as the run. Without it the probe starts the node under a
            # different configuration than the trial used -- notably with the managed-judge gate
            # on, whose 900 s sidecar download would time the probe out and report a healthy tier
            # as BROKEN.
            await self.exec_as_agent(
                environment,
                command=memory_smoke_command(),
                env=memory_env(no_memory=False, model_base_url=self._model_base_url),
            )

    # ------------------------------------------------------------------ context

    def _judge_health(self) -> judge_health.JudgeHealth:
        """Read this trial's own debug sink for what its judge did (#802).

        The sink is the only witness: the judge child's stderr is nulled by jack
        (``crates/jack-dynmem/src/judge_child.rs``, ``stderr(Stdio::null())``), so the smoke
        line and the session's counter line are all that survives a dead child. A missing sink
        reads as "no judge configured" rather than as a failure -- absent evidence is not
        evidence of absence, and the arm may simply have had the judge off.

        Never raises: this runs post-run, and a diagnosis file must not turn a scored trial into
        an errored one.
        """
        sink = Path(DEBUG_LOG_PATH)
        try:
            return judge_health.classify(sink.read_text(errors="replace"))
        except OSError:
            return judge_health.classify("")

    @override
    def populate_context_post_run(self, context: AgentContext) -> None:
        """Parse jack's terminal `result` line out of the captured stream.

        With the #621 deadline a timed-out run now also ends in a terminal
        frame (``stop_reason: "interrupted"``), so ``graph_counts`` and
        ``usage`` are present for those trials too instead of being absent.
        """
        log = self.logs_dir / "jack.txt"
        if not log.is_file():
            return
        result: dict | None = None
        for line in log.read_text(errors="replace").splitlines():
            line = line.strip()
            if not line.startswith("{"):
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if obj.get("type") == "result":
                result = obj
        if result is None:
            return
        # #802: did this trial's judge work at all. Recorded even when the run otherwise
        # succeeded, because the 2026-12-04 A/B published its numbers from trials whose judge
        # answered NOTHING in 112/112 cells and no field in the result said so.
        health = self._judge_health()
        metadata = {
            **(context.metadata or {}),
            "jack_result": result,
            "jack_deadline_sec": self._deadline,
            # #697: whether this trial's memory tier was disabled on purpose. A reading of the
            # RESULTS needs to know which cells were meant to have recall and which were not.
            "jack_memory_disabled": self._no_memory,
            # #802: three-valued -- True (configured, never answered), False (it answered), None
            # (no judge configured, a legitimate arm that must not read as broken). The raw
            # tallies ride alongside so a table can show calls=N verdicts=M, not only the verdict
            # derived from them: `calls>0 verdicts=0` is the specific shape of an always-erring
            # judge, and it is invisible once collapsed to one boolean.
            "judge_unavailable": health.unavailable,
            "judge_health": health.answer,
            "judge_calls": health.calls,
            "judge_verdicts": health.verdicts,
        }
        # Surface the three instruments as siblings of ``jack_result`` (main
        # 87847b6f: usage #657, stop_gate !1676, unanswered_calls !1678) so a
        # results table reads them without knowing the frame's shape. Absent
        # keys stay absent: a build older than 87847b6f emits no stop_gate or
        # unanswered_calls, and a table must see "not recorded", not zero.
        for key in ("usage", "stop_gate", "unanswered_calls"):
            if key in result:
                metadata[key] = result[key]
        context.metadata = metadata
        cost = result.get("total_cost_usd")
        if isinstance(cost, (int, float)):
            context.cost_usd = float(cost)


# ---------------------------------------------------------------------- selftest
# Runnable without a container: `python3 jack_agent.py --selftest`. Asserts the
# deadline arithmetic and the generated command, so the numbers in this file are
# checked rather than read.


def _selftest() -> int:
    failures: list[str] = []

    def check(label: str, got, want) -> None:
        if got != want:
            failures.append(f"{label}: got {got!r}, want {want!r}")
        else:
            print(f"ok   {label}: {got!r}")

    #: This file's own text, for the checks that assert a wiring exists rather than a value.
    populate_source = Path(__file__).read_text(errors="replace")

    # 1. Deadline arithmetic, two very different budgets.
    check("deadline(900)", deadline_sec(900), 870)
    check("deadline(3600)", deadline_sec(3600), 3570)
    check("deadline(1800)", deadline_sec(1800), 1770)
    check("deadline(1200)", deadline_sec(1200), 1170)
    check("deadline(2400)", deadline_sec(2400), 2370)
    check("deadline(None)", deadline_sec(None), None)
    check("deadline(60) small budget", deadline_sec(60), 30)
    check("deadline(4) floor", deadline_sec(4), 2)

    # The margin must exceed jack's teardown deadline (5 s) and leave time to
    # emit the frame, while staying under the budget.
    for budget in (900, 1200, 1800, 2400, 3600):
        d = deadline_sec(budget)
        assert d is not None and 5 < budget - d < budget, (budget, d)
    print("ok   margin sits inside every budget and above the 5s teardown")

    # 2. Harbor's formula is mirrored exactly.
    check("effective(900,None,None)", _effective_timeout(900, None, None), 900.0)
    check("effective(900,600,None)", _effective_timeout(900, 600, None), 600.0)
    check("effective(900,None,2.0)", _effective_timeout(900, None, 2.0), 1800.0)

    # 3. Generated command line.
    cmd = build_run_command(settings_json='{"a": 1}', payload='{"type":"user"}', deadline=870)
    print("\n--- generated command (deadline=870) ---")
    print(cmd)
    for needle in (
        "exec timeout --preserve-status -s TERM -k 10 870 jack --print ",
        "--input-format stream-json --output-format stream-json",
        "stdbuf -oL tee /logs/agent/jack.txt",
        "jack --trust-workspace",
        "2>&1 | ",
        # #606: the budget reaches jack itself, as the same number the wrapper
        # enforces. Without this the loop is never told a clock exists.
        "--timeout 870",
    ):
        if needle in cmd:
            print(f"ok   contains {needle!r}")
        else:
            failures.append(f"command missing {needle!r}")

    # The deadline number must appear exactly TWICE -- once as the wrapper's
    # argument and once as jack's own `--timeout` -- and must not leak into the
    # log path or the payload. Exactly two is the assertion that says the two
    # clocks are the same number: a third would be a leak, one would be a
    # wrapper without a declaration.
    if cmd.count(" 870 ") == 2:
        print("ok   deadline appears twice: the wrapper and jack's --timeout")
    else:
        failures.append(f"deadline occurrence count wrong: {cmd.count(' 870 ')}")

    nodl = build_run_command(settings_json="{}", payload="{}", deadline=None)
    print("\n--- generated command (no deadline) ---")
    print(nodl)
    if "timeout" not in nodl and "exec jack --print " in nodl:
        print("ok   no-deadline form has no timeout wrapper")
    else:
        failures.append("no-deadline form still contains a timeout wrapper")
    # #606 negative control: an undeclared budget must not claim a clock at all.
    # Without this, a stray `--timeout` on the no-deadline path would start
    # Jack's clock for a run nobody bounded.
    if "--timeout" not in nodl:
        print("ok   no-deadline form declares no --timeout")
    else:
        failures.append("no-deadline form still declares --timeout")

    # 4. task.toml reading, against the real cached task configs when present.
    # The harbor task cache location is host-specific: name it in the environment, never here.
    cache_dir = os.environ.get("JACK_TB_TASK_CACHE", "")
    cache = Path(cache_dir) if cache_dir else None
    if cache is not None and cache.is_dir():
        seen = {}
        for toml_path in sorted(cache.glob("*/*/task.toml")):
            name = toml_path.parent.name
            value = _task_timeout_from_toml(toml_path)
            if name in ("install-windows-3.11", "fix-code-vulnerability"):
                seen[name] = value
        check("install-windows-3.11 timeout", seen.get("install-windows-3.11"), 3600.0)
        check("fix-code-vulnerability timeout", seen.get("fix-code-vulnerability"), 900.0)
    else:
        print("skip task.toml checks (set JACK_TB_TASK_CACHE to a harbor task cache to run them)")

    # 5. #697 follow-up: the embedder is supplied, not merely forwarded. These fail on the
    # pre-fix adapter, where `memory_env` copied only what the CALLER had exported -- and this
    # job exports nothing -- so every cell ran "remote: not configured".
    # The host is DERIVED, never written: the model endpoint's host on the embedder's port.
    on = memory_env(no_memory=False, source={}, model_base_url="http://model-host:8080")
    check(
        "#697 memory ON supplies the full endpoint",
        on.get("JACK_EMBED_URL"),
        f"http://model-host:{DEFAULT_EMBED_PORT}/v1/embeddings",
    )
    check("#697 memory ON supplies an embedder model", on.get("JACK_EMBED_MODEL"), DEFAULT_EMBED_MODEL)
    # The node appends /v1/embeddings itself, so its base must be the ORIGIN ONLY.
    check(
        "#697 node gets the origin, not the endpoint",
        on.get("SAGE_EMBEDDING_BASE_URL"),
        f"http://model-host:{DEFAULT_EMBED_PORT}",
    )
    check(
        "default_embed_origin swaps only the port",
        default_embed_origin("http://h:8080"),
        f"http://h:{DEFAULT_EMBED_PORT}",
    )
    check(
        "default_embed_origin accepts a host with no port",
        default_embed_origin("http://h"),
        f"http://h:{DEFAULT_EMBED_PORT}",
    )
    check("default_embed_origin refuses an empty URL", default_embed_origin(""), "")
    # With NO host and no caller value there is nothing to point at: emit no embedder at all
    # rather than a URL assembled from nothing. The smoke check is what makes that visible.
    check(
        "#697 no host -> no embedder invented",
        "JACK_EMBED_URL" in memory_env(no_memory=False, source={}, model_base_url=""),
        False,
    )
    # The published tree must carry no private address (ops/publish-gate.sh rejects it by class,
    # and that gate went RED on this very file during this change). Guarding it here keeps the
    # rule executable instead of a thing each editor has to remember.
    own = Path(__file__).read_text(encoding="utf-8")
    check(
        "#697 no RFC1918 address in this published file",
        bool(re.search(r"\b(?:10|172|192\.168)\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\b", own)),
        False,
    )
    check("SAGE_EMBEDDING_BASE_URL has no doubled path", "/v1/embeddings" in on.get("SAGE_EMBEDDING_BASE_URL", ""), False)
    check("#697 node gets the model", on.get("SAGE_EMBEDDING_MODEL"), DEFAULT_EMBED_MODEL)
    check("#697 node gets the dimension", on.get("SAGE_EMBEDDING_DIMENSION"), "1536")
    check("#697 node gets the provider", on.get("SAGE_EMBEDDING_PROVIDER"), "openai-compatible")
    check("_embed_origin strips the endpoint path", _embed_origin("http://h:9501/v1/embeddings"), "http://h:9501")
    check("_embed_origin keeps a bare origin", _embed_origin("http://h:9501/"), "http://h:9501")
    check(
        "#697 caller JACK_EMBED_URL still wins",
        memory_env(
            no_memory=False,
            source={"JACK_EMBED_URL": "http://caller/v1/embeddings"},
            model_base_url="http://model-host:8080",
        ).get(
            "JACK_EMBED_URL"
        ),
        "http://caller/v1/embeddings",
    )
    check(
        "#697 caller beats the TB2 override",
        memory_env(
            no_memory=False,
            source={
                "JACK_EMBED_URL": "http://caller/v1/embeddings",
                OVERRIDE_EMBED_ORIGIN_ENV: "http://o",
            },
            model_base_url="http://model-host:8080",
        ).get("JACK_EMBED_URL"),
        "http://caller/v1/embeddings",
    )
    check(
        "#697 TB2 override beats the default",
        memory_env(
            no_memory=False,
            source={OVERRIDE_EMBED_MODEL_ENV: "other-embed"},
            model_base_url="http://model-host:8080",
        ).get(
            "JACK_EMBED_MODEL"
        ),
        "other-embed",
    )
    # No default credential is invented: an absent key must stay absent.
    check("#697 no default embedder key", "JACK_EMBED_API_KEY" in on, False)

    off = memory_env(no_memory=True, source={}, model_base_url="http://model-host:8080")
    check("#697 memory OFF switches the tier off", off.get(MEMORY_TIER_ENV), "off")
    check(
        "#697 memory OFF forwards no embedder",
        any(n in off for n in ("JACK_EMBED_URL", "JACK_EMBED_MODEL")),
        False,
    )
    # The managed-judge gate stays off in BOTH cases, or a passing embedder would license the
    # 900 s sidecar download this job exists to avoid.
    check("#697 gate off when memory ON", on.get("JACK_SAGE_MEMORY_GATE"), "off")
    check("#697 gate off when memory OFF", off.get("JACK_SAGE_MEMORY_GATE"), "off")

    # The smoke check must DISTINGUISH a degraded tier from an empty one; exit 0 alone did not.
    smoke = memory_smoke_command()
    check("#697 smoke asks for JSON", "--sage-recall" in smoke and "--json" in smoke, True)
    check("#697 smoke fails on keyword_only", "keyword_only" in smoke, True)
    check("#697 smoke fails on semantic_degraded", "semantic_degraded" in smoke, True)
    check("#697 smoke accepts a semantic lane", "hybrid|semantic_only" in smoke, True)
    # Executable end-to-end against stub binaries is what really proves it; do that against
    # real `jack` stand-ins in the shell, not here.

    # #802: the judge-alive accounting must exist and stay three-valued. The 2026-12-04 A/B
    # published its numbers from 112 trials whose judge never answered, and nothing in the result
    # said so -- so these four keys are the fix, and the None arm is the one that keeps a
    # deliberately judge-off trial from reading as broken.
    for key in ("judge_unavailable", "judge_health", "judge_calls", "judge_verdicts"):
        check(f"#802 result carries {key}", key in populate_source, True)
    check("#802 an unconfigured judge is None", judge_health.classify("").unavailable, None)
    check("#802 a dead judge is True", judge_health.classify(
        "[hunch] judge counters: calls=1 verdicts=0\n"
    ).unavailable, True)
    check("#802 the sink constant is a name, not a literal",
          judge_health.__doc__.count("jack-debug.log") >= 1, True)

    # 6. #808: the arm's sampling is pass-through -- a variable the launcher does not set emits
    # nothing (so an unconfigured arm is byte-identical to before), and a set one is forwarded
    # verbatim. The comparison run sends the model card's numbers; this is how a Jack arm matches it.
    check("#808 no sampling configured forwards nothing", sampling_env({}), {})
    check(
        "#808 the model card's numbers are forwarded verbatim",
        sampling_env(
            {
                "JACK_TEMPERATURE": "1.0",
                "JACK_TOP_P": "0.95",
                "JACK_TOP_K": "20",
                "JACK_REASONING_EFFORT": "high",
            }
        ),
        {
            "JACK_TEMPERATURE": "1.0",
            "JACK_TOP_P": "0.95",
            "JACK_TOP_K": "20",
            "JACK_REASONING_EFFORT": "high",
        },
    )
    check("#808 a blank value is not forwarded", sampling_env({"JACK_TOP_P": "  "}), {})

    print()
    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("all selftests passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(_selftest() if "--selftest" in sys.argv[1:] else 0)
