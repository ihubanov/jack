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

#: The three members of the installed prefix that the #698 r2 yamls bind individually, and where
#: each lands. #728's acceptance is "the mount shape matches #698 exactly", and #698 did NOT bind
#: the whole prefix at /usr/local: it bound `bin/jack`, `bin/sage-gui` and `lib/jack` separately.
#: Binding the parent directory instead would also work for the adapter, but it is a different
#: yaml, and the point of reproducing this shape is that the reference run is the control.
PREFIX_MOUNTS: tuple[tuple[str, str], ...] = (
    ("bin/jack", "/usr/local/bin/jack"),
    ("bin/sage-gui", "/usr/local/bin/sage-gui"),
    ("lib/jack", "/usr/local/lib/jack"),
)

#: The judge and lessons trees #698 mounted read-only under /opt, and the in-container paths the
#: base env points at (`JACK_JUDGE_CHILD`, `JACK_JUDGE_MANAGED_CONFIG`). They are separate from the
#: jack prefix because they are provisioned separately (`judge-prefix-661-35A`,
#: `judge-config-661-35A`, `lessons-640` in the reference). Supplying them is what makes the
#: library judge real rather than a fallback to HTTP.
JUDGE_MOUNT_TARGET = "/opt/jack-judge"
JUDGE_CONFIG_MOUNT_TARGET = "/opt/jack-config"
LESSONS_MOUNT_TARGET = "/opt/jack-lessons"

#: The base-env keys that only mean anything when their mount is present. Rendering them without
#: the tree would point the judge at paths that do not exist in the container, and the library
#: mode is fail-open -- so it would silently judge over HTTP while the yaml claimed "library".
JUDGE_ENV_KEYS: tuple[str, ...] = (
    "JACK_JUDGE_MODE",
    "JACK_JUDGE_CHILD",
    "JACK_JUDGE_MANAGED_CONFIG",
)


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


def tasks_file_for(set_name: str) -> Path:
    """The task list one set runs.

    Almost every set draws from the hold-out pool, which is why that is the fallback. A set that
    declares its own list in `arms.SET_TASKS` (the #680 diagnostic cell) is derived from observed
    failures rather than sampled for coverage, so it must NOT be drawn from the pool.
    """
    name = arms.SET_TASKS.get(set_name)
    return TASKS_FILE if name is None else Path(__file__).resolve().parent / name


def repeats_for(set_name: str) -> int:
    """Repeats per task for one set: the A/B default, or the set's own declared count."""
    return arms.SET_REPEATS.get(set_name, REPEATS)


