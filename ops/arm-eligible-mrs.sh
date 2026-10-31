#!/usr/bin/env bash
# Reconcile merge-when-pipeline-succeeds across ALL open MRs.
#
# Arming at MR-CREATION time only covers the creation paths a hook happens to enumerate (curl
# `-X POST`, `git push -o merge_request.create`, `glab mr create`, …). A RECONCILER cannot miss:
# it lists the open MRs and arms any that is **non-draft, conflict-free and unarmed** — exactly
# what the Architect did by hand every sweep (and why unarmed MRs kept accumulating: an unarmed
# MR waits for a human who is asleep). Idempotent and safe: it only ADDS an arm; it never merges,
# never touches a draft, never touches a conflicted MR.
#
#   ops/arm-eligible-mrs.sh            # arm every eligible open MR
#   ops/arm-eligible-mrs.sh --dry-run  # list what it WOULD arm; change nothing
#   ops/arm-eligible-mrs.sh --check-staleness  # is the copy being RUN main's copy? (arms nothing)
#
# THE RULEBOOK CHECKS ITSELF (follow-up to #411). A reconciler running an OLD copy of itself is not a weaker
# guard — it is a DIFFERENT rulebook, and only the copy that actually executes decides what gets
# armed. Measured 2026-10-30: the laptop cron executes the shared checkout's copy, which sat six
# days behind main and predated the Draft-scope guard, so arming !933 (Draft-scoped green, no
# release-inputs row ever created) was legal on the copy that ran even though main forbade it.
# Refreshing that checkout is a one-command fix but not a fix for the CLASS: the next guard would
# go stale in exactly the same way. So at startup this script compares itself, byte for byte,
# against main's copy and REFUSES TO ARM when they differ (or when main's copy cannot be read).
#
# Run it on a schedule (cron/systemd timer) AND by hand each sweep.
set -euo pipefail
# The path of the copy that is actually EXECUTING: after the `cd` below, `$0` may be relative and
# `dirname $0` resolves against the repo root — i.e. to a different file than this one.
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
cd "$(dirname "$0")/.."
export ARM_MRS_SELF="$SELF"
exec python3 - "$@" <<'PY'
import sys, subprocess, json, time, os, re
sys.path.insert(0, "ops")
import jack_ops as j

DRY = "--dry-run" in sys.argv


def is_byjack(m):
    """HARD FILTER, not a reminder (supervisor ruling 2026-10-24): an MR labeled `by-jack`
    (Jack's own dogfood work) is reviewed and merged by the SUPERVISOR only. The train must
    never arm it — green is irrelevant to this decision."""
    return "by-jack" in (m.get("labels") or [])


# --- the Draft-scope guard --------------------------------------------------------------------
# A pipeline created while its MR is a Draft is STRUCTURALLY incapable of carrying the release
# rows: `.release-inputs`' first rule is `... $CI_MERGE_REQUEST_DRAFT == "true" && labels !~
# /(^|,)run-build(,|$)/ -> when: never`, so `build`, `sage-node`, `install-smoke`, `kanban-e2e`
# and every artifact gate are never CREATED. Undrafting creates no pipeline and does not un-muzzle
# the existing one, so arming on that pipeline's terminal green is "merge with no release
# evidence" even though the row set looks complete-and-clean on its own terms.
#
# Measured 2026-10-30 on !933: p7665 (20 jobs, stages build/conformance/lint/test — no release
# row) terminal green 18:57:04Z; MR marked ready 18:58:34Z; this reconciler armed it; MWPS merged
# it 18:58:58Z, 24.8 s later, with none of the seven release-input rows ever having existed. There
# was never a window for "arm, then a fresh pipeline gates it" — a terminal-green pipeline merges
# on the PUT.
#
# The witness is the JOB SET, not a timestamp: the API exposes no "draft at pipeline creation" flag
# (measured — `GET /pipelines/7665/variables` returns []). Arming requires a POSITIVE marker: at
# least one `.release-inputs` job present in the head pipeline's job list. Such a job is never
# created for a Draft pipeline (the anchor's first rule is `when: never`), so its presence proves
# the pipeline was assembled under the non-Draft regime. The marker set is READ from
# `.gitlab-ci.yml` AT THE PIPELINE'S OWN SHA — the config that actually ran — never transcribed
# here: a copied list rots silently (#204).
#
# The DIFF only explains a MISSING marker (it cannot supply the witness): a docs/ops-only diff
# yields no marker even when non-Draft, so its regime is unwitnessed and it is refused too — that
# is the fail-closed cost of a positive witness, and the remedy is a CI-side unconditional
# non-Draft marker job, not a looser reconciler. `run-build` on a Draft MR produces the full
# release set, so it is armable like any other marker-bearing pipeline.
def raw_file(path):
    r = subprocess.run(["curl", "-sk", "-m", "25", "-K", j.curl_cfg(TOKEN),
                        "%s/projects/%s%s" % (API, PROJ, path)],
                       capture_output=True, text=True, timeout=30)
    return r.stdout if r.returncode == 0 and r.stdout.strip() else None


