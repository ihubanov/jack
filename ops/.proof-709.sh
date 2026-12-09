#!/usr/bin/env bash
# Proof harness for scripts/py-run-mode.sh + the release.sh call sites (#709). Runs HERE; never builds.
#
# NOTE ON ARCH: this box measures x86_64 (uname -m), not aarch64 — recorded, not assumed. So the
# Jetson condition is simulated FAITHFULLY rather than approximated: `pymode_host_arch` is redefined
# to answer `aarch64`, which is the ONLY thing that differs from the runner. The target stays
# x86_64-unknown-linux-musl and the staged file is a genuine x86_64 ELF, so the arch gate passes and
# EXECUTABILITY is the only open question — exactly the shadow-run condition. The host-native path
# is proved separately on the real arch, and its 126 branch with a fake interpreter.
#
# e_machine values are DECIMAL in this file; mkelf takes HEX. x86_64 = 62 = 0x3e, aarch64 = 183 = 0xb7.
set -uo pipefail
W=$(cd "$(dirname "$0")/.." && pwd)   # the checkout this copy of the proof lives in
T=$(mktemp -d "${W}/.proof.XXXXXX")
trap 'rm -rf "$T"' EXIT
pass=0; fail=0

ck() {  # ck <label> <expected-substring> <actual>
    local got; got="$(printf '%s' "$3" | tr '\n' ' ')"   # multi-line output matches as one line
    if printf '%s' "$got" | grep -qF -- "$2"; then
        printf 'PASS %-48s | %s\n' "$1" "$(printf '%s' "$got" | cut -c1-110)"
        pass=$((pass+1))
    else
        printf 'FAIL %-48s | want %q, got: %s\n' "$1" "$2" "$(printf '%s' "$got" | cut -c1-150)"
        fail=$((fail+1))
    fi
}
ck_eq() {  # ck_eq <label> <expected-exact> <actual>
    if [ "$3" = "$2" ]; then
        printf 'PASS %-48s | %s\n' "$1" "$3"; pass=$((pass+1))
    else
        printf 'FAIL %-48s | want %q, got %q\n' "$1" "$2" "$3"; fail=$((fail+1))
    fi
}
# pymode_setup assigns globals, so each scenario runs in its own subshell and reports them back.
scene() {  # scene <triple> <stage-dir> <interp> [path-prefix] [simulate-host-arch]
    local triple="$1" dir="$2" interp="$3" pp="${4:-}" sim="${5:-}"
    [ -n "$pp" ] && PATH="$pp:$PATH"
    # NB: a function body inside "..." must not sit inside ${...}, whose } would close it early.
    TRIPLE="$triple" bash -c "
        . '$W/scripts/py-run-mode.sh'
        if [ -n '$sim' ]; then pymode_host_arch() { echo '$sim'; }; fi
        pymode_setup '$interp' '$dir'; echo \"rc=\$?\"
        echo \"mode=\${PY_EXEC_MODE:-}\"; echo \"detail=\${PY_EXEC_DETAIL:-}\"
        echo \"note=\${PY_EXEC_NOTE:-}\";   echo \"hostpy=\${PY_HOSTPY:-}\"
        echo \"qemu=\${PY_EXEC_QEMU:-}\"" 2>&1
}

# shellcheck disable=SC1091
. "$W/scripts/py-run-mode.sh"

# A genuine x86_64 ELF to clone and re-label. Any ELF of THIS arch will do, so resolve one rather
# than pinning a path only this laptop has: the running `python3` first, then the usual locations.
# `BASE` may be set by the caller — an aarch64 host (the Jetson) still has to prove an x86_64
# artifact, and its own python3 is the wrong arch.
if [ -z "${BASE:-}" ]; then
    for cand in "$(command -v python3 2>/dev/null)" /usr/bin/python3.11 /usr/bin/python3 /bin/ls; do
        [ -n "$cand" ] && [ -x "$cand" ] || continue
        [ "$(pymode_elf_emachine "$cand" 2>/dev/null)" = 62 ] && { BASE=$cand; break; }
    done
