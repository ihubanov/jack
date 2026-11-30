#!/usr/bin/env python3
"""A0 CI baseline (#630, part of #309): median pipeline wall-clock and per-job runner-minutes.

#309 targets a 30-50% cut, but the denominator was not on the record: the census note is old and
the last measured number was #570's 42.9 min MR median. A target nobody can re-measure is not
falsifiable, so this exists to make every later A1/A2 claim checkable by anyone with this file.

Read-only. It fetches pipelines and their job inventories and does arithmetic. It never triggers a
pipeline, never reads an artifact, and never builds.

## Credentials

Same contract as `ops/ci-watch.py` and `ops/gate-verdict.py`, so one set of habits works everywhere:

  * the API base is `GITLAB_API`, then `CI_API_V4_URL`. If neither is set, or either still carries
    the `example.com` placeholder (#106 redaction), this REFUSES at startup rather than guessing.
  * the token is `GITLAB_TOKEN`, then `CI_JOB_TOKEN`, then the GitLab line in `~/.git-credentials`
    read in-process (#486) — so a local run needs no `/tmp` env file.
  * the token reaches curl on STDIN (`-K -`) as a `-K` config, never on a command line and never on
    disk. NEITHER the host NOR the token is ever printed: error paths name the failure, not the
    credential.

## Method

  window        the last N TERMINAL pipelines per shape (default 20), success-only by default.
                Canceled/skipped pipelines are excluded because they under-report wall-clock; the
                count excluded is always printed, so the window is never silently narrower.
  wall-clock    GitLab's own pipeline `duration` (finished_at - started_at). Queue time is NOT in
                it; `queued_duration` is reported separately so the two are never conflated.
  runner-minutes  sum of each job's `duration` over the window, /60, grouped by job name. This is
                wall-clock-per-job, not billed compute: concurrent jobs on one runner each count.
  median        statistics.median (mean of the two central values on an even count).
  p90           NEAREST-RANK: the value at ceil(0.9 * n), 1-indexed, on the sorted sample. Chosen
                over interpolation because a baseline should be a number that actually occurred.
  critical path the longest path through the pipeline's `needs` DAG weighted by job duration. On
                the slowest pipeline in the window, this is the chain that owns the wall-clock;
                every other job has slack. `needs` is NOT in the REST job inventory (no such key
                on any job), so the edges come from GraphQL; without them the critical path is
                reported UNAVAILABLE rather than degraded to "the single longest job", which would
                look like a chain and would not be one.

## Declared limits

  * It cannot see a job a `rules: changes` filter did not create. A job absent from the inventory
    is absent from the runner-minutes, so a tightening filter looks like a saving — which is true
    for cost and false for coverage. `ops/gate-verdict.py` answers the coverage question.
  * Wall-clock is what the runner reported. A pipeline whose job was retried reports the retry's
    duration, not the spent one.
  * The critical path needs GraphQL. If that read fails the tool says so; it does not fall back to
    a REST-only chain, because REST has no edges to walk.
  * There is deliberately NO per-crate compile attribution. An earlier `--compile-split` charged
    each crate the interval from its `Compiling` line to the next one; measured on pipeline 12087's
    `build` trace, 198 crates opened 197 intervals that summed to 0.03 s against a real 74 s
    compile, because cargo emits `Compiling` lines in microsecond bursts as it schedules parallel
    work. The timestamps are real, the attribution is not, so it was removed rather than tuned.
"""

import argparse
import json
import math
import os
import statistics
import subprocess
import sys
from collections import Counter, defaultdict

PROJECT_DEFAULT = os.environ.get("CI_PROJECT_ID", "13")
UA = "jack-ci-baseline/1.0"
TERMINAL = ("success", "failed", "canceled", "skipped")


# --------------------------------------------------------------------------------------------------
# credentials — the ci-watch contract, kept identical on purpose
# --------------------------------------------------------------------------------------------------


def require_api(environ=None):
    """The API base, or a loud refusal. Never guesses, never falls back to a placeholder."""
    env = os.environ if environ is None else environ
    for var in ("GITLAB_API", "CI_API_V4_URL"):
        value = (env.get(var) or "").strip().rstrip("/")
        if not value:
            continue
        if "example.com" in value:
            raise SystemExit(
                "ci-baseline: REFUSING to use %s — that is the #106 redaction placeholder, and "
                "every call against it fails. Export GITLAB_API=<https://host/api/v4>." % var)
        return value
    raise SystemExit(
        "ci-baseline: REFUSING to guess an API base — neither GITLAB_API nor CI_API_V4_URL is set. "
        "Every request would fail, and a baseline that cannot read must say so, not print zeros. "
        "Export GITLAB_API=<https://host/api/v4>.")


