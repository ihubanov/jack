#!/usr/bin/env python3
"""CI watcher that wakes on a BLOCKING JOB, not on the pipeline badge (#477).

The old watch polled `/projects/13/pipelines/<id>` and reported `status`. A pipeline's status only
terminalises when its whole DAG settles, so a blocking job can go red early and the badge keeps
saying `running` for another 10-20 minutes. Measured 2026-11-04 (project 13, captured in
ops/ci-watch-fixtures/):

    pipeline  job    name          allow_failure  job failed (Z)   pipeline terminal (Z)  blind
    8501      164366 feature-tui   false          12:53:59.659     13:10:14.267  failed  16m14s
    8506      164575 fmt-clippy    false          13:21:55.114     13:37:07.030  failed  15m12s

    pipeline 8506 was still `running` when 164575 fmt-clippy had already failed, and pipeline 8501
    was still `running` for 16 minutes after 164366 feature-tui had failed. The red was invisible.

This tool reads the pipeline's JOB INVENTORY and reports a failed job whose `allow_failure` is
false on the very next poll, whatever the pipeline status says. It keeps the old behaviour (a
TERMINAL line when the pipeline settles) so nothing the previous watch gave us is lost.

    python3 ops/ci-watch.py --pipeline 8501             # poll until terminal (default 30s)
    python3 ops/ci-watch.py --pipeline 8501 --once      # one poll, then exit
    python3 ops/ci-watch.py --pipeline 8501 --interval 60
    python3 ops/ci-watch.py --self-test                 # fully offline: recorded fixtures only
    python3 ops/ci-watch.py --record --pipeline 8501 --slug p8501-feature-tui

## What it emits

    EARLY-RED  <job name> <job id>  — failed (allow_failure=false, stage=..., finished=...);
               PIPELINE STILL RUNNING (status=running) — the badge will not say failed yet
    ADVISORY-FAIL <job name> <job id> — failed with allow_failure=true; NOT a blocking red
    TERMINAL <status> — pipeline <id> reached a terminal status
    POLL pipeline <id> status=<status> <n> job(s), <m> blocking red(s) at <iso>
    FETCH-FAIL (<n> consecutive) — <cause>
    NO STATE OBSERVED — <n> consecutive fetch failures; the pipeline's colour is UNKNOWN

`EARLY-RED` carries BOTH the job name and the job id, because a human acting on it needs both: the
name says what broke, the id is the one thing that resolves to the job's trace.

An `allow_failure: true` failure is never an early red: it cannot block the pipeline, so waking
someone for it would train them to ignore the watcher. It is reported once, clearly labelled
advisory. `skipped` / `manual` / `created` / `running` / `success` never trigger anything.

## Exit codes

    0  a terminal pipeline status that is not `failed` was observed (success/canceled/manual/skipped)
    1  the pipeline reached `failed`
    2  configuration error — no usable API base (refused, never guessed)
    3  an EARLY-RED was observed while the pipeline was still running (--once, or the loop ended)
    4  NO STATE OBSERVED — N consecutive fetch failures; the answer is unknown, not green

A failed fetch is LOUD and never reported as "unchanged": an empty or garbled body is a failure,
not "nothing is red". The repo treats a vacuous pass as the cardinal sin, and a watcher that goes
quiet on a broken fetch is a watcher that certifies a colour it never read.

## Credentials

The API base is `GITLAB_API`, then `CI_API_V4_URL`. If neither is set, or either still carries the
`example.com` placeholder (#106 redaction), the tool REFUSES at startup rather than guessing — see
`require_api()` in ops/jack_ops.py. The token is never placed on a command line: it is written to a
mode-600 curl `-K` config (chmod 0600) that is removed at process exit, the same shape as
`ops/jack_ops.py:curl_cfg` and the plugin's scheduled task.

## Declared limits

* It cannot see a job before GitLab CREATES it. A gate filtered out by `rules: changes`, or a job
  in a stage that has not been reached, is absent from the inventory and invisible here. A blue
  pipeline whose gate never ran is `ops/gate-verdict.py`'s question, not this one's.
* It reads the pipeline's job inventory, so it reports reds in the pipeline you name. It does not
  search other pipelines for the same commit.
* `--self-test` runs on recorded fixtures, so it cannot assert anything about the live server; the
  fixture captures are the evidence, and the README beside them names the endpoint and the date.
"""

