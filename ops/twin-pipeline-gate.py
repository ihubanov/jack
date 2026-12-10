#!/usr/bin/env python3
"""Twin-pipeline gate (#631, part of #367): assert no branch pipeline exists for a commit that has an MR.

## The defect this asserts against

`.gitlab-ci.yml`'s `workflow:` block already suppresses the duplicate: a non-default branch push
creates NO pipeline, and an `api` branch build is refused when `CI_OPEN_MERGE_REQUESTS` is non-empty.
That suppression is a RULE, and a rule is only as good as its last edit. Before #367 the same
duplicate was measured at 22 of 38 recent commits (~2x runner cost), and the pair alive at the
moment #367 was written — p7250 (push, `af26b8a3`) + p7251 (same sha, MR) — was 47 job rows for one
commit. `auto_cancel` cannot collapse that pair because they are DIFFERENT refs.

Nothing asserted the rule. The next edit to `workflow:` could reintroduce the twin silently, and
per #204 a bad `workflow:` block creates ZERO pipelines everywhere, which is a strictly worse
failure than a red one. This gate is the assertion for both.

## The rule, and why sha-pairing IS the "open MR" test

A branch pipeline is a twin when its commit ALSO has a merge-request pipeline. That is exactly the
question the operator asked, and it needs no MR API call:

  * GitLab only creates a `merge_request_event` pipeline for a commit that is an MR head. So an MR
    pipeline for sha X is PROOF that an MR existed for X at the time.
  * The window is recent, so that MR is the open one in any sense the rule cares about. An MR that
    closed a minute later does not make the duplicate branch build retroactively free — the runner
    already paid for it.

Reading the MR list instead would mean a second API surface, a pagination loop, and a race between
"was it open then" and "is it closed now". Pairing on the sha the API already returns is direct
evidence with no race.

## What is NOT a twin (each is an arm of the self-test)

  * the DEFAULT branch (`main`) — its push pipeline is the post-merge verification of the whole
    tree, not a duplicate of an MR.
  * a TAG pipeline — `CI_COMMIT_BRANCH` is unset on tags; without one a release would not build.
  * a `schedule` pipeline — board-sync and friends run on a schedule by design.
  * a branch with NO MR pipeline for its sha — a branch whose MR does not exist yet is ALLOWED a
    pipeline (`web` / `api` / `schedule`); that is the escape hatch #367 preserved, not a defect.
  * a SKIPPED branch pipeline (`ci.skip`, status `skipped`, no jobs run) beside its MR pipeline —
    it cost the runner nothing, so it is not a second payment for the commit (#921). A sha needs a
    branch pipeline that actually ran before it is a twin.

## The second failure: ZERO pipelines (#204)

A window that contains no pipelines at all is not a clean window — it is the signature of a broken
`workflow:` block, which creates no pipelines anywhere and shows a green-ish empty state. The gate
FAILS LOUDLY on it rather than reporting "0 twins, pass". A vacuous pass is the failure mode this
whole gate exists to deny, so it is a first-class arm.

A window that is non-empty but has no MR pipeline is also suspicious for the same reason (the MR
pipeline is the only ref that gates a merge), so it is reported as a distinct CONFIG-SUSPECT red
naming the cause, rather than folded into the twin count.

## Credentials and redaction

The API base is `GITLAB_API`, then `CI_API_V4_URL` — the `ops/ci-baseline.py` / `ops/ci-watch.py`
contract, kept identical on purpose so one set of habits works everywhere. The token is
`GITLAB_TOKEN`, then `CI_JOB_TOKEN`, then the GitLab line in `~/.git-credentials` read in-process
(#486). It reaches curl as a `-K` config on STDIN, never on a command line and never on disk.
NEITHER the host NOR the token is ever printed: a fetch error names the failure, not the credential.

## Usage

  ops/twin-pipeline-gate.py                 # live window from the API; PASS(0) / FAIL(1) / FETCH-FAIL(2)
  ops/twin-pipeline-gate.py --window 20     # how many recent pipelines to pull (default 100)
  ops/twin-pipeline-gate.py --self-test     # recorded fixtures: clean GREENs, twin REDs, zero REDs

`--self-test` runs the REAL analysis path over `ops/twin-pipeline-fixtures/` with the network stubbed,
so it proves RED is reachable rather than merely quiet. A check only ever seen to pass is a claim.
"""

