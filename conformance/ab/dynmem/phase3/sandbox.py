#!/usr/bin/env python3
"""Phase-3 execution sandbox (venue A, Ivo-approved): run model-written fixes under bwrap with the design's
isolation posture — network OFF, read-only FS except a scratch dir, CPU+wall capped, no install. Tiny fixed
offline pytest suites only. Returns GRADED fraction-of-tests-passing.

run_tests(solution_code, test_code) -> {"passed":int,"total":int,"frac":float,"err":str|None,"timeout":bool}
  - solution.py = the model's corrected module (we overwrite the whole module with its fix)
  - test_task.py = the fixed suite (stdlib + pytest only)
total is counted from `def test_` in the suite (deterministic), so a collection error = 0/total (frac 0), not a crash.
"""
import os, re, shutil, subprocess, tempfile

PY = "/usr/bin/python3"
WALL = 20          # seconds, SIGKILL
CPU = 15           # seconds CPU rlimit
NPROC = 256        # rlimit, anti-forkbomb


def _bwrap_cmd(workdir):
    # read-only system, private everything, NO network; scratch bound rw at /work.
    cmd = ["bwrap", "--unshare-all", "--die-with-parent", "--new-session",
           "--ro-bind", "/usr", "/usr",
           "--ro-bind", "/etc", "/etc",
           "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
           "--bind", workdir, "/work", "--chdir", "/work",
           "--setenv", "PATH", "/usr/bin:/bin",
           "--setenv", "HOME", "/work",
           "--setenv", "PYTHONDONTWRITEBYTECODE", "1"]
    # merged-usr symlinks so /bin,/lib,/lib64 resolve inside the sandbox
    for link, target in (("/bin", "usr/bin"), ("/lib", "usr/lib"), ("/lib64", "usr/lib64"), ("/sbin", "usr/sbin")):
        if os.path.exists(link):
            cmd += ["--symlink", target, link]
    # inner: cap CPU + procs, then run pytest quietly, no cache, no network plugins
    inner = ["prlimit", f"--cpu={CPU}", f"--nproc={NPROC}", "--",
             PY, "-I", "-m", "pytest", "-q", "--tb=no", "-p", "no:cacheprovider", "test_task.py"]
    return cmd + inner


def _count_tests(test_code):
    return max(1, len(re.findall(r"^\s*def\s+test\w*", test_code, re.M)))  # pytest collects any test* function


def _parse_passed(out):
    # pytest summary: "3 passed", "1 failed, 2 passed in 0.03s", "2 errors", etc.
    m = re.search(r"(\d+)\s+passed", out)
    return int(m.group(1)) if m else 0


def run_tests(solution_code, test_code, wall=WALL):
    total = _count_tests(test_code)
    work = tempfile.mkdtemp(prefix="p3sbx_")
    try:
        with open(os.path.join(work, "solution.py"), "w") as f:
            f.write(solution_code)
        with open(os.path.join(work, "test_task.py"), "w") as f:
            f.write(test_code)
        os.chmod(work, 0o777)
        try:
            p = subprocess.run(["timeout", "-s", "KILL", str(wall)] + _bwrap_cmd(work),
                               capture_output=True, text=True, timeout=wall + 10)
        except subprocess.TimeoutExpired:
            return {"passed": 0, "total": total, "frac": 0.0, "err": "wall-timeout(outer)", "timeout": True}
        out = (p.stdout or "") + (p.stderr or "")
        if p.returncode == 137 or "Killed" in out:
            return {"passed": 0, "total": total, "frac": 0.0, "err": "killed(cpu/wall)", "timeout": True}
        passed = _parse_passed(out)
        err = None if passed else (out.strip().splitlines()[-1][:200] if out.strip() else "no-output")
        return {"passed": passed, "total": total, "frac": passed / total, "err": err, "timeout": False}
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    # SELF-TEST: correct fix → all pass; buggy fix → fails; network attempt → blocked (proves isolation).
    tests = 'from solution import add\n\ndef test_a():\n    assert add(2,3)==5\n\ndef test_b():\n    assert add(-1,1)==0\n'
    good = "def add(a, b):\n    return a + b\n"
    bad = "def add(a, b):\n    return a - b\n"
    print("GOOD:", run_tests(good, tests))
    print("BAD :", run_tests(bad, tests))
    net_test = ('def test_net():\n    import socket\n'
                '    s=socket.create_connection(("1.1.1.1",53),timeout=3)\n')
    net_sol = "x=1\n"
    r = run_tests(net_sol, "from solution import x\n" + net_test)
    print("NET :", r, "(expect 0 passed → network blocked)")