import argparse
import atexit
import json
import os
import sys
import tempfile
import time
from collections import namedtuple
from pathlib import Path

PROJECT_DEFAULT = os.environ.get("CI_PROJECT_ID", "13")
FIXTURES = Path(__file__).resolve().parent / "ci-watch-fixtures"

TERMINAL = ("success", "failed", "canceled", "skipped", "manual")

# (kind, job_id, line) — `line` is what the operator reads and what the self-test asserts on.
Event = namedtuple("Event", "kind job_id line")

JOB_KEYS = ("id", "name", "status", "stage", "allow_failure", "created_at", "started_at",
            "finished_at")
PIPELINE_KEYS = ("id", "ref", "sha", "created_at", "source")


class FetchFailure(RuntimeError):
    """A read that produced no usable state. NEVER silently coerced to 'nothing to report'."""


# --------------------------------------------------------------------------------------------------
# The decision — pure, so it is testable offline
# --------------------------------------------------------------------------------------------------

def early_reds(pipeline_status, jobs, already_reported=None):
    """-> [Event]. THE FIX: a blocking job's failure is reported regardless of pipeline status.

    `already_reported` is a set the caller keeps across polls; job ids (and the marker "TERMINAL")
    are added to it so the same event is reported once. Passing None means "report everything".

    Raises ValueError on a malformed inventory: an unreadable / empty job list must never be read
    as "no reds" (see FETCH-FAIL, which is what a bad read becomes at the fetch layer).
    """
    if pipeline_status not in TERMINAL + ("created", "pending", "running", "preparing", "waiting_for_resource", "manual"):
        raise ValueError("unknown pipeline status %r — refusing to guess its meaning" % (pipeline_status,))
    if not isinstance(jobs, list) or not jobs:
        raise ValueError("empty or non-list job inventory (%r) — that is a failed read, not a "
                         "clean pipeline" % (type(jobs).__name__,))
    for job in jobs:
        if not isinstance(job, dict) or "id" not in job or "status" not in job:
            raise ValueError("malformed job entry %r — expected an object with id/name/status"
                             % (job,))

    reported = set() if already_reported is None else already_reported
    still_running = pipeline_status not in TERMINAL
    where = ("PIPELINE STILL RUNNING (status=%s) — the badge will not say failed until it "
             "terminalises" % pipeline_status) if still_running else \
            ("pipeline status=%s (terminal)" % pipeline_status)

    events = []
    reds, advisories = [], []
    for job in jobs:
        if job.get("status") != "failed":
            continue                       # skipped/manual/created/running/success never trigger
        key = job["id"]
        if key in reported:
            continue
        if job.get("allow_failure"):
            advisories.append(job)         # never an early red: it cannot block the pipeline
        else:
            reds.append(job)

    # Reds before advisories: the operator acts on the red first.
    for job in reds:
        line = ("EARLY-RED  %s %s — failed (allow_failure=false, stage=%s, finished=%s); %s"
                % (job.get("name"), job["id"], job.get("stage") or "?",
                   job.get("finished_at") or "?", where))
        reported.add(job["id"])
        events.append(Event("EARLY-RED", job["id"], line))
    for job in advisories:
        line = ("ADVISORY-FAIL %s %s — failed with allow_failure=true; NOT a blocking red "
                "(advisory only, %s)" % (job.get("name"), job["id"], where))
        reported.add(job["id"])
        events.append(Event("ADVISORY-FAIL", job["id"], line))

    if not still_running and "TERMINAL" not in reported:
        reported.add("TERMINAL")
        note = (" (%d blocking red(s) reported)" % len(reds)) if (pipeline_status == "failed"
                                                                and reds) else ""
        events.append(Event("TERMINAL", None,
                            "TERMINAL %s — pipeline reached a terminal status%s"
                            % (pipeline_status, note)))
    return events


# --------------------------------------------------------------------------------------------------
# API access — token in a mode-600 -K config, never on a command line
# --------------------------------------------------------------------------------------------------

_API_CFG = None


def _discard(path):
    try:
        os.unlink(path)
    except OSError:
        pass


