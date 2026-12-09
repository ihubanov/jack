#!/usr/bin/env bash
# scripts/py-run-mode.sh — decide, WITHOUT EXECUTING IT, whether the staged judge interpreter can run
# on this host, and then give release.sh ONE mechanism for both places that need the answer (#709).
#
# WHY THIS EXISTS. The `build` job's only runner is an aarch64 host (self-hosted/linux/ARM64,
# kernel 5.15.148-tegra) while the artifact is x86_64-unknown-linux-musl. scripts/release.sh
# bundles an x86_64 CPython for the judge and then EXECUTED it twice — for the #516 import trace
# that authorises every prune, and for the post-strip run-probe. On aarch64 with no qemu both
# calls died with "cannot execute binary file: Exec format error" (rc=126) and the build aborted
# although the runtime itself was fine.
#
# The rule this file encodes, in that order:
#   1. the staged interpreter's ELF `e_machine` must match the TARGET triple's. That is fatal in
#      EVERY mode: an arm64 bundle carrying an x86_64 ELF is broken whatever the builder is.
#   2. it runs natively iff the host arch is the target arch.
#   3. otherwise it runs under an explicitly named qemu (`qemu-<arch>`/`qemu-<arch>-static`,
#      invoked directly — NOT via binfmt_misc, which may or may not be registered).
#   4. otherwise `inspect`: the interpreter is NOT executed and the caller verifies by
#      inspection instead. release.sh then runs the arch-independent work under a HOST-compatible
#      python3, logs exactly what is left unverified, and says so, rather than faking a pass.
#
# Sourced by scripts/release.sh. Needs: od (always), readelf (optional — strip inspection
# degrades, and says so).

# ELF e_machine values this project can meet. Anything else is a bug, not a format.
#   3 = EM_386, 40 = EM_ARM, 62 = EM_X86_64, 183 = EM_AARCH64
pymode_arch_of_emachine() {  # pymode_arch_of_emachine <n> — arch name or "" when unknown
    case "$1" in
        62)  echo x86_64 ;;
        183) echo aarch64 ;;
        3)   echo i686 ;;
        40)  echo arm ;;
        *)   return 1 ;;
    esac
}
pymode_emachine_of_arch() {  # pymode_emachine_of_arch <arch> — e_machine or "" when unknown
    case "$1" in
        x86_64)  echo 62 ;;
        aarch64) echo 183 ;;
        i686)    echo 3 ;;
        arm)     echo 40 ;;
        *)       return 1 ;;
    esac
}
pymode_norm_arch() {  # pymode_norm_arch <arch> — normalise the spellings uname/rustc use
    case "$1" in
        arm64)         echo aarch64 ;;
        amd64|x64)     echo x86_64 ;;
        armv7l|armv8l) echo arm ;;
        i386|i486|i586|i686) echo i686 ;;
        *)             echo "$1" ;;
    esac
}

# The TARGET arch comes from the triple release.sh already resolved, never from the builder: the
# whole point is that builder and target differ.
pymode_target_arch() {  # pymode_target_arch <triple> — first triple component, normalised
    local a="${1%%-*}"
    pymode_norm_arch "$a"
}
pymode_host_arch() { pymode_norm_arch "$(uname -m)"; }

# Read the ELF header WITHOUT running the file: e_ident magic at 0, e_machine at offset 18.
pymode_elf_emachine() {  # pymode_elf_emachine <file> — decimal e_machine on stdout
    local f="$1" magic lo hi
    [ -f "$f" ] || return 1
    # 0x7f 'E' 'L' 'F' — the four bytes every ELF starts with, and nothing else does.
    magic="$(od -An -tx1 -j0 -N4 -- "$f" 2>/dev/null)"
    case "$magic" in
        *7f*45*4c*46*) ;;
        *) return 2 ;;   # not an ELF at all
    esac
    read -r lo hi <<<"$(od -An -tx1 -j18 -N2 -- "$f" 2>/dev/null)"
    [ -n "$lo" ] && [ -n "$hi" ] || return 1
    echo $(( 0x$hi * 256 + 0x$lo ))   # e_machine is a little-endian 16-bit field
}

