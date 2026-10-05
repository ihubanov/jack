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
import sys, subprocess, json, os
sys.path.insert(0, "ops")
import jack_ops as j

DRY = "--dry-run" in sys.argv
# In CI (a scheduled pipeline), use the job's variable + GitLab's own constants; locally fall back
# to jack_ops (the ~/.git-credentials token + the hardcoded project).
TOKEN = os.environ.get("ARM_MRS_TOKEN") or j.token()
API = os.environ.get("CI_API_V4_URL") or j.API
PROJ = os.environ.get("CI_PROJECT_ID") or j.PROJECT


def arm(iid):
    r = subprocess.run(["curl", "-sk", "-X", "PUT", "-H", f"PRIVATE-TOKEN: {TOKEN}",
                        "--data", "merge_when_pipeline_succeeds=true",
                        f"{API}/projects/{PROJ}/merge_requests/{iid}/merge"],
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
    if m.get("draft"):
        skipped.append((iid, "draft"))
        continue
    if m.get("has_conflicts"):
        skipped.append((iid, "conflict — needs a rebase, not an arm"))
        continue
    if m.get("merge_when_pipeline_succeeds"):
        skipped.append((iid, "already armed"))
        continue
    if DRY:
        arm2d.append((iid, "WOULD ARM", ds))
        continue
    d = arm(iid)
    if d.get("merge_when_pipeline_succeeds"):
        arm2d.append((iid, "ARMED", ds))
    else:
        skipped.append((iid, "arm declined: " + (d.get("message") or ds or "?")))

print("reconciler: %d %s, %d skipped" % (len(arm2d), "would arm" if DRY else "armed", len(skipped)))
for iid, what, ds in arm2d:
    print("  !%s %s (%s)" % (iid, what, ds))
for iid, why in skipped:
    print("  - !%s %s" % (iid, why))
PY