def require_api(environ=None):
    """The API base, or a loud refusal. Never guesses, never falls back to a placeholder."""
    env = os.environ if environ is None else environ
    for var in ("GITLAB_API", "CI_API_V4_URL"):
        value = (env.get(var) or "").strip().rstrip("/")
        if not value:
            continue
        if "example.com" in value:
            raise SystemExit(
                "ci-watch: REFUSING to use %s=%r — that is the #106 redaction placeholder, and every "
                "call against it fails. Export GITLAB_API=<https://host/api/v4>." % (var, value))
        return value
    raise SystemExit(
        "ci-watch: REFUSING to guess an API base — neither GITLAB_API nor CI_API_V4_URL is set. "
        "Every request would fail, and a watcher that cannot read must say so, not report green. "
        "Export GITLAB_API=<https://host/api/v4>.")


def credential(environ=None):
    """(header, token). An explicit GITLAB_TOKEN wins over CI_JOB_TOKEN (same as gate-verdict)."""
    env = os.environ if environ is None else environ
    if env.get("GITLAB_TOKEN"):
        return "PRIVATE-TOKEN", env["GITLAB_TOKEN"]
    if env.get("CI_JOB_TOKEN"):
        return "JOB-TOKEN", env["CI_JOB_TOKEN"]
    return None, None


def curl_cfg(environ=None):
    """Mode-600 curl -K config carrying the token header; removed at process exit."""
    global _API_CFG
    header, tok = credential(environ)
    if not tok:
        raise SystemExit("ci-watch: no credential — set GITLAB_TOKEN (read_api) or CI_JOB_TOKEN.")
    fd, path = tempfile.mkstemp(prefix="jack-ci-watch-", suffix=".cfg")
    try:
        os.fchmod(fd, 0o600)
        os.write(fd, ('header = "%s: %s"\n' % (header, tok)).encode())
    finally:
        os.close(fd)
    atexit.register(_discard, path)
    _API_CFG = path
    return path


_FETCH = None   # installed by --self-test: path -> parsed JSON. None means "go to the network".


def api_get(path):
    """GET one API path via curl (-K config for the token) and parse it. Raises FetchFailure."""
    if _FETCH is not None:
        return _FETCH(path)
    import subprocess
    url = require_api() + path
    try:
        out = subprocess.run(["curl", "-sk", "-m", "60", "-K", curl_cfg(), url],
                             capture_output=True, text=True, timeout=90)
    except OSError as exc:
        raise FetchFailure("cannot run curl: %s" % exc)
    if out.returncode != 0:
        raise FetchFailure("curl exit %d for %s: %s" % (
            out.returncode, path, (out.stderr or out.stdout).strip()[:300] or "no output"))
    try:
        return json.loads(out.stdout)
    except json.JSONDecodeError as exc:
        raise FetchFailure("non-JSON body for %s (%s): %r"
                           % (path, exc, (out.stdout or "")[:200]))


def fetch_pipeline(project, pipeline_id):
    data = api_get("/projects/%s/pipelines/%s" % (project, pipeline_id))
    if not isinstance(data, dict) or "status" not in data:
        raise FetchFailure("pipeline %s: expected an object with a status, got %r"
                           % (pipeline_id, str(data)[:200]))
    return data


def fetch_jobs(project, pipeline_id):
    """The inventory. An empty list is a FAILURE: a pipeline under watch always has jobs."""
    data = api_get("/projects/%s/pipelines/%s/jobs?per_page=100" % (project, pipeline_id))
    if not isinstance(data, list):
        raise FetchFailure("jobs for pipeline %s: expected a JSON list, got %r"
                           % (pipeline_id, str(data)[:200]))
    if not data:
        raise FetchFailure("jobs for pipeline %s: EMPTY inventory — a read produced nothing, which "
                           "is not the same as 'nothing is red'" % pipeline_id)
    return data


# --------------------------------------------------------------------------------------------------
# The poll loop
# --------------------------------------------------------------------------------------------------

def report(events, pipeline_id, pipeline_status, n_jobs, reds):
    for event in events:
        print(event.line)
    print("POLL pipeline %s status=%s %d job(s), %d blocking red(s) at %s"
          % (pipeline_id, pipeline_status, n_jobs, reds,
             time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())))
    sys.stdout.flush()