def _credential_from_lines(lines):
    """(host, token) from credential-line text — `https://user:[REDACTED]@host` or `https://[REDACTED]@host`.

    Kept a pure function so the self-test proves both shapes without touching a file. The host is
    never baked into the source (#106): it is read at runtime from the operator's own file.
    """
    for line in lines:
        line = line.strip()
        if "://" not in line or "@" not in line:
            continue
        host = line.split("@", 1)[1].split("/", 1)[0]
        if "gitlab" in host or host.startswith("gl-"):
            cred = line.split("://", 1)[1].split("@", 1)[0]
            return host, (cred.split(":", 1)[1] if ":" in cred else cred).strip()
    return "", ""


def _local_credential(path=None):
    """Read the operator's GitLab line in-process (#486). Missing/unreadable -> ("", "")."""
    try:
        with open(path or os.path.expanduser("~/.git-credentials")) as fh:
            return _credential_from_lines(fh)
    except OSError:
        return "", ""


def credential(environ=None, local_path=None):
    """(header, token). An explicit GITLAB_TOKEN wins over CI_JOB_TOKEN (same as ci-watch)."""
    env = os.environ if environ is None else environ
    if env.get("GITLAB_TOKEN"):
        return "PRIVATE-TOKEN", env["GITLAB_TOKEN"]
    if env.get("CI_JOB_TOKEN"):
        return "JOB-TOKEN", env["CI_JOB_TOKEN"]
    tok = _local_credential(local_path)[1]
    if tok:
        return "PRIVATE-TOKEN", tok
    return None, None


def curl_config(environ=None, local_path=None):
    """The curl -K config TEXT, fed on STDIN (`-K -`): no temp file, no secret in argv (#486)."""
    header, tok = credential(environ, local_path)
    if not tok:
        raise SystemExit("ci-baseline: no credential — set GITLAB_TOKEN (read_api), CI_JOB_TOKEN, "
                         "or a GitLab line in ~/.git-credentials.")
    return 'header = "%s: %s"\n' % (header, tok)


class FetchFailure(Exception):
    """A failed fetch is LOUD. It is never coerced to an empty window (a vacuous pass)."""


_FETCH = None   # installed by --self-test: path -> parsed JSON. None means "go to the network".
_FETCH_GRAPHQL = None   # installed by --self-test: query -> data object (job `needs`).


def api_get(path, project=PROJECT_DEFAULT):
    """GET one API path (relative to /projects/:id) via curl and parse it."""
    if _FETCH is not None:
        return _FETCH(path)

    url = "%s/projects/%s%s" % (require_api(), project, path)
    try:
        out = subprocess.run(["curl", "-sk", "-m", "60", "-K", "-", "-A", UA, url],
                             input=curl_config(), capture_output=True, text=True, timeout=90)
    except OSError as exc:
        raise FetchFailure("cannot run curl: %s" % exc)
    if out.returncode != 0:
        raise FetchFailure("curl failed (%d) on %s" % (out.returncode, _safe(path)))
    body = (out.stdout or "").strip()
    if not body:
        raise FetchFailure("empty body on %s — a failed read, not an empty result" % _safe(path))
    try:
        return json.loads(body)
    except json.JSONDecodeError:
        raise FetchFailure("non-JSON body on %s (first 120 bytes: %r)"
                           % (_safe(path), body[:120]))


def _safe(path):
    """A path safe to print: credentials never live in a path, but strip anything query-ish anyway."""
    return path.split("?")[0]


