#!/usr/bin/env python3
"""jack-dev plugin freshness: the marketplace source, its checked-in stamp, and the INSTALLED cache
must agree (#477).

WHY THIS EXISTS. `ops/ci-watch.py`, the #477 instruction in `skills/work-issue/SKILL.md` and the
#486 rewrite of `tasks/ci-watch.sh` all lived in the repository for weeks while the model kept
receiving a plugin cache snapshot from 2026-09-30 that still polled `pipelines?per_page` and
printed `status`. The repo copy IS the marketplace source (`marketplace.json` name `jack-local`,
`source: {source: directory, path: .claude-local/plugins/jack-marketplace}`), but the installed
cache is keyed by the plugin's `version` — and `plugin.json` stayed at `0.1.0` in BOTH trees, so a
version-keyed refresh could never notice the content had moved on. Nothing compared the two.

WHAT IS ASSERTED.

  * `--check` (the gate; no network, no toolchain):
      1. the checked-in stamp `ops/jack-plugin.stamp` matches a digest recomputed over
         `.claude-local/plugins/jack-marketplace/plugins/jack-dev/**` — so editing any plugin file
         without updating the stamp REDS instead of shipping silently;
      2. the stamp's `version` equals the source `plugin.json` version;
      3. IF a claude-local plugin registry is present on this host, the installed cache tree for
         `jack-dev@jack-local` is byte-identical to the source and records the same version. A
         stale cache is a RED on that host, named file by file. On a host with no cache (CI) the
         arm prints `cache: absent` and does not invent a failure.

  * `--stamp` rewrites `ops/jack-plugin.stamp` from the source tree. Only run it as part of a
    deliberate plugin change; the diff is the acknowledgement that the marketplace source moved.

  * `--install` is the REFRESH PATH: copy the source tree over the registered cache installPath
    (atomically, digest-verified), update `installed_plugins.json` (version, lastUpdated,
    gitCommitSha) and `known_marketplaces.json` (lastUpdated). `--install` never edits the repo.

  * `--self-test` proves every arm can FAIL, on a temp tree only: a mutated plugin file, a missing
    stamp, a version-only mismatch, a drifted cache, and an extra cache file all RED; after
    `--install` the same cache checks GREEN. A gate only seen to pass is a claim (plan §6.4.1).

Exit codes: 0 pass, 1 drift/mismatch, 2 configuration error / unreadable input.

    python3 ops/jack-plugin-freshness.py --check
    python3 ops/jack-plugin-freshness.py --install
    python3 ops/jack-plugin-freshness.py --stamp
    python3 ops/jack-plugin-freshness.py --self-test

The home is `--home DIR`, else `$CLAUDE_LOCAL_HOME`, else `~/.claude-local`. `--source` and
`--stamp-file` exist for the self-test; the defaults are the repo's own paths.
"""
from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEFAULT_SOURCE = REPO / ".claude-local/plugins/jack-marketplace/plugins/jack-dev"
DEFAULT_STAMP = REPO / "ops/jack-plugin.stamp"
PLUGIN_KEY = "jack-dev@jack-local"


def die(msg: str, code: int = 2) -> "NoReturn":
    print("ERROR: " + msg, file=sys.stderr)
    raise SystemExit(code)


def tree_digest(root: Path) -> tuple[str, int]:
    """sha256 over (relative path, file sha256) for every file, in sorted order."""
    if not root.is_dir():
        die(f"plugin source is not a directory: {root}")
    h = hashlib.sha256()
    files = sorted(p for p in root.rglob("*") if p.is_file())
    for p in files:
        rel = p.relative_to(root).as_posix()
        h.update(rel.encode("utf-8") + b"\x00")
        h.update(hashlib.sha256(p.read_bytes()).hexdigest().encode("ascii") + b"\n")
    return h.hexdigest(), len(files)


def source_version(root: Path) -> str:
    manifest = root / ".claude-plugin/plugin.json"
    try:
        return str(json.loads(manifest.read_text(encoding="utf-8"))["version"])
    except (OSError, ValueError, KeyError) as exc:
        die(f"cannot read version from {manifest}: {exc}")


def read_stamp(path: Path) -> dict[str, str]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        die(f"no readable stamp at {path} ({exc}); run --stamp as part of the plugin change")
    fields: dict[str, str] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, _, value = line.partition(" ")
        fields[key.rstrip(":")] = value.strip()
    for need in ("version", "files", "sha256"):
        if not fields.get(need):
            die(f"stamp {path} has no '{need}' field; run --stamp")
    return fields


