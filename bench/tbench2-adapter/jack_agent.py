"""Harbor agent adapter for Jack.

Jack is a local-first coding CLI. This exposes it to Harbor/Terminal-Bench as an
installed agent so it can be scored on the same tasks as Terminus 2.

Run it by import path -- no patching of the harbor package is needed:

    [[agents]]
    import_path = "jack_agent:JackAgent"
    model_name  = "Qwen/Qwen3.6-35B-A3B"
    base_url    = "http://host.docker.internal:8081"

The binary is shipped as x86_64-unknown-linux-musl (ops/release.sh), so the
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
import shlex
import sys
import tomllib
from pathlib import Path
from typing import override

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent
from harbor.agents.agent_auth_resolution import ModelConnectionSpec, ProviderAccess
from harbor.models.model_api_format import ModelApiFormat
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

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
        "--input-format stream-json --output-format stream-json"
    )
    if deadline is None:
        return f"exec {argv}"
    return (
        f"exec timeout --preserve-status -s TERM -k {KILL_AFTER_SEC} "
        f"{int(deadline)} {argv}"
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
        """Place the Jack binary in the container and trust the workspace.

        The binary is supplied by the caller as a bind mount / pre-baked image
        path; harbor cannot download it because Jack's releases are not a public
        package registry. `JACK_INSTALL_URL` overrides with a curl-able artifact.
        """
        await self.exec_as_agent(
            environment,
            command=(
                "set -euo pipefail; "
                'if ! command -v jack >/dev/null 2>&1; then '
                '  if [ -n "${JACK_INSTALL_URL:-}" ]; then '
                '    curl -LsSf "$JACK_INSTALL_URL" | tar -xz -C /usr/local/bin jack; '
                "  else "
                '    echo "jack: no binary on PATH and JACK_INSTALL_URL unset" >&2; exit 1; '
                "  fi; "
                "fi; "
                "jack --version"
            ),
        )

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

        # Jack probes for a semantic memory tier at startup. Left alone it retries
        # long enough that the agent sits at 0% CPU and the trial makes no progress,
        # and a *remote* embedder answering would license SAGE's 900 s managed-judge
        # download before the turn starts (sage_node.rs:2533). A benchmark container
        # wants neither, so the gate is off and no embedder is supplied.
        env["JACK_SAGE_MEMORY_GATE"] = "off"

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

    # ------------------------------------------------------------------ context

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
        metadata = {
            **(context.metadata or {}),
            "jack_result": result,
            "jack_deadline_sec": self._deadline,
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
    ):
        if needle in cmd:
            print(f"ok   contains {needle!r}")
        else:
            failures.append(f"command missing {needle!r}")

    # The deadline number must appear exactly once, right after the flags, and
    # must not leak into the log path or the payload.
    if cmd.count(" 870 ") == 1:
        print("ok   deadline appears once and only as the timeout argument")
    else:
        failures.append(f"deadline occurrence count wrong: {cmd.count(' 870 ')}")

    nodl = build_run_command(settings_json="{}", payload="{}", deadline=None)
    print("\n--- generated command (no deadline) ---")
    print(nodl)
    if "timeout" not in nodl and "exec jack --print " in nodl:
        print("ok   no-deadline form has no timeout wrapper")
    else:
        failures.append("no-deadline form still contains a timeout wrapper")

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

    print()
    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("all selftests passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(_selftest() if "--selftest" in sys.argv[1:] else 0)