def render(
    set_name: str,
    arm: str,
    *,
    prefix: str,
    jobs_dir: str,
    bundle_sha256: str | None = None,
    judge_prefix: str | None = None,
    judge_config: str | None = None,
    lessons: str | None = None,
) -> str:
    """One job yaml. Every byte outside the env block is identical across every arm.

    The shape reproduced is the #698 r2 OFF yaml, because that run is the control every number
    here will be read against. Concretely that means three prefix members bound individually at
    /usr/local (not the prefix directory bound at /usr/local), and the judge and lessons trees
    mounted under /opt where the base env's paths point.

    When the judge trees are not supplied, the library-judge env keys are DROPPED rather than
    rendered against paths that do not exist: `JACK_JUDGE_MODE=library` is fail-open, so a yaml
    naming a missing child would judge over HTTP while the header claimed "library". The drop is
    stated in the header and on stderr, so a run without a judge is visible at launch.
    """
    env = arms.arm_env(set_name, arm)
    # One line of prose per set, because the yaml header is what tells a reader which arm a run
    # was. The lookup is explicit rather than a bare `dict[...]`: adding #680 to `arms.ARMS` with
    # this table untouched raised a bare `KeyError: '680'` inside CI's `bench-queue-gate`
    # (pipeline 12270, job 307728) -- a failure with no hint of what was missing. A set that
    # reaches the renderer without a note now says so by name.
    set_note = {
        "711": "the four companion switches (S1-S4), moved whole",
        # #640 carries FOUR treatment arms on top of the SAME plain ON arm, and each is named
        # rather than counted: #721's name map (`on-map`) and #752's three candidate mechanisms,
        # the outcome-grounded rewrite (`on-og`), the code-side count fill (`on-cf`), and
        # exploration plus fill (`on-exf`). All four are judged against `on` and never against
        # `off`, because each is a treatment ON TOP of the armed agent -- all three #752
        # mechanisms are unreachable with the agent off (see `arms.OUTCOME_GROUNDED_SWITCH`,
        # `arms.COUNT_FILL_SWITCH` and `arms.EXPLORE_SWITCH`), so an `off`-based comparison would
        # measure the window and say nothing about the mechanism.
        "640": "the reasoning agent, plus #721's name map (`on-map`) and #752's outcome-grounded "
               "lesson rewrite (`on-og`), code-side count fill (`on-cf`), and exploration+fill "
               "(`on-exf`) on top of the same plain ON arm",
        "680": "the tool-description byte budget (#680 step 2), OFF vs a capped surface",
        # The two #680 lever cells. Both are env-only treatments -- no `--timeout`, no prompt
        # trick -- and the note says what the pair IS, because a reader of the yaml alone would
        # not know that neither switch is visible in the frame, the surface or the debug sink.
        "680-maxout": "the provider output-token cap (#680 lever A), OFF vs 28672 -- the value "
                      "above b2-control's slowest USEFUL call",
        "680-think": "the per-round thinking policy (#680 lever B), OFF vs adaptive -- thinking "
                     "off only on a plain continuation round",
        # #661's cell, and the note has to carry one extra fact the other two do not: the mode it
        # arms is not a value the shipped product accepts yet, so a reader of this yaml who saw
        # nothing on the wire would otherwise read a broken switch rather than an unlanded one.
        "661-budget": "the per-step reasoning budget (#661), OFF vs JACK_THINK_POLICY=budget -- "
                      "a capped effort hint on a routine continuation round only",
        # #606 is the one set whose treatment is not only the env key: `budget_pressure` needs a
        # DECLARED ceiling, and `--timeout` is the only thing that declares one. Both arms carry it
        # (smoke.py adds it for this set alone), so the pair still differs by the switch alone --
        # and the note says so, because a reader who saw `--timeout` on both sides would otherwise
        # read a shared declaration as a leaked treatment.
        "606": "the budget steer (#606 mechanism B), OFF vs JACK_STAGNATION=1, both under a "
               "declared --timeout",
        # #592's treatment is the switch and nothing else, but its PROMPT is part of the treatment
        # in a way no other set's is: the check extracts deliverables from the task statement, so
        # the trial's text is the input the mechanism reads. Both arms get the same prompt (it comes
        # from `smoke.PROMPTS`, never from the yaml), which is what keeps the pair one variable
        # apart -- said here because a reader of the yaml alone would not know the prompt mattered.
        "592": "the deliverable check (#592), OFF vs JACK_DELIVERABLE_CHECK=1, on one prompt that "
               "names an output file nothing writes",
        # A diagnostic cell has no treatment: the ONE arm is the shipped build, and what differs
        # between its trials is the TASK, not a switch. The note says what the cell is FOR, because
        # a reader of the yaml would otherwise look for a variable that is not there.
        "diag680": "NONE -- one arm at the shipped defaults. A diagnostic cell, not an A/B: it "
                   "reads where each timed-out trial's last ten minutes went",
    }.get(set_name)
    if set_note is None:
        raise SystemExit(
            f"render_jobs: no treatment note for set {set_name!r}. Add one to `set_note` in "
            f"render() -- arms.ARMS and this table must name the same sets."
        )

    have_judge = bool(judge_prefix and judge_config)
    dropped: list[str] = []
    if not have_judge:
        dropped = [k for k in JUDGE_ENV_KEYS if k in env]
        for key in dropped:
            del env[key]

    lines = [
        f"# {set_name} / {arm} -- generated by render_jobs.py from arms.py; do not hand-edit.",
        f"# Treatment: {set_note}.",
        # A diagnostic set has no control arm, so there is no `off` to diff against: asking
        # `expected_diff` for one raises KeyError. The header says what the arm IS instead.
        # A diagnostic set has no control arm, so there is no `off` to diff against: asking
        # `expected_diff` for one raises KeyError. `set_note` already says what the arm IS, so this
        # line states only why there is no diff to print.
        (
            "# Env diff: none -- single arm, no control, no pair (see Treatment above)."
            if set_name in arms.DIAGNOSTIC_SETS
            else f"# Env diff vs the OFF arm of this set: "
            f"{', '.join(sorted(arms.expected_diff(set_name, 'off', arm))) or '(none: this IS the control)'}"
        ),
        f"# Shape reproduced: the #698 r2 OFF yaml. The ONE intended deviation is n_attempts "
        f"({repeats_for(set_name)} here, 1 in r2), so this queue scores {repeats_for(set_name)} "
        f"repeat(s) in a single job instead of two launches.",
        f"# Prefix: {prefix} -- bin/jack, bin/sage-gui and lib/jack bound individually at "
        f"{MOUNT_TARGET}, as in r2.",
    ]
    if bundle_sha256:
        lines.append(f"# Bundle sha256: {bundle_sha256}")
    if have_judge:
        lines.append(f"# Judge: {judge_prefix} -> {JUDGE_MOUNT_TARGET}, "
                     f"{judge_config} -> {JUDGE_CONFIG_MOUNT_TARGET}")
    else:
        lines.append(
            "# NO JUDGE MOUNTED: " + ", ".join(dropped) + " dropped for this render. The trial "
            "will judge over HTTP, not with the library judge #698 used. Pass --judge-prefix and "
            "--judge-config (and --lessons) to reproduce r2."
        )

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

    # The task list is written INTO the yaml, as #698 r2 did, rather than left to a
    # `--include-task-name` filter on the command line. A config that only names its tasks when
    # the operator remembers the filter is not the "ready-to-run config" this file promises, and a
    # forgotten filter would run all 89 tasks and silently change the queue.
    lines.extend(["datasets:", "  - path: tasks/terminal-bench-2", "    task_names:"])
    lines.extend(f'      - "{name}"' for name in task_names(tasks_file_for(set_name)))
    lines.extend(["environment:", "  type: docker", "  mounts:",
                  "    # The installed bundle's three members, bound individually exactly as the",
                  "    # #698 r2 yaml bound them. jack must sit beside sage-gui (the managed",
                  "    # memory node) and hunch.pyz (the library judge) or both arms run brainless.",
                  "    # Read-only: the prefix is installed on the host by install_bench_prefix.sh."])
    for rel, target in PREFIX_MOUNTS:
        lines.extend([
            "    - type: bind",
            f"      source: {prefix}/{rel}",
            f"      target: {target}",
            "      read_only: true",
        ])
    if have_judge:
        lines.extend([
            "    # The library judge: the hunch child and its managed config. The config is",
            "    # writable (it is a state dir, as in r2), the child read-only.",
            "    - type: bind",
            f"      source: {judge_prefix}",
            f"      target: {JUDGE_MOUNT_TARGET}",
            "      read_only: true",
            "    - type: bind",
            f"      source: {judge_config}",
            f"      target: {JUDGE_CONFIG_MOUNT_TARGET}",
        ])
    if lessons:
        lines.extend([
            "    # The lessons tree the reasoning agent reads (JACK_LESSONS_DIR's default parent).",
            "    - type: bind",
            f"      source: {lessons}",
            f"      target: {LESSONS_MOUNT_TARGET}",
            "      read_only: true",
        ])
    lines.extend([
        f"n_attempts: {repeats_for(set_name)}",
        f"n_concurrent_trials: {CONCURRENT_TRIALS}",
        "",
    ])
    return "\n".join(lines)


