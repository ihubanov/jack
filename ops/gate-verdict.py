#!/usr/bin/env python3
"""Did the gate RUN and PASS — or did it never run? (#217)

A pipeline's colour is computed from *pipeline* status. A gate that `rules: changes` filtered out
is simply **not in the pipeline's job inventory**, so the pipeline is green for the same reason a
passing gate makes it green. The badge cannot tell the two apart; the job inventory can.

Measured 2026-10-21 (recorded in ops/gate-verdict-fixtures/, project 13):

    pipeline  ref   pipeline status  jobs  surface-coverage-gate  vendor-voice-gate
    5246      main  success          34    success / 61335        success / 61336
    4127      main  failed           31    failed  / 33104        failed  / 33105
    4136      main  success          13    ABSENT                 ABSENT
    4158      main  success          13    ABSENT                 ABSENT
    5313      main  running          34    created / 63342        created / 63343
    5299      MR    failed           31    skipped / 62861        skipped / 62862

4136/4158 are #217 itself: main green while the gate had not run. 4127 is the same window with the
gate present and red — "newest pipeline on the ref that CONTAINS the gate" is the question that has
a verdict, and it was red while the badge was green.

This tool asks that question. It never reads the pipeline badge.

    python3 ops/gate-verdict.py --gate surface-coverage-gate
    python3 ops/gate-verdict.py --gate vendor-voice-gate --ref main --tip 47048bf1
    python3 ops/gate-verdict.py --gate vendor-voice-gate --pipeline 5246   # historical, no coverage
    python3 ops/gate-verdict.py --self-test
    python3 ops/gate-verdict.py --record --pipeline 5246 --gate vendor-voice-gate --slug p5246

## Verdicts and exit codes

    0 PASSED          newest pipeline containing the gate ran it and it passed, and no release
                      input changed between that pipeline's sha and the tip
    1 FAILED          newest pipeline containing the gate ran it and it failed
    2 NEVER_RAN       no pipeline on the ref contains the gate at all (or --pipeline lacks it)
    3 NO_VERDICT      the gate job exists but measured nothing: skipped / canceled / manual
    4 IN_FLIGHT       the gate job is queued or running; no verdict yet
    5 STALE           the gate passed, but a release input changed after the verdict sha and no
                      newer pipeline covered it — the verdict does not speak for the tip
    6 ERROR           API/config/git failure; the answer is unknown, not green
    7 ADVISORY_PASS   success + allow_failure: true — it ran and passed, but its failure would not
                      have blocked anything. An observation, not a gate verdict.
    8 ADVISORY_FAIL   failed + allow_failure: true — it ran and failed, and the pipeline stays green

NO_VERDICT always names its cause ("skipped", "canceled", "manual", "empty"); the fleet has seen
ABSENT produced two ways — `rules: changes` did not match, and a pipeline canceled before the job
was created (p5190/p5194) — so absence alone never decides green here. The 5/STALE coverage test is
what closes that hole: it asks the git history, not the job inventory, whether a release input moved
past the verdict.

## API

Out of band (the default): /tmp/jack-fleet/glapi, `glapi` on PATH, or $GATE_VERDICT_API_CMD.
In CI: CI_API_V4_URL + GITLAB_TOKEN (preferred) or CI_JOB_TOKEN, via urllib — under an explicit
User-Agent, because the Cloudflare edge in front of this GitLab answers urllib's DEFAULT UA with
403 "error code: 1010" before auth runs. GITLAB_TOKEN is preferred because `/projects/:id/pipelines`
is outside CI_JOB_TOKEN's allowlist.

## Known limits (declared, not hidden)

* Coverage is conservative: any commit in `verdict_sha..tip` touching a release input counts as
  movement even if GitLab would not have re-triggered (e.g. a change reverted in the same range).
  It can say STALE where a green would be defensible; it does not say PASSED where it is not.
* `--pipeline` evaluates one historical pipeline and skips coverage (there is no tip assertion to
  make for a backfill).
* The release-input globs are read from `.gitlab-ci.yml` at the tip. If that block is renamed or
  restructured the tool ERRORs rather than guessing — it never silently treats "no globs" as "no
  release inputs".
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

# The edge in front of this GitLab is Cloudflare and it BANS urllib's default User-Agent:
# `Python-urllib/3.x` gets 403 text/plain "error code: 1010", while curl — and urllib carrying any
# explicit UA — gets GitLab's 401 application/json. Measured 2026-10-21 (and known in this repo
# since 2026-09-30: `ops/jack_ops.py` shells out to curl for exactly this reason). Because the
# ban is emitted BEFORE auth, no token change can fix it: the gate's --probe sends NO token on
# /version and got the same 1010 (job 68355, main 026264fb). One identity for every route.
UA = "jack-gate-verdict/1.0 (CI)"

PROJECT_DEFAULT = os.environ.get("CI_PROJECT_ID", "13")
REF_DEFAULT = os.environ.get("CI_DEFAULT_BRANCH", "main")
FIXTURES = Path(__file__).resolve().parent / "gate-verdict-fixtures"

PASSED, FAILED, NEVER_RAN, NO_VERDICT, IN_FLIGHT, STALE, ERROR, ADVISORY_PASS, ADVISORY_FAIL = (
    0, 1, 2, 3, 4, 5, 6, 7, 8,
)


class ApiError(RuntimeError):
    pass


# --------------------------------------------------------------------------------------------------
# API access
# --------------------------------------------------------------------------------------------------

_FETCH = None  # installed by --self-test; None means "go to the network / glapi"


def _api_cmd():
    explicit = os.environ.get("GATE_VERDICT_API_CMD")
    if explicit:
        return explicit.split()
    fleet = "/tmp/jack-fleet/glapi"
    if os.path.exists(fleet):
        return [fleet]
    found = shutil.which("glapi")
    return [found] if found else []


def credential(environ=None):
    """Return (header, token) for the API. An explicit API token WINS over the job token.

    The two are NOT interchangeable: `/projects/:id/pipelines` — the read this gate is built on —
    is outside `CI_JOB_TOKEN`'s allowlist (repository, artifacts, packages, releases). The first
    run (job 66443, pipeline 5436, main ae8e33ed) failed there with 403, which was read as that
    allowlist; the cause is now known to have been the edge User-Agent ban instead (see UA above),
    so the allowlist claim stands on GitLab's documented scope, not on that measurement. The
    precedence is kept regardless: in CI `CI_JOB_TOKEN` is always set, so the old
    `CI_JOB_TOKEN or GITLAB_TOKEN` order meant setting a real `GITLAB_TOKEN` changed the token but
    not the header and still lost. When both are present, send the explicit one as PRIVATE-TOKEN.
    """
    env = os.environ if environ is None else environ
    explicit = env.get("GITLAB_TOKEN")
    if explicit:
        return "PRIVATE-TOKEN", explicit
    job = env.get("CI_JOB_TOKEN")
    if job:
        return "JOB-TOKEN", job
    return None, None


def request(url, extra=None):
    """Build every outbound Request here, so ONE client identity reaches the edge.

    Both the verdict read and the `--probe` routes go through this: a UA set only on the pipelines
    call would leave `--probe` reporting a 1010-class red that no longer names the real client.
    """
    import urllib.request
    headers = {"User-Agent": UA}
    if extra:
        headers.update(extra)
    return urllib.request.Request(url, headers=headers)


def api_get(path):
    """GET one API path, return parsed JSON. Raises ApiError with a named cause."""
    if _FETCH is not None:
        return _FETCH(path)

    cmd = _api_cmd()
    if cmd:
        try:
            out = subprocess.run(cmd + [path], capture_output=True, text=True, timeout=120)
        except OSError as exc:
            raise ApiError("cannot run API command %r: %s" % (" ".join(cmd), exc))
        if out.returncode != 0:
            raise ApiError("API command %r failed (%d): %s"
                           % (" ".join(cmd), out.returncode, (out.stderr or out.stdout).strip()[:300]))
        try:
            return json.loads(out.stdout)
        except json.JSONDecodeError as exc:
            raise ApiError("API command returned non-JSON for %s: %s" % (path, exc))

    base = os.environ.get("CI_API_V4_URL", "").rstrip("/")
    header, token = credential()
    if not base or not token:
        raise ApiError("no API access: set GATE_VERDICT_API_CMD, or CI_API_V4_URL with "
                       "CI_JOB_TOKEN/GITLAB_TOKEN")
    import urllib.error

    req = request(base + path, {header: token})
    host = base.split("://", 1)[-1].split("/", 1)[0]

    # Route EXPLICITLY: the environment's NO_PROXY is wrong for this job, and by inheritance it
    # is wrong silently. `default: before_script` publishes
    #     NO_PROXY="gitlab,$CI_SERVER_HOST,localhost,127.0.0.1"
    # which is correct for every other job — they fetch code and crates and never call the API.
    # This is the first job that does, and CI_API_V4_URL's host IS $CI_SERVER_HOST, so a default
    # opener honoured that bypass, dialled the host directly, and got ECONNREFUSED on a runner
    # with no direct egress (job 65049, pipeline 5378).
    #
    # Clearing NO_PROXY is MANDATORY and it happens in the `gate-verdict` job script in
    # `.gitlab-ci.yml`, NOT here. An explicit ProxyHandler does NOT beat the bypass: urllib's
    # ProxyHandler.proxy_open opens with
    #     if req.host and proxy_bypass(req.host): return None
    # *before* it applies the proxy, so with an inherited NO_PROXY the "via proxy" route below
    # silently degrades to the same direct dial. Do not delete that `export NO_PROXY` line.
    #
    # What this function adds on top of the cleared NO_PROXY is NAMEABILITY, not reachability:
    # both routes are attempted, and when neither works the error names both causes instead of a
    # bare ECONNREFUSED that misattributes the fault to "no route". Direct goes first because a
    # route that works stays cheapest — do not "optimise" it to proxy-only, that drops local runs.
    proxy = (os.environ.get("HTTPS_PROXY") or os.environ.get("https_proxy")
             or os.environ.get("HTTP_PROXY") or os.environ.get("http_proxy"))
    routes = _routes(proxy)

    failures = []
    for label, opener in routes:
        try:
            with opener.open(req, timeout=60) as resp:
                return json.load(resp)
        except urllib.error.HTTPError as exc:
            # The host answered with a status: routing worked, and the status is the verdict's
            # input. Do not retry another route — an HTTPError is an answer, not a transport fault.
            # The answer is not always GitLab's: an egress proxy can answer 403 itself. Name the
            # responder (content-type + body snippet + x-request-id) so a red run says WHICH one.
            # AND a 403 on the JOB token is a CREDENTIAL answer, not a gate answer: name that too,
            # or the next reader diagnoses the gate instead of the token (job 66443's first red
            # did exactly that until the trace was read by hand).
            hint = ""
            if exc.code == 403 and header == "JOB-TOKEN":
                hint = (" — this run presented CI_JOB_TOKEN, whose allowlist does not cover "
                        "/pipelines; set GITLAB_TOKEN to a read_api project access token")
            raise ApiError("HTTP %d for %s %s (cause: %s; content-type: %s; request-id: %s; "
                           "body: %r)%s"
                           % (exc.code, path, label, exc.reason,
                              exc.headers.get("content-type", "?"),
                              exc.headers.get("x-request-id", "-"),
                              _snippet(exc), hint))
        except (urllib.error.URLError, json.JSONDecodeError, OSError) as exc:
            failures.append("%s: %s" % (label, exc))
    raise ApiError("request for %s on %s failed via every route (%s)"
                   % (path, host, "; ".join(failures)))


def _routes(proxy):
    """The ordered route list: direct first (cheapest when it works), then the egress proxy.
    The proxy label carries host:port only — its URL embeds credentials and this text lands in
    a CI trace."""
    import urllib.request
    routes = [("direct", urllib.request.build_opener(urllib.request.ProxyHandler({})))]
    if proxy:
        routes.append(("via proxy %s" % proxy.rsplit("@", 1)[-1],
                       urllib.request.build_opener(
                           urllib.request.ProxyHandler({"http": proxy, "https": proxy}))))
    return routes


def _snippet(exc, limit=200):
    """First `limit` bytes of an HTTPError body, single-line and printable. An error body is the
    only thing that tells 'GitLab denied this token' from 'a proxy blocked this path'."""
    try:
        raw = exc.read(limit)
    except Exception:
        return "<unreadable>"
    text = raw.decode("utf-8", "replace").replace("\n", " ").replace("\r", " ").strip()
    return text[:limit]


def probe():
    """--probe: name the API route WITHOUT claiming a verdict. Always exits 0.

    The gate cannot report a verdict it never got, and ERROR alone does not say WHO answered.
    Two reads separate the cases:
      1. /version with NO token — GitLab answers 401 JSON; an egress proxy answers its own page.
      2. the pipelines list WITH the configured token — the read the verdict actually needs.
    Each is tried on every route. Output is read-only and carries no secrets (host:port only,
    token never printed; the UA is printed because it is itself a discriminator — a default
    `Python-urllib` UA draws 403 "error code: 1010" from the edge before auth)."""
    import urllib.error
    base = os.environ.get("CI_API_V4_URL", "").rstrip("/")
    header, token = credential()  # same precedence as the verdict read, or the probe lies
    proxy = (os.environ.get("HTTPS_PROXY") or os.environ.get("https_proxy")
             or os.environ.get("HTTP_PROXY") or os.environ.get("http_proxy"))
    print("probe: base=%s token=%s ua=%s" % (base or "<unset>",
                                             "present" if token else "ABSENT", UA))
    if not base:
        print("probe: no CI_API_V4_URL — nothing to probe")
        return 0
    if os.environ.get("NO_PROXY") or os.environ.get("no_proxy"):
        print("probe: NO_PROXY=%s (must be loopback-only for the proxy route to apply)"
              % (os.environ.get("NO_PROXY") or os.environ.get("no_proxy")))
    cases = [("/version", None)]
    if token:
        cases.append(("/projects/%s/pipelines?per_page=1" % PROJECT_DEFAULT, token))
    for path, tok in cases:
        headers = {header: tok} if tok else {}
        for label, opener in _routes(proxy):
            req = request(base + path, headers)
            try:
                with opener.open(req, timeout=30) as resp:
                    print("probe: %-14s %-22s -> %d (content-type: %s)"
                          % (label, path.split("?")[0], resp.status,
                             resp.headers.get("content-type", "?")))
            except urllib.error.HTTPError as exc:
                print("probe: %-14s %-22s -> HTTP %d (cause: %s; content-type: %s; "
                      "request-id: %s; body: %r)"
                      % (label, path.split("?")[0], exc.code, exc.reason,
                         exc.headers.get("content-type", "?"),
                         exc.headers.get("x-request-id", "-"), _snippet(exc)))
            except (urllib.error.URLError, OSError) as exc:
                print("probe: %-14s %-22s -> transport failure: %s"
                      % (label, path.split("?")[0], exc))
    return 0


def api_paginate(path):
    """List endpoint with per_page/page; stops on a short page. Bounded to 20 pages."""
    sep = "&" if "?" in path else "?"
    items, page = [], 1
    while page <= 20:
        chunk = api_get("%s%sper_page=100&page=%d" % (path, sep, page))
        if not isinstance(chunk, list):
            raise ApiError("expected a JSON list from %s, got %s" % (path, type(chunk).__name__))
        items.extend(chunk)
        if len(chunk) < 100:
            break
        page += 1
    return items


def pipeline_jobs(project, pipeline_id):
    return api_paginate("/projects/%s/pipelines/%s/jobs" % (project, pipeline_id))


# --------------------------------------------------------------------------------------------------
# Classification
# --------------------------------------------------------------------------------------------------

def classify(job):
    """-> (state, exit_code, one-line cause). The cause is never generic: NO_VERDICT names why."""
    status = job.get("status")
    advisory = bool(job.get("allow_failure"))
    if status == "success":
        if advisory:
            return ("ADVISORY_PASS", ADVISORY_PASS,
                    "success with allow_failure: true — it ran and passed, but its failure would "
                    "not have blocked anything; an observation, not a gate verdict")
        return ("PASSED", PASSED, "the gate ran and passed")
    if status == "failed":
        if advisory:
            return ("ADVISORY_FAIL", ADVISORY_FAIL,
                    "failed with allow_failure: true — it ran and failed, and the pipeline stays "
                    "green; an observation, not a blocking verdict")
        return ("FAILED", FAILED, "the gate ran and failed")
    if status == "skipped":
        return ("NO_VERDICT", NO_VERDICT,
                "status=skipped — rules matched and the pipeline skipped it; nothing was measured")
    if status == "canceled":
        return ("NO_VERDICT", NO_VERDICT,
                "status=canceled — selection/supersede timing; nothing was measured")
    if status == "manual":
        return ("NO_VERDICT", NO_VERDICT,
                "status=manual — waiting for a human; nothing was measured")
    if status in ("created", "pending"):
        if job.get("started_at") is None:
            return ("IN_FLIGHT", IN_FLIGHT,
                    "status=%s, started_at is null — queued, not dispatched; no verdict yet" % status)
        return ("IN_FLIGHT", IN_FLIGHT, "status=%s — started but not terminal" % status)
    if status == "running":
        return ("IN_FLIGHT", IN_FLIGHT, "status=running — not terminal")
    return ("NO_VERDICT", NO_VERDICT, "status=%s — no verdict semantics" % status)


# --------------------------------------------------------------------------------------------------
# Coverage: has a release input moved past the verdict? (option 1 of #217)
# --------------------------------------------------------------------------------------------------

def _git(args, cwd):
    return subprocess.run(["git"] + args, cwd=cwd, capture_output=True, text=True)


def release_input_entries(ci_text):
    """The `changes:` list of `.release-inputs` in .gitlab-ci.yml. Raises on a shape we do not know.

    Two shapes are accepted, because the anchor was refactored (#367) and the older check read
    only the first:

      old — the rule and its key on one line:
          - changes: ["crates/**/*", ...]
      new — each rule anchored, the key on the following line:
          - &release-inputs-rule-changes
            changes: ["crates/**/*", ...]

    A block whose `changes:` key is absent at either shape still raises: the coverage verdict must
    never pass because the scope became unparseable (#217).
    """
    lines = ci_text.splitlines()
    start = next((i for i, line in enumerate(lines) if line.startswith(".release-inputs:")), None)
    if start is None:
        raise ValueError("no top-level `.release-inputs:` block in .gitlab-ci.yml")
    for line in lines[start + 1:]:
        if line and not line[0].isspace() and not line.startswith("#"):
            break  # the next top-level key: the block ended without a changes: line
        match = re.match(r"\s*(?:-\s*)?changes:\s*(\[.*\])\s*$", line)
        if match:
            return json.loads(match.group(1))
    raise ValueError("`.release-inputs:` has no `changes: [...]` line (neither `- changes: [...]` "
                     "nor an anchored rule's `changes: [...]`)")


def glob_matches(path, pattern):
    """GitLab `changes:` glob semantics for the shapes this repo uses (exact, dir/**/*, **)."""
    out, i = [], 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return re.match("^" + "".join(out) + "$", path) is not None


def check_coverage(verdict_sha, tip, cwd, entries=None):
    """-> (is_stale, explanation lines). Raises ValueError when the answer cannot be computed."""
    if verdict_sha == tip:
        return False, ["coverage: tip == verdict sha (%s); no movement" % tip[:8]]

    if _git(["cat-file", "-e", verdict_sha + "^{commit}"], cwd).returncode != 0:
        raise ValueError("verdict sha %s is not in this repository — fetch it, or pass --tip/-pipeline"
                         % verdict_sha)
    if _git(["cat-file", "-e", tip + "^{commit}"], cwd).returncode != 0:
        raise ValueError("tip %s is not in this repository" % tip)

    if _git(["merge-base", "--is-ancestor", verdict_sha, tip], cwd).returncode != 0:
        return True, ["coverage: STALE — %s is not an ancestor of %s (ref rewritten or diverged)"
                      % (verdict_sha[:8], tip[:8])]

    # `git log --name-only` (every commit in the range), not endpoint diff: a release input that was
    # changed and reverted still triggered a push pipeline on the way, so it counts as movement.
    log = _git(["log", "--format=", "--name-only", verdict_sha + ".." + tip], cwd)
    if log.returncode != 0:
        raise ValueError("git log %s..%s failed: %s" % (verdict_sha[:8], tip[:8], log.stderr.strip()))
    changed = []
    for line in log.stdout.splitlines():
        if line and line not in changed:
            changed.append(line)

    if entries is None:
        shown = _git(["show", tip + ":.gitlab-ci.yml"], cwd)
        if shown.returncode != 0:
            raise ValueError("no .gitlab-ci.yml at tip %s" % tip[:8])
        entries = release_input_entries(shown.stdout)

    hits = [path for path in changed if any(glob_matches(path, pat) for pat in entries)]
    if not hits:
        return False, ["coverage: %d changed path(s) between %s..%s; none touch a release input — "
                       "the verdict still covers the tip"
                       % (len(changed), verdict_sha[:8], tip[:8])]
    lines = ["coverage: STALE — %d release-input path(s) after the verdict sha:"
             % len(hits)]
    lines += ["  - " + path for path in hits[:12]]
    if len(hits) > 12:
        lines.append("  - ... %d more" % (len(hits) - 12))
    return True, lines


def resolve_tip(ref, cwd, explicit):
    if explicit:
        return explicit
    for candidate in ("refs/remotes/origin/" + ref, ref):
        out = _git(["rev-parse", "--verify", "--quiet", candidate], cwd)
        if out.returncode == 0:
            return out.stdout.strip()
    raise ValueError("cannot resolve ref %r to a commit in %s" % (ref, cwd))


# --------------------------------------------------------------------------------------------------
# Evaluation
# --------------------------------------------------------------------------------------------------

def describe_pipeline(pipeline):
    return "pipeline %s (%s, sha %s, %s, created %s)" % (
        pipeline.get("id"), pipeline.get("status"), (pipeline.get("sha") or "")[:8],
        pipeline.get("ref"), pipeline.get("created_at"))


def report_gate(gate, pipeline, job, state, code, cause, extra):
    print("gate: %s" % gate)
    print("  %s" % describe_pipeline(pipeline))
    if job is None:
        print("  gate job: ABSENT from the job inventory")
    else:
        started = job.get("started_at")
        print("  gate job: %s status=%s allow_failure=%s%s" % (
            job.get("id"), job.get("status"), str(bool(job.get("allow_failure"))).lower(),
            (" started_at=%s" % started) if started else " started_at=null"))
    for line in extra:
        print("  %s" % line)
    print("  VERDICT: %s — %s" % (state, cause))
    return code


def last_completed(project, ref, gate, skip_pipeline_id, limit=10):
    """Walk older pipelines for context only (never changes the verdict). Bounded: 10 pipelines."""
    pipes = api_paginate("/projects/%s/pipelines?ref=%s&order_by=id&sort=desc" % (project, ref))
    for pipeline in pipes[:limit]:
        if pipeline.get("id") == skip_pipeline_id:
            continue
        for job in pipeline_jobs(project, pipeline["id"]):
            if job.get("name") != gate:
                continue
            state, code, _ = classify(job)
            if code in (PASSED, FAILED, ADVISORY_PASS, ADVISORY_FAIL):
                return pipeline, job, state
            break
    return None


def evaluate_gate(gate, args):
    project = args.project

    if args.pipeline:
        pipeline = api_get("/projects/%s/pipelines/%s" % (project, args.pipeline))
        jobs = pipeline_jobs(project, args.pipeline)
        job = next((j for j in jobs if j.get("name") == gate), None)
        if job is None:
            if not jobs:
                return report_gate(gate, pipeline, None, "NO_VERDICT", NO_VERDICT,
                                   "the pipeline has no jobs at all (invalid config or canceled "
                                   "before creation); nothing was measured", [])
            return report_gate(
                gate, pipeline, None, "NEVER_RAN", NEVER_RAN,
                "the gate job is not in this pipeline's inventory. Cause is NOT established from "
                "inventory alone: rules did not match, or the pipeline was canceled before the job "
                "was created (p5190/p5194). Ref-mode plus the coverage test is what distinguishes them",
                ["job inventory: %d job(s), none named %s" % (len(jobs), gate)])
        state, code, cause = classify(job)
        return report_gate(gate, pipeline, job, state, code, cause,
                           ["mode: --pipeline %s (historical; coverage not asserted)" % args.pipeline])

    pipelines = api_paginate("/projects/%s/pipelines?ref=%s&order_by=id&sort=desc" % (
        project, args.ref))
    pipelines = pipelines[:args.max_pipelines]
    saw_any_job = False

    for pipeline in pipelines:
        jobs = pipeline_jobs(project, pipeline["id"])
        if jobs:
            saw_any_job = True
        job = next((j for j in jobs if j.get("name") == gate), None)
        if job is None:
            continue

        state, code, cause = classify(job)
        extra = []

        if code == PASSED:
            tip = resolve_tip(args.ref, args.cwd, args.tip)
            try:
                stale, lines = check_coverage(pipeline.get("sha"), tip, args.cwd)
            except ValueError as exc:
                return report_gate(gate, pipeline, job, "ERROR", ERROR,
                                   "cannot verify coverage: %s" % exc, extra)
            extra += lines
            if stale:
                extra.append("fix: a release-input pipeline must run this gate to completion "
                             "before the tree is certified")
                return report_gate(gate, pipeline, job, "STALE", STALE,
                                   "the newest gate verdict predates a release-input change", extra)
            return report_gate(gate, pipeline, job, state, code, cause, extra)

        if code in (NO_VERDICT, IN_FLIGHT):
            context = last_completed(project, args.ref, gate, pipeline["id"], min(args.max_pipelines, 10))
            if context:
                p, j, s = context
                extra.append("context: last completed verdict was %s (%s) at %s sha %s — %s"
                             % (s, j.get("id"), p.get("id"), (p.get("sha") or "")[:8],
                                "still not a verdict for the newest release-input change"))
        return report_gate(gate, pipeline, job, state, code, cause, extra)

    if not saw_any_job:
        return report_gate(gate, {"id": "-", "status": "?", "ref": args.ref, "sha": "", "created_at": "-"},
                           None, "ERROR", ERROR,
                           "the API returned no jobs for any of the %d pipeline(s) examined — that is "
                           "an API/creation failure, not evidence of absence" % len(pipelines), [])
    return report_gate(gate, {"id": "-", "status": "%d pipeline(s) examined" % len(pipelines),
                              "ref": args.ref, "sha": "", "created_at": "-"},
                       None, "NEVER_RAN", NEVER_RAN,
                       "no pipeline on %s contains the gate — it has never run there" % args.ref, [])


# --------------------------------------------------------------------------------------------------
# Recording fixtures (so acceptance does not rot with the live board)
# --------------------------------------------------------------------------------------------------

def record(args):
    if not args.pipeline:
        raise SystemExit("--record needs --pipeline <id>")
    if not args.slug and not args.gate:
        raise SystemExit("--record needs --slug or --gate (for the default file name)")
    pipeline = api_get("/projects/%s/pipelines/%s" % (args.project, args.pipeline))
    jobs = pipeline_jobs(args.project, args.pipeline)
    keep = [{k: j.get(k) for k in
             ("id", "name", "status", "allow_failure", "created_at", "started_at", "finished_at")}
            for j in jobs]
    fixture = {
        "recorded": {
            "observed_at": args.observed_at,
            "project": int(args.project),
            "endpoint": "/projects/%s/pipelines/%s/jobs?per_page=100" % (args.project, args.pipeline),
            "note": args.note,
        },
        "pipeline": {k: pipeline.get(k) for k in
                     ("id", "status", "ref", "sha", "created_at", "source")},
        "jobs": keep,
    }
    FIXTURES.mkdir(exist_ok=True)
    name = args.slug or ("p%s-%s" % (args.pipeline, args.gate.replace("/", "-")))
    path = FIXTURES / (name + ".json")
    path.write_text(json.dumps(fixture, indent=1, sort_keys=False) + "\n")
    print("recorded %s (%d jobs; pipeline %s %s)" % (
        path, len(keep), args.pipeline, pipeline.get("status")))


# --------------------------------------------------------------------------------------------------
# Self-test: every branch, from recorded job lists; coverage from a throwaway git repo
# --------------------------------------------------------------------------------------------------

def _fixture(name):
    return json.loads((FIXTURES / (name + ".json")).read_text())


def _synthetic_af_success():
    """No live success+allow_failure job existed in the 500 newest jobs on 2026-10-21; this is a
    labelled control built from the real m8-gate-staleness shape (allow_failure: true)."""
    return {
        "recorded": {"observed_at": "SYNTHETIC-CONTROL", "project": 13,
                     "endpoint": "(synthetic)", "note": "allow_failure:true + success; control"},
        "pipeline": {"id": 9001, "status": "success", "ref": "main", "sha": "0" * 40,
                     "created_at": "2026-10-21T00:00:00Z", "source": "push"},
        "jobs": [{"id": 1, "name": "surface-coverage-gate", "status": "success",
                  "allow_failure": True, "created_at": None, "started_at": None,
                  "finished_at": None}],
    }


def _fixture_fetcher(scenario):
    """Serve the API paths evaluate_gate asks for, from a scenario dict."""
    def fetch(path):
        base = path.split("?", 1)[0]
        if "/pipelines/" in base and base.endswith("/jobs"):
            pid = int(base.split("/pipelines/")[1].split("/")[0])
            return scenario["jobs"][pid]
        if scenario.get("one") is not None and base.endswith("/pipelines/%s" % scenario["one"]):
            return scenario["pipeline"]
        if "/pipelines?" in path:
            return scenario["pipelines"]
        raise AssertionError("self-test fetcher asked for an unexpected path: " + path)
    return fetch


def _run_scenario(scenario, gate, args):
    global _FETCH
    _FETCH = _fixture_fetcher(scenario)
    try:
        return evaluate_gate(gate, args)
    finally:
        _FETCH = None


def self_test(argv):
    global _FETCH
    import io
    import tempfile
    from contextlib import redirect_stdout

    fails = 0
    print("gate-verdict self-test: fixtures recorded %s" % (
        _fixture("p4136-absent")["recorded"]["observed_at"]))

    def expect(name, want, gate, pipeline_fixtures, extra_args=None, one=None):
        nonlocal fails
        jobs = {}
        pipes = []
        one_pipeline = None
        for fixture in pipeline_fixtures:
            jobs[fixture["pipeline"]["id"]] = fixture["jobs"]
            pipes.append(fixture["pipeline"])
            if one is not None and fixture["pipeline"]["id"] == one:
                one_pipeline = fixture["pipeline"]
        scenario = {"pipelines": pipes, "jobs": jobs, "one": one, "pipeline": one_pipeline}
        args = argparse.Namespace(project="13", ref="main", tip=None, cwd=os.getcwd(),
                                  max_pipelines=50, pipeline=None)
        if extra_args:
            args.__dict__.update(extra_args)
        buf = io.StringIO()
        with redirect_stdout(buf):
            got = _run_scenario(scenario, gate, args)
        out = buf.getvalue()
        if got != want:
            print("  FAIL: %s — want exit %d, got %d\n%s" % (name, want, got, out))
            fails += 1
        else:
            print("  ok:   %s (exit %d)" % (name, got))
        return out

    p4136, p4158, p4127 = _fixture("p4136-absent"), _fixture("p4158-absent"), _fixture("p4127-failed")
    p5246, p5296 = _fixture("p5246-passed"), _fixture("p5296-passed")
    p5313 = _fixture("p5313-created")
    p5214 = _fixture("p5214-canceled-conformance")
    p5299 = _fixture("p5299-skipped")
    p5305 = _fixture("p5305-canceled-gate")
    af_fail = _fixture("p5246-af-failed")
    af_pass = _synthetic_af_success()

    # The incident: the newest main pipeline is GREEN and does not contain the gate; the newest one
    # that does contain it is RED. This must be FAILED, not "green".
    out = expect("4136/4158 green + 4127 red -> FAILED (the #217 incident)", FAILED,
                 "surface-coverage-gate", [p4158, p4136, p4127])
    if "4127" not in out or "failed" not in out:
        print("  FAIL: the FAILED report does not name pipeline 4127"); fails += 1

    # Ran and passed, tip == verdict sha -> PASSED.
    expect("5246 passed, tip == sha -> PASSED", PASSED, "vendor-voice-gate", [p5246],
           {"tip": p5246["pipeline"]["sha"]})
    expect("5296 passed, tip == sha -> PASSED", PASSED, "surface-coverage-gate", [p5296],
           {"tip": p5296["pipeline"]["sha"]})

    # No pipeline on the ref ever contains the gate -> NEVER_RAN (not PASSED).
    out = expect("no containing pipeline -> NEVER_RAN", NEVER_RAN, "surface-coverage-gate", [p4136])
    if "never run" not in out:
        print("  FAIL: NEVER_RAN does not say the gate never ran"); fails += 1

    # Queued, started_at null -> IN_FLIGHT, and the cause is named.
    out = expect("created/started_at null -> IN_FLIGHT", IN_FLIGHT, "surface-coverage-gate", [p5313])
    if "started_at is null" not in out:
        print("  FAIL: IN_FLIGHT does not name the queue cause"); fails += 1

    # Canceled and skipped are both NO_VERDICT but must NOT share a message.
    out_c = expect("canceled gate -> NO_VERDICT", NO_VERDICT, "surface-coverage-gate", [p5305])
    out_s = expect("skipped gate -> NO_VERDICT", NO_VERDICT, "surface-coverage-gate", [p5299])
    if "canceled" not in out_c or "supersede timing" not in out_c:
        print("  FAIL: canceled NO_VERDICT does not name its cause"); fails += 1
    if "skipped" not in out_s or "nothing was measured" not in out_s:
        print("  FAIL: skipped NO_VERDICT does not name its cause"); fails += 1
    if out_c.strip() == out_s.strip():
        print("  FAIL: canceled and skipped produced the same message"); fails += 1

    # The gate row vs the pipeline row: conformance canceled in 5214, the two gates still passed.
    expect("5214 conformance canceled -> NO_VERDICT", NO_VERDICT, "conformance", [p5214])
    expect("5214 gates still PASSED despite pipeline canceled", PASSED, "vendor-voice-gate", [p5214],
           {"tip": p5214["pipeline"]["sha"]})

    # allow_failure: the call is a distinct value, never PASSED/FAILED.
    out_ap = expect("success + allow_failure -> ADVISORY_PASS", ADVISORY_PASS,
                    "surface-coverage-gate", [af_pass],
                    {"tip": af_pass["pipeline"]["sha"]})
    out_af = expect("failed + allow_failure -> ADVISORY_FAIL", ADVISORY_FAIL,
                    "m8-gate-staleness", [af_fail])
    if "not a gate verdict" not in out_ap:
        print("  FAIL: ADVISORY_PASS does not say it is not a gate verdict"); fails += 1
    if "not a blocking verdict" not in out_af:
        print("  FAIL: ADVISORY_FAIL does not say it is not a blocking verdict"); fails += 1

    # --pipeline on a tree where the gate did not run: NEVER_RAN with both causes named.
    out_p = expect("--pipeline 4136 -> NEVER_RAN, both causes named", NEVER_RAN,
                   "surface-coverage-gate", [p4136], {"pipeline": 4136}, one=4136)
    if "rules did not match" not in out_p or "canceled before" not in out_p:
        print("  FAIL: --pipeline NEVER_RAN does not name both absence causes"); fails += 1

    # Empty inventory everywhere must be ERROR, never NEVER_RAN (the vacuous-pass guard).
    empty = {"pipelines": [{"id": 8001, "status": "failed", "ref": "main", "sha": "1" * 40,
                            "created_at": "x"}], "jobs": {8001: []}, "one": None}
    _FETCH = _fixture_fetcher(empty)
    buf = io.StringIO()
    with redirect_stdout(buf):
        got = evaluate_gate("vendor-voice-gate", argparse.Namespace(
            project="13", ref="main", tip=None, cwd=os.getcwd(), max_pipelines=50, pipeline=None))
    _FETCH = None
    if got != ERROR:
        print("  FAIL: an all-empty job inventory must be ERROR, got %d" % got); fails += 1
    else:
        print("  ok:   empty inventory everywhere -> ERROR (not NEVER_RAN)")

    # An HTTPError's BODY must reach the message: on a 403 the body is what tells "GitLab denied
    # the token" from "an egress proxy blocked the path" — the ambiguity that made job 66443's
    # ERROR classifiable only by inference.
    import io
    import urllib.error
    he = urllib.error.HTTPError("http://x/api/v4/version", 403, "Forbidden",
                                {"content-type": "text/html"},
                                io.BytesIO(b"<p>Blocked by policy</p>\n"))
    snip = _snippet(he)
    if "Blocked by policy" not in snip or "\n" in snip:
        print("  FAIL: HTTPError body not captured single-line (%r)" % snip); fails += 1
    else:
        print("  ok:   HTTPError body captured single-line (proxy denial stays nameable)")

    # The `.release-inputs` parser must read BOTH anchor shapes (old single-line rule, new
    # per-rule anchors), and must still RAISE — never return an empty/made-up scope — when the
    # changes: key is gone. A blanket-accept here would silently blind every coverage verdict.
    parser_cases = [
        ("old shape",
         '.release-inputs: &release-inputs\n'
         '  - changes: ["crates/**/*", "scripts/release.sh", ".gitlab-ci.yml"]\n'
         'build:\n  rules: *release-inputs\n',
         ["crates/**/*", "scripts/release.sh", ".gitlab-ci.yml"]),
        ("new per-rule-anchored shape",
         '.release-inputs: &release-inputs\n'
         '  - &release-inputs-rule-draft\n'
         '    if: \'$CI_MERGE_REQUEST_DRAFT == "true"\'\n'
         '    when: never\n'
         '  - &release-inputs-rule-tag\n'
         "    if: '$CI_COMMIT_TAG'\n"
         '  - &release-inputs-rule-changes\n'
         '    changes: ["crates/**/*", "bench/**/*", ".gitlab-ci.yml"]\n'
         '\n'
         '.judge-inputs: &judge-inputs\n'
         '  - changes: ["NOT-RELEASE"]\n',
         ["crates/**/*", "bench/**/*", ".gitlab-ci.yml"]),
    ]
    for label, text, want in parser_cases:
        got = release_input_entries(text)
        if got != want:
            print("  FAIL: release_input_entries(%s) -> %r, want %r" % (label, got, want))
            fails += 1
        else:
            print("  ok:   release_input_entries reads the %s (%d paths%s)"
                  % (label, len(got), ", stops at the next top-level key" if label.startswith("new") else ""))
    # Planted negative: the NEW shape with its changes: line deleted must still raise.
    try:
        release_input_entries(
            '.release-inputs: &release-inputs\n'
            '  - &release-inputs-rule-changes\n'
            '    if: \'$CI_COMMIT_TAG\'\n'
            'build:\n  rules: *release-inputs\n')
        print("  FAIL: a `.release-inputs:` without a changes: line did not raise"); fails += 1
    except ValueError:
        print("  ok:   `.release-inputs:` with no changes: line -> ERROR (raises), not an empty scope")

    # Coverage: a throwaway repo. PASSED across a docs change; STALE across a crates change.
    tmp = tempfile.mkdtemp(prefix="gate-verdict-")
    try:
        env = dict(os.environ, GIT_AUTHOR_NAME="gv", GIT_AUTHOR_EMAIL="gv@test",
                   GIT_COMMITTER_NAME="gv", GIT_COMMITTER_EMAIL="gv@test")
        def g(*a):
            subprocess.run(["git"] + list(a), cwd=tmp, check=True, env=env,
                           capture_output=True, text=True)
        g("init", "-q")
        (Path(tmp) / ".gitlab-ci.yml").write_text(
            '.release-inputs: &release-inputs\n'
            '  - changes: ["crates/**/*", "scripts/release.sh", ".gitlab-ci.yml"]\n')
        (Path(tmp) / "README.md").write_text("x\n")
        g("add", "-A"); g("commit", "-qm", "v1")
        v1 = subprocess.run(["git", "rev-parse", "HEAD"], cwd=tmp, capture_output=True,
                            text=True).stdout.strip()
        (Path(tmp) / "docs.md").write_text("docs\n")
        g("add", "-A"); g("commit", "-qm", "docs only")
        docs = subprocess.run(["git", "rev-parse", "HEAD"], cwd=tmp, capture_output=True,
                              text=True).stdout.strip()
        stale, lines = check_coverage(v1, docs, tmp)
        if stale:
            print("  FAIL: a docs-only advance was scored STALE"); fails += 1
        else:
            print("  ok:   docs-only advance -> coverage still valid")
        (Path(tmp) / "crates").mkdir()
        (Path(tmp) / "crates" / "x.rs").write_text("fn x() {}\n")
        g("add", "-A"); g("commit", "-qm", "release input")
        tip = subprocess.run(["git", "rev-parse", "HEAD"], cwd=tmp, capture_output=True,
                             text=True).stdout.strip()
        stale, lines = check_coverage(v1, tip, tmp)
        if not stale or not any("crates/x.rs" in l for l in lines):
            print("  FAIL: a crates change after the verdict was not scored STALE"); fails += 1
        else:
            print("  ok:   release-input advance -> STALE (crates/x.rs named)")
        # Unknown sha must be an error, never a pass.
        try:
            check_coverage("f" * 40, tip, tmp)
            print("  FAIL: an unknown verdict sha did not raise"); fails += 1
        except ValueError:
            print("  ok:   unknown sha -> ERROR (raises), not PASSED")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    # Credential precedence. In CI `CI_JOB_TOKEN` is ALWAYS set, so a plain `or` chain means an
    # explicit GITLAB_TOKEN can never take effect: the 403 that first surfaced this (job 66443,
    # pipeline 5436, main ae8e33ed) is now attributed to the edge UA ban, not to the token — but
    # the precedence is still required, because the header is chosen by *which* credential wins
    # and the two credentials are not interchangeable.
    cred_cases = [
        ({}, (None, None)),
        ({"CI_JOB_TOKEN": "jt"}, ("JOB-TOKEN", "jt")),
        ({"GITLAB_TOKEN": "pt"}, ("PRIVATE-TOKEN", "pt")),
        ({"CI_JOB_TOKEN": "jt", "GITLAB_TOKEN": "pt"}, ("PRIVATE-TOKEN", "pt")),
    ]
    for env, want in cred_cases:
        got = credential(env)
        if got != want:
            print("  FAIL: credential for %s -> %r, want %r"
                  % (sorted(env) or "no env", got, want)); fails += 1
        else:
            print("  ok:   credential %s -> %s" % ("+".join(sorted(env)) or "none", want[0]))

    # Client identity. The edge in front of this GitLab answers urllib's DEFAULT UA with 403
    # "error code: 1010" BEFORE auth, so a correct token can never show up in a trace. Assert the
    # helper actually carries the explicit UA — a request built anywhere else would regress it.
    got_ua = request("https://example.invalid/x").get_header("User-agent")
    if got_ua != UA:
        print("  FAIL: request() UA is %r, want %r" % (got_ua, UA)); fails += 1
    else:
        print("  ok:   request() carries UA %r (never urllib's default)" % UA)
    if "urllib" in UA.lower():
        print("  FAIL: UA %r still names urllib — the edge bans that signature" % UA); fails += 1

    if fails:
        print("SELF-TEST FAIL: %d case(s)" % fails)
        return 1
    print("SELF-TEST PASS: PASSED/FAILED/NEVER_RAN/NO_VERDICT(skipped|canceled)/IN_FLIGHT/STALE/"
          "ERROR/ADVISORY_PASS/ADVISORY_FAIL all reachable.")
    return 0


# --------------------------------------------------------------------------------------------------

def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    parser = argparse.ArgumentParser(description="Did the gate run and pass, or never run? (#217)")
    parser.add_argument("--gate", help="job name, e.g. surface-coverage-gate")
    parser.add_argument("--ref", default=REF_DEFAULT)
    parser.add_argument("--project", default=PROJECT_DEFAULT)
    parser.add_argument("--pipeline", type=int, help="evaluate this pipeline (historical; no coverage)")
    parser.add_argument("--tip", help="coverage tip sha (default: resolve --ref in the current repo)")
    parser.add_argument("--max-pipelines", type=int, default=50)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--probe", action="store_true",
                        help="name the API route (who answers, which status); never a verdict")
    parser.add_argument("--record", action="store_true", help="record a fixture from --pipeline")
    parser.add_argument("--slug", help="fixture file name (default p<id>-<gate>)")
    parser.add_argument("--note", default="", help="fixture note")
    parser.add_argument("--observed-at", default="unknown", help="fixture observation timestamp")
    args = parser.parse_args(argv)
    args.cwd = os.getcwd()

    if args.self_test:
        return self_test(argv)
    if args.probe:
        return probe()
    if not args.gate and not args.record:
        parser.error("--gate is required (or --self-test)")

    try:
        if args.record:
            record(args)
            return 0
        return evaluate_gate(args.gate, args)
    except ApiError as exc:
        print("VERDICT: ERROR — %s" % exc)
        return ERROR
    except ValueError as exc:
        print("VERDICT: ERROR — %s" % exc)
        return ERROR


if __name__ == "__main__":
    sys.exit(main())
