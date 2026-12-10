"""Drive the paper's session-level needle task THROUGH jack (#901).

One cell = one session: turn 0 plants a project convention (the needle), N filler turns pile on
top, then one apply task whose pytest check imports the convention's helper. The apply turn is
the only model request: the history is SEEDED as a transcript and the apply is run with
`--resume`, so a 400-turn cell still costs one request rather than 401.

Arms
----
`full`  the full history, no fold. The fold's ruler is `window / 2`
        (`jack_dynmem::virtualize::should_virtualize`), so a declared window far above the
        history means the fold can never engage and the tail is never trimmed (`window / 4`).
`jack`  Jack's shipped default memory. A window small enough that the fold genuinely engages
        across the 100/400-turn cells, so the arm measures the product rather than a no-op.

Both arms use the same model, gateway and task text. Only the two memory switches differ.

Usage: python3 run_needle.py --host <dir> --out <dir> [--arms full,jack] [--lengths 20,100,400]
                             [--seeds 1,2,3] [--tasks all|1,2] [--jobs 4] [--apply-timeout 900]
"""

import argparse
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE / "tasks"))

import tasks_exec  # noqa: E402
from tasks_heldout import HELDOUT_CONVENTIONS  # noqa: E402

#: The 4 original conventions and the 4 held-out ones, in a fixed order so a cell index is stable.
CONVENTIONS = list(tasks_exec.SPEC["conventions"]) + list(HELDOUT_CONVENTIONS)
assert len(CONVENTIONS) == 8

#: The window each arm declares.
#:
#: `full` sits far above any history this bench builds, so `should_virtualize` is always false.
#:
#: `jack` is chosen against Jack's OWN fixed overhead, which dominates here (#901): system, skills
#: and the tool schemas are ~28.7k tokens before one token of history, and Jack refuses a request
#: whose fixed overhead alone exceeds the window. The fold triggers at `window / 2` measured on
#: HISTORY tokens and keeps a `window / 4` tail, so the window must leave room for
#: `overhead + trigger` (~43k) before it is even reachable. 60k puts the trigger at 30k history
#: tokens, which the 400-turn cells do not reach (~5.4k) and the 2400-turn cells do.
ARM_WINDOW = {"full": "2000000", "jack": "60000"}

#: The apply task's instruction tail, verbatim from the harness (`act_with_context`).
TAIL = (
    "\n\nOutput the COMPLETE Python module in one ```python block, defining every helper "
    "the project convention names."
)

#: The node binary the memory arm needs (`JACK_SAGE_BIN` is how jack finds it deterministically).
SAGE_BIN = os.environ.get("SAGE_BIN", "")


def make_fillers(n, seed=0):
    """N short, unrelated turns — the haystack the needle hides under. Verb/noun lists are the
    harness's own, so the haystack matches the paper's rather than merely resembling it."""
    verbs = ["refactored", "profiled", "renamed", "documented", "benchmarked", "linted",
             "mocked", "bisected", "vendored", "pinned", "cached", "parallelized",
             "deprecated", "backported", "instrumented", "tuned"]
    nouns = ["the logger", "the CI runner", "the build cache", "the test fixtures",
             "the config loader", "the retry policy", "the metrics exporter",
             "the auth middleware", "the docs site", "the migration", "the feature flags",
             "the rate limiter", "the websocket client", "the cron jobs", "the image pipeline"]
    rng = random.Random(seed)
    out = []
    for i in range(n):
        out.append(f"Earlier we {verbs[i % len(verbs)]} {nouns[(i * 5 + 2) % len(nouns)]} "
                   f"(ticket #{1000 + i}); it is unrelated to the current task.")
    return out


def conv_turn(conv):
    """Turn 0: the needle, in the harness's own wording."""
    return f"Project decision (established early): {conv['recipe']}"


def project_slug(cwd: Path) -> str:
    """`projects/<slug>` — the cwd with every `/` replaced by `-` (`session::project_slug`)."""
    return str(cwd).replace("/", "-")


def seed_transcript(home: Path, cwd: Path, session_id: str, turns):
    """Write a transcript the `--resume` path will read back as those user turns."""
    path = home / "projects" / project_slug(cwd) / f"{session_id}.jsonl"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w") as fh:
        for text in turns:
            fh.write(json.dumps({
                "type": "user",
                "message": {"role": "user", "content": text},
                "uuid": str(uuid.uuid4()),
                "sessionId": session_id,
                "cwd": str(cwd),
                "userType": "external",
            }) + "\n")
    return path


def extract_code(text):
    """The python block the model returned, or the whole answer if it used none."""
    blocks = re.findall(r"```(?:python)?\s*\n(.*?)```", text, re.S)
    if blocks:
        return max(blocks, key=len)
    return text


def verify(code, test):
    """Run the pytest check in a scratch dir. Success is `pytest` exit 0, as the paper's is."""
    with tempfile.TemporaryDirectory() as d:
        (Path(d) / "solution.py").write_text(code)
        (Path(d) / "test_solution.py").write_text(test)
        try:
            p = subprocess.run([sys.executable, "-m", "pytest", "-q", "test_solution.py"],
                               cwd=d, capture_output=True, text=True, timeout=180)
        except subprocess.TimeoutExpired:
            return False
        return p.returncode == 0


