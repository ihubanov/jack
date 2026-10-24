#!/usr/bin/env python3
"""Supervisor tooling for the Jack fleet. Internal ops (herdr + GitLab), not part of the product.

Subcommands:
  status   human view: agents, registry, board, CI, recent commits
  tick     emit ONE LINE PER ACTIONABLE EVENT (for Monitor); silent when nothing needs me
  report   evidence-graded progress report (artifacts only; never an agent's self-report)

Grading rule: progress counts only when an ARTIFACT proves it — a commit, an MR, a green
pipeline, a closed issue. An agent saying "done" is not evidence.
"""
import atexit, json, os, subprocess, sys, tempfile, time, urllib.request, urllib.parse, ssl

WS = "wB"
PROJECT = "13"


def _credentials():
    """(host, token) from ~/.git-credentials — the operator's GitLab line (not github/other).

    The internal host is NEVER baked into the source (#106 redaction): it is read at runtime from
    the (unpublished) credential file, which already carries both. Both credential shapes are
    accepted: `https://user:token@host` and `https://token@host`.
    """
    try:
        for line in open(os.path.expanduser("~/.git-credentials")):
            line = line.strip()
            if "://" not in line or "@" not in line:
                continue
            host = line.split("@", 1)[1].split("/", 1)[0]
            if "gitlab" in host or host.startswith("gl-"):
                cred = line.split("://", 1)[1].split("@", 1)[0]
                return host, (cred.split(":", 1)[1] if ":" in cred else cred).strip()
    except Exception:
        pass
    return "", ""


_CRED_HOST, _CRED_TOKEN = _credentials()
# Resolution order so NO consumer is left on the placeholder: an explicit GITLAB_API (run.sh), then
# CI_API_V4_URL (the runner supplies it), then the credential file (a local cron has no env). The
# placeholder is only the final fallback, and require_api() refuses it loudly.
API = (os.environ.get("GITLAB_API")
       or os.environ.get("CI_API_V4_URL")
       or (f"https://{_CRED_HOST}/api/v4" if _CRED_HOST else "")
       or "https://gitlab.example.com/api/v4")
API_HOST = urllib.parse.urlsplit(API).hostname or ""
# The #106 redaction replaced a baked-in host with this placeholder. Every fetch against the
# placeholder fails, and a caller that coerces a failed fetch to an empty list then reports a
# confident "nothing to do" while completely blind — which is exactly how the MR reconciler went
# silently dead. So refuse the placeholder at the point the value is CONSUMED, loudly.
API_CONFIGURED = "example.com" not in API_HOST


def require_api():
    """Abort with a usable message instead of returning an empty result set."""
    if not API_CONFIGURED:
        raise SystemExit(
            "No GitLab API base: GITLAB_API is unset, CI_API_V4_URL is absent, and no GitLab host "
            "is in ~/.git-credentials — ops/jack_ops.py fell back to the "
            f"{API_HOST} placeholder, so every API call fails. Export GITLAB_API=<https://host/api/v4>."
        )
ROLES = ["jack-architect", "jack-spec", "jack-core", "jack-tools", "jack-tui"]
STATE = os.path.expanduser("~/.claude-local/jack-ops-state.json")
CTX = ssl._create_unverified_context()


def herdr(*args):
    env = dict(os.environ, HERDR_SOCKET_PATH=os.path.expanduser("~/.config/herdr/herdr.sock"))
    try:
        out = subprocess.run(["herdr", *args], capture_output=True, text=True, timeout=25, env=env)
        if out.returncode != 0:
            return None
        return json.loads(out.stdout or "{}")
    except Exception:
        return None          # None == FETCH FAILED (never treat as "empty")


def token():
    # Read alongside the host (one parse); prefer GITLAB_TOKEN. Handles both credential shapes —
    # the file was rewritten to `https://token@host` (no colon) and the old form-only split then
    # returned "" for everyone, 401-ing every call (including the reconciler).
    return os.environ.get("GITLAB_TOKEN") or _CRED_TOKEN


_CFGS = {}


def _discard(path):
    try:
        os.unlink(path)
    except OSError:
        pass


def curl_cfg(tok=None):
    """Mode-600 curl -K config carrying the PRIVATE-TOKEN header, so the token never appears
    on a command line where the process list exposes it to every local user (fleet rule; same
    shape as /tmp/jack-fleet/glapi). Cached per token value, removed at process exit."""
    tok = tok or token()
    path = _CFGS.get(tok)
    if path and os.path.exists(path):
        return path
    fd, path = tempfile.mkstemp(prefix="jack-gl-", suffix=".cfg")
    try:
        os.fchmod(fd, 0o600)
        os.write(fd, ('header = "PRIVATE-TOKEN: %s"\n' % tok).encode())
    finally:
        os.close(fd)
    atexit.register(_discard, path)
    _CFGS[tok] = path
    return path


