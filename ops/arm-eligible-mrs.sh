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
    # #486: the -K config rides STDIN, so no credential is written to a temp file or argv.
    r = j.curl(["-m", "25", "%s/projects/%s%s" % (API, PROJ, path)], tok=TOKEN)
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


DRAFT_RX = re.compile(r"marked this merge request as (?:a )?\*\*(ready|draft)\*\*", re.I)

NOTES_PAGE_CAP = 20   # 2000 MR events; past this the collapse order is not worth trusting


def draft_state_at(iid, when):
    """Was the MR a Draft at `when` — the moment its head pipeline was CREATED? 'draft' |
    'ready' | None (unknown). This is the #427 fix: GitLab stamps a pipeline with the MR's Draft
    state as the pipeline is assembled, and that history lives on the MR, so it survives whatever
    a job's `rules:`/`changes:` filtered out of the pipeline. A path-filtered pipeline carries no
    `.release-inputs` job while still being an ordinary non-Draft run (!1018) — absence of a
    marker cannot be read as 'Draft'; only the timestamp can say which regime the pipeline ran."""
    if not when:
        return None
    # THE SEED IS NOT UNCONDITIONALLY "ready". GitLab emits a system note when you DRAFT an
    # existing MR, but NO note at all for an MR CREATED as a Draft — the only draft-related note
    # such an MR will ever carry is the `ready` when someone undrafts it. So the FIRST draft note
    # also reports the regime BEFORE it: `ready` first means created-as-Draft, `draft` first means
    # created-ready. Seeding "ready" unconditionally read a created-as-Draft MR as ready for its
    # whole pre-undraft life, which would arm a Draft-scoped pipeline — #411 failing OPEN, the
    # mirror of the !1018 case #427 was filed for. Measured: !1347 was created as a Draft, and its
    # pipeline 9633 (created 01:51:14Z) correctly carried no `build` job — `build`'s rule 1
    # suppresses only on CI_MERGE_REQUEST_DRAFT == "true" and its `changes:` list matches
    # `crates/**/*`, which the diff touched — yet draft_state_at said "ready".
    # A never-toggled MR still yields "ready": an unauthored Draft is unreachable through this
    # path, because a created-as-Draft MR can only become armable by being undrafted first.
    state, first, last = "ready", None, ""
    for page in range(1, NOTES_PAGE_CAP + 1):
        notes = j.gl("/merge_requests/%s/notes?per_page=100&page=%d&sort=asc&order_by=created_at"
                     % (iid, page))
        if notes is None:
            return None                                    # unreadable history is not 'ready'
        if not notes:
            return state
        for n in notes:
            ts = n.get("created_at") or ""
            if not n.get("system") or not ts:
                continue
            last = ts
            m = DRAFT_RX.search(n.get("body") or "")
            if m:
                v = m.group(1).lower()
                if first is None:
                    first = v
                    # The regime BEFORE the first draft note. `ready` first means the MR was
                    # created as a Draft; `draft` first means it was created ready (the seed).
                    if v == "ready":
                        state = "draft"
                if ts > when:
                    # `when` falls before this note, and the seed is now known — decided.
                    return state
                state = v
                continue
            # A non-draft note after `when` is only conclusive once the seed is known. While
            # `first` is None the seed is still unknown, so we must keep scanning: a created-as-
            # Draft MR has NO pre-undraft draft note, and stopping here would return the "ready"
            # seed for a window that was really a Draft.
            if first is not None and ts > when:
                return state                               # everything after `when` is irrelevant
        if len(notes) < 100:
            return state
        if first is not None and last and last > when:
            return state
    return None      # never reached `when` or the end within the cap: cannot say, so refuse


def anchor_touch_state(iid, mr_sha):
    """True | False | None: does the MR's diff touch a `.release-inputs` path at `mr_sha`?
    None whenever the answer cannot be established (fail closed)."""
    pats = release_input_patterns(mr_sha)
    if pats is None:
        return None
    ch = j.gl("/merge_requests/%s/changes" % iid)
    if ch is None or ch.get("overflow"):
        return None
    rows = ch.get("changes") or []
    paths = sorted({p for x in rows for p in (x.get("old_path"), x.get("new_path")) if p})
    return diff_touches_release_inputs(paths, pats)