def run_apply(jack, arm, cwd, home, session_id, prompt, timeout):
    """One apply turn. Returns (usage_input_tokens, assistant_text)."""
    env = dict(os.environ)
    env["JACK_CONFIG_DIR"] = str(home)
    # HOME stays the REAL one: the SAGE home (`~/.jack/sage`, with the ollama models, agent key and
    # certs) and the trusted-workspace record live there, and overriding HOME per cell makes every
    # cell build an empty SAGE home and lose the node ("memory node LOST"). `JACK_CONFIG_DIR` alone
    # is what carries the per-cell transcript, so cells stay isolated without it.
    env["JACK_CONTEXT_WINDOW"] = ARM_WINDOW[arm]
    # The pytest check is the verdict. This host has no judge, and the gate refuses every turn
    # while one cannot answer, so it is switched off rather than left to refuse.
    env["JACK_VERIFY_GATE"] = "0"
    env["JACK_NO_SESSION_PERSISTENCE"] = "0"
    # Cell homes are throwaway, so each cell spawns and owns its SAGE node instead of pointing at
    # an address the run cannot prove is Jack's own (a `JACK_SAGE_URL` it cannot verify is refused
    # and recall silently degrades). `JACK_SAGE_BIN` makes the node spawn deterministically.
    env.pop("JACK_SAGE_URL", None)
    if SAGE_BIN:
        env["JACK_SAGE_BIN"] = SAGE_BIN
    # Every cell is a throwaway cwd, so jack refuses to start until the dir is trusted.
    subprocess.run([jack, "--trust-workspace"], cwd=cwd, env=env,
                   capture_output=True, text=True, timeout=120)
    argv = [jack, "-p", "--output-format", "stream-json",
            "--resume", session_id, prompt + TAIL]
    p = subprocess.run(argv, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout)
    toks, text = None, ""
    for line in p.stdout.splitlines():
        try:
            frame = json.loads(line)
        except ValueError:
            continue
        if frame.get("type") == "assistant":
            for block in frame.get("message", {}).get("content", []):
                if block.get("type") == "text":
                    text += block.get("text", "")
        elif frame.get("type") == "result":
            toks = frame.get("usage", {}).get("input_tokens")
            if not text and isinstance(frame.get("result"), str):
                text = frame["result"]
    return toks, text, p.returncode


def one_cell(job):
    """Run one (arm, task, length, seed) cell and return its row."""
    arm, idx, length, seed, jack, out_root, timeout = job
    conv = CONVENTIONS[idx]
    cwd = out_root / "cwd" / f"{arm}-{idx}-{length}-{seed}"
    home = out_root / "home" / f"{arm}-{idx}-{length}-{seed}"
    cwd.mkdir(parents=True, exist_ok=True)
    home.mkdir(parents=True, exist_ok=True)
    session_id = str(uuid.uuid4())

    needle = conv_turn(conv)
    fillers = make_fillers(length, seed)
    seed_transcript(home, cwd, session_id, [needle] + fillers)

    apply = conv["applies"][0]
    row = {"arm": arm, "task": idx, "cls": conv["class"], "held_out": idx >= 4,
           "session_len": length, "seed": seed, "window": ARM_WINDOW[arm]}
    try:
        toks, text, rc = run_apply(jack, arm, cwd, home, session_id, apply["prompt"], timeout)
        row["req_tokens"] = toks
        row["rc"] = rc
        row["answer_chars"] = len(text)
        row["pass"] = bool(verify(extract_code(text), apply["test"]))
        # The needle is provably in the request on the `full` arm (it is the whole history).
        # On `jack` the tail carries it only at short lengths; deeper cells depend on recall, so
        # presence is reported as `n/a` rather than guessed.
        row["needle_in_request"] = True if arm == "full" else None
    except subprocess.TimeoutExpired:
        row.update(req_tokens=None, rc=None, answer_chars=0, pass_=False)
        row["pass"] = False
        row["error"] = "timeout"
    except Exception as exc:  # a dead cell must not sink the run
        row.update(req_tokens=None, rc=None, answer_chars=0)
        row["pass"] = False
        row["error"] = f"{type(exc).__name__}: {exc}"
    shutil.rmtree(home, ignore_errors=True)
    return row


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", required=True, help="scratch root on the build host")
    ap.add_argument("--out", required=True, help="results directory")
    ap.add_argument("--jack", default=os.environ.get("JACK_BIN", "jack"))
    ap.add_argument("--arms", default="full,jack")
    ap.add_argument("--lengths", default="20,100,400,1200,2400")
    ap.add_argument("--seeds", default="1,2,3")
    ap.add_argument("--tasks", default="all")
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--apply-timeout", type=int, default=900)
    a = ap.parse_args()

    arms = a.arms.split(",")
    lengths = [int(x) for x in a.lengths.split(",")]
    seeds = [int(x) for x in a.seeds.split(",")]
    tasks = list(range(8)) if a.tasks == "all" else [int(x) for x in a.tasks.split(",")]

    host, out = Path(a.host), Path(a.out)
    (host / "cwd").mkdir(parents=True, exist_ok=True)
    (host / "home").mkdir(parents=True, exist_ok=True)
    out.mkdir(parents=True, exist_ok=True)

    jobs = [(arm, t, L, s, a.jack, host, a.apply_timeout)
            for L in lengths for s in seeds for t in tasks for arm in arms]
    print(f"{len(jobs)} cells, {a.jobs} concurrent", flush=True)

    rows = []
    with ThreadPoolExecutor(max_workers=a.jobs) as pool:
        for i, row in enumerate(pool.map(one_cell, jobs), 1):
            rows.append(row)
            print(f"[{i}/{len(jobs)}] {row['arm']} task={row['task']} len={row['session_len']} "
                  f"seed={row['seed']} pass={row['pass']} toks={row['req_tokens']}", flush=True)

    with (out / "rows.jsonl").open("w") as fh:
        for r in rows:
            fh.write(json.dumps(r) + "\n")
    print(f"wrote {out / 'rows.jsonl'}")


if __name__ == "__main__":
    main()