def watch(pipeline_id, project, interval, once, max_failures):
    reported = set()
    failures = 0
    while True:
        try:
            pipeline = fetch_pipeline(project, pipeline_id)
            jobs = fetch_jobs(project, pipeline_id)
            status = pipeline["status"]
            events = early_reds(status, jobs, reported)
        except (FetchFailure, ValueError) as exc:
            failures += 1
            print("FETCH-FAIL (%d consecutive) — %s" % (failures, exc))
            sys.stdout.flush()
            if failures >= max_failures:
                print("NO STATE OBSERVED — %d consecutive fetch failure(s) for pipeline %s; its "
                      "colour is UNKNOWN" % (failures, pipeline_id))
                return 4
            if once:
                print("NO STATE OBSERVED — --once and the single poll failed; pipeline %s colour is "
                      "UNKNOWN" % pipeline_id)
                return 4
            time.sleep(interval)
            continue

        failures = 0
        reds = sum(1 for e in events if e.kind == "EARLY-RED")
        report(events, pipeline_id, status, len(jobs), reds)
        if status in TERMINAL:
            return 1 if status == "failed" else 0
        if once:
            return 3 if reds or any(e.kind == "EARLY-RED" for e in events) else 0
        time.sleep(interval)


# --------------------------------------------------------------------------------------------------
# Recording fixtures (so acceptance does not rot with the live board)
# --------------------------------------------------------------------------------------------------

def record(args):
    """Write a fixture with the REDUCED job shape only — no URL, host, runner, user, web_url."""
    pipeline = fetch_pipeline(args.project, args.pipeline)
    jobs = fetch_jobs(args.project, args.pipeline)
    fixture = {
        "recorded": {
            "observed_at": args.observed_at,
            "project": int(args.project),
            "endpoint": "/projects/%s/pipelines/%s/jobs?per_page=100" % (args.project,
                                                                        args.pipeline),
            "note": args.note,
        },
        "pipeline": {k: pipeline.get(k) for k in PIPELINE_KEYS},
        "pipeline_status_at_capture": pipeline.get("status"),
        "jobs": [{k: job.get(k) for k in JOB_KEYS} for job in jobs],
    }
    FIXTURES.mkdir(exist_ok=True)
    name = args.slug or ("p%s" % args.pipeline)
    path = FIXTURES / (name + ".json")
    path.write_text(json.dumps(fixture, indent=1, sort_keys=False) + "\n")
    print("recorded %s (%d jobs; pipeline %s %s at capture)"
          % (path, len(jobs), args.pipeline, pipeline.get("status")))


# --------------------------------------------------------------------------------------------------
# Self-test — POSITIVE and NEGATIVE controls over the recorded inventories, fully offline
# --------------------------------------------------------------------------------------------------

def _fixture(name):
    return json.loads((FIXTURES / (name + ".json")).read_text())


def _runner(scenario):
    """A fetcher serving scenario={'pipeline_status':..., 'jobs':[...]} or a planted failure."""
    def fetch(path):
        if "planted_error" in scenario:
            raise FetchFailure(scenario["planted_error"])
        if path.endswith("/jobs?per_page=100"):
            return scenario["jobs"]
        return {"id": scenario.get("pipeline_id", 0), "status": scenario["pipeline_status"]}
    return fetch


def _run(scenario, pipeline_id=8501):
    """Run the real watch() against a scenario and return (exit code, emitted text)."""
    global _FETCH
    import io
    from contextlib import redirect_stdout
    buf = io.StringIO()
    _FETCH = _runner(scenario)
    try:
        with redirect_stdout(buf):
            code = watch(pipeline_id, "13", 0, True, 5)
    finally:
        _FETCH = None
    return code, buf.getvalue()