def api_graphql(query, project=PROJECT_DEFAULT):
    """POST one GraphQL query and return the `data` object.

    The REST jobs endpoint does not carry `needs` at all (no such key on any job — verified on
    pipeline 11989), so a REST-only critical path degrades to "the single longest job" and
    understates the chain. GraphQL exposes `jobs.needs`, which is what the DAG needs.
    """
    if _FETCH_GRAPHQL is not None:
        return _FETCH_GRAPHQL(query)

    base = require_api()
    url = base.replace("/api/v4", "/api/graphql")
    if url == base:                      # a base that is not /api/v4 — do not silently POST the REST URL
        raise FetchFailure("cannot derive a GraphQL URL from the API base (expected .../api/v4)")
    try:
        out = subprocess.run(["curl", "-sk", "-m", "60", "-K", "-", "-A", UA,
                              "-X", "POST", "-H", "Content-Type: application/json",
                              "--data-binary", json.dumps({"query": query}), url],
                             input=curl_config(), capture_output=True, text=True, timeout=90)
    except OSError as exc:
        raise FetchFailure("cannot run curl: %s" % exc)
    if out.returncode != 0:
        raise FetchFailure("curl failed (%d) on the GraphQL endpoint" % out.returncode)
    body = (out.stdout or "").strip()
    if not body:
        raise FetchFailure("empty body from the GraphQL endpoint")
    try:
        parsed = json.loads(body)
    except json.JSONDecodeError:
        raise FetchFailure("non-JSON body from GraphQL (first 120 bytes: %r)" % body[:120])
    if parsed.get("errors"):
        raise FetchFailure("GraphQL errors: %s" % (parsed["errors"][:2],))
    return parsed.get("data") or {}


def api_get_all(path, project=PROJECT_DEFAULT, cap=1000):
    """Follow X-Next-Page style pagination by page number; stop at `cap` rows."""
    rows, page = [], 1
    while len(rows) < cap:
        sep = "&" if "?" in path else "?"
        batch = api_get("%s%spage=%d" % (path, sep, page), project)
        if not isinstance(batch, list) or not batch:
            break
        rows.extend(batch)
        if len(batch) < 100:
            break
        page += 1
    return rows[:cap]


# --------------------------------------------------------------------------------------------------
# arithmetic
# --------------------------------------------------------------------------------------------------


def p90(values):
    """Nearest-rank p90: the value at ceil(0.9 * n), 1-indexed. A number that actually occurred."""
    vals = sorted(values)
    if not vals:
        return None
    rank = max(1, int(math.ceil(0.9 * len(vals))))
    return vals[min(rank, len(vals)) - 1]


def median(values):
    return statistics.median(values) if values else None


def critical_path(jobs):
    """Longest path through the `needs` DAG, weighted by job duration.

    Returns (total_seconds, [job names root -> leaf]). Jobs with no `needs` are roots. A `needs`
    entry naming a job absent from the inventory (e.g. an optional job a rule skipped) is treated
    as a root edge, not as a failure: it contributes no time because it did not run.
    """
    by_name = {j["name"]: j for j in jobs if j.get("name")}
    dur = {n: float(j.get("duration") or 0.0) for n, j in by_name.items()}
    needs = {}
    for name, j in by_name.items():
        parents = [n.get("name") for n in (j.get("needs") or []) if isinstance(n, dict)]
        needs[name] = [p for p in parents if p in by_name]

    best, best_chain = {}, {}

    def walk(name, seen):
        if name in best:
            return best[name], best_chain[name]
        if name in seen:            # a cycle would be a CI config error; do not hang on it
            return 0.0, [name]
        seen = seen | {name}
        tail_total, tail_chain = 0.0, []
        for parent in needs.get(name, []):
            t, c = walk(parent, seen)
            if t > tail_total:
                tail_total, tail_chain = t, c
        best[name] = dur.get(name, 0.0) + tail_total
        best_chain[name] = tail_chain + [name]
        return best[name], best_chain[name]

    total, chain = 0.0, []
    for name in by_name:
        t, c = walk(name, frozenset())
        if t > total:
            total, chain = t, c
    return total, chain


# --------------------------------------------------------------------------------------------------
# collection
# --------------------------------------------------------------------------------------------------


def fetch_window(shape, count, project, only_success=True, hydrate=True):
    """The last `count` terminal pipelines for one shape. Returns (kept, excluded_counts).

    The LIST endpoint (/pipelines) omits `duration` — it comes back null even on a finished
    pipeline (pipeline 12087: status success, duration null). Filtering on it therefore selected
    nothing and the first live run correctly refused an empty window. `duration` and
    `queued_duration` are only on /pipelines/:id, so each candidate is hydrated before it is
    counted: a pipeline that cannot be hydrated is EXCLUDED and reported, never counted as zero.
    """
    if shape == "main":
        path = "/pipelines?ref=main&order_by=id&sort=desc&per_page=100"
    else:
        path = "/pipelines?source=merge_request_event&order_by=id&sort=desc&per_page=100"

    raw = api_get_all(path, project, cap=100)
    considered = Counter()
    kept = []
    unhydrated = 0
    for p in raw:
        status = p.get("status")
        if status not in TERMINAL:
            continue
        considered[status] += 1
        if only_success and status != "success":
            continue
        if p.get("duration") is None and hydrate:
            p = api_get("/pipelines/%d" % p["id"], project)
        if p.get("duration") is None:
            unhydrated += 1
            continue
        kept.append(p)
        if len(kept) >= count:
            break
    excluded = {k: v for k, v in considered.items() if not (only_success and k == "success")}
    if unhydrated:
        excluded["no-duration"] = unhydrated
    return kept, excluded


