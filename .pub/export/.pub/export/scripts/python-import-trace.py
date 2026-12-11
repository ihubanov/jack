"""Emit the import trace the #516 prune is driven from.

Run under the BUNDLED interpreter:

    TRACE_ROOT=<runtime>/python <runtime>/python/bin/python3 -I -B \
        scripts/python-import-trace.py <hunch.pyz> --selftest

Executes the zipapp's ``__main__`` in-process (``runpy`` understands a zipapp) and then
prints every ``sys.modules[...].__file__`` that resolves under TRACE_ROOT, relative to
that root. ``scripts/release.sh`` refuses to prune a path that appears in this output, so the
trace — not a hand-maintained guess about the layout — is the authority.

``-I`` keeps the run hermetic (no host user site-packages leaking into the module set) and
``-B`` stops bytecode writes into the runtime tree, which would otherwise be captured by
the deterministic re-pack.

The app's own stdout is redirected to stderr so stdout stays a pure, machine-readable
trace; the caller still sees the ``--selftest`` verdict on stderr and the exit status.
"""
import os
import runpy
import sys

if len(sys.argv) < 2:
    print("usage: python-import-trace.py <zipapp> [args...]", file=sys.stderr)
    sys.exit(2)

pyz = sys.argv[1]
args = sys.argv[2:]
root = os.environ.get("TRACE_ROOT", "")
real_root = os.path.realpath(root) if root else ""

saved_stdout = sys.stdout
saved_argv = sys.argv
sys.stdout = sys.stderr  # keep the trace clean; the app's output is diagnostics here
sys.argv = [pyz] + args

rc = 0
try:
    runpy.run_path(pyz, run_name="__main__")
except SystemExit as exc:
    rc = exc.code if isinstance(exc.code, int) else (0 if exc.code is None else 1)
finally:
    sys.stdout = saved_stdout
    sys.argv = saved_argv

paths = set()
for name in sorted(sys.modules):
    f = getattr(sys.modules[name], "__file__", None)
    if not f:
        continue
    rp = os.path.realpath(f)
    if real_root and (rp == real_root or rp.startswith(real_root + os.sep)):
        rp = os.path.relpath(rp, real_root)
    paths.add(rp)

print("# TRACE_MODULES_BEGIN")
for p in sorted(paths):
    print(p)
print("# TRACE_MODULES_END")
print("# TRACE_RC=%d" % rc)
sys.exit(rc)
