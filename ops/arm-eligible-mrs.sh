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
# The witness is the job SET against the DIFF, not a timestamp: the API exposes no "draft at
# pipeline creation" flag (measured — `GET /pipelines/7665/variables` returns []). On a
# merge_request_event pipeline the anchor's OWN `changes:` list decides whether `build` exists:
#   * `build` PRESENT -> the anchor ran (the `run-build` label is such a case: a Draft MR with it
#     DOES get the full release set) -> not Draft-scoped.
#   * `build` absent, diff touches nothing the anchor lists -> correctly absent (docs/ops-only MR).
#   * `build` absent, diff DOES touch an anchor path -> only the Draft rule could have suppressed it.
# The list is READ from `.gitlab-ci.yml` AT THE PIPELINE'S OWN SHA — the config that actually ran —
# never transcribed here: a copied list rots silently (#204) and the rot would show up as "arm a
# Draft pipeline", not as a red.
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


def draft_scoped_pipeline(source, job_names, paths, patterns):
    """'yes' | 'no' | 'unknown' — did the head pipeline run as a DRAFT pipeline?"""
    if source != "merge_request_event":
        return "no"          # push/tag pipelines carry no CI_MERGE_REQUEST_DRAFT: no muzzle
    if "build" in job_names:
        return "no"          # the anchor ran, so this pipeline was not muzzled
    if patterns is None:
        return "unknown"     # no `build` AND the anchor is unreadable: cannot exonerate it
    t = diff_touches_release_inputs(paths, patterns)
    return "unknown" if t is None else ("yes" if t else "no")


if "--self-test" in sys.argv:
    # Prove the filter refuses both a fresh and an already-armed by-jack MR, and that it does
    # not refuse an ordinary one — a skip nobody watches fire is not a hard filter.
    assert is_byjack({"labels": ["P1", "by-jack", "dogfood"]})
    assert is_byjack({"labels": ["by-jack"]})
    assert not is_byjack({"labels": ["P1", "dogfood"]})
    assert not is_byjack({"labels": None})
    # The Draft-scope guard, on the shapes measured today. A filter nobody watches fire is not a
    # filter, so every arm of the decision is exercised here, including the two that must refuse.
    CRATES = ["crates/**/*", "Cargo.toml", "install.sh"]          # the anchor, abbreviated
    assert diff_touches_release_inputs(["crates/jack-core/src/dispatch.rs"], CRATES) is True
    assert diff_touches_release_inputs(["Cargo.toml"], CRATES) is True
    assert diff_touches_release_inputs(["docs/provenance/core.md"], CRATES) is False
    # THIS MR's own diff: the ops script is not a release input, so a build-less pipeline over it
    # must still be armable — the naive "require build in every MR pipeline" rule deadlocks here.
    assert diff_touches_release_inputs(["ops/arm-eligible-mrs.sh"], CRATES) is False
    # An unfamiliar glob is "cannot decide", never "no match".
    assert diff_touches_release_inputs(["a"], ["ops/*gate*.sh"]) is None
    # !933's actual shape: MR pipeline, no `build`, diff touches crates -> refuse.
    assert draft_scoped_pipeline("merge_request_event", ["test", "conformance"],
                                 ["crates/jack-core/src/dispatch.rs"], CRATES) == "yes"
    # A docs-only MR pipeline legitimately has no `build` -> arm.
    assert draft_scoped_pipeline("merge_request_event", ["test"],
                                 ["docs/provenance/core.md"], CRATES) == "no"
    # A Draft MR carrying `run-build` DOES get the release set -> arm (the anchor's own escape).
    assert draft_scoped_pipeline("merge_request_event", ["build", "sage-node"],
                                 ["crates/x.rs"], CRATES) == "no"
    # A push pipeline has no draft flag at all -> never judged by this guard.
    assert draft_scoped_pipeline("push", ["test"], ["crates/x.rs"], CRATES) == "no"
    # No `build` and the anchor unreadable -> refuse, do not guess.
    assert draft_scoped_pipeline("merge_request_event", ["test"], ["crates/x.rs"], None) == "unknown"
    print("SELF-TEST PASS: an MR carrying the by-jack label is refused by the train; an MR "
          "without it is not. A head pipeline with no `build` row is refused only when the MR's "
          "diff touches a release input (Draft-scoped), and is armable when it does not.")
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
    head = pls[0]
    if head.get("status") in ("skipped", "canceled"):
        skipped.append((iid, "head pipeline %s is %s (0-job pipelines merge instantly under MWPS) "
                             "— refusing to arm" % (head["id"], head["status"])))
        continue
    names = pipeline_job_names(head["id"])
    if names is None:
        skipped.append((iid, "head pipeline %s job fetch FAILED — refusing to arm blind" % head["id"]))
        continue
    if not names:
        skipped.append((iid, "head pipeline %s has ZERO jobs — refusing to arm" % head["id"]))
        continue
    if head.get("source") == "merge_request_event" and "build" not in names:
        # No `build` on an MR pipeline is normal for a docs/ops-only diff and a red flag for
        # everything else. The diff decides which — see the guard's comment at the top.
        ch = j.gl("/merge_requests/%s/changes" % iid)
        if ch is None:
            skipped.append((iid, "diff fetch FAILED — cannot prove the head pipeline is not "
                                 "Draft-scoped; refusing to arm blind"))
            continue
        if ch.get("overflow"):
            skipped.append((iid, "diff is TRUNCATED (%s files) — cannot prove the head pipeline "
                                 "is not Draft-scoped; refusing to arm" % ch.get("changes_count")))
            continue
        rows = ch.get("changes") or []
        paths = sorted({p for x in rows for p in (x.get("old_path"), x.get("new_path")) if p})
        scope = draft_scoped_pipeline(head.get("source"), names, paths,
                                      release_input_patterns(head.get("sha")))
        if scope != "no":
            skipped.append((iid, "head pipeline %s ran as a DRAFT pipeline (%s) — no release-inputs "
                                 "row was ever created, so its green is not the merge gate; NOT "
                                 "arming. Undraft creates no pipeline: POST a fresh one (or add "
                                 "the run-build label while still Draft) and let build/install-smoke/"
                                 "kanban-e2e run first"
                            % (head["id"],
                               "diff touches a release input" if scope == "yes"
                               else "release-inputs anchor unreadable at %s"
                                    % (head.get("sha") or "?")[:8])))
            continue
    if DRY:
        arm2d.append((iid, "WOULD ARM", ds))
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