def self_stale():
    """Does the copy being EXECUTED differ from main's copy of this file?

    True = stale (refuse to arm), False = current, None = main's copy unreadable.
    A stale reconciler is not a weaker guard — it is a DIFFERENT rulebook, and its verdicts are
    made under rules main may have already replaced. The 2026-10-30 incident is exactly that: the
    copy the cron ran was six days old and had no Draft-scope guard, so it armed !933 on a
    Draft-scoped green. The comparison is byte-exact against the API, so it cannot rot the way a
    transcribed commit list can: any difference at all, forward or backward, is "not main's".
    """
    want = raw_file("/repository/files/ops%2Farm-eligible-mrs.sh/raw?ref=main")
    if want is None:
        return None
    try:
        with open(os.environ["ARM_MRS_SELF"], "rb") as f:
            have = f.read().decode("utf-8", "replace")
    except (KeyError, OSError):
        return None
    return have != want


_RI = {}


def release_input_patterns(sha):
    """The `.release-inputs` anchor's `changes:` list at `sha`; None when it cannot be read."""
    if sha in _RI:
        return _RI[sha]
    pats = None
    txt = raw_file("/repository/files/.gitlab-ci.yml/raw?ref=%s" % sha) if sha else None
    m = re.search(r"^\.release-inputs:\s*&release-inputs\b(?:.*\n){0,8}?\s*-\s*changes:\s*(\[[^\]]*\])",
                  txt or "", re.M)
    if m:
        try:
            pats = json.loads(m.group(1))
        except Exception:
            pats = None
    _RI[sha] = pats
    return pats


def diff_touches_release_inputs(paths, patterns):
    """True/False, or None when a pattern uses glob syntax this checker cannot evaluate — and
    then the caller REFUSES TO ARM rather than under-match a widened anchor."""
    for pat in patterns:
        if pat.endswith("/**/*"):
            continue
        if any(c in pat for c in "*?[]{}"):
            return None
    for p in paths:
        for pat in patterns:
            if p == pat or (pat.endswith("/**/*") and p.startswith(pat[:-4])):
                return True
    return False


# --- the marker-witness gate ------------------------------------------------------------------
# The diff-based inference above can say "this ABSENCE of build is explainable", but it cannot
# PROVE the pipeline was assembled under the non-Draft regime: a docs/ops pipeline carries no
# release row whether it was drafted or not, so its regime is unwitnessed. So arming now requires
# a POSITIVE witness: at least one `.release-inputs` job present in the head pipeline's job list.
# A job under that anchor is created ONLY by a non-Draft pipeline (its first rule is
# `when: never` on `CI_MERGE_REQUEST_DRAFT == "true"`), so its presence is proof the pipeline was
# not muzzled. The set is READ from `.gitlab-ci.yml` at the pipeline's own sha, never transcribed.
_RJ = {}