def head_pipeline_verdict(mr_sha, hp, job_names, markers, draft, touched=None):
    """('ok', why) | ('refuse', why). Checks 1-3 of the required head_pipeline gate; EVERY
    unknown refuses — an unreadable field is not a pass.

    The Draft decision is `draft` (see draft_state_at), NOT the marker set: `markers` can only
    CORROBORATE, because a non-Draft pipeline whose diff misses the anchor jobs creates no marker
    at all (#427, !1018). `touched` says whether the diff touches the anchor."""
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
    if draft is None:
        return "refuse", ("head_pipeline %s: the MR's Draft history around its creation time is "
                          "unreadable — cannot tell which regime the pipeline ran, refusing" % hid)
    if draft == "draft":
        return "refuse", ("head_pipeline %s was created at %s while the MR was still a DRAFT — a "
                          "Draft-run pipeline is not armable until a non-Draft pipeline exists on "
                          "this head (#411)" % (hid, hp.get("created_at")))
    if markers is None:
        return "refuse", ("release-inputs marker set unreadable at %s — cannot corroborate the "
                          "non-Draft run" % (hsha or "?")[:8])
    present = sorted(set(job_names) & markers)
    if present:
        return "ok", ("non-Draft pipeline (MR not a Draft at %s) with release-inputs marker: %s"
                      % (hp.get("created_at"), ",".join(present)))
    if touched is None:
        return "refuse", ("head_pipeline %s carries no release-inputs marker and the diff's anchor "
                          "coverage is undetermined — refusing" % hid)
    if touched:
        return "refuse", ("head_pipeline %s: the diff touches a release input, so a non-Draft "
                          "pipeline WOULD carry a marker and none is present — the pipeline does "
                          "not match the non-Draft regime; refusing" % hid)
    return "ok", ("non-Draft pipeline (MR not a Draft at %s); no marker expected — the diff misses "
                  "every `.release-inputs` path" % hp.get("created_at"))


# --- the stale-base guard (#602, option 3) -----------------------------------------------------
# MEASURED 2026-11-17: !1553 and !1552 were each green against their OWN base and the COMBINATION
# broke main. !1553's constructors do not set `reasoning_tokens`; `Event` gained that field on main
# (`b10127ee`, #599) inside the 4 commits that landed between !1553's base `275e9712` and its merge
# `36b72db3`. Neither tree is wrong alone, so no per-MR rule can see it — and this instance is CE
# (`/version` enterprise:false, `merge_pipelines_enabled` absent), so a merged-results pipeline does
# not exist. The mechanism left is the cheap one: a pipeline that never saw the merged tree is not
# evidence about the merged tree, so do not arm on it.
#
# SCOPE, and why it is not "any movement": measured over the last 20 merges into main, main had
# moved since the pipeline's base for 11 of them (55%), but the movement landed in a scope the MR
# also touches for only 4 (20%). The blunt rule would freeze or re-run 330 runner-min to buy what
# 119 buys, and a guard that blocks half the fleet gets disabled rather than obeyed.
#
# HONEST LIMIT: this refuses to ARM on a stale base. An MR armed BEFORE main moved is not disarmed
# here — disarming on every tick would thrash the fleet, since main moves on most ticks. That case
# is covered by the rebase the supervisor's sweep already asks for, and by the arm-time refusal on
# the next cycle. Stated rather than hidden.
_CMP = {}
_MAIN_TIP = {}