def fetch_jobs(pipeline_id, project):
    """Every job in a pipeline. per_page=100: the fleet has pipelines with 60+ jobs."""
    return api_get_all("/pipelines/%d/jobs?per_page=100" % pipeline_id, project, cap=1000)


def fetch_needs(iid):
    """{job name: [needed job names]} for a pipeline IID, from GraphQL.

    The REST jobs inventory has no `needs` key, so this is the only source for the DAG. Returns
    {} when GraphQL cannot answer — the caller must then DEGRADE VISIBLY (say the critical path
    is unavailable) rather than compute a chain from absent edges and call it the critical path.
    """
    query = ('{project(fullPath:"dreamteam/jack"){pipeline(iid:%d){jobs{nodes{name '
             'needs{nodes{name}}}}}}}' % iid)
    try:
        data = api_graphql(query)
    except FetchFailure:
        return {}
    try:
        nodes = data["project"]["pipeline"]["jobs"]["nodes"]
    except (KeyError, TypeError):
        return {}
    out = {}
    for n in nodes or []:
        name = n.get("name")
        if not name:
            continue
        out[name] = [x.get("name") for x in ((n.get("needs") or {}).get("nodes") or [])
                     if x.get("name")]
    return out


def summarise(shape, pipelines, project):
    """Runner-minutes by job name, plus the per-pipeline wall-clock sample."""
    wall = [float(p["duration"]) for p in pipelines]
    minutes = defaultdict(float)
    runs = Counter()
    pipelines_with_jobs = 0
    for p in pipelines:
        jobs = fetch_jobs(p["id"], project)
        if not jobs:
            continue
        pipelines_with_jobs += 1
        for j in jobs:
            name = j.get("name") or "(unnamed)"
            minutes[name] += float(j.get("duration") or 0.0) / 60.0
            runs[name] += 1
    return {
        "shape": shape,
        "pipelines": len(pipelines),
        "pipelines_with_jobs": pipelines_with_jobs,
        "wall": wall,
        "wall_median_min": (median(wall) or 0.0) / 60.0,
        "wall_p90_min": (p90(wall) or 0.0) / 60.0,
        "queue_median_min": (median([float(p.get("queued_duration") or 0.0)
                                     for p in pipelines]) or 0.0) / 60.0,
        "runner_minutes": dict(minutes),
        "runs": dict(runs),
        "total_runner_minutes": sum(minutes.values()),
    }


# --------------------------------------------------------------------------------------------------
# rendering
# --------------------------------------------------------------------------------------------------


def _fmt_min(v):
    return "%.1f" % v


def svg_placeholder():
    return ""