def _marker_names(txt):
    """Job NAMES that inherit `.release-inputs`: every top-level job whose block carries
    `rules: *release-inputs` or `extends: .artifact-gate` (the one template that carries it).
    Anchors/templates (`.foo`) are dropped — they are never real jobs. None when nothing matched."""
    names, cur = set(), None
    for line in (txt or "").splitlines():
        if line and not line[0].isspace() and line.rstrip().endswith(":"):
            cur = line[:-1].strip()
            continue
        if (re.match(r"\s*rules:\s*\*release-inputs\b", line)
                or re.match(r"\s*extends:\s*\.artifact-gate\b", line)):
            if cur and not cur.startswith("."):
                names.add(cur)
    return names or None


def release_input_markers(sha):
    """The `.release-inputs` job-name set at `sha`; None when the config cannot be read."""
    if sha in _RJ:
        return _RJ[sha]
    txt = raw_file("/repository/files/.gitlab-ci.yml/raw?ref=%s" % sha) if sha else None
    _RJ[sha] = _marker_names(txt) if txt else None
    return _RJ[sha]


def head_pipeline_verdict(mr_sha, hp, job_names, markers):
    """('ok', why) | ('refuse', why). Checks 1-3 of the required head_pipeline gate; EVERY
    unknown refuses — an unreadable field is not a pass."""
    if not hp or hp.get("id") is None:
        return "refuse", "head_pipeline is ABSENT — no pipeline evidence to arm on"
    hid, hsha, hst = hp.get("id"), hp.get("sha"), hp.get("status")
    if not hsha or hsha != mr_sha:
        return "refuse", ("head_pipeline %s sha=%s != MR sha=%s — an armed MWPS does not follow a "
                          "head rewrite" % (hid, (hsha or "?")[:8], (mr_sha or "?")[:8]))
    if hst != "success":
        return "refuse", ("head_pipeline %s is %r, not terminal success — refusing to arm on a "
                          "pipeline that has not run to green" % (hid, hst))
    if job_names is None:
        return "refuse", "head_pipeline %s job list UNREADABLE — refusing to arm blind" % hid
    if markers is None:
        return "refuse", ("release-inputs marker set unreadable at %s — cannot witness that the "
                          "pipeline was non-Draft" % (hsha or "?")[:8])
    present = sorted(set(job_names) & markers)
    if present:
        return "ok", "release-inputs marker present: " + ",".join(present)
    return "refuse", ("head_pipeline %s carries NO release-inputs marker job (a non-Draft pipeline "
                      "creates one of: %s) — the pipeline was assembled as a DRAFT pipeline"
                      % (hid, ",".join(sorted(markers))))


def marker_refusal_reason(iid, mr_sha, markers):
    """Enrich the missing-marker refusal with whether the MR's diff touches the anchor: that
    distinguishes 'certainly Draft-scoped' from 'docs/ops-only — regime unwitnessable'."""
    base = ("head_pipeline carries NO release-inputs marker job (a non-Draft pipeline creates one "
            "of: %s)" % ",".join(sorted(markers or [])))
    pats = release_input_patterns(mr_sha)
    if pats is None:
        return base + "; release-inputs anchor unreadable at %s — cannot exonerate; refusing" \
                      % (mr_sha or "?")[:8]
    return base + "; " + _diff_note(iid, pats)


def _diff_note(iid, pats):
    ch = j.gl("/merge_requests/%s/changes" % iid)
    if ch is None:
        return "diff fetch FAILED — cannot show the negative, refusing (fail closed)"
    if ch.get("overflow"):
        return "diff is TRUNCATED (%s files) — cannot show the negative, refusing" % ch.get("changes_count")
    rows = ch.get("changes") or []
    paths = sorted({p for x in rows for p in (x.get("old_path"), x.get("new_path")) if p})
    t = diff_touches_release_inputs(paths, pats)
    if t is None:
        return "diff matches an anchor glob this checker cannot evaluate — refusing"
    if t:
        return ("the diff touches a release input, so a non-Draft pipeline WOULD have created one "
                "— this pipeline was assembled as a DRAFT pipeline")
    return ("docs/ops-only diff yields no marker even non-Draft, so the pipeline's regime cannot be "
            "witnessed — refusing (fail closed; an unconditional non-Draft marker job in "
            ".gitlab-ci.yml is the CI-side fix)")