import argparse
import json
import os
import subprocess
import sys

PROJECT_DEFAULT = os.environ.get("CI_PROJECT_ID", "13")
UA = "jack-twin-pipeline-gate/1.0"
DEFAULT_BRANCH = os.environ.get("JACK_DEFAULT_BRANCH", "main")
FIXTURES = os.path.join(os.path.dirname(os.path.abspath(__file__)), "twin-pipeline-fixtures")

EXIT_PASS, EXIT_RED, EXIT_FETCH = 0, 1, 2


# --------------------------------------------------------------------------------------------------
# credentials — the ci-baseline / ci-watch contract, kept identical on purpose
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
                "twin-pipeline-gate: REFUSING to use %s — that is the #106 redaction placeholder, "
                "and every call against it fails. Export GITLAB_API=<https://host/api/v4>." % var)
        return value
    raise SystemExit(
        "twin-pipeline-gate: REFUSING to guess an API base — neither GITLAB_API nor CI_API_V4_URL is "
        "set. A gate that cannot read must say so, not report a clean window. "
        "Export GITLAB_API=<https://host/api/v4>.")


def _credential_from_lines(lines):
    """(host, token) from credential-line text — `https://user:TOKEN@host` or `https://TOKEN@host`.

    A pure function so the self-test proves both shapes without touching a file. The host is never
    baked into the source (#106): it is read at runtime from the operator's own file.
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
    """The curl -K config TEXT, fed to curl on STDIN (`-K -`): no temp file, no secret in argv (#486)."""
    header, tok = credential(environ, local_path)
    if not tok:
        raise SystemExit("twin-pipeline-gate: no credential — set GITLAB_TOKEN (read_api), "
                         "CI_JOB_TOKEN, or a GitLab line in ~/.git-credentials.")
    return 'header = "%s: %s"\n' % (header, tok)


class FetchFailure(Exception):
    """A failed fetch is LOUD. It is never coerced to an empty window (a vacuous pass)."""


_FETCH = None   # installed by --self-test: path -> parsed JSON. None means "go to the network".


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


# --------------------------------------------------------------------------------------------------
# classification — the whole rule, in one place, so the self-test exercises the real thing
# --------------------------------------------------------------------------------------------------


def is_mr_pipeline(row):
    """True for a merge-request pipeline. Source is authoritative; the ref is a belt-and-braces arm."""
    return (row.get("source") == "merge_request_event"
            or str(row.get("ref") or "").startswith("refs/merge-requests/"))


def is_tag_pipeline(row):
    return str(row.get("ref") or "").startswith("refs/tags/")


def is_default_branch(row, default=DEFAULT_BRANCH):
    return row.get("ref") == default


def is_branch_pipeline(row):
    """A pipeline that is neither an MR, nor the default branch, nor a tag."""
    ref = str(row.get("ref") or "")
    if not ref or is_mr_pipeline(row) or is_tag_pipeline(row):
        return False
    return not is_default_branch(row)


def is_skipped(row):
    """True for a pipeline that ran no jobs at all. `ci.skip` collapses it to status `skipped`."""
    return row.get("status") == "skipped"


def ran_no_jobs(rows):
    """True when EVERY row here is skipped — i.e. the pair paid the runner nothing for it."""
    return all(is_skipped(r) for r in rows)


def find_twins(rows, default=DEFAULT_BRANCH):
    """[(sha, [branch rows], [mr rows])] for every sha carrying BOTH a branch and an MR pipeline.

    A branch pipeline counts only if it actually RAN. A `ci.skip` push collapses to status
    `skipped` and executes no jobs, so pairing it with the MR pipeline charges the runner twice for
    one commit on paper and once in fact — the gate went RED on exactly that (#921). The skipped
    row is dropped from the pair, so a sha left with no live branch pipeline is not a twin; if the
    same sha also carries a real branch pipeline, that one still pairs.
    """
    by_sha = {}
    for row in rows:
        sha = row.get("sha")
        if not sha:
            continue
        slot = by_sha.setdefault(sha, {"branch": [], "mr": []})
        if is_mr_pipeline(row):
            slot["mr"].append(row)
        elif is_branch_pipeline(row):
            slot["branch"].append(row)
    pairs = []
    for sha, slot in sorted(by_sha.items()):
        # Drop the skipped rows: they ran no jobs and are the arm #921 rules out.
        live = [r for r in slot["branch"] if not is_skipped(r)]
        if live and slot["mr"]:
            pairs.append((sha, live, slot["mr"]))
    return pairs


def _describe(rows):
    """One line per pipeline: id, ref, source, status. No host, no token — these are public fields."""
    return ", ".join("!p%s %s (%s, %s)" % (r.get("id"), r.get("ref"), r.get("source"), r.get("status"))
                     for r in rows)


def analyse(rows, default=DEFAULT_BRANCH, window=None):
    """Return (exit_code, [lines]). The single analysis path the live run and --self-test share."""
    lines = []
    total = len(rows)
    mr_count = sum(1 for r in rows if is_mr_pipeline(r))
    branch_count = sum(1 for r in rows if is_branch_pipeline(r))
    where = "of the last %d pipeline(s)" % window if window else "of %d pipeline(s)" % total
    lines.append("window: %d pipeline(s) — %d merge-request, %d non-default branch, %d main/tag/other"
                 % (total, mr_count, branch_count, total - mr_count - branch_count))

    # ---- arm 1: ZERO pipelines. The #204 signature, and the worst failure of the three. ----------
    if total == 0:
        lines.append("")
        lines.append("RED (#204): the window has ZERO pipelines %s." % where)
        lines.append("  An empty window is NOT a clean window. A broken `workflow:` block creates no")
        lines.append("  pipelines at all — for every ref, every branch, every MR. That failure is")
        lines.append("  strictly worse than a red pipeline, because there is no red to look at.")
        lines.append("  Check `.gitlab-ci.yml` `workflow:rules:` first: a rule that matches nothing,")
        lines.append("  or a `when: never` that is too broad, produces exactly this.")
        return EXIT_RED, lines

    # ---- arm 2: no MR pipeline in a non-empty window. Same config suspect, narrower evidence. ----
    if mr_count == 0:
        lines.append("")
        lines.append("RED (config-suspect): %d pipeline(s) but NOT ONE merge-request pipeline %s."
                     % (total, where))
        lines.append("  The MR pipeline is the only ref that gates a merge, so a window without one")
        lines.append("  is not evidence that the twin rule works — it is evidence the rule that")
        lines.append("  CREATES MR pipelines is broken. This is the #204 family: zero of a kind.")
        return EXIT_RED, lines

    # ---- arm 3: the twins themselves. ------------------------------------------------------------
    twins = find_twins(rows, default=default)
    if twins:
        lines.append("")
        lines.append("RED: %d commit(s) in this window have BOTH a branch pipeline and an MR pipeline."
                     % len(twins))
        lines.append("  `workflow:rules` is supposed to make a non-default branch push create NO")
        lines.append("  pipeline. A pair here means it did not, and the runner paid twice for one commit.")
        for sha, branch_rows, mr_rows in twins:
            lines.append("")
            lines.append("  sha %s" % sha)
            lines.append("    branch: %s" % _describe(branch_rows))
            lines.append("    mr    : %s" % _describe(mr_rows))
        lines.append("")
        lines.append("  If a lane deliberately forced a branch build, it must pass")
        lines.append("  JACK_FORCE_PIPELINE=true in the trigger body (see `workflow:rules`); that")
        lines.append("  opt-in is the only sanctioned way to get this pair.")
        return EXIT_RED, lines

    lines.append("PASS: no commit in this window carries both a branch and an MR pipeline.")
    lines.append("      %d distinct commit(s) checked; the twin rule (#367) is holding." %
                 len({r.get("sha") for r in rows if r.get("sha")}))
    return EXIT_PASS, lines


# --------------------------------------------------------------------------------------------------
# live window
# --------------------------------------------------------------------------------------------------


def fetch_window(window=100, project=PROJECT_DEFAULT):
    """The most recent `window` pipelines, newest first. Read-only; one request, no pagination loop."""
    path = "/pipelines?per_page=%d&order_by=id&sort=desc" % window
    rows = api_get(path, project=project)
    if not isinstance(rows, list):
        raise FetchFailure("pipelines endpoint did not return a list (%r)" % type(rows).__name__)
    return rows


# --------------------------------------------------------------------------------------------------
# self-test — the RED branches must be reachable, or a green means nothing (§6.4.1)
# --------------------------------------------------------------------------------------------------


def _load(name):
    with open(os.path.join(FIXTURES, name)) as fh:
        return json.load(fh)


def _run_case(fixture, want_exit, label, want_text=None, default=DEFAULT_BRANCH):
    global _FETCH
    rows = _load(fixture)
    _FETCH = lambda path: rows
    try:
        code, lines = analyse(rows, default=default, window=len(rows))
    finally:
        _FETCH = None
    ok = code == want_exit and (want_text is None or any(want_text in ln for ln in lines))
    print("  %s %-46s exit=%d (want %d)%s"
          % ("ok:  " if ok else "FAIL:", label, code, want_exit,
             "" if want_text is None or ok else " — missing %r" % want_text))
    if not ok:
        for ln in lines:
            print("        " + ln)
    return ok


def _check(label, condition, detail=""):
    print("  %s %s%s" % ("ok:  " if condition else "FAIL:", label,
                         "" if condition else " — " + detail))
    return condition


def self_test():
    print("twin-pipeline-gate --self-test")
    print("  fixtures: %s" % FIXTURES)
    ok = True

    # ---- the three recorded windows, which are REAL captures from this project ------------------
    ok &= _run_case("zero-window.json", EXIT_RED, "zero pipelines GREENs nothing — RED (#204)",
                    "ZERO pipelines")
    ok &= _run_case("twin-window.json", EXIT_RED, "a real twin window is RED",
                    "have BOTH a branch pipeline")
    ok &= _run_case("clean-window.json", EXIT_PASS, "a real clean window is GREEN",
                    "PASS: no commit")

    # The twin fixture must actually contain the pair #367 documented, or it is not evidence.
    twins = find_twins(_load("twin-window.json"))
    pairs = {(int(b[0]["id"]), int(m[0]["id"])) for _, b, m in twins}
    ok &= _check("twin fixture carries the documented p7250/p7251 pair", (7250, 7251) in pairs,
                 "found pairs=%s" % sorted(pairs))
    ok &= _check("twin fixture carries exactly 4 pairs", len(pairs) == 4, "found %d" % len(pairs))
    ok &= _check("clean fixture carries zero pairs", find_twins(_load("clean-window.json")) == [],
                 "a clean window has a twin in it")

    # ---- the NOT-a-twin arms, one synthetic window each ---------------------------------------
    def one(rows):
        return analyse(rows, window=len(rows))

    base_sha = "a" * 40
    mr_row = {"id": 2, "sha": base_sha, "ref": "refs/merge-requests/9/head",
              "source": "merge_request_event", "status": "success"}
    ok &= _check("default-branch push + its MR is NOT a twin",
                 one([{"id": 1, "sha": base_sha, "ref": "main", "source": "push",
                       "status": "success"}, mr_row])[0] == EXIT_PASS)
    ok &= _check("tag + its MR is NOT a twin",
                 one([{"id": 1, "sha": base_sha, "ref": "refs/tags/v1.0.0", "source": "push",
                       "status": "success"}, mr_row])[0] == EXIT_PASS)
    # The branch row must be a DIFFERENT sha: an MR for `base_sha` is present in every window below
    # (arm 2 needs one), so reusing `base_sha` here would synthesize the very pair being ruled out.
    ok &= _check("branch with NO MR for that sha is NOT a twin",
                 one([{"id": 1, "sha": "d" * 40, "ref": "feat/x", "source": "web",
                       "status": "success"}, mr_row])[0] == EXIT_PASS)
    ok &= _check("schedule pipeline on a branch with no MR is NOT a twin",
                 one([{"id": 1, "sha": "e" * 40, "ref": "feat/y", "source": "schedule",
                       "status": "success"}, mr_row])[0] == EXIT_PASS)
    # #921: a skipped branch pipeline ran NO jobs, so pairing it with the MR is not a twin.
    ok &= _check("a SKIPPED branch pipeline + its MR is NOT a twin (#921)",
                 one([{"id": 1, "sha": base_sha, "ref": "feat/skipped", "source": "push",
                       "status": "skipped"}, mr_row])[0] == EXIT_PASS)
    # The pair must still RED when the same sha ALSO carries a branch pipeline that really ran:
    # the skip only excuses its own row, not the commit.
    ok &= _check("a skipped branch + a RUN branch + its MR is still a twin",
                 one([{"id": 1, "sha": base_sha, "ref": "feat/skipped", "source": "push",
                       "status": "skipped"},
                      {"id": 3, "sha": base_sha, "ref": "feat/skipped", "source": "push",
                       "status": "failed"}, mr_row])[0] == EXIT_RED)
    ok &= _check("a branch + MR pair on a DIFFERENT sha is NOT a twin",
                 one([{"id": 1, "sha": "b" * 40, "ref": "feat/z", "source": "push",
                       "status": "success"}, mr_row])[0] == EXIT_PASS)

    # The positive control for the arm above: same two rows, same sha -> RED.
    ok &= _check("the same pair on the SAME sha IS a twin (positive control)",
                 one([{"id": 1, "sha": base_sha, "ref": "feat/z", "source": "push",
                       "status": "success"}, mr_row])[0] == EXIT_RED)

    # ---- a non-empty window with no MR pipeline at all (#204, narrower) -------------------------
    ok &= _check("non-empty window with zero MR pipelines is RED (config-suspect)",
                 one([{"id": 1, "sha": "c" * 40, "ref": "main", "source": "push",
                       "status": "success"}])[0] == EXIT_RED)

    # ---- a fetch failure must never read as an empty window ------------------------------------
    global _FETCH
    _FETCH = lambda path: (_ for _ in ()).throw(FetchFailure("planted: curl exit 28"))
    try:
        try:
            fetch_window(10)
            raised = False
        except FetchFailure:
            raised = True
    finally:
        _FETCH = None
    ok &= _check("a fetch failure raises, never yields an empty window", raised)
    ok &= _check("an empty HTTP body raises rather than parsing as an empty window",
                 _raises(FetchFailure, lambda: _api_get_verbatim("")))
    # And the mirror: a body that really IS `[]` must parse to [] — that is a genuinely empty
    # window, which arm 1 then REDs (#204). The gate must not confuse "unreadable" with "empty".
    ok &= _check("a body of [] parses to an empty window (which arm 1 then REDs)",
                 _api_get_verbatim("[]") == []
                 and analyse([], window=0)[0] == EXIT_RED)

    # ---- credential contract, identical to ci-baseline / ci-watch ------------------------------
    ok &= _check("GITLAB_TOKEN wins over CI_JOB_TOKEN",
                 credential({"GITLAB_TOKEN": "pt", "CI_JOB_TOKEN": "jt"}) == ("PRIVATE-TOKEN", "pt"))
    ok &= _check("CI_JOB_TOKEN alone is JOB-TOKEN",
                 credential({"CI_JOB_TOKEN": "jt"}) == ("JOB-TOKEN", "jt"))
    ok &= _check("an empty env with no credential file yields no token",
                 credential({}, local_path="/nonexistent/no-such-credentials") == (None, None))
    ok &= _check("both credential-file shapes parse",
                 _credential_from_lines(["https://user:tok1@gl-ci.invalid"]) == ("gl-ci.invalid", "tok1")
                 and _credential_from_lines(["https://tok2@gl-ci.invalid"]) == ("gl-ci.invalid", "tok2"))
    ok &= _check("a non-GitLab credential line is ignored",
                 _credential_from_lines(["https://user:tok@github.invalid"]) == ("", ""))
    ok &= _check("the -K config carries the token and nothing else",
                 curl_config({"GITLAB_TOKEN": "pt"}) == 'header = "PRIVATE-TOKEN: pt"\n')
    ok &= _check("GITLAB_API is the first base",
                 require_api({"GITLAB_API": "https://h/api/v4"}) == "https://h/api/v4")
    ok &= _check("CI_API_V4_URL is the fallback",
                 require_api({"CI_API_V4_URL": "https://h/api/v4"}) == "https://h/api/v4")
    ok &= _check("the example.com placeholder is REFUSED",
                 _raises(SystemExit, lambda: require_api({"GITLAB_API": "https://gitlab.example.com/api/v4"})))
    ok &= _check("an unset base REFUSES rather than guessing",
                 _raises(SystemExit, lambda: require_api({})))

    print()
    if ok:
        print("SELF-TEST PASS: clean GREENs, a real twin REDs, zero-pipelines REDs, and every")
        print("               not-a-twin arm stays GREEN. RED is reachable.")
        return 0
    print("SELF-TEST FAIL: at least one case did not behave as the rule says it must.")
    return 1


def _raises(exc, fn):
    try:
        fn()
    except exc:
        return True
    except Exception:
        return False
    return False


def _api_get_verbatim(body):
    """Drive api_get through a stubbed transport that returns `body` verbatim.

    Both the base and the token are supplied here: the arm under test is the BODY handling, and a
    missing base would raise SystemExit from require_api() before the body is ever looked at —
    which would make the case pass for the wrong reason.
    """
    global _FETCH
    saved = _FETCH
    _FETCH = None

    class _Out:
        returncode = 0
        stdout = body
        stderr = ""

    saved_run = subprocess.run
    saved_env = {k: os.environ.get(k) for k in ("GITLAB_API", "CI_API_V4_URL", "GITLAB_TOKEN")}
    subprocess.run = lambda *a, **k: _Out()
    os.environ["GITLAB_API"] = "https://stub.invalid/api/v4"
    os.environ["GITLAB_TOKEN"] = "stub-token"
    os.environ.pop("CI_API_V4_URL", None)
    try:
        return api_get("/pipelines?per_page=1")
    finally:
        subprocess.run = saved_run
        _FETCH = saved
        for k, v in saved_env.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v


# --------------------------------------------------------------------------------------------------
# main
# --------------------------------------------------------------------------------------------------


def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Assert no branch pipeline shares a commit with a merge-request pipeline (#631).")
    ap.add_argument("--self-test", action="store_true",
                    help="run the recorded fixtures; prove RED is reachable, offline")
    ap.add_argument("--window", type=int, default=100,
                    help="how many recent pipelines to inspect (default 100)")
    ap.add_argument("--project", default=PROJECT_DEFAULT, help="project id (default: CI_PROJECT_ID or 13)")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()

    if args.window <= 0:
        print("twin-pipeline-gate: --window must be positive", file=sys.stderr)
        return EXIT_FETCH

    try:
        rows = fetch_window(args.window, project=args.project)
    except FetchFailure as exc:
        print("FETCH-FAIL: %s" % exc, file=sys.stderr)
        print("twin-pipeline-gate: NO VERDICT — a read that failed is not a clean window.",
              file=sys.stderr)
        return EXIT_FETCH

    code, lines = analyse(rows, window=args.window)
    for line in lines:
        print(line)
    return code


if __name__ == "__main__":
    sys.exit(main())
