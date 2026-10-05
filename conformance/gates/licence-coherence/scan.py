#!/usr/bin/env python3
"""Licence coherence gate (#114).

The machine-readable licence must be declared in exactly ONE place — the root
``[workspace.package].license`` — and every member crate must resolve to that same expression
(by inheriting it with ``license.workspace = true``). ``licensing/apply.sh <dual|apache>`` sets
that one field; if a crate hard-codes its own ``license = "..."`` it keeps granting the OLD
expression after the pick, so the published metadata contradicts the LICENSE the pick shipped.

This gate resolves each member's *effective* licence the same way Cargo does (``cargo metadata
--no-deps``) and fails if any of them disagrees with the root. Before #114 the default (dual)
path agreed by accident while the apache path could not — this makes the disagreement visible.

  conformance/gates/licence-coherence/run.sh              # scan the repo; exit 1 on any disagreement
  conformance/gates/licence-coherence/run.sh --self-test  # prove the check catches the #114 shape

Exit: 0 coherent; 1 a disagreement / missing licence / vacuous scan.
Stdlib-only python3; needs `cargo` (to resolve inheritance).
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.abspath(os.path.join(HERE, "..", "..", ".."))


def read_workspace_license(root):
    """Return the [workspace.package].license expression from the root manifest, or None."""
    path = os.path.join(root, "Cargo.toml")
    try:
        text = open(path, encoding="utf-8").read()
    except OSError:
        return None
    try:
        import tomllib  # py3.11+

        data = tomllib.loads(text)
        lic = data.get("workspace", {}).get("package", {}).get("license")
        if lic:
            return lic
    except Exception:
        pass
    # Fallback for older python: read the licence line inside the [workspace.package] section.
    m = re.search(r"(?ms)^\[workspace\.package\][^\n]*\n(.*?)(?=^\[|\Z)", text)
    if m:
        for line in m.group(1).splitlines():
            mm = re.match(r'\s*license\s*=\s*"([^"]*)"', line)
            if mm:
                return mm.group(1)
    return None


def cargo_metadata(root):
    """Run `cargo metadata --no-deps` and return the parsed JSON."""
    proc = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=root,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        sys.stderr.write(proc.stderr)
        raise SystemExit(
            "licence-coherence: `cargo metadata` failed (exit %d); cannot resolve licences"
            % proc.returncode
        )
    return json.loads(proc.stdout)


def effective_licenses(metadata):
    """(name, effective_license_or_None) for every workspace member, sorted by name."""
    return sorted(
        (p["name"], p.get("license")) for p in metadata.get("packages", [])
    )


def check(packages, root_license):
    """Return a list of violation strings ([] == coherent). Pure, so it is self-testable."""
    violations = []
    if not root_license:
        violations.append(
            "Cargo.toml has no [workspace.package].license — no root licence to check against"
        )
        return violations
    if not packages:
        violations.append(
            "no workspace member packages found — refusing to pass vacuously"
        )
        return violations
    for name, lic in packages:
        if not lic:
            violations.append(
                "%s: declares no license (expected %r via license.workspace = true)"
                % (name, root_license)
            )
        elif lic != root_license:
            violations.append(
                "%s: license = %r disagrees with [workspace.package].license = %r"
                % (name, lic, root_license)
            )
    return violations


def live(root):
    root_license = read_workspace_license(root)
    packages = effective_licenses(cargo_metadata(root))
    print("licence-coherence: root [workspace.package].license = %r" % (root_license,))
    for name, lic in packages:
        mark = "ok " if lic == root_license else "BAD"
        print("  [%s] %-14s %s" % (mark, name, lic))
    violations = check(packages, root_license)
    if violations:
        print("\nFAIL: root licence and %d manifest(s) disagree:" % len(violations))
        for v in violations:
            print("  - " + v)
        return 1
    print("\nOK: all %d member manifests resolve to %r" % (len(packages), root_license))
    return 0


def self_test():
    """Prove the check is not vacuous: it must flag the #114 shape and accept the fixed one."""
    failures = []

    def expect(label, got, want_violation):
        is_violation = bool(got)
        if is_violation != want_violation:
            failures.append(
                "%s: expected %s, got %r"
                % (label, "a violation" if want_violation else "no violation", got)
            )

    # Pure check() cases.
    expect("coherent dual", check([("a", "MIT OR Apache-2.0")], "MIT OR Apache-2.0"), False)
    expect("coherent apache", check([("a", "Apache-2.0")], "Apache-2.0"), False)
    expect("mixed (#114)", check([("a", "Apache-2.0"), ("b", "MIT OR Apache-2.0")], "Apache-2.0"), True)
    expect("missing crate licence", check([("a", None)], "Apache-2.0"), True)
    expect("empty package set", check([], "Apache-2.0"), True)
    expect("no root licence", check([("a", "Apache-2.0")], None), True)

    # Live-path case: a temp workspace proves Cargo resolves `license.workspace = true` and the
    # gate catches a hard-coded crate — the exact #114 shape, with no reliance on the repo state.
    if shutil.which("cargo") is None:
        failures.append("cargo not on PATH — cannot exercise the inheritance path")
    else:
        tmp = tempfile.mkdtemp(prefix="licence-coherence-selftest-")
        try:
            root_toml = (
                '[workspace]\nresolver = "2"\nmembers = ["a", "b"]\n\n'
                '[workspace.package]\nversion = "0.1.0"\nedition = "2021"\nlicense = "Apache-2.0"\n'
            )
            pkg = '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n%s\n'
            for crate in ("a", "b"):
                os.makedirs(os.path.join(tmp, crate, "src"))
                open(os.path.join(tmp, crate, "src", "lib.rs"), "w").write("")
            open(os.path.join(tmp, "Cargo.toml"), "w").write(root_toml)
            open(os.path.join(tmp, "a", "Cargo.toml"), "w").write(
                pkg % ("a", "license.workspace = true")
            )
            open(os.path.join(tmp, "b", "Cargo.toml"), "w").write(
                pkg % ("b", 'license = "MIT OR Apache-2.0"')
            )
            lic = read_workspace_license(tmp)
            if lic != "Apache-2.0":
                failures.append("temp root licence parsed as %r, expected 'Apache-2.0'" % lic)
            resolved = effective_licenses(cargo_metadata(tmp))
            expect("temp workspace mixed", check(resolved, lic), True)
            # Fix b to inherit — the normalised shape must pass.
            open(os.path.join(tmp, "b", "Cargo.toml"), "w").write(
                pkg % ("b", "license.workspace = true")
            )
            resolved = effective_licenses(cargo_metadata(tmp))
            expect("temp workspace normalised", check(resolved, lic), False)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)

    if failures:
        print("licence-coherence self-test FAILED:")
        for f in failures:
            print("  - " + f)
        return 1
    print("licence-coherence self-test OK: flags the #114 disagreement, accepts the inheritance.")
    return 0


def main():
    ap = argparse.ArgumentParser(description="licence coherence gate (#114)")
    ap.add_argument("--self-test", action="store_true", help="exercise the checker and exit")
    ap.add_argument(
        "--root", default=REPO_ROOT, help="repository root (default: the gate's repo)"
    )
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    return live(os.path.abspath(args.root))


if __name__ == "__main__":
    sys.exit(main())