if "--self-test" in sys.argv:
    # Prove the filter refuses both a fresh and an already-armed by-jack MR, and that it does
    # not refuse an ordinary one — a skip nobody watches fire is not a hard filter.
    assert is_byjack({"labels": ["P1", "by-jack", "dogfood"]})
    assert is_byjack({"labels": ["by-jack"]})
    assert not is_byjack({"labels": ["P1", "dogfood"]})
    assert not is_byjack({"labels": None})
    # The diff-matching helper still explains a missing marker (anchor list is read at the
    # pipeline sha, never transcribed). One unfamiliar glob is "cannot decide", never "no match".
    CRATES = ["crates/**/*", "Cargo.toml", "install.sh"]          # the anchor, abbreviated
    assert diff_touches_release_inputs(["crates/jack-core/src/dispatch.rs"], CRATES) is True
    assert diff_touches_release_inputs(["Cargo.toml"], CRATES) is True
    assert diff_touches_release_inputs(["docs/provenance/core.md"], CRATES) is False
    assert diff_touches_release_inputs(["a"], ["ops/*gate*.sh"]) is None
    # The marker-set parser: a job with `rules: *release-inputs` AND a `.artifact-gate` consumer
    # are markers; a plain job is not; templates (`.foo`) are dropped.
    YML = ("build:\n  stage: build\n  rules: *release-inputs\n"
           "vendor-voice-gate:\n  extends: .artifact-gate\n"
           "test:\n  script: [echo hi]\n"
           ".artifact-gate:\n  rules: *release-inputs\n")
    M = _marker_names(YML)
    assert M == {"build", "vendor-voice-gate"}, M
    # The head_pipeline gate. Every unknown refuses; only a green, sha-matched pipeline carrying a
    # marker passes. `M` is the marker set; `HP` is a green head sha-matched to "abc".
    HP = {"id": 7665, "status": "success", "sha": "abc"}
    assert head_pipeline_verdict("abc", HP, ["test", "build"], M)[0] == "ok"
    assert head_pipeline_verdict("abc", HP, ["test"], None)[0] == "refuse"        # markers unreadable
    assert head_pipeline_verdict("abc", HP, None, M)[0] == "refuse"               # jobs unreadable
    assert head_pipeline_verdict("def", HP, ["build"], M)[0] == "refuse"          # sha rewrite
    assert head_pipeline_verdict("abc", dict(HP, status="running"), ["build"], M)[0] == "refuse"
    assert head_pipeline_verdict("abc", dict(HP, status="failed"), ["build"], M)[0] == "refuse"
    assert head_pipeline_verdict("abc", None, ["build"], M)[0] == "refuse"        # head absent
    # !933's exact measured shape: green, sha-matched, 20 non-release jobs, no marker -> refuse,
    # and the reason NAMES the missing marker.
    v, why = head_pipeline_verdict("abc", HP, ["test", "conformance", "lint"], M)
    assert v == "refuse" and "NO release-inputs marker" in why and "build" in why, why
    print("SELF-TEST PASS: a by-jack MR is refused; an MR without the label is not. A head "
          "pipeline is armable ONLY when it is terminal-success, sha-matched to the MR, and "
          "carries a `.release-inputs` marker job; a green pipeline with no marker (the !933 "
          "shape) is refused, naming the missing marker. Every unreadable field refuses.")
    raise SystemExit(0)

# In CI (a scheduled pipeline), use the job's variable + GitLab's own constants; locally fall back
# to jack_ops (the ~/.git-credentials token + the hardcoded project).
TOKEN = os.environ.get("ARM_MRS_TOKEN") or j.token()
API = os.environ.get("CI_API_V4_URL") or j.API
PROJ = os.environ.get("CI_PROJECT_ID") or j.PROJECT