fi
[ -n "${BASE:-}" ] && [ -x "$BASE" ] ||
    { echo "FATAL: no x86_64 ELF on this host to clone as a fixture (set BASE=)" >&2; exit 1; }
mkelf() {  # mkelf <path> <emachine-hex> — real ELF, chosen e_machine (LE u16 at offset 18)
    cp "$BASE" "$1"
    python3 - "$1" "$2" <<'PY'
import sys
p, v = sys.argv[1], int(sys.argv[2], 16)
b = bytearray(open(p, 'rb').read())
b[18] = v & 0xff
b[19] = (v >> 8) & 0xff
open(p, 'wb').write(b)
PY
    chmod +x "$1"
}

echo "== host =="
echo "uname -m (real)      = $(uname -m)"
echo "qemu-x86_64          = $(command -v qemu-x86_64 || echo MISSING)"
echo "qemu-x86_64-static   = $(command -v qemu-x86_64-static || echo MISSING)"
echo "readelf              = $(command -v readelf || echo MISSING)"
echo "BASE                 = $BASE ($("$BASE" --version 2>&1))"
echo "BASE e_machine (dec) = $(pymode_elf_emachine "$BASE")"
echo

echo "== B0 the e_machine field is decoded byte-exactly, in decimal =="
for pair in 3:i686 40:arm 3e:x86_64 b7:aarch64; do
    mkelf "$T/e_${pair##*:}" "${pair%%:*}"
    ck_eq "0x${pair%%:*} decodes to $(( 0x${pair%%:*} )) (${pair##*:})" "$(( 0x${pair%%:*} ))" "$(pymode_elf_emachine "$T/e_${pair##*:}")"
done
ck_eq "the genuine x86_64 ELF decodes to 62" "62" "$(pymode_elf_emachine "$BASE")"

echo
echo "== B1 host-native on the REAL arch: native is chosen and it really executes =="
cp "$BASE" "$T/x86"; chmod +x "$T/x86"
out=$(scene x86_64-unknown-linux-musl "$T" "$T/x86")
ck "native mode chosen" "mode=native" "$out"
ck "native declares nothing left unverified" "nothing about start-up is left unverified" "$out"
ck "no emulator is involved" "natively" "$out"
out=$(TRIPLE=x86_64-unknown-linux-musl bash -c ". '$W/scripts/py-run-mode.sh'; pymode_setup '$T/x86' '$T' >/dev/null 2>&1; pymode_run '$T/x86' -c 'print(\"REALLY-RAN\")'" 2>&1)
ck "native run really executes the staged file" "REALLY-RAN" "$out"

echo
echo "== B2 SIMULATED aarch64 runner + x86_64 artifact, no qemu: inspection, and it says so =="
out=$(scene x86_64-unknown-linux-musl "$T" "$T/x86" "" aarch64)
ck "an ELF matching the TARGET is accepted (not called wrong-arch)" "mode=inspect" "$out"
ck "inspect names the interpreter NEVER EXECUTED" "NEVER EXECUTED" "$out"
ck "inspect states UNVERIFIED" "UNVERIFIED" "$out"
ck "inspect says the trace runs HOST-side" "run under the HOST interpreter" "$out"
ck "inspect says WHY: no qemu for the target" "no qemu-x86_64" "$out"
ck "inspect resolved a host python by CAPABILITY" "hostpy=/" "$out"
ck "setup itself returned 0 (inspect is not an error)" "rc=0" "$out"

echo
echo "== B3 under inspection the HOST interpreter stands in — this is the real trace path =="
out=$(TRIPLE=x86_64-unknown-linux-musl bash -c "
    . '$W/scripts/py-run-mode.sh'
    pymode_host_arch() { echo aarch64; }
    pymode_setup '$T/x86' '$T' >/dev/null 2>&1
    echo \"mode=\$PY_EXEC_MODE\"
    pymode_run '$T/x86' -c 'import sys;print(\"EXEC=\"+sys.executable)'" 2>&1)
ck "the run happened under inspection" "mode=inspect" "$out"
ck "and it was NOT the staged file that ran" "EXEC=/" "$out"
# The stand-in is whichever host python the mode resolved, so compare against THAT rather than
# the laptop's `/home/...` path — the runner's is /usr/local/bin or /usr/bin.
ck "specifically, not the staged path" "mode=inspect EXEC=$(pymode_host_python 2>/dev/null)" "$out"

echo
echo "== B4 an installed qemu for the target is PREFERRED over inspection, and is explicit =="
mkdir -p "$T/qbin"
printf '#!/bin/sh\n[ "$1" = "-L" ] && shift 2\nexec "$@"\n' > "$T/qbin/qemu-x86_64"; chmod +x "$T/qbin/qemu-x86_64"
out=$(scene x86_64-unknown-linux-musl "$T" "$T/x86" "$T/qbin" aarch64)
ck "qemu mode chosen when one exists" "mode=qemu" "$out"
ck "the emulator is resolved to a path" "qemu=$T/qbin/qemu-x86_64" "$out"
ck "and it is invoked directly, not via binfmt" "no binfmt" "$out"
out=$(TRIPLE=x86_64-unknown-linux-musl PATH="$T/qbin:$PATH" bash -c "
    . '$W/scripts/py-run-mode.sh'; pymode_host_arch() { echo aarch64; }
    pymode_setup '$T/x86' '$T' >/dev/null 2>&1; pymode_run '$T/x86' -c 'print(\"VIA-EMULATOR\")'" 2>&1)
ck "the run goes through the emulator" "VIA-EMULATOR" "$out"

echo
echo "== B5 WRONG ARCH is fatal in EVERY mode, and names BOTH offenders =="
mkelf "$T/arm" b7
out=$(scene x86_64-unknown-linux-musl "$T" "$T/arm")
ck "an aarch64 ELF in an x86_64 stage is rejected (native judgement)" "WRONG ARCH" "$out"
ck "wrong arch is non-zero" "rc=1" "$out"
ck "it names the file's arch AND the target's" "is 'aarch64' but the target 'x86_64-unknown-linux-musl' is 'x86_64'" "$out"
out=$(scene x86_64-unknown-linux-musl "$T" "$T/arm" "$T/qbin" aarch64)
ck "and it is fatal under a qemu that could have run it" "WRONG ARCH" "$out"
out=$(TRIPLE=x86_64-unknown-linux-musl pymode_check_arch "$T/arm" "staged/bin/python3" 2>&1)
ck "check_arch names the labelled file" "staged/bin/python3 is 'aarch64'" "$out"
out=$(TRIPLE=x86_64-unknown-linux-musl pymode_check_arch "$T/x86" ok 2>&1; echo "rc=$?")
ck "the correct arch passes quietly" "rc=0" "$out"
out=$(TRIPLE=aarch64-unknown-linux-musl pymode_check_arch "$T/x86" x 2>&1; echo "rc=$?")
ck "the reverse direction is rejected too" "rc=1" "$out"

echo
echo "== B6 a non-ELF and a missing file fail, never silently pass =="
printf 'not an elf' > "$T/txt"
out=$(TRIPLE=x86_64-unknown-linux-musl pymode_check_arch "$T/txt" x 2>&1; echo "rc=$?")
ck "non-ELF rejected" "cannot read an ELF header" "$out"
ck "non-ELF is non-zero" "rc=1" "$out"
out=$(TRIPLE=x86_64-unknown-linux-musl pymode_check_arch "$T/absent" x 2>&1; echo "rc=$?")
ck "missing file rejected" "rc=1" "$out"

echo
echo "== B7 a 126 on the NATIVE path degrades to inspection, never aborts (brief item 3) =="
printf 'int main(void){return 126;}\n' > "$T/one2six.c"
gcc -o "$T/f126" "$T/one2six.c" 2>/dev/null
ck_eq "the 126 fake is a real ELF of this arch" "62" "$(pymode_elf_emachine "$T/f126")"
out=$(TRIPLE=x86_64-unknown-linux-musl bash -c "
    . '$W/scripts/py-run-mode.sh'; pymode_setup '$T/f126' '$T' >/dev/null 2>&1
    echo \"before=\$PY_EXEC_MODE\"
    pymode_run '$T/f126' -c 'print(\"RECOVERED\")'; echo \"runrc=\$?\"
    echo \"after=\$PY_EXEC_MODE\"; echo \"note=\$PY_EXEC_NOTE\"" 2>&1)
ck "it was chosen native first" "before=native" "$out"
ck "126 on NATIVE degrades to inspect" "after=inspect" "$out"
ck "126 is named as not-a-defect-of-the-runtime" "not a defect of the runtime" "$out"
ck "the fallback still produced a run" "RECOVERED" "$out"
ck "and that run reported success" "runrc=0" "$out"
ck "the note now marks start-up UNVERIFIED" "UNVERIFIED" "$out"

echo
echo "== B8 no fake pass: a witness the host python cannot produce fails loudly =="
mkdir -p "$T/oldpath"
ln -sf /bin/bash "$T/oldpath/bash"; ln -sf /usr/bin/od "$T/oldpath/od"
# A 3.10-STAND-IN rather than a link to /usr/bin/python3.10: the runner image installs only
# `python3` (3.11.2 on bookworm), so a link to the exact 3.10 path dangles there — `command -v`
# then finds no python3 at all and the "lists what IS present" case fails for want of a file
# the case is not about. The stub answers the two shapes the resolver uses: the tomllib probe
# (unavailable on 3.10) and --version. The 3.10-host condition is thereby simulated exactly.
cat > "$T/oldpath/python3" <<'STUB'
#!/bin/bash
case "${1:-}" in
  -c) case "${2:-}" in *tomllib*) exit 1 ;; *) exit 0 ;; esac ;;
  --version) echo "Python 3.10.12" ;;
