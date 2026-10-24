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
#
# Run it on a schedule (cron/systemd timer) AND by hand each sweep.
set -euo pipefail
cd "$(dirname "$0")/.."
exec python3 - "$@" <<'PY'
import sys, subprocess, json, time, os
sys.path.insert(0, "ops")
import jack_ops as j

DRY = "--dry-run" in sys.argv


def is_byjack(m):
    """HARD FILTER, not a reminder (supervisor ruling 2026-10-24): an MR labeled `by-jack`
    (Jack's own dogfood work) is reviewed and merged by the SUPERVISOR only. The train must
    never arm it — green is irrelevant to this decision."""
    return "by-jack" in (m.get("labels") or [])


if "--self-test" in sys.argv:
    # Prove the filter refuses both a fresh and an already-armed by-jack MR, and that it does
    # not refuse an ordinary one — a skip nobody watches fire is not a hard filter.
    assert is_byjack({"labels": ["P1", "by-jack", "dogfood"]})
    assert is_byjack({"labels": ["by-jack"]})
    assert not is_byjack({"labels": ["P1", "dogfood"]})
    assert not is_byjack({"labels": None})
    print("SELF-TEST PASS: an MR carrying the by-jack label is refused by the train; an MR "
          "without it is not.")
    raise SystemExit(0)

# In CI (a scheduled pipeline), use the job's variable + GitLab's own constants; locally fall back
# to jack_ops (the ~/.git-credentials token + the hardcoded project).
TOKEN = os.environ.get("ARM_MRS_TOKEN") or j.token()
API = os.environ.get("CI_API_V4_URL") or j.API
PROJ = os.environ.get("CI_PROJECT_ID") or j.PROJECT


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


j.require_api()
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
    if len(j.gl("/pipelines/%s/jobs?per_page=1" % head["id"]) or []) == 0:
        skipped.append((iid, "head pipeline %s has ZERO jobs — refusing to arm" % head["id"]))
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
