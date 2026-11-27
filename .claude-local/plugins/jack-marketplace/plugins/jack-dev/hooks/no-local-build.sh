#!/usr/bin/env bash
# DENY every local compile, test and format run. The operator's laptop is deliberately power-capped
# and is the machine they are working on; a build pins it and degrades their session.
#
# 2026-10-12: `scripts/release.sh --out dist` was run from a worktree while working #139. It ran
# `cargo build --release --workspace --all-features`, spawned nine rustc processes and took the
# load average to 23. The operator noticed before any of us did.
#
# 2026-10-30 (#412): the rule was written as a DENYLIST keyed on `--release` / `--workspace` /
# `--all-features` / `--all-targets`, so a bare `cargo test` sailed through — and `cargo check -p
# <crate>` was ALLOWED on purpose — one lane ran `cargo test` eight times on this laptop in a
# night. The list is now inverted: every cargo subcommand is DENIED unless it is one of the
# read-only ones below, so the next `cargo nextest` / `cargo xtask` / `cargo msrv` is closed by
# default instead of by having been remembered. `rustc`, `rustfmt`, `rustdoc` and `cargo-<tool>`
# are denied outright.
#
# 2026-10-30 (#425): the same hole one layer down. A lane ran clang-cl compiles on the operator's
# laptop — the C/C++ toolchain was simply not listed, so a compile, link, assemble or build-driver
# run was allowed by OMISSION. The compilers, linkers, assemblers and build drivers are now read in
# command position too: a driver is denied unless every argument is a query (`--version`,
# `-dumpmachine`, `-print-search-dirs`, …), and `make` needs its own read-only form (`-n`, `-q`,
# `--version`) because a bare `make` builds.
#
# Push to a branch and let the runner build. The artifact is downloadable from the job.
#
# Declared limit: this reads the COMMAND LINE, and only in command position (a wrapper's arguments
# and a `sh -c` string are followed). A build hidden behind a script name this file does not know
# (`./ci-local.sh` containing a cargo call) is not visible here.
#
# The self-test PARSES the payload it just built instead of grepping its text: a deny that Claude
# Code cannot parse is ignored, and the command runs. A green here therefore means "a parsed deny".
set -uo pipefail

deny() { printf '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":%s}}\n' "$1"; exit 0; }

# cargo subcommands that only READ: index metadata, the dependency graph, the manifest location,
# the version. None of them invokes rustc, so none of them is a build.
cargo_readonly() {
  case "$1" in
    metadata|tree|locate-project|pkgid|search|version|help|info) return 0 ;;
  esac
  return 1
}

# Global cargo flags that consume the NEXT word as their value. Skipping only the flag would leave
# its value looking like the subcommand (`cargo --color always test` must still see `test`).
flag_takes_value() {
  case "$1" in
    --manifest-path|--color|-Z|--config|-C|--target-dir|--message-format) return 0 ;;
  esac
  return 1
}

# `cargo <flags> <subcommand>` — print the subcommand when it is a build/test/format one.
cargo_hit() {
  local n=$#
  local -a ws=("$@")
  local j=1 w
  while [ "$j" -lt "$n" ]; do
    w="${ws[j]//[\"\']/}"
    case "$w" in
      ''|+*) j=$((j + 1)) ;;                      # `cargo +nightly test`
      -*) if flag_takes_value "$w"; then j=$((j + 2)); else j=$((j + 1)); fi ;;
      *) break ;;
    esac
  done
  [ "$j" -ge "$n" ] && return 1                   # bare `cargo` prints its help
  w="${ws[j]//[\"\']/}"
  cargo_readonly "$w" && return 1
  printf 'cargo %s' "$w"
}

# C/C++ toolchain (#425): compilers, linkers, assemblers and the build drivers. A versioned
# compiler binary (`clang-18`, `gcc-13`) is the same tool under another name, and `ld.gold` is the
# gold linker beside `ld.lld`, so both spellings are listed.
c_tool() {
  case "${1##*/}" in
    clang|clang-cl|clang++|gcc|g++|cc|c++|cc1|ld|ld.lld|ld.gold|lld|nasm|make|cmake) printf '%s' "${1##*/}" ;;
    clang-[0-9]*|clang++-[0-9]*|gcc-[0-9]*|g++-[0-9]*) printf '%s' "${1##*/}" ;;
    *) return 1 ;;
  esac
}