# pymode_check_arch <file> <label> — the WRONG-ARCH gate, on the ELF header alone. 0 only when the
# file's e_machine is the target's. release.sh calls this on every interpreter it is about to trust
# (and on the tarball member it does not unpack), because every digest further down proves
# bytes-identity only: an x86_64 ELF inside an arm64 bundle would otherwise stay invisible until it
# hit "Exec format error" on the consumer's CPU.
pymode_check_arch() {
    local file="$1" label="${2:-$1}" target target_em got
    target="$(pymode_target_arch "${TRIPLE:?pymode_check_arch needs TRIPLE}")"
    target_em="$(pymode_emachine_of_arch "$target")" || {
        echo "pymode: unknown target arch '$target' from triple '$TRIPLE' — cannot check arch" >&2
        return 1
    }
    got="$(pymode_elf_emachine "$file")" || {
        echo "pymode: cannot read an ELF header from $label (rc=$?) — cannot check its arch" >&2
        return 1
    }
    [ "$got" = "$target_em" ] || {
        echo "pymode: ERROR: $label is '$(pymode_arch_of_emachine "$got" || echo "e_machine=$got")' but the target '$TRIPLE' is '$target' — WRONG ARCH staged" >&2
        return 1
    }
    return 0
}

# Resolve a HOST-side python for the inspection mode. It must be able to import `tomllib`: the
# judge reads TOML, tomllib is stdlib only from 3.11, and this runner's /usr/bin/python3 is
# 3.10.12. Resolve by CAPABILITY, newest first, exactly like the `test` job does, and fail loudly
# when nothing qualifies rather than quietly tracing with a python the judge cannot use.
pymode_host_python() {  # pymode_host_python — path on stdout; 1 with a report on stderr
    local c
    for c in ${PY3:-} python3.13 python3.12 python3.11 python3; do
        command -v "$c" >/dev/null 2>&1 || continue
        "$c" -c 'import tomllib' >/dev/null 2>&1 || continue
        command -v "$c"
        return 0
    done
    echo "pymode: no python3 on PATH can 'import tomllib' — the host-side selftest witness cannot be produced" >&2
    for c in python3 python3.10 python3.11 python3.12 python3.13; do
        command -v "$c" >/dev/null 2>&1 && echo "pymode:   present: $c $("$c" --version 2>&1)" >&2
    done
    return 1
}

# pymode_setup <interpreter> <runtime-root> — pick the mode, set PY_EXEC_MODE, PY_EXEC_DETAIL (why),
# PY_EXEC_NOTE (what is therefore unverified), PY_EXEC_TARGET and (in qemu mode) PY_EXEC_QEMU.
# Returns non-zero — with the reason already printed — when the stage is wrong-arch or undecidable.
# <runtime-root> is the extracted tree the interpreter's own libs live under; qemu needs it as `-L`
# so the emulated loader finds a target-arch libc inside the staged runtime, not the host's.
pymode_setup() {
    local interp="$1" root="${2:-}" target target_em host_em q
    PY_EXEC_MODE=""; PY_EXEC_DETAIL=""; PY_EXEC_NOTE=""; PY_EXEC_QEMU=""; PY_EXEC_ROOT="$root"
    PY_EXEC_TARGET="$(pymode_target_arch "${TRIPLE:?pymode_setup needs TRIPLE}")"
    target_em="$(pymode_emachine_of_arch "$PY_EXEC_TARGET")" || {
        echo "pymode: unknown target arch '$PY_EXEC_TARGET' from triple '${TRIPLE}' — cannot decide executability" >&2
        return 1
    }
    pymode_check_arch "$interp" "$interp" || return 1
    host_em="$(pymode_emachine_of_arch "$(pymode_host_arch)")" || host_em=""
    if [ "$host_em" = "$target_em" ]; then
        PY_EXEC_MODE=native
        PY_EXEC_DETAIL="host $(pymode_host_arch) executes $PY_EXEC_TARGET natively"
        PY_EXEC_NOTE="; nothing about start-up is left unverified"
        return 0
    fi
    for q in "qemu-$PY_EXEC_TARGET" "qemu-$PY_EXEC_TARGET-static"; do
        if command -v "$q" >/dev/null 2>&1; then
            PY_EXEC_MODE=qemu
            PY_EXEC_QEMU="$(command -v "$q")"
            PY_EXEC_DETAIL="host $(pymode_host_arch) cannot execute $PY_EXEC_TARGET; running under $PY_EXEC_QEMU explicitly (no binfmt)"
            PY_EXEC_NOTE="; the interpreter really runs, emulated"
            return 0
        fi
    done
    PY_EXEC_MODE=inspect
    PY_EXEC_DETAIL="host $(pymode_host_arch) cannot execute $PY_EXEC_TARGET and no qemu-$PY_EXEC_TARGET/qemu-$PY_EXEC_TARGET-static is installed"
    PY_EXEC_NOTE="; the staged interpreter is NEVER EXECUTED, so that it starts and that its stripped build starts stay UNVERIFIED — the import trace and the judge selftest run under the HOST interpreter instead"
    PY_HOSTPY="$(pymode_host_python)" || return 1
    return 0
}