if "--check-staleness" in sys.argv:
    # The operator-facing half: one command, no arming, no disarm, exit 3 unless the copy being
    # run is main's copy. Exit 2 would collide with curl's usage code, and 0 is reserved for
    # "current", so a cron wrapper can tell the three states apart.
    st = self_stale()
    print("reconciler: %s" % (
        "STALE — the executed copy is NOT main's copy of ops/arm-eligible-mrs.sh (%s); it would "
        "arm under a different rulebook. Refresh the checkout the cron runs."
        % (os.environ.get("ARM_MRS_SELF") or "?")
        if st else
        "current — the executed copy is byte-identical to main's copy of ops/arm-eligible-mrs.sh"
        if st is False else
        "UNKNOWN — main's copy could not be read (token/API), so staleness cannot be ruled out"))
    raise SystemExit(0 if st is False else 3)


def arm(iid):
    # The token rides in a mode-600 curl -K config, never a `-H` on the command line (fleet rule).
    r = subprocess.run(["curl", "-sk", "-X", "PUT", "-K", j.curl_cfg(TOKEN),
                        "--data", "merge_when_pipeline_succeeds=true",
                        f"{API}/projects/{PROJ}/merge_requests/{iid}/merge"],
                       capture_output=True, text=True)
    try:
        return json.loads(r.stdout or "{}")
    except Exception:
        return {}


def disarm(iid):
    """Cancel merge-when-pipeline-succeeds. Mirrors arm()'s own curl pattern deliberately:
    jack_ops.gl() is GET-only (signature is gl(path)), so routing a POST through it raises
    TypeError and takes the whole reconciler down."""
    r = subprocess.run(["curl", "-sk", "-X", "POST", "-K", j.curl_cfg(TOKEN),
                        f"{API}/projects/{PROJ}/merge_requests/{iid}"
                        "/cancel_merge_when_pipeline_succeeds"],
                       capture_output=True, text=True)
    try:
        return json.loads(r.stdout or "{}")
    except Exception:
        return {}


def pipeline_job_names(pid):
    """Every job NAME in the pipeline, or None on a failed fetch. Paginated: the caller now reads
    the SET (`build` present?), not just "is it non-empty" as the zero-job probe did."""
    names, page = [], 1
    while page <= 5:
        chunk = j.gl("/pipelines/%s/jobs?per_page=100&page=%d" % (pid, page))
        if chunk is None:
            return None
        names += [c.get("name") for c in chunk]
        if len(chunk) < 100:
            return names
        page += 1
    return names


j.require_api()

# #411 follow-up — REFUSE TO ARM FROM A STALE RULEBOOK. This runs BEFORE the MR list, so a stale copy
# arms nothing at all (the by-jack disarm pass included): an old copy's disarms are as
# untrustworthy as its arms. Fail-closed on an unreadable main, too — "I could not check" is not
# "I am current", and the next tick (3 min) retries.
_st = self_stale()
if _st is None:
    raise SystemExit("reconciler: cannot read main's copy of ops/arm-eligible-mrs.sh — refusing to "
                     "arm: an unverifiable rulebook is not a current one.")
if _st:
    raise SystemExit("reconciler: STALE — the executed copy (%s) is NOT main's copy of this script, "
                     "so it would arm under a DIFFERENT rulebook (measured 2026-10-30: a copy six "
                     "days old predated the Draft-scope guard and armed !933 on a Draft-scoped "
                     "green). Nothing was armed or disarmed. Refresh the checkout the cron runs, "
                     "then re-run ('--check-staleness' tests just this)."
                     % (os.environ.get("ARM_MRS_SELF") or "?"))

mrs = j.gl("/merge_requests?state=opened&per_page=100")
if mrs is None:
    # NEVER coerce a failed fetch to an empty list: "0 armed, 0 skipped" over a dead API reads
    # exactly like a healthy no-op. Observed 2026-10-05 with 4 unarmed-looking MRs open.
    raise SystemExit("reconciler: FETCH FAILED listing open MRs — refusing to report 0 armed.")