# Arguments that only ASK the tool something: a version banner, a target triple, a search path.
c_query_flag() {
  case "$1" in
    --version|--help|-h|-\?|-V|-v|--verbose|-dumpspecs|--system-information) return 0 ;;
    -dumpversion|-dumpmachine|-dumpfullversion) return 0 ;;
    -print-search-dirs|-print-targets|-print-multiarch|-print-multi-lib|-print-sysroot) return 0 ;;
    -print-prog-name=*|-print-file-name=*) return 0 ;;
  esac
  return 1
}

# Print the tool name when this invocation would BUILD, else nothing. A driver with no arguments
# only prints its usage, so the rule is: it builds unless every remaining word is a query flag.
# `make` is the exception — a bare `make` builds its default goal — so it needs one of its own
# read-only forms, with the values of `-C`/`-f`/`-I` skipped rather than read as goals.
c_hit() {
  local tool i n bad=0 rehearsed=0
  local -a ws=("$@")
  n=${#ws[@]}
  tool="$(c_tool "${ws[0]//[\"\']/}")" || return 1
  i=1
  if [ "$tool" = make ]; then
    while [ "$i" -lt "$n" ]; do
      case "${ws[i]//[\"\']/}" in
        -n|--dry-run|--just-print|--recon|-q|--question|--version|-v|--help|-h) rehearsed=1 ;;
        -C|--directory|-f|--file|-I|--include-dir) i=$((i + 1)) ;;   # its value is not a goal
        --directory=*|--file=*|--include-dir=*) ;;
        *) printf '%s' "$tool"; return 0 ;;
      esac
      i=$((i + 1))
    done
    [ "$rehearsed" = 1 ] && return 1
  else
    while [ "$i" -lt "$n" ]; do
      c_query_flag "${ws[i]//[\"\']/}" || bad=1
      i=$((i + 1))
    done
    [ "$bad" = 0 ] && return 1
  fi
  printf '%s' "$tool"
}

# One shell segment (already split on ; & | newline): identify the COMMAND at the front of it.
# Matching in command position, not by substring, is what keeps `grep -rn cargo docs/` allowed
# while `cargo test` is denied.
segment_hit() {
  local n=$#
  [ "$n" -eq 0 ] && return 1
  local -a ws=("$@")
  local w="${ws[0]//[\"\']/}" k r

  case "$w" in
    # A loop body arrives as its own segment: `for f in src/*.c; do gcc -c $f; done` splits at the
    # `;` into `for f in src/*.c`, `do gcc -c $f`, `done`. Drop the shell keyword so the command
    # underneath is in command position.
    do|then|else|elif|if|fi|while|until|done|!|\{|\() segment_hit "${ws[@]:1}" ;;
    [A-Za-z_]*=*) segment_hit "${ws[@]:1}" ;;     # FOO=bar cargo test
    rustc|rustfmt|rustdoc|cargo-*) printf '%s' "$w" ;;   # direct compiler / cargo-<tool>
    release.sh|*/release.sh) printf '%s' "$w" ;;  # ./scripts/release.sh, in command position only
    cargo) cargo_hit "${ws[@]}" ;;
    env|sudo|time|nohup|command|exec|builtin|nice|stdbuf|xargs|timeout)
      # a wrapper: drop it, its own flags and any assignment it carries, then look again
      k=1
      while [ "$k" -lt "$n" ]; do
        r="${ws[k]//[\"\']/}"
        case "$r" in
          -*) k=$((k + 1)) ;;
          [A-Za-z_]*=*) k=$((k + 1)) ;;
          *) break ;;
        esac
      done
      # `timeout 60 make` / `nice 19 make`: the wrapper's own operand is not the command.
      r="${ws[k]:-}"
      case "${r//[\"\']/}" in
        ''|*[!0-9smhd.]*) ;;
        *) k=$((k + 1)) ;;
      esac
      segment_hit "${ws[@]:$k}" ;;
    sh|bash|zsh|dash|ksh)
      # `bash -lc 'cargo test'` carries a nested command STRING, so re-split the rest
      k=1
      while [ "$k" -lt "$n" ]; do
        case "${ws[k]}" in
          -c|-[a-z]*c) rust_runner "$(unquote_nested "${ws[@]:$((k + 1))}")"; return $? ;;
          -*) k=$((k + 1)) ;;
          # `bash scripts/release.sh` names the build script as the interpreter's own argument.
          # The `return` is load-bearing: without it this arm neither advances k nor breaks, so
          # the loop re-reads ws[k] forever and the hook HANGS instead of denying. The self-test
          # caught it spinning at 99% CPU — a hang is not a deny, the command still runs.
          release.sh|*/release.sh) printf '%s' "${ws[k]//[\"\']/}"; return 0 ;;
          *) return 1 ;;                          # `bash script.sh …` — the script decides
        esac
      done
      return 1 ;;
    # LAST arm on purpose: a `*)` matches everything, so anything placed here sits after the
    # wrapper (`env cargo test`, `timeout 60 make`) and shell (`bash -lc 'make'`) arms and cannot
    # shadow them. That is why the C toolchain (#425) check lives here and not above them.
    *) c_tool "$w" >/dev/null || return 1; c_hit "${ws[@]}" ;;
  esac
}