def write_stamp(path: Path, version: str, files: int, digest: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    body = (
        "# jack-dev marketplace source stamp (#477) — regenerate with:\n"
        "#   python3 ops/jack-plugin-freshness.py --stamp\n"
        "# `--check` recomputes this digest and refuses a plugin edit that did not update it.\n"
        f"version {version}\n"
        f"files {files}\n"
        f"sha256 {digest}\n"
    )
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(body, encoding="utf-8")
    os.replace(tmp, path)


def compare_trees(src: Path, dst: Path, label: str) -> list[str]:
    """Return human-readable drift lines (empty = identical)."""
    problems: list[str] = []
    src_files = {p.relative_to(src).as_posix(): p for p in src.rglob("*") if p.is_file()}
    dst_files = {p.relative_to(dst).as_posix(): p for p in dst.rglob("*") if p.is_file()}
    for rel in sorted(set(src_files) - set(dst_files)):
        problems.append(f"{label}: missing {rel}")
    for rel in sorted(set(dst_files) - set(src_files)):
        problems.append(f"{label}: extra {rel} (not in the marketplace source)")
    for rel in sorted(set(src_files) & set(dst_files)):
        if src_files[rel].read_bytes() != dst_files[rel].read_bytes():
            problems.append(f"{label}: differs {rel}")
    return problems


def registry_path(home: Path) -> Path:
    return home / "plugins/installed_plugins.json"


def load_registry(home: Path) -> tuple[Path, dict]:
    path = registry_path(home)
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except OSError:
        return path, {}
    except ValueError as exc:
        die(f"registry {path} is not JSON: {exc}")
    return path, data


def installed_entries(data: dict) -> list[tuple[str, dict]]:
    out = []
    plugins = data.get("plugins", {})
    for name, entries in plugins.items():
        if name != PLUGIN_KEY:
            continue
        for entry in entries if isinstance(entries, list) else [entries]:
            if isinstance(entry, dict) and entry.get("installPath"):
                out.append((name, entry))
    return out


def check_source(src: Path, stamp_path: Path) -> list[str]:
    problems: list[str] = []
    version = source_version(src)
    digest, files = tree_digest(src)
    if not stamp_path.is_file():
        return [f"no stamp at {stamp_path}: the marketplace source has no checked-in digest "
                f"(#477); run --stamp and commit the result"]
    stamp = read_stamp(stamp_path)
    if stamp["sha256"] != digest:
        problems.append(
            f"stale stamp: plugin source digest is {digest} ({files} files) but "
            f"{stamp_path.name} records {stamp['sha256']} ({stamp.get('files')} files) — a plugin "
            f"file changed without a stamp update (#477). Run --stamp if the change is intended.")
    if stamp["version"] != version:
        problems.append(
            f"stamp version {stamp['version']!r} != plugin.json version {version!r} — "
            f"a version-only change shipped without a stamp update (#477)")
    return problems


def check_cache(src: Path, home: Path) -> tuple[list[str], str]:
    reg_path, data = load_registry(home)
    if not data:
        return [], f"cache: absent at {reg_path} — no installed plugin on this host, nothing to drift"
    entries = installed_entries(data)
    if not entries:
        return [], f"cache: {PLUGIN_KEY} not installed under {reg_path} — nothing to drift"
    version = source_version(src)
    problems: list[str] = []
    seen = f"cache: {PLUGIN_KEY} under {reg_path}"
    for _, entry in entries:
        target = Path(entry["installPath"])
        if not target.is_dir():
            problems.append(f"cache: installPath {target} is absent")
            continue
        problems.extend(compare_trees(src, target, f"cache {target}"))
        if entry.get("version") != version:
            problems.append(
                f"cache {target}: registry version {entry.get('version')!r} != source "
                f"plugin.json version {version!r}")
    return problems, seen


def cmd_check(args: argparse.Namespace) -> int:
    src = Path(args.source)
    problems = check_source(src, Path(args.stamp_file))
    if not args.no_cache:
        cache_problems, note = check_cache(src, Path(args.home))
        print(note)
        problems.extend(cache_problems)
    digest, files = tree_digest(src)
    version = source_version(src)
    if problems:
        for p in problems:
            print("FAIL: " + p, file=sys.stderr)
        print(f"jack-plugin-freshness: FAIL ({len(problems)} problem(s))", file=sys.stderr)
        return 1
    print(f"jack-plugin-freshness: PASS — source {src} sha256={digest} files={files} version={version}")
    return 0


def _copy_verified(src: Path, target: Path) -> None:
    """Copy src to target atomically; verify the copy before replacing the old target."""
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(prefix=target.name + ".new.", dir=target.parent))
    try:
        staged = tmp / target.name
        shutil.copytree(src, staged)
        want, _ = tree_digest(src)
        got, _ = tree_digest(staged)
        if want != got:
            die(f"copy verification failed: {src} -> {staged} digest {got} != {want}")
        aside = None
        if target.exists():
            aside = target.with_name(target.name + ".old." + str(os.getpid()))
            if aside.exists():
                shutil.rmtree(aside)
            os.replace(target, aside)
        os.replace(staged, target)
        if aside is not None:
            shutil.rmtree(aside)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def cmd_install(args: argparse.Namespace) -> int:
    src = Path(args.source)
    home = Path(args.home)
    reg_path, data = load_registry(home)
    entries = installed_entries(data)
    if not entries:
        die(f"no {PLUGIN_KEY} entry with installPath in {reg_path}; install the plugin first "
            f"(the marketplace is a directory source at {REPO}/.claude-local/plugins/jack-marketplace)")
    version = source_version(src)
    digest, files = tree_digest(src)
    head = ""
    try:
        head = subprocess.run(["git", "-C", str(REPO), "rev-parse", "HEAD"],
                              capture_output=True, text=True, timeout=10).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    now = _dt.datetime.now(_dt.timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")
    for _, entry in entries:
        target = Path(entry["installPath"])
        if entry.get("version") != version:
            # version changed: the cache convention is <cache-root>/<plugin>/<version>
            target = target.parent / version
            entry["installPath"] = str(target)
        _copy_verified(src, target)
        entry["version"] = version
        entry["lastUpdated"] = now
        if head:
            entry["gitCommitSha"] = head
        print(f"REFRESHED {target} — sha256={digest} files={files} version={version}")
    tmp = reg_path.with_name(reg_path.name + ".tmp")
    tmp.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    os.replace(tmp, reg_path)
    known = home / "plugins/known_marketplaces.json"
    if known.is_file():
        try:
            km = json.loads(known.read_text(encoding="utf-8"))
        except ValueError:
            km = None
        if isinstance(km, dict) and "jack-local" in km:
            km["jack-local"]["lastUpdated"] = now
            ktmp = known.with_name(known.name + ".tmp")
            ktmp.write_text(json.dumps(km, indent=2) + "\n", encoding="utf-8")
            os.replace(ktmp, known)
            print(f"REFRESHED {known} — jack-local lastUpdated={now}")
    return cmd_check(argparse.Namespace(**{**vars(args), "no_cache": False}))


def cmd_stamp(args: argparse.Namespace) -> int:
    src = Path(args.source)
    version = source_version(src)
    digest, files = tree_digest(src)
    write_stamp(Path(args.stamp_file), version, files, digest)
    print(f"STAMPED {args.stamp_file} — sha256={digest} files={files} version={version}")
    return 0


# ---------------------------------------------------------------- self-test

def _self_test() -> int:
    failures = 0

    def ok(name: str) -> None:
        print(f"  ok:   {name}")

    def bad(name: str, detail: str = "") -> None:
        nonlocal failures
        failures += 1
        print(f"  FAIL: {name}" + (f" — {detail}" if detail else ""), file=sys.stderr)

    def expect(cond: bool, name: str, detail: str = "") -> None:
        ok(name) if cond else bad(name, detail)

    tmp = Path(tempfile.mkdtemp(prefix="jack-plugin-freshness-"))
    try:
        src = tmp / "source"
        shutil.copytree(DEFAULT_SOURCE, src)
        stamp = tmp / "plugin.stamp"
        version = source_version(src)

        # 1. stamp round-trip
        d, n = tree_digest(src)
        write_stamp(stamp, version, n, d)
        expect(check_source(src, stamp) == [], "unmutated source + stamp PASS")

        # 2. a mutated plugin file without a stamp update REDS and names the stale stamp
        victim = src / "skills/work-issue/SKILL.md"
        original = victim.read_bytes()
        victim.write_bytes(original + b"\n<!-- mutation -->\n")
        probs = check_source(src, stamp)
        expect(any("stale stamp" in p for p in probs), "mutated plugin file REDS (stale stamp)", str(probs))
        victim.write_bytes(original)
        expect(check_source(src, stamp) == [], "restored source PASSES again")

        # 3. missing stamp REDS
        missing = tmp / "absent.stamp"
        probs = check_source(src, missing)
        expect(len(probs) == 1 and "no stamp" in probs[0], "missing stamp REDS", str(probs))

        # 4. version-only mismatch REDS (digest current, version flipped)
        d, n = tree_digest(src)
        write_stamp(stamp, version + "-bumped", n, d)
        probs = check_source(src, stamp)
        expect(any("version" in p and "!=" in p for p in probs), "version-only mismatch REDS", str(probs))
        write_stamp(stamp, version, n, d)

        # 5. fake installed cache: identical first, then drifted
        home = tmp / "home"
        cache = home / "plugins/cache/jack-local/jack-dev/0.1.0"
        shutil.copytree(src, cache)
        reg = home / "plugins/installed_plugins.json"
        reg.parent.mkdir(parents=True, exist_ok=True)
        reg.write_text(json.dumps({"version": 2, "plugins": {PLUGIN_KEY: [{
            "scope": "project", "installPath": str(cache), "version": version}]}}, indent=2))
        probs, _ = check_cache(src, home)
        expect(probs == [], "identical fake cache PASSES", str(probs))

        drifted = cache / "skills/work-issue/SKILL.md"
        drifted_bytes = drifted.read_bytes()
        drifted.write_bytes(drifted_bytes + b"\n<!-- old cache -->\n")
        probs, _ = check_cache(src, home)
        expect(any("differs" in p and "work-issue/SKILL.md" in p for p in probs),
               "drifted cache REDS naming the file", str(probs))
        (cache / "tasks/extra.sh").write_text("#!/bin/sh\n")
        probs, _ = check_cache(src, home)
        expect(any("extra tasks/extra.sh" in p for p in probs), "extra cache file REDS", str(probs))
        drifted.write_bytes(drifted_bytes)
        (cache / "tasks/extra.sh").unlink()

        # 6. a registry entry with the wrong version REDS
        data = json.loads(reg.read_text())
        data["plugins"][PLUGIN_KEY][0]["version"] = "0.0.1"
        reg.write_text(json.dumps(data, indent=2))
        probs, _ = check_cache(src, home)
        expect(any("registry version" in p for p in probs), "registry version mismatch REDS", str(probs))
        data["plugins"][PLUGIN_KEY][0]["version"] = version
        reg.write_text(json.dumps(data, indent=2))

        # 7. --install repairs the drift and --check then passes end to end
        ns = argparse.Namespace(source=str(src), stamp_file=str(stamp), home=str(home),
                                no_cache=False, install=False, stamp=False, self_test=False)
        rc = cmd_install(ns)
        expect(rc == 0, "--install repairs the fake cache and re-checks GREEN", f"rc={rc}")
        expect(check_cache(src, home)[0] == [], "post-install cache is byte-identical")
        entry = json.loads(reg.read_text())["plugins"][PLUGIN_KEY][0]
        expect(entry.get("lastUpdated"), "--install stamps lastUpdated in the registry")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    if failures:
        print(f"SELF-TEST FAIL: {failures} case(s).", file=sys.stderr)
        return 1
    print("SELF-TEST PASS: source/stamp/cache arms each go RED on drift and GREEN when consistent; "
          "missing stamp and a version-only mismatch both RED; --install repairs a drifted cache.")
    return 0


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--source", default=str(DEFAULT_SOURCE))
    p.add_argument("--stamp-file", default=str(DEFAULT_STAMP))
    p.add_argument("--home", default=os.environ.get("CLAUDE_LOCAL_HOME", str(Path.home() / ".claude-local")))
    p.add_argument("--no-cache", action="store_true", help="check the stamp only (CI has no plugin cache)")
    g = p.add_mutually_exclusive_group()
    g.add_argument("--check", action="store_true")
    g.add_argument("--install", action="store_true")
    g.add_argument("--stamp", action="store_true")
    g.add_argument("--self-test", action="store_true")
    args = p.parse_args(argv)

    if args.self_test:
        return _self_test()
    if args.stamp:
        return cmd_stamp(args)
    if args.install:
        return cmd_install(args)
    return cmd_check(args)


if __name__ == "__main__":
    raise SystemExit(main())