arm2d, skipped = [], []
for m in mrs:
    iid, ds = m["iid"], m.get("detailed_merge_status")
    if is_byjack(m):
        # The creation-time hook arms before anyone can label-check, so a by-jack MR can reach
        # here ALREADY ARMED. Skipping alone would leave it armed and it would merge on green —
        # DISARM is the half that makes the filter hard. Observed 2026-10-24: !681 and !698 both
        # merged on green without the supervisor's review.
        if m.get("merge_when_pipeline_succeeds"):
            disarm(iid)
            fresh = j.gl("/merge_requests/%s" % iid) or {}
            still = fresh.get("merge_when_pipeline_succeeds")
            skipped.append((iid, "by-jack — DISARMED; supervisor reviews and merges it%s"
                            % ("" if not still else " (cancel did NOT take — check by hand)")))
        else:
            skipped.append((iid, "by-jack — supervisor reviews and merges it; never armed by the train"))
        continue
    if m.get("draft"):
        skipped.append((iid, "draft"))
        continue
    if m.get("has_conflicts"):
        skipped.append((iid, "conflict — needs a rebase, not an arm"))
        continue
    # An MR can be ARMED and later acquire a red pipeline (a new push, or a branch pipeline
    # finishing after the MR pipeline). Refusing to arm does not help then — it is already armed,
    # and a Draft flag being lifted is all that stands between that and a merge. So also DISARM.
    # Observed 2026-10-05 on !206: armed=True, draft=True, MR pipeline green, branch pipeline RED.
    if m.get("merge_when_pipeline_succeeds"):
        _pls = j.gl("/merge_requests/%s/pipelines" % iid)
        if _pls is None:
            skipped.append((iid, "already armed; pipeline fetch FAILED — left as-is"))
            continue
        _bad = [p["id"] for p in _pls if p.get("sha") == m.get("sha") and p.get("status") == "failed"]
        if _bad:
            disarm(iid)
            fresh = j.gl("/merge_requests/%s" % iid) or {}
            still = fresh.get("merge_when_pipeline_succeeds")
            skipped.append((iid, "DISARMED — pipeline(s) %s failed at this sha%s"
                            % (",".join(str(x) for x in _bad),
                               "" if not still else " (cancel did NOT take — check by hand)")))
            continue
        skipped.append((iid, "already armed"))
        continue
    # NEVER arm an MR whose head pipeline did not RUN. `merge_when_pipeline_succeeds` against a
    # pipeline that is already terminal-and-not-failed merges essentially at once, so arming a
    # `skipped` (zero-job) pipeline is not "merge when green" — it is "merge with no evidence".
    #
    # Observed 2026-10-05: !198 changed `.gitlab-ci.yml` itself and both its pipelines were
    # `skipped` with 0 jobs, because the commit message CONTAINED the literal string "[skip ci]"
    # inside a sentence explaining the practice. GitLab scans the whole message, so a commit that
    # merely TALKS about skip-ci invokes it. This reconciler would have armed it and landed an
    # untested CI-config change — standing check 4 ("a skipped job is not evidence") broken by the
    # tool that is supposed to enforce it.
    # The LIST endpoint does NOT include `head_pipeline` (verified 2026-10-05: the key is absent
    # for every MR), so reading it from `m` refuses EVERY MR with "pipeline absent" — a guard that
    # blocks all arming while printing a plausible safety reason, which is worse than the bug it
    # fixes. Fetch the MR's own pipelines instead.
    pls = j.gl("/merge_requests/%s/pipelines" % iid)
    if pls is None:
        skipped.append((iid, "pipeline fetch FAILED — refusing to arm blind"))
        continue
    if not pls:
        skipped.append((iid, "no pipeline at all — refusing to arm an MR with no CI evidence"))
        continue
    # A FAILED pipeline anywhere at this MR's head sha blocks arming — not just the newest one.
    # Observed 2026-10-05 on !206: pipelines for one sha were [3150 MR success, 3137 MR success,
    # 3149 BRANCH failed]. The MR pipeline is a gated subset; the branch push pipeline carries the
    # full job set, and here the MR's own NEW job (msrv-tightness) failed only on the branch
    # pipeline. Reading pls[0] — or even pls[:2] — reports green while the real verdict is red.
    head_sha = m.get("sha")
    same_sha = [p for p in pls if p.get("sha") == head_sha] or pls[:1]
    failed = [p["id"] for p in same_sha if p.get("status") == "failed"]
    if failed:
        skipped.append((iid, "pipeline(s) %s FAILED at this sha — refusing to arm "
                             "(an MR pipeline can be green while the branch pipeline is red)"
                        % ",".join(str(x) for x in failed)))
        continue
    # --- head_pipeline gate (required behaviour; incident !933 / #411) -------------------------
    # The LIST endpoint omits `head_pipeline`, so read the single MR. Fail-closed: EVERY unreadable
    # field refuses. The gate needs (1) a terminal-success head, (2) head_pipeline.sha == MR sha
    # (an armed MWPS does not follow a head rewrite), and (3) at least one `.release-inputs` marker
    # job in the job list — the POSITIVE witness that the pipeline was assembled as a non-Draft
    # pipeline. A 20-job build/conformance/lint-only pipeline (p7665's exact shape) has no marker
    # and is refused; its green is not the release gate no matter how clean it looks.
    det = j.gl("/merge_requests/%s" % iid)
    if det is None:
        skipped.append((iid, "MR detail fetch FAILED — cannot read head_pipeline; refusing to arm "
                             "blind"))
        continue
    mr_sha = det.get("sha")
    hp = det.get("head_pipeline")
    names = pipeline_job_names(hp["id"]) if hp and hp.get("id") is not None else None
    markers = release_input_markers(hp.get("sha")) if hp else None
    verdict, why = head_pipeline_verdict(mr_sha, hp, names, markers)
    if verdict != "ok":
        # Enrich ONLY the no-marker refusal (sha+status already passed) with whether the diff
        # explains the absence; every other refusal's reason is already specific.
        if (hp and hp.get("id") is not None and hp.get("sha") == mr_sha
                and hp.get("status") == "success" and names is not None
                and markers and not (set(names) & markers)):
            why = "head pipeline %s: %s" % (hp["id"], marker_refusal_reason(iid, mr_sha, markers))
        skipped.append((iid, why))
        continue
    if DRY:
        arm2d.append((iid, "WOULD ARM [witness: %s]" % why, ds))
        continue
    # A decline is only worth retrying while GitLab is still COMPUTING mergeability
    # (detailed_merge_status == "checking"). Observed 2026-10-05: !159 and !161 were declined
    # in that window, reached "mergeable" minutes later, and sat UNARMED because the single
    # attempt had already been given up on. Declining loudly is right; declining permanently
    # is not.
    #
    # The condition is the MR's own status, NOT the error text: a real decline returns
    # {"message": "Branch cannot be merged"} with no status code in the body (arm() does not
    # capture the HTTP code), while another returns "405 Method Not Allowed" — verified, so
    # string-matching the message would catch one form and miss the other.
    d = arm(iid)
    tries = 1
    while not d.get("merge_when_pipeline_succeeds") and tries < 4:
        fresh = j.gl("/merge_requests/%s" % iid) or {}
        if fresh.get("detailed_merge_status") != "checking":
            break
        time.sleep(5)
        d = arm(iid)
        tries += 1
    if d.get("merge_when_pipeline_succeeds"):
        arm2d.append((iid, "ARMED" + ("" if tries == 1 else " (after %d tries)" % tries), ds))
    else:
        skipped.append((iid, "arm declined after %d tr%s: %s"
                        % (tries, "y" if tries == 1 else "ies",
                           (d.get("message") or ds or "?"))))

print("reconciler: %d %s, %d skipped" % (len(arm2d), "would arm" if DRY else "armed", len(skipped)))
for iid, what, ds in arm2d:
    print("  !%s %s (%s)" % (iid, what, ds))
for iid, why in skipped:
    print("  - !%s %s" % (iid, why))
PY