# Split the command line into SEGMENTS, one per REAL separator: `;`, `&&`, `||`, `|`, and an
# unquoted newline. Quoting and heredoc bodies are honoured, because a newline inside "…"/'…' or
# between `<<'EOF'` and its terminator is DATA, not a new command.
#
# 2026-11-04 (#481): the split was a blind `tr ';&|\n' '\n\n\n\n'`, so EVERY newline was a
# boundary — including the ones inside a quoted `-m` message and a `-F -` heredoc body. A
# multi-line commit message whose line began with `cargo`/`rustfmt` therefore reached
# `segment_hit` in command position and was DENIED, and lanes reworded good messages to get past
# it. A deny that fires on prose is not a guard, it is noise that teaches agents to dodge it.
#
# Newlines INSIDE a surviving segment become spaces, so the one-segment-per-line reader below can
# never re-split at the very newline this function just proved was quoted.
#
# If python3 is unavailable the OLD blind split is the fallback: over-splitting only ever makes
# this deny hook stricter, which is the safe direction to fail.
split_segments() {
  local out rc
  # A QUOTED heredoc: the shell passes the body through verbatim, so the scanner can use any
  # character it likes without fighting the hook's own quoting.
  out="$(python3 - "$1" 2>/dev/null <<'PYEOF'
import sys
s = sys.argv[1]
DQ = chr(34); SQ = chr(39); BS = chr(92); NL = chr(10)
out = []
cur = []
pending = []
i = 0
n = len(s)
q = None
while i < n:
    c = s[i]
    if q is not None:
        cur.append(c)
        if c == BS and q == DQ and i + 1 < n:
            cur.append(s[i+1]); i += 2; continue
        if c == q:
            q = None
        i += 1
        continue
    if c == BS and i + 1 < n:
        cur.append(c); cur.append(s[i+1]); i += 2; continue
    if c == DQ or c == SQ:
        q = c; cur.append(c); i += 1; continue
    if s[i:i+3] == chr(60)*3:
        cur.append(s[i:i+3]); i += 3; continue
    if s[i:i+2] == chr(60)*2:
        j = i + 2
        strip_tabs = False
        if j < n and s[j] == chr(45):
            strip_tabs = True; j += 1
        while j < n and s[j] in " " + chr(9):
            j += 1
        if j < n and (s[j] == DQ or s[j] == SQ):
            d = s[j]; k = j + 1; buf = []
            while k < n and s[k] != d:
                buf.append(s[k]); k += 1
            delim = "".join(buf); j = k + 1 if k < n else n
        else:
            k = j
            while k < n and (not s[k].isspace()) and s[k] not in chr(59) + chr(38) + chr(124) + chr(60) + chr(62) + chr(40) + chr(41):
                k += 1
            delim = s[j:k]; j = k
        cur.append(s[i:j])
        if delim != "":
            pending.append((delim, strip_tabs))
        i = j
        continue
    if c == chr(59) or c == chr(38) or c == chr(124):
        out.append("".join(cur)); cur = []
        if s[i:i+2] == chr(38)*2 or s[i:i+2] == chr(124)*2:
            i += 2
        else:
            i += 1
        continue
    if c == NL:
        out.append("".join(cur)); cur = []
        i += 1
        for delim, strip_tabs in pending:
            while i < n:
                nl = s.find(NL, i)
                if nl == -1:
                    line = s[i:]; i = n
                else:
                    line = s[i:nl]; i = nl + 1
                cand = line.lstrip(chr(9)) if strip_tabs else line
                if cand == delim:
                    break
        pending = []
        continue
    cur.append(c); i += 1
out.append("".join(cur))
if q is not None:
    # An unbalanced quote means this scan cannot be trusted: everything after it would be read as
    # one quoted blob, which is exactly how a real `cargo test` could HIDE. Fail closed by exiting
    # non-zero so the caller uses the conservative blind split instead.
    raise SystemExit(1)
res = [x.replace(NL, " ") for x in out if x.strip() != ""]
if res:
    sys.stdout.write(NL.join(res) + NL)
PYEOF
)"
  rc=$?
  if [ "$rc" -eq 0 ]; then
    # The trailing NL is load-bearing: `$(...)` strips it, and `while IFS= read -r seg` DROPS a
    # final line that has no terminator. Without this newline the LAST segment is never scanned —
    # which is exactly how `echo "x"⏎rustfmt src/main.rs` slipped through as an allow.
    printf '%s\n' "$out"
  else
    # Fail CLOSED: the blind split below never splits inside a string, so it can only over-split,
    # which makes this deny hook stricter. A scanner that cannot be trusted must not be permissive.
    printf '%s\n' "$1" | tr ';&|\n' '\n\n\n\n'
  fi
}