def _cmp_paths(base, head):
    """{path} changed in `base..head`, or None when it cannot be PROVEN complete.

    NOT `/repository/compare`. Measured 2026-11-17 on this instance: that endpoint IGNORES
    `per_page` and `page` (21 diffs returned for both `per_page=20` and `per_page=100`, and
    `page=2` repeated page 1's first file) and NEVER sets `has_more` — the key is absent from the
    response, not false. A truncated diff array there is indistinguishable from a complete one,
    which would make a moved main look disjoint from an MR it really shares code with: a fail-open
    in a guard whose entire job is to refuse on ignorance.

    So this walks two endpoints that DO paginate (verified: page 1 != page 2 on both) — the commit
    list, to find the commits in the range, and each commit's own diff, to collect its paths. A
    final page that comes back FULL means more exists and we refused to look, which is UNKNOWN,
    not a short answer. Every caller refuses on None."""
    key = (base, head)
    if key in _CMP:
        return _CMP[key]
    if base == head:
        _CMP[key] = set()
        return set()
    # The range, as commits reachable from `head` and listed before `base` (the endpoint is
    # reverse-chronological, so every commit strictly between them precedes `base`).
    shas, seen_base, page = [], False, 1
    while page <= 60:
        chunk = j.gl("/repository/commits?ref_name=%s&per_page=100&page=%d" % (head, page))
        if chunk is None:
            _CMP[key] = None
            return None
        for c in chunk:
            cid = c.get("id")
            if cid == base:
                seen_base = True
                break
            if cid:
                shas.append(cid)
        if seen_base or len(chunk) < 100:
            break
        page += 1
    if not seen_base:
        _CMP[key] = None        # `base` is not reachable from `head` in the window we walked
        return None
    if len(shas) > 200:
        _CMP[key] = None        # pathological movement: refuse rather than spend minutes proving it
        return None
    paths = set()
    for sha in shas:
        dpage = 1
        while dpage <= 20:
            chunk = j.gl("/repository/commits/%s/diff?per_page=100&page=%d" % (sha, dpage))
            if chunk is None:
                _CMP[key] = None
                return None
            for x in chunk:
                for p in (x.get("old_path"), x.get("new_path")):
                    if p:
                        paths.add(p)
            if len(chunk) < 100:
                break
            dpage += 1
        else:
            _CMP[key] = None    # this commit's diff was still full at the page limit: unproven
            return None
    _CMP[key] = paths
    return paths


def path_scope(path):
    """The comparison key for a path: the crate directory under `crates/`, else the top-level
    component. Coarse on purpose — it answers 'same region of the tree', not 'same hunk'."""
    parts = path.split("/")
    if parts[0] == "crates" and len(parts) > 1:
        return "/".join(parts[:2])
    return parts[0]


def main_tip():
    """The tip of `main` right now, or None. Cached for the run, because a sweep arms many MRs and
    they must all be judged against the SAME main or the run contradicts itself."""
    if "v" in _MAIN_TIP:
        return _MAIN_TIP["v"]
    b = j.gl("/repository/branches/main")
    _MAIN_TIP["v"] = ((b or {}).get("commit") or {}).get("id")
    return _MAIN_TIP["v"]