def self_test(argv):
    fails = 0
    p8501 = _fixture("p8501-feature-tui")
    p8506 = _fixture("p8506-fmt-clippy")
    p8433 = _fixture("p8433-advisory-only")
    green = _fixture("p8507-success")

    def check(name, ok, detail=""):
        nonlocal fails
        if ok:
            print("  ok   %s" % name)
        else:
            print("  FAIL %s%s" % (name, ("\n" + detail) if detail else ""))
            fails += 1

    print("ci-watch self-test: fixtures recorded %s (p8501), %s (p8506), %s (p8433), %s (p8507)"
          % (p8501["recorded"]["observed_at"], p8506["recorded"]["observed_at"],
             p8433["recorded"]["observed_at"], green["recorded"]["observed_at"]))

    # ---- POSITIVE: the incident itself. p8501's inventory is REAL and contains a failed
    # allow_failure=false job (164366 feature-tui). The pipeline recorded terminal `failed` at
    # capture; the "still running" case is driven by an EXPLICIT, LABELLED override.
    print("  [the pipeline status below is an EXPLICIT SYNTHETIC OVERRIDE: the fixture recorded "
          "%r; 'running' is what the watch saw for 16 minutes]"
          % p8501["pipeline_status_at_capture"])
    code, out = _run({"pipeline_status": "running", "jobs": p8501["jobs"]})
    check("POSITIVE: running pipeline + p8501 inventory -> early red", code == 3, out)
    check("POSITIVE: the early-red line names feature-tui AND id 164366",
          "EARLY-RED" in out and "feature-tui" in out and "164366" in out, out)
    check("POSITIVE: the line says the pipeline is still running",
          "STILL RUNNING" in out and "status=running" in out, out)
    check("POSITIVE: the pipeline has NOT terminalised in this poll (no TERMINAL line yet)",
          "TERMINAL" not in out, out)
    check("POSITIVE: skipped conformance/tui-parity never trigger",
          out.count("EARLY-RED") == 1 and "conformance" not in out and "tui-parity" not in out, out)
    print("       positive output: " + " | ".join(l for l in out.splitlines() if l))

    # p8506 is the second live instance.
    code, out6 = _run({"pipeline_status": "running", "jobs": p8506["jobs"]})
    check("POSITIVE: running pipeline + p8506 inventory -> fmt-clippy 164575",
          code == 3 and "fmt-clippy" in out6 and "164575" in out6, out6)

    # ---- NEGATIVE 1: an allow_failure: true failure alone must NOT produce an early red.
    # p8433 is a real `success` push pipeline whose ONLY red is m8-evidence-staleness (af=true).
    code, out_a = _run({"pipeline_status": "running", "jobs": p8433["jobs"]}, pipeline_id=8433)
    check("NEGATIVE: allow_failure=true failure alone -> NO early red", "EARLY-RED" not in out_a,
          out_a)
    check("NEGATIVE: it is still reported, clearly labelled advisory",
          "ADVISORY-FAIL" in out_a and "m8-evidence-staleness" in out_a
          and "NOT a blocking red" in out_a, out_a)
    check("NEGATIVE: an advisory-only running pipeline exits 0 (nothing to act on)", code == 0, out_a)

    # ---- NEGATIVE 2: an all-green inventory produces nothing at all.
    code, out_g = _run({"pipeline_status": "running", "jobs": green["jobs"]}, pipeline_id=8507)
    check("NEGATIVE: all-green running inventory -> no events, exit 0",
          code == 0 and "EARLY-RED" not in out_g and "ADVISORY-FAIL" not in out_g
          and "TERMINAL" not in out_g, out_g)

    # ---- TERMINAL is kept: the old behaviour is not lost.
    code, out_t = _run({"pipeline_status": "failed", "jobs": p8501["jobs"]})
    check("TERMINAL preserved: a settled failed pipeline says so and exits 1",
          code == 1 and "TERMINAL failed" in out_t, out_t)
    check("TERMINAL preserved: the blocking red is reported in the same poll",
          "EARLY-RED" in out_t and "164366" in out_t, out_t)

    # ---- DEDUPE: a second poll must not re-report the same job.
    reported = set()
    first = early_reds("running", p8501["jobs"], reported)
    second = early_reds("running", p8501["jobs"], reported)
    check("DEDUPE: first poll reports the job", any(e.job_id == 164366 for e in first))
    check("DEDUPE: second poll on the same inventory is silent",
          not [e for e in second if e.kind == "EARLY-RED"], str(second))
    check("DEDUPE: TERMINAL is also reported once",
          [e.kind for e in early_reds("failed", p8501["jobs"], reported)].count("TERMINAL") == 1
          and "TERMINAL" not in [e.kind for e in early_reds("failed", p8501["jobs"], reported)])

    # ---- FAILED FETCH is loud, never "unchanged".
    code, out_f = _run({"planted_error": "non-JSON body for /jobs (Expecting value: line 1)"})
    check("FETCH-FAIL: a garbled read prints FETCH-FAIL and NOT a clean poll", "FETCH-FAIL" in out_f
          and "POLL pipeline" not in out_f, out_f)
    code, out_f2 = _run({"pipeline_status": "running", "jobs": []})
    check("FETCH-FAIL: an EMPTY inventory is a failure, not 'nothing red'",
          code == 4 and "FETCH-FAIL" in out_f2 and "NO STATE OBSERVED" in out_f2, out_f2)
    code, out_f3 = _run({"planted_error": "curl exit 28 (timeout)"})
    check("FETCH-FAIL: NO STATE OBSERVED and a non-zero exit after the failure budget",
          code == 4 and "NO STATE OBSERVED" in out_f3, out_f3)

    # ---- Malformed input cannot be read as clean.
    for bad, why in ((None, "None"), ("not-json", "a string"), ([{"name": "x"}], "a job with no id")):
        try:
            early_reds("running", bad)
            check("garbled inventory (%s) raises" % why, False)
        except ValueError:
            check("garbled inventory (%s) raises, never reads as clean" % why, True)

    # ---- Credential precedence and the refusal to guess a base.
    check("credential: explicit GITLAB_TOKEN wins over CI_JOB_TOKEN",
          credential({"GITLAB_TOKEN": "pt", "CI_JOB_TOKEN": "jt"}) == ("PRIVATE-TOKEN", "pt"))
    check("credential: CI_JOB_TOKEN alone is JOB-TOKEN",
          credential({"CI_JOB_TOKEN": "jt"}) == ("JOB-TOKEN", "jt"))
    check("require_api: GITLAB_API wins", require_api({"GITLAB_API": "https://h/api/v4",
                                                       "CI_API_V4_URL": "https://z/api/v4"})
          == "https://h/api/v4")
    check("require_api: CI_API_V4_URL is the fallback",
          require_api({"CI_API_V4_URL": "https://h/api/v4"}) == "https://h/api/v4")
    for env, why in (({}, "unset"), ({"GITLAB_API": "https://gitlab.example.com/api/v4"},
                                     "placeholder")):
        try:
            require_api(env)
            check("require_api refuses %s" % why, False)
        except SystemExit as exc:
            check("require_api refuses %s loudly (no guess)" % why, "REFUSING" in str(exc))

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: a blocking job red on a RUNNING pipeline is reported (name + id); an "
          "allow_failure failure is advisory only; an all-green inventory is silent; the second "
          "poll dedupes; a garbled/empty read is a loud FETCH-FAIL -> NO STATE OBSERVED (exit 4).")
    return 0


# --------------------------------------------------------------------------------------------------

def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    parser = argparse.ArgumentParser(
        description="Watch a pipeline's JOB inventory for an early blocking red (#477)")
    parser.add_argument("--pipeline", type=int, help="pipeline id to watch")
    parser.add_argument("--project", default=PROJECT_DEFAULT)
    parser.add_argument("--interval", type=float, default=30.0, help="seconds between polls")
    parser.add_argument("--once", action="store_true", help="one poll, then exit")
    parser.add_argument("--max-failures", type=int, default=5,
                        help="consecutive fetch failures before NO STATE OBSERVED")
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--record", action="store_true", help="record a fixture from --pipeline")
    parser.add_argument("--slug", help="fixture file name (default p<id>)")
    parser.add_argument("--note", default="", help="fixture note")
    parser.add_argument("--observed-at", default="unknown", help="fixture observation timestamp")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test(argv)
    if args.record:
        if not args.pipeline:
            parser.error("--record needs --pipeline <id>")
        record(args)
        return 0
    if not args.pipeline:
        parser.error("--pipeline is required (or --self-test)")
    return watch(args.pipeline, args.project, args.interval, args.once, args.max_failures)


if __name__ == "__main__":
    sys.exit(main())