# The nested code a `sh -c` string carried, with the OUTER level of quoting removed.
#
# `bash -c 'cd build && make'` arrives as ONE word — `'cd build && make'` — because the splitter
# now honours the quotes (#481). The quotes are the OUTER shell's wrappers, not part of the code,
# so re-splitting the wrapped text would see a quoted `&&` and never reach the `make` inside it.
# Strip exactly one matching outer pair, then let rust_runner re-parse the code itself.
unquote_nested() {
  local s="$*"
  if [ "${#s}" -ge 2 ]; then
    case "$s" in
      \'*\'|\"*\") s="${s:1:${#s}-2}" ;;
    esac
  fi
  printf '%s' "$s"
}

# Print the offending runner for any segment of the command line, else nothing.
rust_runner() {
  local cmd="$1" seg hit
  local -a ws
  while IFS= read -r seg; do
    [ -n "${seg//[[:space:]]/}" ] || continue
    IFS=$' \t' read -r -a ws <<< "$seg" || continue
    if hit="$(segment_hit "${ws[@]}")"; then printf '%s' "$hit"; return 0; fi
  done < <(split_segments "$cmd")
  return 1
}

check() {
  local cmd="$1" hit
  if hit="$(rust_runner "$cmd")"; then
    # release.sh does a full --release --workspace --all-features build, so it gets its own reason
    case "$hit" in
      *release.sh)
        deny '"scripts/release.sh runs a full release build and must NOT run on this machine - it is power-capped and the operator is working on it. Push the branch and let CI build; download the artifact from the build job. If you need to verify release.sh LOGIC, test the version-derivation function in isolation, not by running the build."'
        ;;
      cargo|cargo\ *|rustc|rustfmt|rustdoc)
        hit="${hit//[^A-Za-z0-9_. -]/}"
        deny "\"Local $hit is DENIED on this laptop (#412) — every compile, test and format run is blocked, for every lane, because the machine is power-capped and the operator is working on it. Push the branch: CI builds and tests it and the artifact downloads from the job. Read-only cargo (metadata / tree / locate-project / pkgid / search / --version) is still allowed; it never invokes rustc.\""
        ;;
    esac
    hit="${hit//[^A-Za-z0-9_. -]/}"
    deny "\"Local $hit is DENIED on this laptop (#425) — every C/C++ compile, link, assemble and build-driver run is blocked for the same reason: the machine is power-capped and the operator is working on it. Push the branch and let CI compile; download the artifact from the job. Version and target queries (--version, -dumpmachine, -print-search-dirs) and dry-run make (-n / -q) are still allowed; they build nothing.\""
  fi
  printf '{}\n'
}

