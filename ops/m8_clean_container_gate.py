#!/usr/bin/env python3
"""M8 clean-container install gate driver (issue #97).

Runs the #99 release artifact inside ONE stock container that provably has NO Rust toolchain and
NO cargo cache, proves cargo/rustc/rustup are absent there, installs Jack via the artifact's own
installer, then runs the INSTALLED binary -- `jack --version` plus one real `-p` turn that must
echo a fresh nonce minted by this runner.

PASS is decided by files the container wrote into the mounted scratch (the probe, the installer
log, the version line, the turn output) plus a structural parse of the shipped ELF. Every
decision function is exercised by --self-test against positive AND negative samples, including a
0-byte/absent artifact, so the gate cannot pass vacuously.

Artifact contract: a `jack-<tag>-linux-x64.tar.gz` from #99 containing a static x86-64 `jack`
and a PREFIX-honouring `install.sh`. Design: docs/gates/m8-clean-container-gate.md.

Usage:
    python3 ops/m8_clean_container_gate.py [--artifact PATH] [--keep] [--self-test]
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse
from pathlib import Path

# ELF constants (System V gABI; the only architecture this gate covers).
EM_X86_64 = 0x3E
PT_INTERP = 3
ELF_MAGIC = b"\x7fELF"

VERSION_RE = re.compile(r"^jack \S+.*$", re.MULTILINE)
NONCE_PREFIX = "M8-"

# The defaults the design doc pins.
DEFAULT_IMAGE = "debian:bookworm-slim"
INSTALLER_NAMES = ("install.sh", "install")
ENGINE_ENV = "CONTAINER_ENGINE"


class GateFail(Exception):
    """A gate assertion failed (or the run could not satisfy one)."""


# --------------------------------------------------------------------------------------
# ELF reader (structural proof the shipped binary is static x86-64)
# --------------------------------------------------------------------------------------


def parse_elf(data: bytes) -> dict:
    """Parse the ELF header + program headers. Raises GateFail on a non-ELF/short file."""
    if len(data) < 64 or data[:4] != ELF_MAGIC:
        raise GateFail("artifact 'jack' is not an ELF file")
    if data[4] != 2:  # EI_CLASS: 2 = ELFCLASS64
        raise GateFail(f"artifact 'jack' is not 64-bit (EI_CLASS={data[4]})")
    if data[5] != 1:  # EI_DATA: 1 = little-endian
        raise GateFail(f"artifact 'jack' is not little-endian (EI_DATA={data[5]})")
    e_type = struct.unpack_from("<H", data, 16)[0]
    e_machine = struct.unpack_from("<H", data, 18)[0]
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize = struct.unpack_from("<H", data, 54)[0]
    e_phnum = struct.unpack_from("<H", data, 56)[0]
    phdrs = []
    has_interp = False
    for i in range(e_phnum):
        off = e_phoff + i * e_phentsize
        if off + 4 > len(data):
            raise GateFail("ELF program header table is truncated")
        p_type = struct.unpack_from("<I", data, off)[0]
        phdrs.append(p_type)
        if p_type == PT_INTERP:
            has_interp = True
    return {"type": e_type, "machine": e_machine, "interp": has_interp, "phdrs": phdrs}


def assert_static_x86_64(parsed: dict) -> None:
    """A2: the shipped binary is ELF x86-64 and has no interpreter (statically linked)."""
    if parsed["machine"] != EM_X86_64:
        raise GateFail(
            f"artifact 'jack' is not an x86-64 ELF (e_machine=0x{parsed['machine']:x}); "
            "this gate covers x86_64 only"
        )
    if parsed["interp"]:
        raise GateFail(
            "artifact 'jack' has a PT_INTERP segment: it is dynamically linked, so it depends "
            "on a loader that the clean container does not guarantee (design §5 A2)"
        )


# --------------------------------------------------------------------------------------
# Toolchain-absence probe parser (A3)
# --------------------------------------------------------------------------------------


def parse_probe(text: str) -> dict:
    """Parse the container's key=value probe into a dict of lists (last wins for scalars)."""
    out: dict[str, object] = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or "=" not in line:
            continue
        key, _, value = line.partition("=")
        if key.startswith("scan_") or key == "find_hits":
            out.setdefault(key, [])  # type: ignore[arg-type]
            out[key].append(value)  # type: ignore[union-attr]
        else:
            out[key] = value
    return out


def assert_no_toolchain(probe: dict) -> None:
    """A3: the container that installs and runs Jack has no cargo/rustc/rustup anywhere."""
    for tool in ("cargo", "rustc", "rustup"):
        path = str(probe.get(f"path_{tool}", "ABSENT"))
        if path != "ABSENT":
            raise GateFail(f"container has {tool} on PATH at {path!r}: not a clean container")
        for hit in probe.get(f"scan_{tool}", []):
            raise GateFail(f"container PATH scan found {tool} at {hit!r}: not a clean container")
    for home in ("cargo_home", "rustup_home"):
        if str(probe.get(home, "ABSENT")) != "ABSENT":
            raise GateFail(f"container has {home.replace('_', ' ')} present: not a clean container")
    hits = probe.get("find_hits", [])
    if not hits or all(h in ("NONE", "") for h in hits):
        return
    raise GateFail(f"container filesystem contains a toolchain: {hits!r}")


def assert_ran(ran: str) -> None:
    if "OK" not in ran:
        raise GateFail("container sentinel 'ran' missing: install/run did not complete")


def assert_version(version: str) -> None:
    """A4: the installed binary answers --version with a jack version line."""
    if not VERSION_RE.search(version):
        raise GateFail(f"installed `jack --version` did not print a version line: {version!r}")