def main_moved_verdict(base_sha, head_sha, tip):
    """('ok'|'refuse', why) — has main moved since this pipeline's base, in a region the MR touches?
    EVERY unknown refuses: an unreadable tip, an unreadable compare and a truncated compare are all
    'cannot prove the merge is covered', which is not a pass."""
    if not base_sha or not head_sha:
        return "refuse", ("diff_refs incomplete (base=%s head=%s) — cannot tell what this MR "
                          "changes" % ((base_sha or "?")[:8], (head_sha or "?")[:8]))
    if not tip:
        return "refuse", ("main's tip is unreadable — cannot tell whether this pipeline's base is "
                          "still current, and an unverifiable base is not a fresh one")
    if tip == base_sha:
        return "ok", "main has not moved since the pipeline's base (%s)" % tip[:8]
    mr = _cmp_paths(base_sha, head_sha)
    if mr is None:
        return "refuse", ("this MR's changed-path set is unreadable — cannot prove it is disjoint "
                          "from what landed on main")
    mv = _cmp_paths(base_sha, tip)
    if mv is None:
        return "refuse", ("main moved (%s..%s) but its changed-path set is unreadable — cannot "
                          "prove the movement is disjoint from this MR"
                          % (base_sha[:8], tip[:8]))
    shared = sorted({path_scope(p) for p in mr} & {path_scope(p) for p in mv})
    if shared:
        return "refuse", ("main moved since this pipeline's base (%s..%s) and the movement lands in "
                          "%s, which this MR also touches — this green is against a tree that will "
                          "NOT be the merged tree. Rebase onto main and push: a pipeline on the new "
                          "base is the only evidence that covers the merge (#602)"
                          % (base_sha[:8], tip[:8], ", ".join(shared[:4])))
    return "ok", ("main moved (%s..%s) but every changed path is disjoint from this MR's %s"
                  % (base_sha[:8], tip[:8],
                     ", ".join(sorted({path_scope(p) for p in mr})[:3]) or "none"))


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
    # The Draft decision itself (#427): from the MR's note history at the pipeline's creation
    # time, never from which jobs a path-filtered pipeline happens to contain.
    # Bodies are the EXACT bytes this instance emits (captured from !979, which really toggled):
    # "marked this merge request as **draft**" — a bare system note, no actor prefix.
    NOTES = [
        {"system": True, "created_at": "2026-10-01T09:00:00.000Z",
         "body": "marked this merge request as **draft**"},
        {"system": True, "created_at": "2026-10-02T09:00:00.000Z",
         "body": "marked this merge request as **ready**"},
        {"system": False, "created_at": "2026-10-03T09:00:00.000Z",
         "body": "marked this merge request as **draft**"},          # not a system note: ignored
        {"system": True, "created_at": "2026-10-04T09:00:00.000Z",
         "body": "marked this merge request as a **draft**"},        # older/tolerant spelling
    ]

    def _fake_gl(path):
        if "/notes" not in path:
            return None
        # `[?&]page=` — matching bare `page=` here hits `per_page=100` first and silently
        # returns page 2, which made every window read "ready" and hid the Draft path.
        return NOTES if int(re.search(r"[?&]page=(\d+)", path).group(1)) == 1 else []

    # CREATED AS A DRAFT. GitLab writes NO note when an MR is created already-draft, so the only
    # draft-related note such an MR carries is the `ready` when it is undrafted. Before that note
    # the MR WAS a Draft — the seed that assumed "ready" here armed Draft-scoped pipelines
    # (#411 failing open; measured on !1347, pipeline 9633). One note, and it is `ready`.
    CREATED_DRAFT = [
        {"system": True, "created_at": "2026-10-02T09:00:00.000Z",
         "body": "marked this merge request as **ready**"},
    ]
    # CREATED READY, then drafted, never readied again: the mirror shape, so the seed cannot be
    # faked a different way.
    CREATED_READY = [
        {"system": True, "created_at": "2026-10-02T09:00:00.000Z",
         "body": "marked this merge request as **draft**"},
    ]
    NEVER_TOGGLED = [
        {"system": True, "created_at": "2026-10-02T09:00:00.000Z",
         "body": "added 1 commit"},
    ]

    def _stub(notes):
        def f(path):
            if "/notes" not in path:
                return None
            return notes if int(re.search(r"[?&]page=(\d+)", path).group(1)) == 1 else []
        return f

    _orig_gl = j.gl
    try:
        j.gl = _fake_gl
        assert draft_state_at(1, "2026-09-30T00:00:00.000Z") == "ready"  # created ready
        assert draft_state_at(1, "2026-10-01T12:00:00.000Z") == "draft"  # inside a Draft window
        assert draft_state_at(1, "2026-10-02T12:00:00.000Z") == "ready"  # the !1018 window
        assert draft_state_at(1, "2026-10-05T00:00:00.000Z") == "draft"  # re-drafted later
        assert draft_state_at(1, None) is None

        # The created-as-Draft shape: before the single `ready` note it was a Draft; after, ready.
        j.gl = _stub(CREATED_DRAFT)
        assert draft_state_at(1, "2026-10-01T12:00:00.000Z") == "draft", \
            "a created-as-Draft MR must read 'draft' before it is undrafted (#427/#411)"
        assert draft_state_at(1, "2026-10-03T12:00:00.000Z") == "ready", \
            "after the undraft note it is ready — the !1018 case must still arm"

        # The mirror: created ready, then drafted, never readied. Must NOT flip to ready after.
        j.gl = _stub(CREATED_READY)
        assert draft_state_at(1, "2026-10-01T12:00:00.000Z") == "ready"
        assert draft_state_at(1, "2026-10-03T12:00:00.000Z") == "draft"

        # No draft-related note at all: unchanged, and this is the case that must still arm.
        j.gl = _stub(NEVER_TOGGLED)
        assert draft_state_at(1, "2026-10-03T12:00:00.000Z") == "ready"

        # Unreadable is never "ready", in every fixture.
        j.gl = lambda path: None
        assert draft_state_at(1, "2026-10-02T12:00:00.000Z") is None     # unreadable != ready
    finally:
        j.gl = _orig_gl
    # The head_pipeline gate. Every unknown refuses; only a green, sha-matched pipeline assembled
    # in the NON-Draft regime passes. `M` is the marker set; `HP` is a green head sha-matched to
    # "abc", created while the MR was not a Draft.
    T = "2026-11-01T10:00:00.000Z"
    HP = {"id": 7665, "status": "success", "sha": "abc", "created_at": T}
    assert head_pipeline_verdict("abc", HP, ["test", "build"], M, "ready")[0] == "ok"
    assert head_pipeline_verdict("abc", HP, ["test"], None, "ready")[0] == "refuse"  # markers unread
    assert head_pipeline_verdict("abc", HP, None, M, "ready")[0] == "refuse"         # jobs unread
    assert head_pipeline_verdict("def", HP, ["build"], M, "ready")[0] == "refuse"    # sha rewrite
    assert head_pipeline_verdict("abc", dict(HP, status="running"), ["build"], M, "ready")[0] == "refuse"
    assert head_pipeline_verdict("abc", dict(HP, status="failed"), ["build"], M, "ready")[0] == "refuse"
    assert head_pipeline_verdict("abc", None, ["build"], M, "ready")[0] == "refuse"  # head absent
    assert head_pipeline_verdict("abc", HP, ["build"], M, None)[0] == "refuse"       # history unread
    # BOTH WAYS, the whole point of #427.
    # (a) #411 stays pinned: a pipeline created inside a Draft window is refused — and refused
    #     even when it carries a marker, because a Draft run's jobs say nothing about arming.
    v, why = head_pipeline_verdict("abc", HP, ["test", "build"], M, "draft")
    assert v == "refuse" and "DRAFT" in why, why
    # (b) !1018's real shape: green, sha-matched, NON-Draft, path-filtered down to no marker at
    #     all, and a diff that touches no release input -> ARMED.
    v, why = head_pipeline_verdict("abc", HP, ["test", "conformance", "lint"], M, "ready", False)
    assert v == "ok" and "not a Draft" in why and "no marker expected" in why, why
    # (c) no marker AND the diff DOES touch a release input: a non-Draft pipeline would have
    #     created one, so this is not the regime we think it is -> refuse.
    v, why = head_pipeline_verdict("abc", HP, ["test", "conformance"], M, "ready", True)
    assert v == "refuse" and "WOULD carry a marker" in why, why
    # (d) no marker and the diff's anchor coverage is undetermined -> refuse, never assume.
    assert head_pipeline_verdict("abc", HP, ["test"], M, "ready", None)[0] == "refuse"

    # --- #602 option 3: the stale-base guard, BOTH WAYS -------------------------------------
    # A guard that only ever refuses is untestable and a guard that only ever passes is
    # decoration, so this drives the arm and the refusal from the same stub.
    BASE, HEAD_, TIP = "b" * 40, "a" * 40, "c" * 40
    MR_C, MAIN_C = "1" * 40, "2" * 40          # one commit inside each range

    def _cmp_stub(mr_paths, main_paths, *, fail=False, truncated=False, diff_full=False):
        """Stubs the TWO endpoints the guard actually reads. `/repository/compare` is deliberately
        not stubbed: it is the endpoint the guard must NOT trust (it ignores paging and never sets
        `has_more`), and a stub for it would hide a regression back to it."""
        def f(path):
            if fail:
                return None
            m = re.search(r"/repository/commits/([0-9a-f]+)/diff", path)
            if m:
                sha = m.group(1)
                if diff_full:                       # a page that is always FULL -> unproven
                    return [{"old_path": "crates/x/f%d.rs" % i} for i in range(100)]
                ps = mr_paths if sha == MR_C else main_paths if sha == MAIN_C else []
                return [{"old_path": p, "new_path": p} for p in ps]
            m = re.search(r"/repository/commits\?ref_name=([0-9a-f]+)", path)
            if m:
                if truncated:                   # a FULL page that never reaches `base`
                    return [{"id": "9" * 40} for _ in range(100)]
                ref = m.group(1)
                if ref == HEAD_:
                    return [{"id": MR_C}, {"id": BASE}]
                if ref == TIP:
                    return [{"id": MAIN_C}, {"id": BASE}]
                return []
            return None
        return f

    _orig_gl2 = j.gl
    try:
        # Both ways on the DECISION: disjoint movement arms, shared scope refuses.
        _CMP.clear()
        j.gl = _cmp_stub(["crates/jack-cli/src/a.rs"], ["crates/jack-core/src/b.rs"])
        v, why = main_moved_verdict(BASE, HEAD_, TIP)
        assert v == "ok" and "disjoint" in why, why
        # The !1553 shape exactly: main gained `reasoning_tokens` in jack-core, and this MR
        # constructs those events in jack-core too. Green, and not evidence about the merge.
        _CMP.clear()
        j.gl = _cmp_stub(["crates/jack-core/src/event.rs"], ["crates/jack-core/src/lib.rs"])
        v, why = main_moved_verdict(BASE, HEAD_, TIP)
        assert v == "refuse" and "crates/jack-core" in why, why
        # base == tip: main never moved, nothing to cover.
        _CMP.clear()
        j.gl = _cmp_stub([], [])
        assert main_moved_verdict(TIP, HEAD_, TIP)[0] == "ok"
        # EVERY unknown refuses — fail closed, never "assume disjoint". These are the three real
        # unproven shapes: the API is unreadable, the commit list page is FULL and never reaches
        # `base` (so the range could extend past what we walked), and a commit's diff page is FULL
        # at the page limit.
        for kw in ({"fail": True}, {"truncated": True}, {"diff_full": True}):
            _CMP.clear()
            j.gl = _cmp_stub(["crates/x/a.rs"], ["crates/x/a.rs"], **kw)
            assert main_moved_verdict(BASE, HEAD_, TIP)[0] == "refuse", kw
        _CMP.clear()
        j.gl = _cmp_stub([], [])
        assert main_moved_verdict(BASE, HEAD_, None)[0] == "refuse"    # main tip unreadable
        assert main_moved_verdict(None, HEAD_, TIP)[0] == "refuse"     # base unreadable
        # A path OUTSIDE crates/ scopes to its top-level component, so `docs/` movement does not
        # silently collide with `crates/` movement just because both are in the repo.
        assert path_scope("docs/ci/197-x.md") == "docs"
        assert path_scope("crates/jack-core/src/lib.rs") == "crates/jack-core"
    finally:
        j.gl = _orig_gl2

    # #486: the credential is fed to curl on STDIN — no temp file, no token on the command line.
    # Prove it by stubbing subprocess.run and making any mkstemp() a hard failure.
    import subprocess as _sp, tempfile as _tf
    _calls = []
    class _R:
        returncode, stdout, stderr = 1, "", ""
    _orig_run, _orig_mk = _sp.run, _tf.mkstemp
    _sp.run = lambda argv, **kw: (_calls.append((argv, kw)), _R())[1]
    _tf.mkstemp = lambda *a, **k: (_ for _ in ()).throw(
        AssertionError("#486: a credential temp file was created"))
    try:
        assert j.gl("/merge_requests/1") is None       # stubbed curl "fails" -> FETCH FAILED
        j.curl(["/x"], tok="tok-486")
    finally:
        _sp.run, _tf.mkstemp = _orig_run, _orig_mk
    assert len(_calls) == 2, _calls
    for argv, _kw in _calls:
        assert argv[:1] == ["curl"], argv
        k = argv.index("-K")
        assert argv[k + 1] == "-", argv                 # the config comes from stdin, not a path
        assert "tok-486" not in " ".join(argv), argv    # the token never rides argv
    assert _calls[0][1].get("input", "").startswith('header = "PRIVATE-TOKEN: '), _calls[0][1]
    assert "tok-486" in _calls[1][1].get("input", ""), _calls[1][1]
    print("SELF-TEST PASS: a by-jack MR is refused; an MR without the label is not. The Draft "
          "regime is read from the MR's own history at the pipeline's creation time, so a "
          "path-filtered non-Draft pipeline (!1018, no marker, no release-input in the diff) IS "
          "armed, while a pipeline created while the MR was a Draft is refused even with a marker "
          "(#411 / !933). The window BEFORE the first draft note is now read from that note's "
          "direction, so an MR CREATED as a Draft (no draft note at all, only the undrafting "
          "'ready') reads 'draft' for its whole pre-undraft life instead of arming a Draft-scoped "
          "green; an MR that never toggled still reads 'ready'. No marker plus an anchor touch, or "
          "undetermined coverage, refuses. Every unreadable field refuses. #602: an MR whose base "
          "is stale AND whose touched scope overlaps what landed on main since is refused (a "
          "green on a tree that will not be the merged tree is not evidence), while disjoint "
          "main movement still arms — and an unreadable or truncated compare refuses.")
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
    # The token rides in a -K config on STDIN, never a `-H` and never a temp file (fleet rule).
    r = j.curl(["-X", "PUT", "--data", "merge_when_pipeline_succeeds=true",
                f"{API}/projects/{PROJ}/merge_requests/{iid}/merge"],
               tok=TOKEN, timeout=None)
    try:
        return json.loads(r.stdout or "{}")
    except Exception:
        return {}