if [ "${1:-}" = "--self-test" ]; then
  fails=0
  # The verdict is read by PARSING the payload, not by grepping its text: Claude Code ignores a
  # payload it cannot parse and lets the command run, so a substring match would certify a
  # silent allow. `unparseable` is therefore a third verdict, and it can never satisfy a row.
  verdict() { printf '%s' "$1" | python3 -c 'import json, sys
try:
    d = json.load(sys.stdin)
except Exception:
    print("unparseable"); raise SystemExit
print("deny" if d.get("hookSpecificOutput", {}).get("permissionDecision") == "deny" else "allow")' 2>/dev/null || echo unparseable; }
  t() { local out got; out="$(check "$3")"; got="$(verdict "$out")"
    if [ "$got" = "$2" ]; then echo "  ok   $1 ($got)"; else echo "  FAIL $1: expected $2, got $got"; fails=1; fi; }
  t "scripts/release.sh"                 deny  "bash scripts/release.sh --out dist"
  t "release.sh via path"            deny  "cd /tmp && ./scripts/release.sh"
  t "release.sh behind sudo"         deny  "sudo ./scripts/release.sh --out dist"
  # --- the #412 regression rows: deny without any release/workspace flag at all ---------------
  t "bare cargo build"               deny  "cargo build"
  t "bare cargo test"                deny  "cargo test"
  t "cargo test -p one-crate"        deny  "cargo test -p jack-config --lib"
  t "cargo check -p one-crate"       deny  "cargo check -p jack-config"
  t "cargo clippy"                   deny  "cargo clippy --all-targets"
  t "cargo fmt"                      deny  "cargo fmt --check"
  t "cargo bench"                    deny  "cargo bench"
  t "cargo run"                      deny  "cargo run -p jack-cli -- --version"
  t "cargo doc"                      deny  "cargo doc --no-deps"
  t "cargo nextest"                  deny  "cargo nextest run"
  t "cargo xtask"                    deny  "cargo xtask build"
  t "cargo +nightly test"            deny  "cargo +nightly test"
  t "cargo with a value flag"        deny  "cargo --color always test"
  t "cargo with --manifest-path"     deny  "cargo --manifest-path Cargo.toml build"
  t "cargo under an env prefix"      deny  "CARGO_INCREMENTAL=0 cargo build"
  t "cargo behind env"               deny  "env RUST_LOG=info cargo test"
  t "cargo in bash -c"               deny  "bash -lc 'cargo test --release'"
  t "cargo after a pipe"             deny  "git status && cargo test 2>&1 | tail -5"
  t "rustc directly"                 deny  "rustc src/main.rs -o /tmp/x"
  t "rustfmt directly"               deny  "rustfmt --check src/main.rs"
  # --- the #425 rows: the C/C++ toolchain, which was not listed at all before ------------------
  t "clang compile"                  deny  "clang -c src/a.c -o /tmp/a.o"
  t "clang-cl compile"               deny  "clang-cl /c src/smoke.c"
  t "clang++ compile"                deny  "clang++ -std=c++20 src/a.cpp -o /tmp/a"
  t "gcc compile"                    deny  "gcc -O2 src/a.c -o /tmp/a"
  t "g++ compile"                    deny  "g++ src/a.cpp -o /tmp/a"
  t "cc compile"                     deny  "cc -c a.c"
  t "c++ compile"                    deny  "c++ -c a.cpp"
  t "cc1 directly"                   deny  "cc1 -quiet a.c -o a.s"
  t "ld link"                        deny  "ld a.o -o /tmp/a"
  t "ld.lld link"                    deny  "ld.lld a.o -o /tmp/a"
  t "lld link"                       deny  "lld a.o -o /tmp/a"
  t "nasm assemble"                  deny  "nasm -f elf64 a.asm -o /tmp/a.o"
  t "bare make"                      deny  "make"
  t "make a goal"                    deny  "make all -j4"
  t "cmake configure"                deny  "cmake -S . -B build"
  t "cmake build"                    deny  "cmake --build build"
  t "clang through a cd chain"       deny  "cd /tmp/build && clang -O2 a.c -o a"
  t "make through a cd chain"        deny  "cd build && make -j4"
  t "clang behind CC= env"           deny  "CC=clang make"
  t "clang behind env"               deny  "env CC=clang make all"
  t "clang behind timeout"           deny  "timeout 60 make"
  t "clang in a for loop"            deny  "for f in src/*.c; do gcc -c \$f -o /tmp/x; done"
  t "make in a while loop"           deny  "while read -r d; do make -C \$d; done < dirs"
  t "make in bash -c"                deny  "bash -lc 'cd build && make'"
  t "clang after a pipe"             deny  "echo 'int main(){}' | gcc -x c -"
  # --- the allow side, so a deny-only hook cannot pass by denying everything -------------------
  t "cargo metadata"                 allow "cargo metadata --format-version 1"
  t "cargo tree"                     allow "cargo tree -p jack-core"
  t "cargo --version"                allow "cargo --version"
  t "bare cargo prints help"         allow "cargo"
  t "reading the word cargo"         allow "grep -rn 'cargo test' docs/"
  t "a commit message about cargo"   allow "git commit -m 'never run cargo test locally'"
  # --- the #481 rows: a newline inside a quote or a heredoc body is DATA, not a boundary -------
  # These are the two shapes that were DENIED in the #431 acceptance run (#460), where the whole
  # point of the command was to avoid running anything: the message merely described the fix.
  t "a quoted -m body with a newline before rustfmt" allow "$(printf 'git commit -m "Relates to #460: style fix\n\nrustfmt patch applied from job 167390"')"
  t "a quoted -m body whose line starts with cargo"  allow "$(printf 'git commit -m "chore: notes\ncargo test was never run here"')"
  t "a heredoc body naming rustfmt"  allow "$(printf "git commit -F - <<'EOF'\nRelates to #460: style fix\n\nrustfmt reordered the test module.\nEOF")"
  t "a heredoc body naming cargo"    allow "$(printf "git commit -F - <<'EOF'\nchore: explain the rule\ncargo build never runs on this laptop\nEOF")"
  t "a double-quoted heredoc body naming rustfmt" allow "$(printf 'git commit -F - <<EOF\nnote: rustfmt\nEOF')"
  # ...and the split must still happen for a REAL separator, or the fix would be a blanket allow.
  t "a real newline still splits"    allow "$(printf 'echo "x"\n')"
  t "rustfmt on a real newline"      deny  "$(printf 'echo "x"\nrustfmt src/main.rs')"
  t "cargo test on a real newline"   deny  "$(printf 'git status\ncargo test')"
  t "rustfmt after a quoted string"  deny  "$(printf 'echo "a\nb"\nrustfmt --check src/lib.rs')"
  t "rustfmt after a heredoc closes" deny  "$(printf "cat <<'EOF'\nhello\nEOF\nrustfmt src/main.rs")"
  t "cargo test after a heredoc closes" deny "$(printf "cat <<'EOF'\ncargo test\nEOF\ncargo test")"
  t "an ordinary command"            allow "git status"
  t "the word release in a message"  allow "git commit -m 'prep release notes'"
  t "release.sh as an argument"      allow "git log -- scripts/release.sh"
  t "grepping for release.sh"        allow "grep -n 'release.sh' ops/"
  # --- the #425 allow side: a query or a rehearsal builds nothing ------------------------------
  t "clang --version"                allow "clang --version"
  t "clang-cl --version"             allow "clang-cl --version"
  t "gcc --version"                  allow "gcc --version"
  t "cc version banner"              allow "cc -v"
  t "gcc target query"               allow "gcc -dumpmachine"
  t "clang search dirs"              allow "clang -print-search-dirs"
  t "cc1 --version"                  allow "cc1 --version"
  t "ld --version"                   allow "ld --version"
  t "lld --version"                  allow "lld -V"
  t "nasm -v"                        allow "nasm -v"
  t "make --version"                 allow "make --version"
  t "make dry run"                   allow "make -n"
  t "make dry run in a dir"          allow "make -C build -n"
  t "make question mode"             allow "make -q"
  t "cmake --version"                allow "cmake --version"
  t "clang --version in a chain"     allow "clang --version && git status"
  t "reading the word clang"         allow "grep -rn 'clang-cl' ops/"
  t "a commit message about make"    allow "git commit -m 'no clang-cl or make on the laptop'"
  t "the word gcc in a note"         allow "git log --oneline -- ops/gcc.md"
  # ...and the harness must itself reject an un-parseable deny, or every row above is vacuous.
  if [ "$(verdict '{"hookSpecificOutput":{"permissionDecision":deny}}')" = unparseable ]; then
    echo "  ok   harness rejects a malformed payload (unparseable)"
  else
    echo "  FAIL harness accepted a malformed deny payload"; fails=1
  fi
  [ "$fails" = 0 ] && echo "no-local-build: self-test OK (denies AND allows)" || { echo "no-local-build: SELF-TEST FAILED" >&2; exit 1; }
  exit 0
fi

payload="$(cat)"
cmd="$(printf '%s' "$payload" | python3 -c 'import json,sys
try: print(json.load(sys.stdin).get("tool_input",{}).get("command",""))
except Exception: print("")' 2>/dev/null)"

check "$cmd"