# pymode_run <interpreter> <args...> — run <interpreter> with <args> in the chosen mode, stdio
# passed through. The interpreter is passed explicitly because release.sh runs two names in the
# staged tree (`python3` for the trace, `python3.12` for the run-probe) and both must go through
# this one mechanism. In inspect mode the HOST python stands in for it, so only call it where the
# caller already accounts for that (and logs the mode).
#
# A run that reports 126 ("cannot execute binary file") degrades to inspect instead of failing, in
# EVERY executed mode. rc=126 is always about executability, never about the interpreter's content:
# in qemu mode it means the emulator is broken or absent, in native mode that the arch is not what
# we were told, binfmt is half-registered, or the tree sits on a noexec mount. Reading it as a
# runtime defect is exactly the misdiagnosis #709 started from, so it is never one.
pymode_run() {
    local interp="$1"; shift
    local rc=0
    case "$PY_EXEC_MODE" in
        native) "$interp" "$@" ;;
        qemu)   LD_LIBRARY_PATH="${PY_EXEC_ROOT:+$PY_EXEC_ROOT/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}" \
                    "$PY_EXEC_QEMU" ${PY_EXEC_ROOT:+-L "$PY_EXEC_ROOT"} "$interp" "$@" ;;
        inspect) "$PY_HOSTPY" "$@" ;;
        *) echo "pymode: pymode_run with no mode set" >&2; return 1 ;;
    esac || rc=$?
    if [ "$rc" -eq 126 ] && [ "$PY_EXEC_MODE" != inspect ]; then
        echo "pymode: WARNING: $PY_EXEC_MODE run could not execute the staged interpreter (rc=126) — not a defect of the runtime; falling back to inspection for the rest of this build" >&2
        case "$PY_EXEC_MODE" in
            qemu) PY_EXEC_DETAIL="qemu $PY_EXEC_QEMU failed with rc=126; host $(pymode_host_arch) cannot execute $PY_EXEC_TARGET" ;;
            *)    PY_EXEC_DETAIL="the run failed with rc=126 despite a $PY_EXEC_TARGET target on a $(pymode_host_arch) host; treating the interpreter as not executable here" ;;
        esac
        PY_EXEC_MODE=inspect
        PY_EXEC_NOTE="; the staged interpreter is NEVER EXECUTED — start-up stays UNVERIFIED, host-side runs stand in"
        PY_HOSTPY="$(pymode_host_python)" || return 1
        pymode_run "$interp" "$@"
        return $?
    fi
    return "$rc"
}