def disarm(iid):
    """Cancel merge-when-pipeline-succeeds. Mirrors arm()'s own curl pattern deliberately:
    jack_ops.gl() is GET-only (signature is gl(path)), so routing a POST through it raises
    TypeError and takes the whole reconciler down."""
    r = j.curl(["-X", "POST",
                f"{API}/projects/{PROJ}/merge_requests/{iid}"
                "/cancel_merge_when_pipeline_succeeds"],
               tok=TOKEN, timeout=None)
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
    # #427: decide the regime from the MR's OWN evidence — its Draft history at the moment the
    # pipeline was created, and its diff — never from which jobs a path-filtered pipeline happens
    # to contain. !1018 was green and non-Draft with no marker: arming it is correct, and the old
    # "no marker ⇒ Draft" reading refused it forever. Both are None when unreadable, and every
    # None refuses inside the gate, so this widens what is armed without widening what is guessed.
    draft = draft_state_at(iid, hp.get("created_at")) if hp else None
    touched = anchor_touch_state(iid, mr_sha) if hp else None
    verdict, why = head_pipeline_verdict(mr_sha, hp, names, markers, draft, touched)
    if verdict != "ok":
        skipped.append((iid, why))
        continue
    # #602 option 3 — the stale-base guard. A pipeline is evidence about the tree it RAN on, and an
    # MR pipeline runs on the MR's own base: two green MRs whose bases each miss what the other
    # added can still break main (measured: !1552 + !1553). Refuse to arm when main moved since
    # this pipeline's base IN A SCOPE THIS MR TOUCHES. Applies to main-targeted MRs only: another
    # target's tip is a different question this guard has no evidence for.
    if (m.get("target_branch") or "main") == "main":
        _dr = det.get("diff_refs") or {}
        sb_verdict, sb_why = main_moved_verdict(_dr.get("base_sha"), _dr.get("head_sha") or mr_sha,
                                                main_tip())
        if sb_verdict != "ok":
            skipped.append((iid, sb_why))
            continue
    else:
        sb_why = None
    if DRY:
        arm2d.append((iid, "WOULD ARM [witness: %s%s]"
                      % (why, "; base: " + sb_why if sb_why else ""), ds))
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
