#!/usr/bin/env python3
"""Harbor smoke gate for the #711 / #640 bench queues (#728).

`smoke.py` proves the switches reach a process it starts itself, in a scratch workspace, with a
prompt written to provoke the triggers. This script proves the same thing one layer down: that the
arm keys reach jack **inside a harbor container**, mounted from the installed bundle prefix, and
that the counters still arrive on the trial's terminal `result` frame.

That is a different question, and #728 exists because nothing answered it. A yaml can be
well-formed and a prefix can be installed and the keys can still never reach the process in the
container -- the adapter forwards only names it knows about, and a mount that replaces the bundle
tree silently removes the node and the judge. So this runs a real (small) harbor job per arm and
reads the frames harbor actually wrote:

  * 2 trials per arm, on the task(s) you name;
  * the counters come off `<jobs_dir>/<job_name>/<task>__<id>/agent/jack.txt`, the stream the
    adapter tees into the trial, not from any file this script invents;
  * it applies `smoke._judge`, the SAME rule the activation gate uses -- so a reading this script
    calls ACTIVE is one `smoke.py` would also call ACTIVE. One rule, two harnesses, no drift.

Exit: 0 ACTIVE (every ON arm fired, no OFF arm moved); 3 INCONCLUSIVE (named reasons); 2 usage /
setup. Never 0 without a frame that carried a non-zero action on an ON arm.

Run it on the bench host, where harbor and the installed prefix live:

    python3 harbor_smoke.py --set 711 \
        --prefix ~/jack592/prefix-<sha256> \
        --jobs-dir ~/jack592/tb/smoke-jobs \
        --task build-cython-ext
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import arms  # noqa: E402
import render_jobs  # noqa: E402
import smoke  # noqa: E402

#: The trial's teed agent stream, relative to the trial directory. The adapter writes it inside the
#: container at `/logs/agent/jack.txt` and harbor copies the log tree back, so it lands here.
FRAME_NAME = Path("agent") / "jack.txt"

#: The dataset path the rendered yamls name, relative to the harbor root. Same constant the
#: renderer writes, read from there rather than repeated, so the two cannot disagree.
DATASET_REL = "tasks/terminal-bench-2"

#: The one task a smoke run uses when the operator names none.
#:
#: The rendered yaml lists every task in the hold-out, so `harbor run --config` with no filter
#: would run ALL of them in BOTH arms -- hours of container time to answer a question that two
#: trials of one task settle. It is small and fails fast, so a broken launch is visible in minutes
#: rather than after the queue has been spent. `--task` overrides it; naming none is never "run
#: everything".
SMOKE_TASK = "build-cython-ext"


def resolve_harbor(harbor: str, harbor_root: Path) -> Path:
    """Resolve ``--harbor`` against ``--harbor-root``, never against this process's cwd.

    The default is ``./harbor-venv/bin/harbor`` -- a path relative to the HARBOR ROOT, because
    that is where the operator's harbor venv lives. Resolving it against the caller's cwd made the
    script work only when it happened to be started from the harbor root, and the manual fixes
    were exactly that: run from anywhere else and ``--harbor`` pointed at nothing. An absolute
    path is taken as given.
    """
    p = Path(harbor).expanduser()
    if p.is_absolute():
        return p
    return (harbor_root / p).resolve()


def launch_env(harbor_root: Path, api_key: str) -> dict[str, str]:
    """The environment harbor itself must be launched with.

    Two entries are load-bearing and neither can come from the yaml:

    * ``PYTHONPATH`` -- harbor resolves the agent's ``import_path: "jack_agent:JackAgent"`` in its
      own interpreter, and the adapter is a plain file on the harbor root. Without the root on the
      path the job dies ``ModuleNotFoundError`` before any container exists, which reads like a
      broken adapter rather than a missing path entry.
    * ``JACK_API_KEY`` -- the yaml names ``model_api_key_name: JACK_API_KEY``, so harbor forwards
      that name to the model call. Unset, every trial 401s. The #698 launcher exported it for each
      arm's own harbor process; this script has to do the same.
    """
    env = dict(os.environ)
    existing = env.get("PYTHONPATH")
    parts = [str(harbor_root)] + ([existing] if existing else [])
    env["PYTHONPATH"] = os.pathsep.join(parts)
    env["JACK_API_KEY"] = api_key
    return env


def trial_dirs(jobs_dir: Path, job_name: str, tasks: list[str] | None) -> list[Path]:
    """Every trial directory harbor wrote for this arm, optionally restricted to some tasks.

    Harbor names a trial ``<task>__<attempt-id>``. The task name is matched up to the ``__``
    separator, never by prefix, so a task called ``regex-log`` cannot collect ``regex-log-2``'s
    trials. Restricting by task keeps a smoke run to the tasks the operator named.
    """
    root = jobs_dir / job_name
    if not root.is_dir():
        return []
    out: list[Path] = []
    for d in sorted(root.iterdir()):
        if not d.is_dir() or "__" not in d.name:
            continue
        if tasks is not None and d.name.split("__", 1)[0] not in tasks:
            continue
        out.append(d)
    return out


def frame_of(trial: Path) -> dict | None:
    """The terminal `result` frame from a trial's teed stream, or None if it never got there.

    The LAST `result` line wins: a stream that emitted one and then an error still has the account
    of the run that matters. A trial with no such line is an ABSENT reading, which the judge
    reports as unmeasured -- never as a zero.
    """
    stream = trial / FRAME_NAME
    if not stream.is_file():
        return None
    frame = None
    for line in stream.read_text(errors="replace").splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if obj.get("type") == "result":
            frame = obj
    return frame


def read_arm(
    jobs_dir: Path, set_name: str, arm: str, tasks: list[str] | None
) -> list[dict[str, int] | None]:
    """This arm's readings, one per trial, in the shape `smoke._judge` expects.

    Uses `smoke._trial_counters` rather than re-deriving the distinction it encodes: for #640 an
    OFF trial is EXPECTED to carry no `reasoning_directives` key (zero action, not a missing
    reading), and only a missing frame is unmeasured. Reading it anywhere else would let this
    harness and the activation gate disagree about the same bytes.
    """
    job_name = f"bench-{set_name}-{arm}"
    return [smoke._trial_counters(set_name, {"frame": frame_of(d)}) for d in trial_dirs(
        jobs_dir, job_name, tasks)]


def run_arm(
    *,
    harbor: Path,
    harbor_root: Path,
    out_dir: Path,
    launch: dict[str, str],
    set_name: str,
    arm: str,
    tasks: list[str] | None,
    timeout: int,
) -> None:
    """Run one arm through harbor. Streams harbor's own output; raises on a non-zero exit.

    ``launch`` is the environment harbor is started with (see `launch_env`): the yaml carries the
    in-container env, but PYTHONPATH and the model API key only exist in harbor's own process.
    """
    cfg = out_dir / f"job-{set_name}-{arm}.yaml"
    argv = [
        str(harbor), "run",
        "--config", str(cfg),
        "--path", DATASET_REL,
        "-y",
    ]
    if tasks:
        for task in tasks:
            argv.extend(["--include-task-name", task])
    print(f"\n$ (cd {harbor_root} && {' '.join(argv)})", flush=True)
    proc = subprocess.run(argv, cwd=harbor_root, timeout=timeout, check=False, env=launch)
    if proc.returncode != 0:
        raise SystemExit(
            f"harbor run for {set_name}/{arm} exited {proc.returncode}. Nothing below it is a "
            f"reading of the switch; fix the launch first."
        )


def render(
    *,
    prefix: Path,
    jobs_dir: Path,
    out_dir: Path,
    judge_prefix: Path | None = None,
    judge_config: Path | None = None,
    lessons: Path | None = None,
) -> None:
    """Render the yamls for this prefix, with the same renderer the real queue uses.

    The judge and lessons trees are threaded through rather than omitted. Without them the
    renderer drops `JACK_JUDGE_MODE`/`_CHILD`/`_MANAGED_CONFIG` (library mode is fail-open) and the
    smoke would exercise a container judging over HTTP -- a different system from the one #698
    scored, which is the whole thing this script exists to rule out.
    """
    script = Path(__file__).resolve().parent / "render_jobs.py"
    argv = [sys.executable, str(script), "--prefix", str(prefix),
            "--jobs-dir", str(jobs_dir), "--out", str(out_dir)]
    if judge_prefix and judge_config:
        argv += ["--judge-prefix", str(judge_prefix), "--judge-config", str(judge_config)]
    if lessons:
        argv += ["--lessons", str(lessons)]
    proc = subprocess.run(argv, check=False, capture_output=True, text=True)
    if proc.returncode != 0:
        raise SystemExit(f"render_jobs.py failed:\n{proc.stdout}\n{proc.stderr}")


def _selftest() -> int:
    """Prove the reader and the judge with no harbor, no prefix and no model.

    Fabricates harbor's trial layout exactly as the adapter leaves it, so this asserts the same
    path the real run reads -- a self-test that built its own shape would prove nothing about
    production.
    """
    failures: list[str] = []

    def eq(label: str, got, want) -> None:
        if got == want:
            print(f"ok   {label}")
        else:
            failures.append(f"{label}: got {got!r}, want {want!r}")

    def lay(root: Path, job: str, task: str, attempt: int, frame: dict | None) -> None:
        d = root / job / f"{task}__{attempt}"
        (d / "agent").mkdir(parents=True, exist_ok=True)
        if frame is not None:
            (d / "agent" / "jack.txt").write_text(json.dumps(frame) + "\n", encoding="utf-8")

    with tempfile.TemporaryDirectory() as td:
        root = Path(td)

        # 711: an ON arm that steered, an OFF arm that did not.
        lay(root, "bench-711-on", "alpha", 1,
            {"type": "result", "companion_steer": {"steers": 2, "interrupts": 0}})
        lay(root, "bench-711-on", "alpha", 2,
            {"type": "result", "companion_steer": {"steers": 1, "interrupts": 0}})
        lay(root, "bench-711-off", "alpha", 1,
            {"type": "result", "companion_steer": {"steers": 0, "interrupts": 0}})

        eq("711/on: two trials collected",
           len(trial_dirs(root, "bench-711-on", None)), 2)
        eq("711/on: steers summed off the frames",
           sum(r["steers"] for r in read_arm(root, "711", "on", None) if r), 3)
        eq("the judge calls it ACTIVE",
           smoke._judge("711", ["off", "on"],
                        {"off": read_arm(root, "711", "off", None),
                         "on": read_arm(root, "711", "on", None)}), 0)

        # The rejection direction: the SAME `on` arm, with readings that never fired, must NOT
        # pass. The judge resolves arm names against arms.ARMS, so the inert case is fed under a
        # real arm name -- inventing a name only tests the judge's KeyError.
        inert = [{"steers": 0, "interrupts": 0}]
        eq("an inert ON arm is rejected",
           smoke._judge("711", ["off", "on"],
                        {"off": read_arm(root, "711", "off", None), "on": inert}), 3)

        # A trial with no frame at all is UNMEASURED, not zero.
        lay(root, "bench-711-on", "beta", 1, None)
        eq("no frame reads as an absent reading",
           read_arm(root, "711", "on", ["beta"]), [None])

        # 640: armed carries the field, off genuinely omits it, and the two must not collapse.
        lay(root, "bench-640-on", "alpha", 1, {
            "type": "result", "reasoning_directives": {
                "asked": 4, "applied": 2, "not_relevant": 1, "malformed": 1, "mapped": 0}})
        lay(root, "bench-640-off", "alpha", 1, {"type": "result", "companion_steer": {}})
        eq("640/on: applied read from the frame field",
           read_arm(root, "640", "on", None)[0]["directives_applied"], 2)
        eq("640/off: an absent field is zero action, not unmeasured",
           read_arm(root, "640", "off", None), [{}])

        # Task restriction is by name up to `__`, never by prefix.
        lay(root, "bench-711-on", "alpha-2", 1,
            {"type": "result", "companion_steer": {"steers": 9}})
        eq("`alpha` does not collect `alpha-2`",
           len(trial_dirs(root, "bench-711-on", ["alpha"])), 2)

        # --- the three launch-path fixes -----------------------------------
        # 1. `--harbor` resolves against --harbor-root, not the caller's cwd.
        hroot = root / "harbor-root"
        hroot.mkdir()
        eq("a relative --harbor resolves against the harbor root",
           resolve_harbor("./harbor-venv/bin/harbor", hroot),
           hroot / "harbor-venv" / "bin" / "harbor")
        abs_harbor = root / "elsewhere" / "harbor"
        eq("an absolute --harbor is taken as given",
           resolve_harbor(str(abs_harbor), hroot), abs_harbor)

        # 2. harbor's own process needs the root on PYTHONPATH or 'jack_agent' does not import.
        env = launch_env(hroot, "sk-test")
        eq("PYTHONPATH leads with the harbor root",
           env["PYTHONPATH"].split(os.pathsep)[0], str(hroot))
        eq("JACK_API_KEY is exported for harbor", env["JACK_API_KEY"], "sk-test")

        # An existing PYTHONPATH is APPENDED, not dropped. Asserted against a planted value
        # rather than the ambient one: an assertion that reads `or True` proves nothing.
        saved = os.environ.get("PYTHONPATH")
        os.environ["PYTHONPATH"] = "/preexisting/dir"
        try:
            planted = launch_env(hroot, "sk-test")
        finally:
            if saved is None:
                os.environ.pop("PYTHONPATH", None)
            else:
                os.environ["PYTHONPATH"] = saved
        eq("an existing PYTHONPATH entry is appended, not dropped",
           planted["PYTHONPATH"].split(os.pathsep), [str(hroot), "/preexisting/dir"])

        # 3. Naming no --task must not mean "every task in the rendered yaml".
        eq("the default smoke task is one small task", SMOKE_TASK, "build-cython-ext")
        eq("SMOKE_TASK is a real task in the hold-out",
           SMOKE_TASK in render_jobs.task_names(), True)

    print()
    if failures:
        for f in failures:
            print(f"FAIL {f}", file=sys.stderr)
        return 1
    print("all harbor-smoke selftests passed")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--set", dest="set_name", choices=sorted(arms.ARMS))
    ap.add_argument("--prefix", help="the installed bundle prefix render_jobs.py mounts")
    ap.add_argument("--judge-prefix", default=None,
                    help="the judge tree bound at /opt/jack-judge (r2: judge-prefix-661-35A)")
    ap.add_argument("--judge-config", default=None,
                    help="the managed judge config bound at /opt/jack-config")
    ap.add_argument("--lessons", default=None,
                    help="the lessons tree bound at /opt/jack-lessons (r2: lessons-640)")
    ap.add_argument("--jobs-dir", help="where harbor writes the trials")
    ap.add_argument("--task", action="append", default=None,
                    help=f"restrict the smoke to this task (repeatable; default: {SMOKE_TASK!r} "
                         f"alone, NOT every task in the rendered yaml)")
    ap.add_argument("--api-key", default=os.environ.get("JACK_API_KEY", ""),
                    help="model API key, exported as JACK_API_KEY for harbor "
                         "(default: $JACK_API_KEY)")
    ap.add_argument("--harbor", default="./harbor-venv/bin/harbor",
                    help="harbor executable (default: ./harbor-venv/bin/harbor)")
    ap.add_argument("--harbor-root", default=".",
                    help="dir harbor runs in, the one holding tasks/terminal-bench-2")
    ap.add_argument("--timeout", type=int, default=3600, help="per-arm bound, seconds")
    ap.add_argument("--keep", action="store_true", help="keep the rendered yamls")
    ap.add_argument("--self-test", action="store_true",
                    help="prove the reader and the judge; needs no harbor, prefix or model")
    args = ap.parse_args()

    if args.self_test:
        return _selftest()

    for name in ("set_name", "prefix", "jobs_dir"):
        if not getattr(args, name):
            ap.error(f"--{name.replace('_', '-')} is required unless --self-test")

    # A wire set's witness is the REQUEST BODY, recorded by a loopback server this process starts.
    # Inside harbor that server is not reachable from the container and the bodies are never
    # written, so `read_arm` would hand `_judge_wire` frame counters and the judge would read "no
    # request reached the gateway" on a perfectly armed arm. Refuse by name rather than produce
    # that reading: this harness's claim is "the ARM KEYS reach jack inside the container", and for
    # these two sets the keys are not what needs checking.
    if arms.EVIDENCE.get(args.set_name) == "wire":
        raise SystemExit(
            f"--set {args.set_name}: this set is judged from the request bodies "
            f"(`arms.EVIDENCE == 'wire'`), which needs a loopback scripted gateway that a harbor "
            f"container cannot reach. Run `smoke.py --set {args.set_name} --jack <binary>` on the "
            f"host instead; this harness has nothing to say about it."
        )

    prefix = Path(args.prefix).expanduser()
    missing = [r for r in ("bin/jack", "bin/sage-gui") if not (prefix / r).exists()]
    if not prefix.is_dir() or missing:
        raise SystemExit(
            f"--prefix: {prefix} is not an installed bundle"
            f"{' (missing ' + ', '.join(missing) + ')' if missing else ''}. Run "
            f"install_bench_prefix.sh first -- a binary-only mount is what #728 exists to stop."
        )
    # `--harbor` resolves against the harbor root, not this process's cwd: the default is
    # `./harbor-venv/bin/harbor`, which is meaningful only relative to the root.
    harbor_root = Path(args.harbor_root).expanduser().resolve()
    if not (harbor_root / DATASET_REL).is_dir():
        raise SystemExit(f"--harbor-root: no {DATASET_REL} under {harbor_root}")
    harbor = resolve_harbor(args.harbor, harbor_root)
    if not harbor.is_file() or not os.access(harbor, os.X_OK):
        raise SystemExit(f"--harbor: no executable at {harbor} (resolved against {harbor_root})")

    if not args.api_key:
        raise SystemExit(
            "--api-key: no key given and $JACK_API_KEY is unset. The yaml names "
            "model_api_key_name: JACK_API_KEY, so every trial 401s without it. Pass --api-key or "
            "export JACK_API_KEY (the #698 launcher exported it for each arm's own harbor)."
        )
    launch = launch_env(harbor_root, args.api_key)

    # No `--task` does NOT mean "every task in the yaml" -- it means the one small smoke task.
    tasks = args.task or [SMOKE_TASK]

    if bool(args.judge_prefix) != bool(args.judge_config):
        raise SystemExit(
            "--judge-prefix and --judge-config go together (the library judge needs the child "
            "and its managed config, or it degrades to a single-token mode silently)."
        )
    judge_prefix = Path(args.judge_prefix).expanduser() if args.judge_prefix else None
    judge_config = Path(args.judge_config).expanduser() if args.judge_config else None
    lessons = Path(args.lessons).expanduser() if args.lessons else None
    if judge_prefix and not (judge_prefix / "bin" / "jack-hunch").exists():
        raise SystemExit(f"--judge-prefix: no bin/jack-hunch under {judge_prefix}")
    if judge_config and not (judge_config / "judge-managed.json").exists():
        raise SystemExit(f"--judge-config: no judge-managed.json under {judge_config}")
    if not judge_prefix:
        print("note: no --judge-prefix/--judge-config; the library-judge keys are dropped and "
              "this smoke judges over HTTP, unlike #698 r2.", file=sys.stderr)

    jobs_dir = Path(args.jobs_dir).expanduser().resolve()
    jobs_dir.mkdir(parents=True, exist_ok=True)

    out_dir = Path(tempfile.mkdtemp(prefix="jack-harbor-smoke-"))
    try:
        render(prefix=prefix, jobs_dir=jobs_dir, out_dir=out_dir,
               judge_prefix=judge_prefix, judge_config=judge_config, lessons=lessons)

        arm_names = list(arms.ARMS[args.set_name])
        print(f"#728 harbor smoke -- set {args.set_name}")
        print(f"prefix:  {prefix}")
        print(f"harbor:  {harbor} (root {harbor_root})")
        print(f"jobs:    {jobs_dir}")
        print(f"tasks:   {', '.join(tasks)}")
        print(f"arms:    {', '.join(arm_names)}")

        # Stale trials from an earlier invocation would be scored as this one's. The arm's job dir
        # is replaced by harbor on a fresh run, but a failed run can leave the old one, so say so
        # rather than average two runs together.
        for arm in arm_names:
            d = jobs_dir / f"bench-{args.set_name}-{arm}"
            if d.is_dir() and any(d.iterdir()):
                print(f"note: {d} already holds trials; harbor will add to them. "
                      f"Remove it first for a clean reading.", file=sys.stderr)

        for arm in arm_names:
            run_arm(harbor=harbor, harbor_root=harbor_root, out_dir=out_dir, launch=launch,
                    set_name=args.set_name, arm=arm, tasks=tasks, timeout=args.timeout)

        readings = {arm: read_arm(jobs_dir, args.set_name, arm, tasks) for arm in arm_names}
        rc = smoke._judge(args.set_name, arm_names, readings)
        if rc == 0:
            print("  This says the arm keys reached jack inside the container. "
                  "It is NOT an A/B result.")
        return rc
    finally:
        if not args.keep:
            import shutil
            shutil.rmtree(out_dir, ignore_errors=True)
        else:
            print(f"rendered yamls kept in {out_dir}")


if __name__ == "__main__":
    raise SystemExit(main())