# pymode_trace_fold <trace> <libver> <host-python> — rewrite the HOST interpreter's stdlib prefixes
# in an inspect-mode trace to `lib/<libver>/`, so the prune candidates (which are expressed against
# the BUNDLED layout, e.g. `lib/python3.12/tkinter`) still match a trace produced by the host's own
# 3.10/3.11 stdlib. Without it every candidate under the stdlib would look unimported and be pruned
# on evidence that never had the chance to match. Non-stdlib absolute paths (host site-packages,
# interpreter dir) are left alone on purpose: they are not under the runtime, so they cannot be a
# prune candidate either.
pymode_trace_fold() {
    local trace="$1" libver="$2" hostpy="$3" p1 p2 tmp
    [ -s "$trace" ] || { echo "pymode: WARNING: empty trace — not folding stdlib paths" >&2; return 0; }
    tmp="$trace.fold"
    read -r p1 p2 <<<"$("$hostpy" -c 'import sysconfig
d = sysconfig.get_paths()
print(d["stdlib"], d.get("platstdlib") or d["stdlib"])' 2>/dev/null)"
    [ -n "$p1" ] || {
        echo "pymode: WARNING: cannot ask $hostpy for its stdlib paths — the host trace stays unfolded and a stdlib candidate may under-match" >&2
        return 0
    }
    awk -v a="$p1/" -v b="${p2:-$p1}/" -v repl="lib/python$libver/" '
        { if (index($0, a) == 1) { $0 = repl substr($0, length(a) + 1) } }
        { if (index($0, b) == 1) { $0 = repl substr($0, length(b) + 1) } }
        { print }' "$trace" > "$tmp" && mv "$tmp" "$trace"
}

# pymode_strip_check <before> <after> — the inspection-mode stand-in for the post-strip RUN probe.
# A stripped interpreter that cannot start is indistinguishable from an arch error without
# executing it, so this proves the things a strip defect breaks, to the extent static inspection
# can: same file, same arch, the `.debug_*` sections gone, and unchanged load shape (entry point,
# PT_LOAD count, dynamic link tables byte-identical — the known binutils failure on this
# BOLT-optimized asset was `.dynstr` moving out of its PT_LOAD and leaving
# `undefined symbol: , version ` at start-up).
pymode_strip_check() {
    local before="$1" after="$2" n_before n_after sec pre post size_before size_after
    [ -f "$before" ] && [ -f "$after" ] || { echo "pymode: strip check needs both files" >&2; return 1; }
    n_before="$(pymode_elf_emachine "$before")" || { echo "pymode: strip check: '$before' is not an ELF" >&2; return 1; }
    n_after="$(pymode_elf_emachine "$after")" || { echo "pymode: strip check: '$after' is not an ELF" >&2; return 1; }
    [ "$n_before" = "$n_after" ] || {
        echo "pymode: strip check: e_machine changed $(pymode_arch_of_emachine "$n_before" || echo "$n_before") -> $(pymode_arch_of_emachine "$n_after" || echo "$n_after")" >&2
        return 1
    }
    size_before="$(wc -c <"$before" | tr -d ' ')"; size_after="$(wc -c <"$after" | tr -d ' ')"
    [ "$size_after" -lt "$size_before" ] || {
        echo "pymode: strip check: nothing was removed ($size_before -> $size_after bytes)" >&2
        return 1
    }
    if ! command -v readelf >/dev/null 2>&1; then
        echo "pymode: strip check: no readelf — only e_machine and a smaller file were checked" >&2
        return 0
    fi
    if readelf -S -W -- "$after" 2>/dev/null | grep -q ' \.debug_'; then
        echo "pymode: strip check: .debug_* sections survive the strip" >&2
        return 1
    fi
    pre="$(readelf -h -W -- "$before" 2>/dev/null | sed -n 's/^ *Entry point address: *//p')"
    post="$(readelf -h -W -- "$after" 2>/dev/null | sed -n 's/^ *Entry point address: *//p')"
    [ "$pre" = "$post" ] || { echo "pymode: strip check: entry point moved '$pre' -> '$post'" >&2; return 1; }
    pre="$(readelf -l -W -- "$before" 2>/dev/null | grep -c '^  LOAD')"
    post="$(readelf -l -W -- "$after" 2>/dev/null | grep -c '^  LOAD')"
    [ "$pre" = "$post" ] || { echo "pymode: strip check: PT_LOAD count changed $pre -> $post" >&2; return 1; }
    for sec in .dynstr .dynsym .gnu.version .gnu.version_r; do
        pre="$(readelf -x "$sec" -W -- "$before" 2>/dev/null)"
        post="$(readelf -x "$sec" -W -- "$after" 2>/dev/null)"
        if [ -n "$pre" ] || [ -n "$post" ]; then
            [ "$pre" = "$post" ] || { echo "pymode: strip check: contents of $sec changed" >&2; return 1; }
        fi
    done
    return 0
}