def render(summaries, excluded, window=20):
    """The table block for docs/ci/. Deterministic: same window -> same bytes."""
    lines = []
    lines.append("| shape | pipelines | wall-clock median | wall-clock p90 | queue median |")
    lines.append("|---|---|---|---|---|")
    for s in summaries:
        lines.append("| %s | %d | %s min | %s min | %s min |"
                     % (s["shape"], s["pipelines"], _fmt_min(s["wall_median_min"]),
                        _fmt_min(s["wall_p90_min"]), _fmt_min(s["queue_median_min"])))
    lines.append("")
    lines.append("| job | runner-minutes | runs | median per run |")
    lines.append("|---|---|---|---|")
    combined = defaultdict(float)
    runs = Counter()
    for s in summaries:
        for job, m in s["runner_minutes"].items():
            combined[job] += m
        for job, n in s["runs"].items():
            runs[job] += n
    top = sorted(combined.items(), key=lambda kv: (-kv[1], kv[0]))[:10]
    for job, m in top:
        per = m / runs[job] * 60.0 if runs[job] else 0.0
        lines.append("| `%s` | %.1f | %d | %.0f s |" % (job, m, runs[job], per))
    lines.append("")
    if any(excluded.values()):
        lines.append("Excluded from the window (not success): %s."
                     % ", ".join("%s=%d" % (k, v) for k, v in sorted(excluded.items())))
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def render_critical_path(pipeline, jobs, needs_by_name=None):
    """The chain that OWNS the wall-clock — or an honest statement that it is unavailable.

    `needs` is not in the REST job inventory, so without GraphQL the edges are unknown. Falling
    back to "the longest job" would print a one-line "critical path" that looks like a chain and
    is not one, so that case is named as unavailable instead.
    """
    wall = float(pipeline.get("duration") or 0.0)

    if needs_by_name:
        jobs = [dict(j, needs=[{"name": n} for n in needs_by_name.get(j.get("name"), [])])
                for j in jobs]

    total, chain = critical_path(jobs)
    lines = []
    lines.append("Critical path on pipeline %d (%s, wall %.0f s):"
                 % (pipeline["id"], pipeline.get("ref", "?"), wall))
    lines.append("")
    if not needs_by_name:
        lines.append("Unavailable: the REST job inventory carries no `needs`, so the DAG edges "
                     "could not be read. (A single longest job is not a critical path.)")
        lines.append("")
        return "\n".join(lines)
    lines.append("```")
    by_name = {j["name"]: j for j in jobs}
    for name in chain:
        d = float((by_name.get(name) or {}).get("duration") or 0.0)
        lines.append("  %-28s %6.0f s" % (name, d))
    lines.append("  %-28s %6.0f s  (sum of the chain)" % ("", total))
    lines.append("```")
    if wall > 0:
        gap = wall - total
        lines.append("")
        lines.append("Chain %.0f s of %.0f s wall-clock; the remaining %.0f s is stage serialisation "
                     "and runner queueing outside the needs graph." % (total, wall, gap))
    lines.append("")
    return "\n".join(lines)


# --------------------------------------------------------------------------------------------------
# self-test — no network, no live server
# --------------------------------------------------------------------------------------------------