def render_all(
    *,
    prefix: str,
    jobs_dir: str,
    bundle_sha256: str | None = None,
    judge_prefix: str | None = None,
    judge_config: str | None = None,
    lessons: str | None = None,
) -> dict[str, str]:
    """Every arm of every set, keyed by file name.

    The judge and lessons trees are passed down rather than defaulted: each arm must mount the
    SAME ones, or the pair would differ by its judge as well as by its treatment.
    """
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
                judge_prefix=judge_prefix,
                judge_config=judge_config,
                lessons=lessons,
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
    ap.add_argument(
        "--judge-prefix",
        default=None,
        help="the judge tree bound at /opt/jack-judge (r2 used judge-prefix-661-35A)",
    )
    ap.add_argument(
        "--judge-config",
        default=None,
        help="the managed judge config bound at /opt/jack-config (r2 used judge-config-661-35A)",
    )
    ap.add_argument(
        "--lessons",
        default=None,
        help="the lessons tree bound at /opt/jack-lessons (r2 used lessons-640)",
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

    # The judge and lessons trees are checked the same way the prefix is: a path that is not a
    # directory would render as a mount of nothing, and the library judge would fail open to HTTP.
    judge_prefix = judge_config = lessons = None
    if bool(args.judge_prefix) != bool(args.judge_config):
        raise SystemExit(
            "--judge-prefix and --judge-config go together: the library judge needs both the "
            "child and its managed config, or it degrades to a single-token mode silently "
            "(crates/jack-dynmem/src/judge.rs, the #224 trap)."
        )
    if args.judge_prefix:
        judge_prefix = Path(args.judge_prefix).expanduser()
        judge_config = Path(args.judge_config).expanduser()
        for label, path, rel in (
            ("--judge-prefix", judge_prefix, "bin/jack-hunch"),
            ("--judge-config", judge_config, "judge-managed.json"),
        ):
            if not path.is_dir():
                raise SystemExit(f"{label}: no directory at {path}")
            if not (path / rel).exists():
                raise SystemExit(f"{label}: {path} has no {rel}")
    if args.lessons:
        lessons = Path(args.lessons).expanduser()
        if not lessons.is_dir():
            raise SystemExit(f"--lessons: no directory at {lessons}")
    if not judge_prefix:
        print(
            "note: no --judge-prefix/--judge-config, so the library-judge keys are dropped and "
            "these arms will judge over HTTP. Pass both (and --lessons) to reproduce #698 r2.",
            file=sys.stderr,
        )

    out_dir = Path(args.out).expanduser()
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, text in render_all(
        prefix=str(prefix),
        jobs_dir=str(Path(args.jobs_dir).expanduser()),
        bundle_sha256=args.bundle_sha256,
        judge_prefix=str(judge_prefix) if judge_prefix else None,
        judge_config=str(judge_config) if judge_config else None,
        lessons=str(lessons) if lessons else None,
    ).items():
        (out_dir / name).write_text(text, encoding="utf-8")
        print(f"wrote {out_dir / name}")

    print()
    for set_name in arms.ARMS:
        print(
            f"set {set_name}: {len(task_names(tasks_file_for(set_name)))} tasks "
            f"x {repeats_for(set_name)} repeat(s)"
        )
    print(f"{CONCURRENT_TRIALS} concurrent")
    print("launch (one arm at a time; the supervisor launches, not this script):")
    for set_name, set_arms in arms.ARMS.items():
        for arm in set_arms:
            print(
                f"  ./harbor-venv/bin/harbor run --config {out_dir}/job-{set_name}-{arm}.yaml "
                f"--path tasks/terminal-bench-2 -y"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