esac
exit 0
STUB
chmod +x "$T/oldpath/python3"
out=$(PATH="$T/oldpath" TRIPLE=x86_64-unknown-linux-musl bash -c "
    . '$W/scripts/py-run-mode.sh'; pymode_host_arch() { echo aarch64; }
    pymode_setup '$T/x86' '$T'; echo rc=\$?" 2>&1)
ck "a 3.10-only host is REFUSED rather than faked" "no python3 on PATH can 'import tomllib'" "$out"
ck "the refusal is non-zero" "rc=1" "$out"
ck "the refusal lists what IS present" "present: python3" "$out"
out=$(PATH="$T/oldpath" bash -c ". '$W/scripts/py-run-mode.sh'; PY3=/usr/bin/python3.11 pymode_host_python" 2>&1)
ck "PY3 is honoured as the first candidate" "/usr/bin/python3.11" "$out"
out=$(pymode_host_python 2>&1; echo "rc=$?")
ck "a capable PATH resolves to a tomllib-capable python" "rc=0" "$out"

echo
echo "== B9 trace fold rewrites host stdlib onto the prune-candidate layout =="
hb=$("$BASE" -c 'import sysconfig;print(sysconfig.get_paths()["stdlib"])')
printf '%s/tkinter/__init__.py\n%s/json/__init__.py\n/opt/host/site-packages/x.py\n' "$hb" "$hb" > "$T/trace"
pymode_trace_fold "$T/trace" 3.12 "$BASE" 2>/dev/null
ck "stdlib path folded onto the candidate layout" "lib/python3.12/tkinter/__init__.py" "$(cat "$T/trace")"
ck "a second stdlib path folded too" "lib/python3.12/json/__init__.py" "$(cat "$T/trace")"
ck "non-stdlib absolute path left alone" "/opt/host/site-packages/x.py" "$(cat "$T/trace")"
out=$(awk -v p='lib/python3.12/tkinter' '$0 == p || index($0, p "/") == 1 { f = 1 } END { exit !f }' "$T/trace" && echo FOLDED-LINE-MATCHES-CANDIDATE)
ck "a folded line satisfies trace_has's own test" "MATCHES" "$out"
printf '%s/tkinter/__init__.py\n' "$hb" > "$T/raw"
out=$(awk -v p='lib/python3.12/tkinter' '$0 == p || index($0, p "/") == 1 { f = 1 } END { exit !f }' "$T/raw" || echo NO-MATCH)
ck "NEGATIVE CONTROL: an unfolded stdlib line does not match" "NO-MATCH" "$out"

echo
echo "== B10 strip inspection: passes a real strip, catches every defect it can =="
printf '#include <stdio.h>\nint main(void){puts("hi");return 0;}\n' > "$T/s.c"
gcc -g -o "$T/pre" "$T/s.c" 2>/dev/null
strip --strip-debug -o "$T/post" "$T/pre"
ck "the strip really removed the debug sections" "yes" "$(readelf -S -W "$T/post" | grep -q ' \.debug_' && echo no || echo yes)"
out=$(pymode_strip_check "$T/pre" "$T/post" 2>&1; echo "rc=$?")
ck "a REAL --strip-debug PASSES inspection" "rc=0" "$out"
cp "$T/pre" "$T/same"
out=$(pymode_strip_check "$T/pre" "$T/same" 2>&1; echo "rc=$?")
ck "a no-op (unstrip) FAILS: nothing removed" "nothing was removed" "$out"
objcopy --remove-section=.comment "$T/pre" "$T/bd"
ck "the bad-strip fixture IS smaller" "yes" "$([ "$(wc -c <"$T/bd")" -lt "$(wc -c <"$T/pre")" ] && echo yes || echo no)"
ck "the bad-strip fixture KEEPS .debug_*" "yes" "$(readelf -S -W "$T/bd" | grep -q ' \.debug_' && echo yes || echo no)"
out=$(pymode_strip_check "$T/pre" "$T/bd" 2>&1; echo "rc=$?")
ck "debug surviving a SMALLER strip still FAILS" ".debug_* sections survive" "$out"
mkelf "$T/wrong" b7
out=$(pymode_strip_check "$T/pre" "$T/wrong" 2>&1; echo "rc=$?")
ck "a wrong-arch result FAILS" "e_machine changed" "$out"
out=$(printf 'x' > "$T/bad"; pymode_strip_check "$T/bad" "$T/post" 2>&1; echo "rc=$?")
ck "a non-ELF 'before' FAILS" "is not an ELF" "$out"
out=$(pymode_strip_check "$T/pre" "$T/absent" 2>&1; echo "rc=$?")
ck "a missing 'after' FAILS" "needs both files" "$out"
# .dynstr perturbed on a REAL stripped result: the known binutils failure this check exists for
cp "$T/post" "$T/dyn"
python3 - "$T/dyn" <<'PY'
import sys, subprocess
p = sys.argv[1]
off = int(subprocess.run(['readelf','-S','-W',p], capture_output=True, text=True)
          .stdout.split('.dynstr')[1].split()[2], 16)
b = bytearray(open(p, 'rb').read()); b[off] ^= 0xff
open(p, 'wb').write(b)
PY
out=$(pymode_strip_check "$T/pre" "$T/dyn" 2>&1; echo "rc=$?")
ck "a perturbed .dynstr FAILS (the binutils failure)" "contents of .dynstr changed" "$out"

echo
echo "RESULT pass=$pass fail=$fail"
[ "$fail" -eq 0 ]