def self_test():
    fails = []

    def check(name, ok, detail=""):
        print(("  ok:   " if ok else "  FAIL: ") + name + (("  -- " + detail) if (detail and not ok) else ""))
        if not ok:
            fails.append(name)

    def _raises_systemexit(fn):
        """True iff fn REFUSES (SystemExit). A bare return is a silent guess and fails the arm."""
        try:
            fn()
            return False
        except SystemExit:
            return True

    print("[ci-baseline] self-test (no network)")

    # --- credentials ---
    check("explicit GITLAB_TOKEN wins over CI_JOB_TOKEN",
          credential({"GITLAB_TOKEN": "pt", "CI_JOB_TOKEN": "jt"}) == ("PRIVATE-TOKEN", "pt"))
    check("CI_JOB_TOKEN alone is JOB-TOKEN",
          credential({"CI_JOB_TOKEN": "jt"}) == ("JOB-TOKEN", "jt"))
    # local_path must be pinned to a path that does not exist: with the default, the #486 fallback
    # reads the operator's real ~/.git-credentials and this arm would pass or fail on the machine
    # it runs on rather than on the code.
    check("no credential anywhere -> (None, None), never a guess",
          credential({}, local_path="/nonexistent/no-such-credentials") == (None, None))
    check("curl_config refuses loudly when there is no credential",
          _raises_systemexit(lambda: curl_config({}, local_path="/nonexistent/no-such-credentials")))
    check("the -K config carries the token and nothing else",
          curl_config({"GITLAB_TOKEN": "pt"}) == 'header = "PRIVATE-TOKEN: pt"\n')
    check("GITLAB_API is the first base",
          require_api({"GITLAB_API": "https://h/api/v4"}) == "https://h/api/v4")
    check("CI_API_V4_URL is the fallback",
          require_api({"CI_API_V4_URL": "https://h/api/v4"}) == "https://h/api/v4")
    try:
        require_api({"GITLAB_API": "https://gitlab.example.com/api/v4"})
        check("the #106 placeholder is refused", False, "it was accepted")
    except SystemExit:
        check("the #106 placeholder is refused", True)
    try:
        require_api({})
        check("no base at all is refused, not guessed", False, "it was accepted")
    except SystemExit:
        check("no base at all is refused, not guessed", True)

    # --- credential-line shapes (the #486 bug: the no-colon form) ---
    host, tok = _credential_from_lines(["https://user:secret@gl-x.example/"])
    check("credential line with user:token yields the token", (host, tok) == ("gl-x.example", "secret"))
    host, tok = _credential_from_lines(["https://onlytoken@gl-x.example/"])
    check("credential line with a bare token yields it", (host, tok) == ("gl-x.example", "onlytoken"))
    check("a non-GitLab host is ignored",
          _credential_from_lines(["https://u:t@github.com/"]) == ("", ""))

    # --- percentiles ---
    check("median of an odd sample is the middle", median([1, 2, 3]) == 2)
    check("median of an even sample is the mean of the two central", median([1, 2, 3, 4]) == 2.5)
    check("p90 of 20 is the 18th value, not the max",
          p90(list(range(1, 21))) == 18, "got %r" % (p90(list(range(1, 21))),))
    check("p90 of 10 is the 9th value", p90(list(range(1, 11))) == 9)
    check("p90 of one value is that value", p90([7]) == 7)
    check("p90 of nothing is None, not 0", p90([]) is None)

    # --- critical path ---
    jobs = [
        {"name": "a", "duration": 10, "needs": []},
        {"name": "b", "duration": 30, "needs": [{"name": "a"}]},
        {"name": "c", "duration": 5, "needs": [{"name": "a"}]},
        {"name": "d", "duration": 2, "needs": [{"name": "b"}, {"name": "c"}]},
    ]
    total, chain = critical_path(jobs)
    check("critical path takes the LONGEST chain, not the widest",
          (total, chain) == (42.0, ["a", "b", "d"]), "got %r %r" % (total, chain))
    check("a needs entry naming an absent job is a root edge, not a crash",
          critical_path([{"name": "x", "duration": 4, "needs": [{"name": "ghost"}]}]) == (4.0, ["x"]))
    check("a cycle does not hang the walk",
          critical_path([{"name": "a", "duration": 1, "needs": [{"name": "b"}]},
                         {"name": "b", "duration": 1, "needs": [{"name": "a"}]}])[0] == 2.0)

    # --- window selection ---
    global _FETCH
    fake = {
        "/pipelines?ref=main&order_by=id&sort=desc&per_page=100&page=1": [
            {"id": 5, "status": "success", "duration": 600, "queued_duration": 5},
            {"id": 4, "status": "canceled", "duration": 12},
            {"id": 3, "status": "success", "duration": 300, "queued_duration": 0},
            {"id": 2, "status": "running", "duration": None},
        ],
    }
    _FETCH = lambda path: fake.get(path, [])
    kept, excl = fetch_window("main", 20, "13", only_success=True)
    check("the window is success-only by default", [p["id"] for p in kept] == [5, 3])
    check("what was excluded is reported, not silently dropped", excl.get("canceled") == 1)
    kept_all, _ = fetch_window("main", 20, "13", only_success=False)
    check("--all-status widens the window past success", [p["id"] for p in kept_all] == [5, 4, 3])
    _FETCH = None

    # --- the fetch must be LOUD, never an empty window ---
    class _Boom(FetchFailure):
        pass

    def _raises(fn):
        try:
            fn()
            return False
        except FetchFailure:
            return True

    saved = subprocess.run

    def fake_run(*a, **k):
        class R:
            returncode = 0
            stdout = ""
            stderr = ""
        return R()

    subprocess.run = fake_run
    try:
        ok = _raises(lambda: api_get("/pipelines"))
    finally:
        subprocess.run = saved
    check("an EMPTY body is a failure, not 'no pipelines'", ok)

    def fake_run_json(*a, **k):
        class R:
            returncode = 0
            stdout = "{not json"
            stderr = ""
        return R()

    subprocess.run = fake_run_json
    try:
        ok2 = _raises(lambda: api_get("/pipelines"))
    finally:
        subprocess.run = saved
    check("a garbled body is a failure, not an empty window", ok2)

    # --- GraphQL needs ---
    def fake_gql(*a, **k):
        class R:
            returncode = 0
            stdout = json.dumps({"data": {"project": {"pipeline": {"jobs": {"nodes": [
                {"name": "build", "needs": {"nodes": []}},
                {"name": "test", "needs": {"nodes": [{"name": "build"}]}},
            ]}}}}})
            stderr = ""
        return R()

    subprocess.run = fake_gql
    try:
        needs = fetch_needs(12087)
    finally:
        subprocess.run = saved
    check("GraphQL needs are read into a name->parents map",
          needs == {"build": [], "test": ["build"]}, "got %r" % (needs,))

    # --- the critical path must DEGRADE VISIBLY without needs, not print a single job ---
    fake_jobs = [{"name": "msrv-floor", "duration": 1027}, {"name": "build", "duration": 300}]
    unavailable = render_critical_path({"id": 1, "ref": "main", "duration": 2412}, fake_jobs, None)
    check("no needs -> the critical path says UNAVAILABLE",
          "Unavailable" in unavailable and "msrv-floor" not in unavailable)
    available = render_critical_path({"id": 1, "ref": "main", "duration": 2412}, fake_jobs,
                                    {"build": [], "msrv-floor": ["build"]})
    check("with needs, the chain is the build->msrv-floor chain, not the longest job alone",
          "msrv-floor" in available and "build" in available and "Unavailable" not in available)

    # --- rendering is deterministic and names the exclusions ---
    s = {"shape": "main", "pipelines": 2, "wall": [600, 300], "wall_median_min": 7.5,
         "wall_p90_min": 9.5, "queue_median_min": 0.1, "runner_minutes": {"test": 30.0, "build": 12.0},
         "runs": {"test": 2, "build": 2}, "total_runner_minutes": 42.0, "pipelines_with_jobs": 2}
    out_a = render([s], {"canceled": 3})
    out_b = render([s], {"canceled": 3})
    check("rendering is byte-deterministic", out_a == out_b)
    check("the table names the top jobs by runner-minutes",
          "`test`" in out_a and "`build`" in out_a)
    check("exclusions appear in the output", "canceled=3" in out_a)

    print()
    if fails:
        print("SELF-TEST FAIL: %d arm(s) failed: %s" % (len(fails), "; ".join(fails)))
        return 1
    print("SELF-TEST PASS: credentials follow the ci-watch contract and refuse a placeholder base; "
          "a failed fetch is loud rather than an empty window; p90 is nearest-rank so the baseline "
          "is a value that occurred; the critical path follows the longest needs chain read from "
          "GraphQL, treats an absent parent and a cycle without crashing or hanging, and says "
          "UNAVAILABLE rather than degrading to one job; and the rendered table is deterministic.")
    return 0