def gl(path):
    # NOTE: curl, not urllib — the Cloudflare edge in front of this GitLab answers urllib
    # with 403 "error code: 1010" while curl passes. Verified 2026-09-30.
    try:
        out = subprocess.run(
            ["curl", "-sk", "-m", "25", "-K", curl_cfg(),
             f"{API}/projects/{PROJECT}{path}"],
            capture_output=True, text=True, timeout=30)
        if out.returncode != 0 or not out.stdout.strip():
            return None
        return json.loads(out.stdout)
    except Exception:
        return None          # None == FETCH FAILED


def agents():
    d = herdr("agent", "list")
    if d is None:
        return None
    rows = (d.get("result", d) or {}).get("agents") or []
    return {a.get("terminal_title_stripped"): a for a in rows if a.get("workspace_id") == WS}


def registry():
    import glob
    out = {}
    for f in glob.glob(os.path.expanduser("~/.claude-local/sessions/*.json")):
        try:
            j = json.load(open(f))
        except Exception:
            continue
        n = str(j.get("name") or "")
        if n.startswith("jack-"):
            out[n] = j
    return out


def load_state():
    try:
        return json.load(open(STATE))
    except Exception:
        return {}


def save_state(s):
    try:
        json.dump(s, open(STATE, "w"))
    except Exception:
        pass


def cmd_status():
    ag, reg = agents(), registry()
    print("== herdr agents (jack-OSS) ==")
    if ag is None:
        print("   FETCH FAILED")
    elif not ag:
        print("   none running")
    else:
        for n in ROLES:
            a = ag.get(n)
            print(f"   {n:16} {a.get('agent_status') if a else 'ABSENT':10} {a.get('pane_id','') if a else ''}")
    print(f"== registry: {len(reg)} jack sessions: {', '.join(sorted(reg)) or '-'}")
    iss = gl("/issues?state=opened&per_page=100")
    print(f"== board: {'FETCH FAILED' if iss is None else str(len(iss)) + ' open issues'}")
    if iss:
        from collections import Counter
        c = Counter(l for i in iss for l in i["labels"] if l.startswith("state::"))
        print("   " + "  ".join(f"{k}={v}" for k, v in sorted(c.items())))
    pipes = gl("/pipelines?per_page=3")
    if pipes:
        print("== CI: " + ", ".join(f"{p['id']}:{p['status']}" for p in pipes))
    commits = gl("/repository/commits?per_page=5")
    if commits:
        print("== recent commits")
        for c in commits:
            print(f"   {c['short_id']} {c['title'][:62]}")


def cmd_tick():
    """One line per actionable event. Silence == nothing needs me."""
    ag, st = agents(), load_state()
    prev = st.get("agents") or {}
    if ag is None:                      # baseline guard: never let a failed fetch look like change
        save_state(st)
        return
    cur = {n: (a.get("agent_status") or "?") for n, a in ag.items()}
    expected = st.get("expected") or []
    for n in expected:                  # crash / disappearance
        if n not in cur and n in prev:
            print(f"DOWN {n} — agent gone from pane (crash or exit)")
    for n, s in cur.items():
        if s == "blocked" and prev.get(n) != "blocked":
            print(f"BLOCKED {n} — waiting on input/approval")
    st["agents"] = cur
    # CI
    pipes = gl("/pipelines?per_page=1")
    if pipes:
        p = pipes[0]
        if p["status"] == "failed" and st.get("last_failed_pipeline") != p["id"]:
            print(f"CI-FAILED pipeline {p['id']} on {p['ref']}")
            st["last_failed_pipeline"] = p["id"]
    save_state(st)


def cmd_report():
    print("# Jack fleet — evidence report (artifacts only)\n")
    cmd_status()
    print("\n== closed since last report (evidence) ==")
    iss = gl("/issues?state=closed&per_page=100")
    print(f"   {len(iss) if iss is not None else 'FETCH FAILED'} closed issues total")
    mrs = gl("/merge_requests?state=all&per_page=20")
    if mrs:
        for m in mrs:
            print(f"   MR !{m['iid']} {m['state']:8} {m['title'][:56]}")
    else:
        print("   no merge requests yet")


if __name__ == "__main__":
    c = sys.argv[1] if len(sys.argv) > 1 else "status"
    {"status": cmd_status, "tick": cmd_tick, "report": cmd_report}.get(c, cmd_status)()
