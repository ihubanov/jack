"""Render the harbor job yamls for the #711 and #640 bench queues.

The yamls are GENERATED, not hand-kept, for the reason the frozen instrument gives about its own
fixtures: a config that is edited by hand is a config that can be edited between a pre-registration
and the run read against it. Here the risk is narrower but the same shape -- two arms rendered from
two slightly different copies of the env list would differ by something other than the switch,
and the resulting table would attribute that difference to the flag.

So `arms.py` is the only place an arm is defined, and this file only formats it.

## What is mounted, and why it is a PREFIX (#728)

This used to bind-mount ONE file at `/usr/local/bin/jack`. That is not the artifact the #698 run
scored: #698 installed the CI linux-x64 bundle into a prefix inside a linux/amd64 container, so
`jack` sat beside `sage-gui`, `hunch.pyz` and the judge's own interpreter, and
`bundle-pin-check`/`bundle-health-check` passed against that tree.

With only the binary, both arms run without the managed memory node and the library judge. That is
not production and not comparable to #698: the companion's S2 memory duty and the verify gate both
touch memory, so a binary-only mount would measure a different system and call the difference a
treatment effect.

The mount target is `/usr/local` because that is the adapter's own `INSTALL_PREFIX`
(`bench/tbench2-adapter/jack_agent.py:112`): the adapter looks for `jack` under
`<prefix>/bin`, and the bundle's installer places it there. Mounting the prefix at that path is
what makes the container see a *installed bundle* rather than one file.

## What is deliberately NOT in source

  * the prefix path -- the artifact under test does not exist until the CI `build` job finishes,
    and a yaml carrying a plausible-looking path would be worse than one carrying none;
  * the jobs directory -- it is the operator's, and harbor writes results under it.

Both are required arguments. That makes "ready to run" a command the supervisor runs rather than
a file that looks ready and is stale.

    python3 render_jobs.py \
        --prefix ~/jack592/prefix-<sha256> \
        --jobs-dir ~/jack592/tb/jobs \
        --out ../jobs

`--bundle-sha256` is optional provenance: it records which bundle produced the prefix, in the
header comment where a launcher will see it, without being required.

Writes one yaml per arm: `job-711-off.yaml`, `job-711-on.yaml`, `job-640-off.yaml`,
`job-640-on.yaml`, `job-640-on-map.yaml`.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms  # noqa: E402

#: The task pool, in the fixed order this queue runs it. Read from the hold-out list so the queue
#: and the hold-out cannot drift: a task quietly added here would be a task the pool never drew.
TASKS_FILE = Path(__file__).resolve().parents[3] / "bench" / "tbench2-holdout" / "tasks.txt"

#: Repeats per task. Two is what the #699 lesson requires: with one, a task that flakes is
#: indistinguishable from a task the switch broke, and `pass_any`/`pass_all` cannot be computed at
#: all. Aggregating repeats separately is what turned a spurious ANY-DIFF into an agreement there.
REPEATS = 2

#: Trials in flight. Two is what both prior queues used on the same hardware; more would contend
#: for the single model endpoint and make per-trial latency -- which the deadline reads -- a
#: function of the other trials rather than of the task.
CONCURRENT_TRIALS = 2

#: The model and endpoint. Stated here because every arm of every set must use the same one: a
#: per-arm endpoint would make the arm difference a provider difference.
MODEL_NAME = "nvidia/DeepSeek-V4.1-Flash-NVFP4"
MODEL_BASE_URL = "http://172.30.40.9:9510"

#: Where the installed bundle is mounted INSIDE the container. This is the adapter's own
#: `INSTALL_PREFIX` (bench/tbench2-adapter/jack_agent.py:112) -- the path the bundle's installer
#: targets and the path the adapter resolves `jack` under. It is a constant for that reason, not a
#: knob: mounting the prefix anywhere else would put the binaries where the adapter does not look.
MOUNT_TARGET = "/usr/local"


def task_names(path: Path = TASKS_FILE) -> list[str]:
    """The task names, in file order, skipping comments and blanks.

    Order is fixed on purpose: harbor runs what it is given in the order it is given, so a stable
    list plus `n_attempts` is a reproducible queue. A shuffled order would move a task's position
    between arms and let a warm endpoint or a cold cache masquerade as a treatment effect.
    """
    names: list[str] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        names.append(line)
    if not names:
        raise SystemExit(f"{path}: no task names")
    return names


def render(
    set_name: str,
    arm: str,
    *,
    prefix: str,
    jobs_dir: str,
    bundle_sha256: str | None = None,
) -> str:
    """One job yaml. Every byte outside the env block is identical across every arm."""
    env = arms.arm_env(set_name, arm)
    set_note = {
        "711": "the four companion switches (S1-S4), moved whole",
        "640": "the reasoning agent, plus #721's name map on the third arm",
    }[set_name]

    lines = [
        f"# {set_name} / {arm} -- generated by render_jobs.py from arms.py; do not hand-edit.",
        f"# Treatment: {set_note}.",
        f"# Env diff vs the OFF arm of this set: "
        f"{', '.join(sorted(arms.expected_diff(set_name, 'off', arm))) or '(none: this IS the control)'}",
        f"# Prefix mounted at {MOUNT_TARGET}: {prefix}",
    ]
    if bundle_sha256:
        lines.append(f"# Bundle sha256: {bundle_sha256}")
    lines.extend(
        [
            f"job_name: bench-{set_name}-{arm}",
            f"jobs_dir: {jobs_dir}",
            "agents:",
            "  - name: jack",
            '    import_path: "jack_agent:JackAgent"',
            f'    model_name: "{MODEL_NAME}"',
            f'    base_url: "{MODEL_BASE_URL}"',
            "    model_api_format: openai_chat_completions",
            "    model_api_key_name: JACK_API_KEY",
        ]
    )
    if env:
        lines.append("    env:")
        lines.extend(arms.env_lines(env))
    else:
        # An arm with no keys writes no env block at all. An empty block would be a different
        # yaml and, worse, invites an editor to "fill it in" with the shipped defaults -- which
        # would make the control something other than the shipped default.
        lines.append(f"    # control arm: no {set_name} treatment keys are set (see arms.py)")
    lines.extend(
        [
            "datasets:",
            "  - path: tasks/terminal-bench-2",
            "environment:",
            "  type: docker",
            "  mounts:",
            "    # The FULL installed bundle prefix, not one binary: jack has to sit beside",
            "    # sage-gui (the managed memory node) and hunch.pyz (the library judge) or both",
            "    # arms run brainless and are not comparable to #698. Read-only: the prefix is",
            "    # installed on the host by install_bench_prefix.sh and never written in-trial.",
            "    - type: bind",
            f"      source: {prefix}",
            f"      target: {MOUNT_TARGET}",
            "      read_only: true",
            f"n_attempts: {REPEATS}",
            f"n_concurrent_trials: {CONCURRENT_TRIALS}",
            "",
        ]
    )
    return "\n".join(lines)


def render_all(
    *, prefix: str, jobs_dir: str, bundle_sha256: str | None = None
) -> dict[str, str]:
    """Every arm of every set, keyed by file name."""
    out: dict[str, str] = {}
    for set_name, set_arms in arms.ARMS.items():
        for arm in set_arms:
            name = f"job-{set_name}-{arm}.yaml"
            out[name] = render(
                set_name,
                arm,
                prefix=prefix,
                jobs_dir=jobs_dir,
                bundle_sha256=bundle_sha256,
            )
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument(
        "--prefix",
        required=True,
        help="an installed bundle prefix (jack + sage-gui + hunch.pyz), mounted at /usr/local",
    )
    ap.add_argument(
        "--bundle-sha256",
        default=None,
        help="optional: sha256 of the bundle the prefix was installed from (provenance)",
    )
    ap.add_argument("--jobs-dir", required=True, help="where harbor writes the trials")
    ap.add_argument("--out", required=True, help="directory to write the yamls into")
    args = ap.parse_args()

    prefix = Path(args.prefix).expanduser()
    if not prefix.is_dir():
        raise SystemExit(f"--prefix: no directory at {prefix}")
    # Fail here rather than at trial time. A prefix without these is exactly the brainless
    # configuration #728 exists to prevent, and the mount would succeed while the run was wrong.
    missing = [name for name in ("bin/jack", "bin/sage-gui") if not (prefix / name).exists()]
    if missing:
        raise SystemExit(
            f"--prefix: {prefix} is not an installed bundle; missing {', '.join(missing)}. "
            f"Run install_bench_prefix.sh first."
        )

    out_dir = Path(args.out).expanduser()
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, text in render_all(
        prefix=str(prefix),
        jobs_dir=str(Path(args.jobs_dir).expanduser()),
        bundle_sha256=args.bundle_sha256,
    ).items():
        (out_dir / name).write_text(text, encoding="utf-8")
        print(f"wrote {out_dir / name}")

    print()
    print(f"tasks: {len(task_names())} x {REPEATS} repeats, {CONCURRENT_TRIALS} concurrent")
    print("launch (one arm at a time; the supervisor launches, not this script):")
    for set_name, set_arms in arms.ARMS.items():
        for arm in set_arms:
            print(
                f"  ./harbor-venv/bin/harbor run --config {out_dir}/job-{set_name}-{arm}.yaml "
                f"--path tasks/terminal-bench-2 $(sed -n 's/^[^#].*/--include-task-name &/p' "
                f"{TASKS_FILE}) -y"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