# --------------------------------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------------------------------


def main(argv=None):
    ap = argparse.ArgumentParser(description="A0 CI baseline over API timestamps only (#630).")
    ap.add_argument("--window", type=int, default=20, help="pipelines per shape (default 20)")
    ap.add_argument("--all-status", action="store_true",
                    help="include failed/canceled pipelines in the window (default: success only)")
    ap.add_argument("--project", default=PROJECT_DEFAULT)
    ap.add_argument("--critical-path", action="store_true",
                    help="print the critical path of the slowest pipeline in the main window")
    ap.add_argument("--json", action="store_true", help="emit the raw summary as JSON")
    ap.add_argument("--self-test", action="store_true", help="run the offline self-test and exit")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    require_api()           # refuse a placeholder base before any request is attempted

    summaries, excluded_all = [], defaultdict(int)
    windows = {}
    for shape in ("main", "mr"):
        kept, excl = fetch_window(shape, args.window, args.project,
                                  only_success=not args.all_status)
        if not kept:
            raise SystemExit("ci-baseline: the %s window is EMPTY — refusing to publish a table "
                             "with no sample. Check the API base and the pipeline filters." % shape)
        windows[shape] = kept
        for k, v in excl.items():
            excluded_all[k] += v
        summaries.append(summarise(shape, kept, args.project))

    payload = {"summaries": summaries, "excluded": dict(excluded_all), "window": args.window}

    if args.json:
        print(json.dumps(payload, indent=2, sort_keys=True, default=float))
        return 0

    print("# A0 CI baseline (#630)\n")
    print("window: last %d %s pipelines per shape\n"
          % (args.window, "terminal" if args.all_status else "successful"))
    print(render(summaries, excluded_all, window=args.window))
    if args.critical_path and windows.get("main"):
        slowest = max(windows["main"], key=lambda p: float(p.get("duration") or 0.0))
        needs = fetch_needs(slowest.get("iid") or slowest["id"])
        print(render_critical_path(slowest, fetch_jobs(slowest["id"], args.project), needs))
    return 0


if __name__ == "__main__":
    sys.exit(main())