def assert_nonce(turn: str, nonce: str) -> None:
    """A5: the one real -p turn returned the fresh nonce, and ONLY the nonce (#122).

    Containment is NOT enough. The gate puts the nonce IN the prompt, so a binary that merely
    echoes its input — a stub, a shell wrapper, a jack with the model call ripped out — would
    satisfy `nonce in turn`, and the gate would report that the release installs and runs. That is
    the agreement-on-absence shape this gate exists to prevent; M7's gate fixed the identical hole
    in #107 ("a prefix-only echo does NOT satisfy the full probe"). The prompt commands the model
    to "reply with exactly this token and nothing else", so we require the response to BE the nonce
    modulo surrounding whitespace: any prompt echo, or a nonce embedded in other text, is a FAIL.
    """
    got = turn.strip()
    if got != nonce:
        raise GateFail(
            f"one real -p turn did not return the fresh nonce {nonce!r} alone — got {got[:80]!r} "
            f"(a prompt echo / nonce-in-other-text does NOT satisfy A5; #122)")


def assert_installed(path_output: str) -> None:
    """A4: the binary was resolved by PATH after the artifact's own installer ran."""
    if not path_output.strip():
        raise GateFail("installed `jack` did not resolve on PATH after the installer ran")


def assert_host_python_absent(text: str) -> None:
    """A6 (#516): the gate image is python-free, so the judge can only run on the BUNDLED runtime.

    This is what makes the clean-container run evidence of self-containedness: if the image ever
    supplies python3, the run would no longer prove that the bundle's judge needs no host
    interpreter, so a host interpreter is a FAIL here rather than a convenience.
    """
    got = text.strip()
    if got != "ABSENT":
        raise GateFail(
            f"the gate image has a host python3 at {got!r}; #516 requires the M8 image to stay "
            "python-free so the run proves the bundle is self-contained"
        )


def assert_bundled_python(marker: str, version: str) -> None:
    """A6 (#516): the installed bundle carries its own RUNNABLE CPython."""
    if marker.strip() != "yes":
        raise GateFail(
            "the installed bundle carries no runnable bundled Python at "
            "lib/jack/python/bin/python3 (#516)"
        )
    if not version.strip():
        raise GateFail("the bundled Python printed no --version output (#516)")


def assert_judge_available(exit_text: str, output: str) -> None:
    """A6 (#516): the installed judge ANSWERS through that interpreter — not merely exit 0."""
    status = exit_text.strip()
    if status != "0":
        raise GateFail(
            f"the installed jack-hunch failed (exit {status or '?'}); the judge is NOT available: "
            f"{output[:200]!r}"
        )
    if not output.strip():
        raise GateFail("jack-hunch --selftest printed nothing: an available judge answers")


def assert_trusted(trust_output: str) -> None:
    """A4b: the workspace was trusted before the turn (#188/#518).

    A fresh HOME starts with an empty `trusted-workspaces.json`, so the very first `-p` turn in a
    clean container is refused unless the gate records trust first. The container writes `trust=OK`
    only after `jack --trust-workspace` exits 0; a refusal message without that marker is a FAIL.
    """
    if "trust=OK" not in trust_output:
        raise GateFail(
            "workspace was not trusted before the live turn: `jack --trust-workspace` did not "
            "complete in /work (#188/#518). A fresh HOME refuses the first turn by design, so the "
            "gate must record trust first — a refusal here is a runner defect, not an artifact one"
        )


def assert_provider(provider_output: str, provider: str) -> None:
    """A0b: the container ran the provider adapter the gate selected, not the binary's default."""
    want = f"provider={provider}"
    if want not in provider_output.splitlines():
        raise GateFail(
            f"container did not run the selected provider {provider!r} (recorded: "
            f"{provider_output.strip()!r}). The anthropic wire 401s against an OpenAI-only "
            "gateway, so the gate must forward the provider it pre-flighted"
        )


# --------------------------------------------------------------------------------------
# Artifact validation (A1) -- the M5 zero-byte lesson
# --------------------------------------------------------------------------------------


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def validate_artifact(path: Path) -> dict:
    """A1: exist, non-empty, a readable tar carrying a `jack` and an installer. Never skips."""
    if not path.exists():
        raise GateFail(f"artifact does not exist: {path}")
    if not path.is_file():
        raise GateFail(f"artifact is not a regular file: {path}")
    size = path.stat().st_size
    if size == 0:
        raise GateFail(f"artifact is 0 bytes: {path} (a vacuous PASS must not be possible)")
    if not tarfile.is_tarfile(path):
        raise GateFail(f"artifact is not a readable tar archive: {path}")
    with tarfile.open(path) as tar:
        names = [m.name for m in tar.getmembers() if m.isfile()]
    basenames = [Path(n).name for n in names]
    if "jack" not in basenames:
        raise GateFail(f"artifact contains no file named 'jack' (members: {basenames[:20]})")
    if not any(n in INSTALLER_NAMES for n in basenames):
        raise GateFail(
            "artifact contains no installer (expected 'install.sh' or 'install'); the gate "
            "requires installing via the artifact's own installer, not just extraction"
        )
    return {"path": str(path), "size": size, "sha256": sha256_file(path)}


# --------------------------------------------------------------------------------------
# Self-test (CI: must execute and pass with no container/gateway/artifact)
# --------------------------------------------------------------------------------------


def _synth_elf(machine: int = EM_X86_64, interp: bool = False) -> bytes:
    """A minimal 64-bit LE ELF header with one (optionally PT_INTERP) program header."""
    data = bytearray(64 + 56)
    data[0:4] = ELF_MAGIC
    data[4] = 2  # 64-bit
    data[5] = 1  # little-endian
    struct.pack_into("<H", data, 16, 3 if not interp else 3)  # e_type = ET_DYN
    struct.pack_into("<H", data, 18, machine)
    struct.pack_into("<Q", data, 32, 64)  # e_phoff
    struct.pack_into("<H", data, 54, 56)  # e_phentsize
    struct.pack_into("<H", data, 56, 1)  # e_phnum
    struct.pack_into("<I", data, 64, PT_INTERP if interp else 1)  # PT_INTERP / PT_LOAD
    return bytes(data)


def run_self_test() -> int:
    ok = True

    def check(cond: bool, msg: str) -> None:
        nonlocal ok
        print(("  PASS " if cond else "  FAIL ") + msg)
        ok = ok and cond

    def expect_fail(fn, msg: str) -> None:
        nonlocal ok
        try:
            fn()
            check(False, msg + " (was wrongly accepted)")
        except GateFail:
            check(True, msg)

    # 1. ELF reader: static x86-64 accepted; dynamic / wrong-arch rejected.
    parsed = parse_elf(_synth_elf())
    check(parsed["machine"] == EM_X86_64 and not parsed["interp"], "static x86-64 ELF parses")
    assert_static_x86_64(parsed)
    expect_fail(lambda: assert_static_x86_64(parse_elf(_synth_elf(interp=True))),
                "dynamically-linked ELF (PT_INTERP) is rejected")
    expect_fail(lambda: assert_static_x86_64(parse_elf(_synth_elf(machine=0xB7))),
                "non-x86-64 ELF (e_machine=0xB7/aarch64) is rejected")
    expect_fail(lambda: parse_elf(b"not an elf"),
                "non-ELF bytes are rejected")

    # 2. Toolchain-absence probe: clean sample passes; every leak is caught.
    clean = (
        "path_cargo=ABSENT\npath_rustc=ABSENT\npath_rustup=ABSENT\n"
        "cargo_home=ABSENT\nrustup_home=ABSENT\nfind_hits=NONE\n"
    )
    assert_no_toolchain(parse_probe(clean))
    check(True, "clean probe passes")
    expect_fail(lambda: assert_no_toolchain(parse_probe(clean.replace("path_cargo=ABSENT", "path_cargo=/usr/local/cargo/bin/cargo"))),
                "cargo on PATH is rejected")
    expect_fail(lambda: assert_no_toolchain(parse_probe(clean + "scan_rustc=/opt/rust/rustc\n")),
                "rustc found by the PATH scan is rejected")
    expect_fail(lambda: assert_no_toolchain(parse_probe(clean.replace("cargo_home=ABSENT", "cargo_home=PRESENT"))),
                "a cargo cache in HOME is rejected")
    expect_fail(lambda: assert_no_toolchain(parse_probe(clean.replace("find_hits=NONE", "find_hits=/root/.cargo/bin/cargo,"))),
                "a filesystem-wide toolchain hit is rejected")

    # 3. Run / version / nonce assertions, positive then negative.
    assert_ran("OK\n")
    assert_version("jack 1.0.0-local+gdeadbeef.20261004\n")
    # A5 positive: the response IS the nonce (modulo surrounding whitespace). The former positive
    # here was `assert_nonce("hello M8-abc123 world", "M8-abc123")` — that BLESSED the #122 defect
    # (a nonce inside other text passed), so it is removed, not merely supplemented.
    assert_nonce("M8-abc123\n", "M8-abc123")
    assert_installed("/work/prefix/bin/jack\n")
    # A6 (#516): the judge must be AVAILABLE with NO host python3, through the bundle's own
    # interpreter. Positive samples first, then every wrong shape.
    assert_host_python_absent("ABSENT\n")
    assert_bundled_python("yes\n", "Python 3.12.16\n")
    assert_judge_available("0\n", "selftest: judge answered yes to a calibrated question\n")
    check(True, "judge-availability positive samples pass (#516)")
    check(True, "version/nonce/installed positive samples pass")
    expect_fail(lambda: assert_version("error: no such option\n"), "non-version output is rejected")
    expect_fail(lambda: assert_host_python_absent("/usr/bin/python3\n"),
                "a HOST python3 in the gate image is rejected (#516)")
    expect_fail(lambda: assert_bundled_python("no\n", ""),
                "a bundle without its own runnable interpreter is rejected (#516)")
    expect_fail(lambda: assert_judge_available("127\n", "no interpreter\n"),
                "a judge that cannot run is rejected (#516)")
    expect_fail(lambda: assert_judge_available("0\n", "\n"),
                "a SILENT judge (exit 0, no answer) is rejected (#516)")
    expect_fail(lambda: assert_nonce("hello M8-zzz999", "M8-abc123"), "a mutated nonce is rejected")
    # #122 — a turn that CONTAINS the prompt (or the nonce inside any other text) must NOT satisfy
    # A5. Mirrors M7's #107 "prefix-only echo does NOT satisfy the full probe". Samples are the
    # real shapes observed in gate scratch: a bare prompt echo, and a nonce embedded in prose.
    expect_fail(lambda: assert_nonce(
        "echo: Reply with exactly this token and nothing else: M8-abc123", "M8-abc123"),
        "negative: a PROMPT ECHO does NOT satisfy A5 (#122)")
    expect_fail(lambda: assert_nonce("hello M8-abc123 world", "M8-abc123"),
        "negative: the nonce inside other text does NOT satisfy A5 (#122)")
    expect_fail(lambda: assert_installed(" \n"), "an empty PATH resolution is rejected")

    # 3b. The needs-cargo FAILURE branch (not just the 0-byte case): an artifact whose run shells
    # out to cargo leaves no completion sentinel and echoes no nonce, even though the
    # toolchain-absence probe recorded a clean container. Both stages must reject it.
    expect_fail(lambda: assert_ran(""),
                "cargo-needing artifact (no completion sentinel) is rejected")
    expect_fail(lambda: assert_nonce("execlp cargo: No such file or directory\n", "M8-abc123"),
                "cargo-needing artifact (nonce absent from the turn) is rejected")

    # 3c. Endpoint pre-flight (A0, the #106 lesson): an unset endpoint and a set-but-unreachable
    # endpoint are BOTH hard failures -- the gate must never report PASS over a run that could
    # not have happened.
    expect_fail(lambda: resolve_endpoint({}), "an UNSET endpoint variable is rejected (A0)")
    # The DISCRIMINATOR this gate rotted without (#181): the DELETED vendor name must NOT satisfy
    # the endpoint. Before the fix this very self-test SET `ANTHROPIC_BASE_URL` and passed, so it
    # proved the gate worked against a name the binary no longer reads — a positive-only control
    # encoding the stale assumption. A gate handed only the stale name must BLOCK.
    expect_fail(lambda: resolve_endpoint({"ANTHROPIC_BASE_URL": "http://stale.example:1"}),
                "the DELETED ANTHROPIC_BASE_URL does NOT satisfy the endpoint (must block)")
    var, url = resolve_endpoint({"JACK_BASE_URL": "http://gw.example:1234"})
    check(var == "JACK_BASE_URL" and url == "http://gw.example:1234",
          "the endpoint resolves from JACK_BASE_URL (the name the binary reads)")
    var2, _ = resolve_endpoint({"M8_GATEWAY_URL": "http://a:1",
                                "JACK_BASE_URL": "http://b:2"})
    check(var2 == "M8_GATEWAY_URL", "M8_GATEWAY_URL takes precedence over JACK_BASE_URL")

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    live_host, live_port = srv.getsockname()
    try:
        check(assert_endpoint_reachable(f"http://{live_host}:{live_port}", timeout=2)
              == (live_host, live_port), "a reachable endpoint passes A0")
    finally:
        srv.close()
    expect_fail(lambda: assert_endpoint_reachable(f"http://{live_host}:{live_port}", timeout=2),
                "a SET-but-UNREACHABLE endpoint is rejected (A0)")

    # 3d. Model pre-flight (A0, the #193 lesson): A0 pre-flighted the endpoint but NOT the model,
    # so a gate run with JACK_MODEL unset reported an A5 nonce failure against a GOOD artifact. A0
    # must now require a resolvable model and NAME JACK_MODEL when there is none.
    expect_fail(lambda: resolve_model({}), "an UNSET model is rejected (A0)")
    # The DISCRIMINATOR: the DELETED vendor name (#153 removed ANTHROPIC_MODEL) must NOT satisfy
    # the model -- a positive-only control over the stale name would prove nothing.
    expect_fail(lambda: resolve_model({"ANTHROPIC_MODEL": "stale-model"}),
                "the DELETED ANTHROPIC_MODEL does NOT satisfy the model (must block)")
    mvar, mname = resolve_model({"JACK_MODEL": "glm-4.5"})
    check(mvar == "JACK_MODEL" and mname == "glm-4.5",
          "the model resolves from JACK_MODEL (the name the binary reads)")

    # 3e. Provider pre-flight (A0b, the !1249 lesson): the binary's default wire is the anthropic
    # one, which 401s against an OpenAI-only gateway. The provider must be selected EXPLICITLY (the
    # binary never sniffs it from the URL), and the container must run the one the gate selected.
    expect_fail(lambda: resolve_provider({}), "an UNSET provider is rejected (A0b)")
    expect_fail(lambda: resolve_provider({"M8_PROVIDER": "openai"}),
                "an UNKNOWN provider is rejected, naming the adapters")
    pvar, pname = resolve_provider({"JACK_PROVIDER": "openai-compat"})
    check(pvar == "JACK_PROVIDER" and pname == "openai-compat",
          "the provider resolves from JACK_PROVIDER (the name the binary reads)")
    pvar2, _ = resolve_provider({"M8_PROVIDER": "openai-compat",
                                 "JACK_PROVIDER": "anthropic-wire"})
    check(pvar2 == "M8_PROVIDER", "M8_PROVIDER takes precedence over JACK_PROVIDER")
    assert_provider("provider=openai-compat\n", "openai-compat")
    expect_fail(lambda: assert_provider("provider=anthropic-wire\n", "openai-compat"),
                "a container that ran a DIFFERENT provider than the gate selected is rejected")
    expect_fail(lambda: assert_provider("", "openai-compat"),
                "a container with no provider record is rejected")

    # 3f. Workspace trust (#188/#518): the marker is written only after `--trust-workspace` exits 0.
    assert_trusted("jack: trusted /work\ntrust=OK\n")
    expect_fail(lambda: assert_trusted(
        "jack: this directory is not recorded as trusted: /work\n"),
        "negative: a trust REFUSAL is rejected (#188/#518)")
    expect_fail(lambda: assert_trusted(""),
                "negative: an absent trust record is rejected (#188/#518)")

    # 4. Artifact validation: the non-vacuity core -- empty/absent MUST fail.
    with tempfile.TemporaryDirectory() as td:
        d = Path(td)
        empty = d / "empty.tar.gz"
        empty.write_bytes(b"")
        expect_fail(lambda: validate_artifact(empty), "0-byte artifact is rejected (M5 lesson)")
        expect_fail(lambda: validate_artifact(d / "does-not-exist.tar.gz"), "absent artifact is rejected")

        nojack = d / "nojack.tar.gz"
        import io
        with tarfile.open(nojack, "w:gz") as tar:
            info = tarfile.TarInfo("install.sh")
            info.size = 0
            tar.addfile(info, io.BytesIO(b""))
        expect_fail(lambda: validate_artifact(nojack), "artifact without 'jack' is rejected")

        noinst = d / "noinst.tar.gz"
        with tarfile.open(noinst, "w:gz") as tar:
            info = tarfile.TarInfo("jack")
            info.size = 4
            tar.addfile(info, io.BytesIO(b"\x7fELF"))
        expect_fail(lambda: validate_artifact(noinst), "artifact without an installer is rejected")

        good = d / "good.tar.gz"
        with tarfile.open(good, "w:gz") as tar:
            for name, payload in (("jack", b"\x7fELFxxxx"), ("install.sh", b"#!/bin/sh\n")):
                info = tarfile.TarInfo(name)
                info.size = len(payload)
                tar.addfile(info, io.BytesIO(payload))
        result = validate_artifact(good)
        check(result["size"] > 0 and len(result["sha256"]) == 64,
              "valid artifact passes and its SHA-256 is recorded")

    print("SELF-TEST " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


# --------------------------------------------------------------------------------------
# Live gate
# --------------------------------------------------------------------------------------


def repo_root() -> Path:
    return Path(__file__).resolve().parents[1]


def pick_engine() -> str:
    env = os.environ.get(ENGINE_ENV)
    if env:
        if shutil.which(env):
            return env
        raise GateFail(f"{ENGINE_ENV}={env} is not on PATH")
    for cand in ("docker", "podman"):
        if shutil.which(cand):
            return cand
    raise GateFail(
        "no container engine found (need docker or podman); this gate must run a REAL "
        "container -- an in-process check cannot prove the absence of a toolchain"
    )


def engine_version(engine: str) -> str:
    try:
        out = subprocess.run([engine, "version", "--format", "{{.Server.Version}}"],
                             capture_output=True, text=True, timeout=30)
        if out.returncode == 0 and out.stdout.strip():
            return out.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        pass
    return subprocess.run([engine, "--version"], capture_output=True, text=True).stdout.strip()


def image_digest(engine: str, image: str) -> str:
    for fmt in ("{{index .RepoDigests 0}}", "{{.Id}}"):
        out = subprocess.run([engine, "image", "inspect", "--format", fmt, image],
                             capture_output=True, text=True)
        if out.returncode != 0:
            raise GateFail(f"cannot inspect image {image!r}: {out.stderr.strip()}")
        digest = out.stdout.strip()
        if digest:
            return digest
    raise GateFail(f"image {image!r} has no digest/id")


# --------------------------------------------------------------------------------------
# Endpoint pre-flight (A0) -- never run a turn that cannot have happened
#
# A redaction that moved an endpoint into an env var that nothing supplies can leave a gate
# reporting PASS over a run that did nothing (the #106 finding). So before any container run:
# the model endpoint variable MUST be set, and MUST be reachable. An unset or dead endpoint is a
# hard FAIL, never a skip; and the nonce check (A5) makes a turn that never executed a FAIL too.
# --------------------------------------------------------------------------------------

# M8_GATEWAY_URL is the gate's OWN override; JACK_BASE_URL is the name the BINARY actually reads.
# #153 deleted the ANTHROPIC_*/CLAUDE_* fallbacks (`BASE_URL_KEYS = ["JACK_BASE_URL"]`), so carrying
# the vendor name here handed the container an endpoint the binary ignores — the one real `-p` turn
# failed with "no base URL set", so the gate became UNRUNNABLE the moment #153 landed (#181). The
# gate must carry the name the binary reads, not the name the reference used.
ENDPOINT_VARS = ("M8_GATEWAY_URL", "JACK_BASE_URL")


def resolve_endpoint(env: dict | None = None) -> tuple[str, str]:
    """Return (var_name, url) for the model endpoint, or FAIL if no variable supplies one."""
    env = os.environ if env is None else env
    for var in ENDPOINT_VARS:
        val = str(env.get(var, "")).strip()
        if val:
            return var, val
    raise GateFail(
        "no model endpoint: set M8_GATEWAY_URL or JACK_BASE_URL to the gateway base URL. "
        "Refusing to run a turn against an unset endpoint -- that would be a silent no-op, not a "
        "PASS"
    )


# JACK_MODEL is the name the BINARY actually reads (#153): `config::MODEL_KEYS = ["JACK_MODEL"]`,
# the ANTHROPIC_*/CLAUDE_* fallbacks were deleted. A0 asserted the endpoint but NOT the model, so a
# gate run with JACK_MODEL unset sent the container's turn out with no model; the stream came back
# with zero content blocks and (pre-#193) jack still exited 0, so the gate reported an A5 nonce
# failure against a GOOD artifact -- pointing at the artifact instead of the caller. Requiring a
# resolvable model here names JACK_MODEL BEFORE the container ever runs.
MODEL_VARS = ("JACK_MODEL",)


# JACK_PROVIDER is the name the BINARY reads (#206 MR2); M8_PROVIDER is the gate's own override,
# mirroring M8_GATEWAY_URL. Selection is EXPLICIT, never sniffed from the URL (the binary's own
# contract), so the gate demands it too: the binary's default is the anthropic wire, which 401s
# against an OpenAI-only gateway like the one the A5 re-run used (!1249). A 401 read as an A5
# failure points at the ARTIFACT instead of at the caller — the same shape as the #193 model
# pre-flight, fixed the same way.
PROVIDER_VARS = ("M8_PROVIDER", "JACK_PROVIDER")
PROVIDERS = ("anthropic-wire", "openai-compat")


def resolve_provider(env: dict | None = None) -> tuple[str, str]:
    """Return (var_name, provider) for the turn's wire adapter, or FAIL if none is resolvable."""
    env = os.environ if env is None else env
    for var in PROVIDER_VARS:
        val = str(env.get(var, "")).strip()
        if val:
            if val not in PROVIDERS:
                raise GateFail(
                    f"unknown provider {val!r} (from {var}); expected one of {list(PROVIDERS)}"
                )
            return var, val
    raise GateFail(
        "no provider: set M8_PROVIDER (or JACK_PROVIDER) to the wire adapter the gateway speaks. "
        f"The binary defaults to {PROVIDERS[0]!r}, which 401s against an OpenAI-only gateway; "
        "refusing to run a turn whose provider was never selected would blame the artifact for a "
        "caller defect (the #193 lesson)"
    )


def resolve_model(env: dict | None = None) -> tuple[str, str]:
    """Return (var_name, model) for the turn's model, or FAIL if none is resolvable."""
    env = os.environ if env is None else env
    for var in MODEL_VARS:
        val = str(env.get(var, "")).strip()
        if val:
            return var, val
    raise GateFail(
        "no model: set JACK_MODEL to the model the gateway serves. Refusing to run a turn with no "
        "model configured -- the request would carry no usable model and the turn would come back "
        "with zero content blocks (#193), which reads as an A5 failure against the ARTIFACT "
        "instead of naming the missing model here"
    )


def endpoint_host_port(url: str) -> tuple[str, int]:
    parsed = urllib.parse.urlsplit(url if "://" in url else "http://" + url)
    host = parsed.hostname
    if not host:
        raise GateFail(f"model endpoint URL has no host: {url!r}")
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    return host, port


def assert_endpoint_reachable(url: str, timeout: float = 5.0) -> tuple[str, int]:
    """A0: the configured endpoint must accept a TCP connection before we run the turn."""
    host, port = endpoint_host_port(url)
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return host, port
    except OSError as exc:
        raise GateFail(
            f"model endpoint {host}:{port} (from {url!r}) is SET but UNREACHABLE: {exc}. "
            "Refusing to run a turn that cannot have happened"
        )


def resolve_artifact(args: argparse.Namespace, scratch: Path) -> Path:
    if args.artifact:
        return Path(args.artifact)
    env_path = os.environ.get("JACK_ARTIFACT")
    if env_path:
        return Path(env_path)
    url = os.environ.get("JACK_ARTIFACT_URL")
    if url:
        dest = scratch / Path(url).name
        out = subprocess.run(["curl", "-fsSL", "-o", str(dest), url],
                             capture_output=True, text=True)
        if out.returncode != 0:
            raise GateFail(f"failed to download artifact from {url}: {out.stderr.strip()}")
        return dest
    raise GateFail(
        "no artifact: set JACK_ARTIFACT (or JACK_ARTIFACT_URL, or pass --artifact). This gate "
        "consumes the #99 release tarball; it cannot PASS without one"
    )


# The script the container runs. Kept dependency-light: only tools present in debian:bookworm-slim
# (sh, tar, find). All PASS/FAIL judgement happens on the host; this only records observations.
CONTAINER_SCRIPT = r"""set -eu
cd /work
rm -rf src prefix out
mkdir -p src prefix out

# --- toolchain-absence probe (judged on the host) -------------------------------------
{
  echo "probe_home=$HOME"
  for t in cargo rustc rustup; do
    p="$(command -v "$t" 2>/dev/null || true)"
    echo "path_$t=${p:-ABSENT}"
  done
  IFS=:
  for d in $PATH; do
    for t in cargo rustc rustup; do
      [ -e "$d/$t" ] && echo "scan_$t=$d/$t"
    done
  done
  unset IFS
  if [ -e "$HOME/.cargo" ];  then echo "cargo_home=PRESENT"; else echo "cargo_home=ABSENT";  fi
  if [ -e "$HOME/.rustup" ]; then echo "rustup_home=PRESENT"; else echo "rustup_home=ABSENT"; fi
  found="$(find / -xdev \( -name cargo -o -name rustc -o -name rustup \) 2>/dev/null | head -20 || true)"
  if [ -n "$found" ]; then echo "find_hits=$(echo "$found" | tr '\n' ',')"; else echo "find_hits=NONE"; fi
} > out/probe.txt

# --- extract + locate (the artifact is the single input) -------------------------------
tar -xzf "$ARTIFACT" -C src
JACK_BIN="$(find src -type f -name jack | head -1)"
INSTALLER="$(find src -type f \( -name install.sh -o -name install \) | head -1)"
[ -n "$JACK_BIN" ] || { echo "ARTIFACT_MISSING_JACK" >&2; exit 21; }
[ -n "$INSTALLER" ] || { echo "ARTIFACT_MISSING_INSTALLER" >&2; exit 22; }
printf 'jack=%s\ninstaller=%s\n' "$JACK_BIN" "$INSTALLER" > out/layout.txt
cp "$JACK_BIN" out/jack.extracted

# --- install via the artifact's own installer, then run the INSTALLED binary ------------
PREFIX="$PREFIX" sh "$INSTALLER" > out/install.txt 2>&1
export PATH="$PREFIX/bin:$PATH"
command -v jack > out/jack.path 2>&1
jack --version > out/version.txt 2>&1

# --- #516: the judge must be AVAILABLE with NO host python3 in this image ---------------
# Record the host lookup (this image must say ABSENT), then run the INSTALLED shim, which must
# select the bundle's OWN interpreter and get an answer out of the judge. All judgement is on
# the host; here we only record what happened, including a nonzero shim status.
if p="$(command -v python3 2>/dev/null)"; then
  printf '%s\n' "$p" > out/host_python.txt
else
  printf 'ABSENT\n' > out/host_python.txt
fi
BUNDLED_PY="$PREFIX/lib/jack/python/bin/python3"
if [ -x "$BUNDLED_PY" ] && "$BUNDLED_PY" --version > out/bundled_python.txt 2>&1; then
  printf 'yes\n' > out/bundled_python.marker
else
  printf 'no\n' > out/bundled_python.marker
  : > out/bundled_python.txt
fi
if "$PREFIX/bin/jack-hunch" --selftest > out/judge.txt 2>&1; then
  printf '0\n' > out/judge.exit
else
  printf '%s\n' "$?" > out/judge.exit
fi

# --- trust THIS directory before the turn (#188/#518) ----------------------------------
# A fresh HOME has an empty trusted-workspaces list, so the first -p turn is refused by
# design. The marker is written only after the command exits 0; `set -e` aborts otherwise.
jack --trust-workspace > out/trust.txt 2>&1
echo "trust=OK" >> out/trust.txt

# --- the turn needs an endpoint and an explicitly selected provider ----------------------
[ -n "${JACK_BASE_URL:-}" ] || { echo "ENDPOINT_UNSET" >&2; exit 31; }
[ -n "${JACK_PROVIDER:-}" ] || { echo "PROVIDER_UNSET" >&2; exit 32; }
echo "endpoint_set=yes" > out/endpoint.txt
echo "provider=$JACK_PROVIDER" > out/provider.txt
jack -p "$PROMPT" > out/turn.txt 2> out/turn.err
echo OK > out/ran
"""


def _execute_gate(args: argparse.Namespace, artifact: Path, gateway: str, provider: str,
                  scratch: Path) -> dict:
    """Run the container gate in `scratch`. On PASS return the recorded info; else raise GateFail."""
    engine = pick_engine()
    image = os.environ.get("M8_IMAGE", DEFAULT_IMAGE)
    info = validate_artifact(artifact)                           # A1
    digest = image_digest(engine, image)
    print(f"artifact: {info['path']} ({info['size']} bytes) sha256={info['sha256']}")
    print(f"engine:   {engine} {engine_version(engine)}")
    print(f"image:    {image} digest={digest}")
    print(f"gateway:  {gateway}")
    print(f"provider: {provider}")
    print(f"scratch:  {scratch}")

    nonce = NONCE_PREFIX + secrets.token_hex(6)
    prompt = f"Reply with exactly this token and nothing else: {nonce}"

    script = scratch / "run-in-container.sh"
    script.write_text(CONTAINER_SCRIPT)

    env_args = []
    # The keys the BINARY reads (#153 renamed them; `config::API_KEY_KEYS`/`MODEL_KEYS` are JACK_*).
    # Passing the vendor names forwards nothing the binary looks at.
    for key in ("JACK_API_KEY", "JACK_MODEL"):
        if key in os.environ:
            env_args += ["-e", f"{key}={os.environ[key]}"]
    # Always pass the endpoint we pre-flighted as reachable, never whatever happens to be in the
    # ambient env -- the turn must talk to the endpoint this gate asserted (A0). The name MUST be
    # the one `config::BASE_URL_KEYS` reads, or the turn inside the container finds no endpoint.
    env_args += ["-e", f"JACK_BASE_URL={gateway}"]
    # Same for the wire adapter (A0b): explicitly selected, never the binary's anthropic default.
    env_args += ["-e", f"JACK_PROVIDER={provider}"]

    cmd = [
        engine, "run", "--rm", "--network", "host",
        "-v", f"{scratch}:/work", "-w", "/work",
        "-e", f"PROMPT={prompt}", "-e", "PREFIX=/work/prefix",
        "-e", f"ARTIFACT=/work/{artifact.name}",
        *env_args,
        image, "sh", "/work/run-in-container.sh",
    ]
    # Docker bind-mounts dirs, not single files; copy the artifact under its own name so it
    # is visible at /work/<name> inside the container.
    if artifact.resolve().parent != scratch.resolve():
        shutil.copy2(artifact, scratch / artifact.name)

    print("running container (install + one real -p turn) ...")
    proc = subprocess.run(cmd, capture_output=True, text=True,
                          timeout=float(os.environ.get("M8_GATE_TIMEOUT", "240")))
    if proc.stdout.strip():
        print(proc.stdout.strip())
    if proc.returncode != 0 and proc.stderr.strip():
        print(proc.stderr.strip(), file=sys.stderr)

    out = scratch / "out"

    def read(name: str) -> str:
        p = out / name
        return p.read_text(errors="replace") if p.is_file() else ""

    probe_text = read("probe.txt")
    if not probe_text:
        raise GateFail(
            f"container wrote no probe.txt (exit {proc.returncode}); install/run did not "
            f"reach the probe stage (kept: {scratch})"
        )
    assert_no_toolchain(parse_probe(probe_text))             # A3

    extracted = out / "jack.extracted"
    if not extracted.is_file() or extracted.stat().st_size == 0:
        raise GateFail(f"container did not copy out the shipped 'jack' binary (kept: {scratch})")
    assert_static_x86_64(parse_elf(extracted.read_bytes()))  # A2

    if not read("install.txt") and not (scratch / "prefix" / "bin" / "jack").exists():
        raise GateFail(
            f"installer produced no install log and no prefix binary (exit {proc.returncode}; "
            f"kept: {scratch})"
        )
    assert_installed(read("jack.path"))                      # A4
    assert_version(read("version.txt"))                     # A4
    assert_trusted(read("trust.txt"))                       # A4b (#188/#518)

    # The turn stage only runs with a set endpoint; its absence means the container refused the
    # blank var (exit 31) -- a precise FAIL, not a silent skip.
    if "endpoint_set=yes" not in read("endpoint.txt"):
        raise GateFail(
            "container did not reach the turn with a set model endpoint "
            "(JACK_BASE_URL unset or blank inside the container)"
        )
    assert_provider(read("provider.txt"), provider)          # A0b
    if "PROVIDER_UNSET" in read("turn.err"):
        raise GateFail("container refused the turn with no provider "
                       "(JACK_PROVIDER unset or blank inside the container)")

    ran = read("ran")
    if "OK" not in ran:
        tail = " | ".join(read("turn.err").strip().splitlines()[-3:])
        raise GateFail(
            f"container sentinel 'ran' missing: install/run did not complete (exit "
            f"{proc.returncode}; turn.err tail: {tail})"
        )
    assert_nonce(read("turn.txt"), nonce)                   # A5

    # A6 (#516): the judge is AVAILABLE, running on the bundle's interpreter, in an image with
    # no host python3. "Installer exit 0" alone is not this assertion.
    assert_host_python_absent(read("host_python.txt"))
    assert_bundled_python(read("bundled_python.marker"), read("bundled_python.txt"))
    assert_judge_available(read("judge.exit"), read("judge.txt"))
    print(
        "judge: AVAILABLE via bundled "
        f"{read('bundled_python.txt').strip()} (host python3 ABSENT, #516)"
    )

    info.update(engine=engine, image=image, image_digest=digest, nonce=nonce)
    return info


def run_live(args: argparse.Namespace) -> int:
    # A0: the endpoint must be SET and REACHABLE, and a model must be RESOLVABLE, before we run
    # anything. A blank/dead endpoint or an unset model is a hard FAIL -- never a run that
    # silently does nothing and looks fine (#106, #193).
    endpoint_var, gateway = resolve_endpoint()
    host, port = assert_endpoint_reachable(gateway)
    model_var, model = resolve_model()
    provider_var, provider = resolve_provider()
    print(f"endpoint: {gateway} (from {endpoint_var}) reachable at {host}:{port}")
    print(f"model:    {model} (from {model_var})")
    print(f"provider: {provider} (from {provider_var})")
    scratch = Path(tempfile.mkdtemp(prefix="m8-gate-"))
    try:
        artifact = resolve_artifact(args, scratch)
        info = _execute_gate(args, artifact, gateway, provider, scratch)
        print(f"image digest (recorded): {info['image_digest']}")
        print(f"artifact sha256 (recorded): {info['sha256']}")
        print(f"nonce echoed: {info['nonce']}")
        print("M8 CLEAN-CONTAINER GATE: PASS")
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
        else:
            print(f"kept: {scratch}")
        return 0
    except Exception:
        if not args.keep:
            print(f"(scratch kept on failure: {scratch})", file=sys.stderr)
            args.keep = True
        raise


# --------------------------------------------------------------------------------------
# Negative control (the FAILURE branch: an artifact that secretly needs cargo)
# --------------------------------------------------------------------------------------

# A "jack" that passes the static-ELF check but whose run shells out to `cargo` -- which the
# clean container provably does not have. The gate must FAIL this, not pass it.
NEGATIVE_CONTROL_C = r"""
#include <stdio.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    for (int i = 1; i < argc; i++) {
        if (!strcmp(argv[i], "--version")) {
            printf("jack 0.0.0-negative+gbadc0de.20261004\n"); return 0;
        }
        if ((!strcmp(argv[i], "-p") || !strcmp(argv[i], "--print")) && i + 1 < argc) {
            fflush(stdout);
            execlp("cargo", "cargo", "--version", (char *)NULL);   /* secretly needs cargo */
            perror("execlp cargo"); return 127;
        }
    }
    return 0;
}
"""


def build_negative_artifact(scratch: Path) -> Path:
    """Craft a cargo-needing artifact. Prefer a static x86-64 ELF that execs `cargo` at run time
    (so it passes A2 and fails only because the container truly lacks cargo); fall back to a
    non-ELF shell script (a deliberately non-static artifact) if no C compiler is present."""
    src = scratch / "neg-src"
    src.mkdir(parents=True, exist_ok=True)
    jack = src / "jack"
    mode = "static-elf-execs-cargo"
    fake_c = src / "fake.c"
    fake_c.write_text(NEGATIVE_CONTROL_C)
    cc = shutil.which("cc") or shutil.which("gcc")
    built = False
    if cc:
        r = subprocess.run([cc, "-static", "-O2", "-o", str(jack), str(fake_c)],
                           capture_output=True, text=True)
        built = r.returncode == 0
        if not built:
            print(f"negative control: {cc} -static failed, using script fallback "
                  f"({r.stderr.strip()[:160]})")
    if not built:
        mode = "sh-script-needs-cargo"
        jack.write_text("#!/bin/sh\ncase \"$1\" in\n"
                        "  --version) echo 'jack 0.0.0-negative+gbadc0de.20261004';;\n"
                        "  -p|--print) echo 'about to invoke cargo'; exec cargo --version;;\n"
                        "esac\n")
        jack.chmod(0o755)
    installer = src / "install.sh"
    installer.write_text("#!/bin/sh\nset -eu\n"
                         "here=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n"
                         "dest=\"${PREFIX:-$HOME/.local}\"\nmkdir -p \"$dest/bin\"\n"
                         "cp \"$here/jack\" \"$dest/bin/jack\"\nchmod +x \"$dest/bin/jack\"\n")
    installer.chmod(0o755)
    artifact = scratch / "jack-negative-linux-x64.tar.gz"
    with tarfile.open(artifact, "w:gz") as tar:
        tar.add(jack, arcname="jack")
        tar.add(installer, arcname="install.sh")
    print(f"negative control: crafted a cargo-needing artifact ({mode}) at {artifact}")
    return artifact


def run_negative_control(args: argparse.Namespace) -> int:
    """Prove the FAILURE branch: the gate must REJECT an artifact that secretly needs cargo/rustc.

    A gate whose PASS reproduces only against a good artifact is half a gate; this runs the SAME
    container gate against a deliberately cargo-dependent artifact and requires it to FAIL for the
    right reason. Exit 0 iff the gate rejected it at the run stage (sentinel/nonce) or as a
    non-static binary.
    """
    scratch = Path(tempfile.mkdtemp(prefix="m8-neg-"))
    artifact = build_negative_artifact(scratch)
    # The fake never contacts a gateway; use a dead one so the live gateway requirement is moot.
    gateway = (os.environ.get("M8_GATEWAY_URL") or os.environ.get("JACK_BASE_URL")
               or "http://127.0.0.1:1")
    # The fake fails at the run stage, before any wire is spoken; use the binary's default name so
    # the container's provider guard is satisfiable and the rejection is for the cargo reason only.
    provider = os.environ.get("M8_PROVIDER") or os.environ.get("JACK_PROVIDER") or PROVIDERS[0]
    try:
        _execute_gate(args, artifact, gateway, provider, scratch)
    except GateFail as exc:
        msg = str(exc)
        if not any(marker in msg for marker in ("sentinel", "nonce", "ELF", "PT_INTERP")):
            print(f"NEGATIVE-CONTROL: FAIL -- artifact was rejected for the wrong reason: {msg}",
                  file=sys.stderr)
            print(f"(kept: {scratch})", file=sys.stderr)
            return 1
        print("NEGATIVE-CONTROL: PASS -- the gate FAILED the cargo-needing artifact as required")
        print(f"observed FAIL: {msg}")
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
        return 0
    print("NEGATIVE-CONTROL: FAIL -- the gate PASSED an artifact that secretly needs cargo; that "
          "is exactly the vacuous pass this gate exists to prevent", file=sys.stderr)
    print(f"(kept: {scratch})", file=sys.stderr)
    return 1


def main() -> int:
    ap = argparse.ArgumentParser(description="M8 clean-container install gate (#97)")
    ap.add_argument("--artifact", help="path to the #99 release tarball (else $JACK_ARTIFACT)")
    ap.add_argument("--keep", action="store_true", help="keep the scratch dir for inspection")
    ap.add_argument("--self-test", action="store_true", help="CI-safe assertion self-check")
    ap.add_argument("--negative-control", action="store_true",
                    help="prove the FAILURE branch: reject an artifact that secretly needs cargo")
    args = ap.parse_args()

    if args.self_test:
        return run_self_test()
    if args.negative_control:
        try:
            return run_negative_control(args)
        except GateFail as exc:
            print(f"NEGATIVE-CONTROL: FAIL -- {exc}", file=sys.stderr)
            return 1
    try:
        return run_live(args)
    except GateFail as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    except subprocess.TimeoutExpired:
        print("FAIL: container timed out (see M8_GATE_TIMEOUT)", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
