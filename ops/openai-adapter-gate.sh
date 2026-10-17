#!/usr/bin/env bash
# openai-adapter gate (#206 MR2): the SHIPPED binary must expose TWO provider adapters.
#
#   ops/openai-adapter-gate.sh <binary>
#   ops/openai-adapter-gate.sh --self-test
#
# WHY. A unit test can prove `openai-compat` exists in the LIBRARY and still ship a binary that
# only ever speaks `anthropic-wire` — the capability-present / surface-absent family (#140 #181
# #187 #188). So this gate asks the SHIPPED binary the questions only a real second adapter can
# answer, per the captured transcripts in `conformance/fixtures/provider/openai/`:
#
#   1. it NAMES the adapter it selected (`--dump-provider`), for BOTH `anthropic-wire` and
#      `openai-compat` — a gate that only ever exercised one adapter proves nothing;
#   2. the AUTH header is the per-adapter one — `x-api-key: …` for anthropic-wire and
#      `authorization: Bearer …` for openai-compat — and is NOT the other adapter's;
#   3. the endpoint PATH differs (`/v1/messages` vs `/v1/chat/completions`);
#   4. `--provider` WINS over `JACK_PROVIDER` (explicit selection, not URL-sniffing);
#   5. the token-ceiling field matches the CAPTURED request (`max_tokens`);
#   6. each adapter REPLAYS its captured transcript: anthropic-wire the `sse-text-turn.sse`, and
#      openai-compat the openai `plain-stream`/`plain-nonstream`/`tool-one`/`tool-two` captures —
#      including TWO parallel tool calls in one assistant message.
#
# Exit: 0 GREEN; 1 RED; 2 usage/precondition error.
set -euo pipefail
self_path() {
  local s="$1"
  case "$s" in
    */*) printf '%s/%s\n' "$(cd "$(dirname "$s")" && pwd)" "$(basename "$s")" ;;
    *)   command -v -- "$s" 2>/dev/null || printf '%s\n' "$s" ;;
  esac
}
SELF="$(self_path "$0")"
HERE="$(cd "$(dirname "$SELF")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
FIX="$ROOT/conformance/fixtures/provider/openai"
refuse() { echo "openai-adapter-gate: $1" >&2; exit 2; }

# gate <bin> — run every assertion; print the run; return 0 GREEN / 1 RED.
gate() {
  local bin="$1"
  [ -x "$bin" ] || refuse "binary '$bin' not found/executable (pass the path; CI supplies the artifact)"
  [ -f "$FIX/plain-stream.request.json" ] || refuse "capture dir missing: $FIX"
  local fail=0
  note() { echo "openai-adapter-gate: $*"; }
  bad()  { echo "  MISS/FAIL: $*" >&2; fail=1; }

  # (1/2/3) anthropic-wire: name + x-api-key + Messages path; never Bearer.
  local a
  a="$(JACK_PROVIDER=anthropic-wire JACK_API_KEY=probe-key "$bin" --dump-provider 2>&1 || true)"
  printf '%s\n' "$a" | grep -qF 'provider: anthropic-wire' || bad "anthropic-wire name absent"
  printf '%s\n' "$a" | grep -qF 'x-api-key: probe-key'    || bad "anthropic-wire must send x-api-key"
  printf '%s\n' "$a" | grep -qF '/v1/messages'            || bad "anthropic-wire path wrong"
  printf '%s\n' "$a" | grep -qF 'Bearer'                  && bad "anthropic-wire must NOT use Bearer"

  # (1/2/3) openai-compat: name + Authorization: Bearer + Chat Completions path; never x-api-key.
  local b
  b="$(JACK_PROVIDER=openai-compat JACK_API_KEY=probe-key "$bin" --dump-provider 2>&1 || true)"
  printf '%s\n' "$b" | grep -qF 'provider: openai-compat'           || bad "openai-compat name absent"
  printf '%s\n' "$b" | grep -qF 'authorization: Bearer probe-key'   || bad "openai-compat must send Authorization: Bearer"
  printf '%s\n' "$b" | grep -qF '/v1/chat/completions'              || bad "openai-compat path wrong"
  printf '%s\n' "$b" | grep -qF 'x-api-key'                         && bad "openai-compat must NOT use x-api-key"

  # (5) the token-ceiling field must equal the CAPTURED request's key. The capture stores the body
  # as a JSON string, so its inner quotes are escaped — match the bare field name.
  grep -qF 'max_tokens' "$FIX/plain-stream.request.json" \
    || bad "the capture no longer uses max_tokens — re-check the token field"
  printf '%s\n' "$b" | grep -qF 'max_tokens' || bad "adapter must emit the captured token field (max_tokens)"

  # (4) an explicit --provider WINS over JACK_PROVIDER.
  local c
  c="$(JACK_PROVIDER=anthropic-wire "$bin" --provider openai-compat --dump-provider 2>&1 || true)"
  printf '%s\n' "$c" | grep -qF 'provider: openai-compat' || bad "--provider must win over JACK_PROVIDER"

  # (6) replay BOTH adapters against their captured transcripts.
  local at
  at="$(JACK_PROVIDER=anthropic-wire "$bin" --replay-provider "$ROOT/conformance/fixtures/provider/sse-text-turn.sse" 2>&1 || true)"
  printf '%s\n' "$at" | grep -qF '"provider":"anthropic-wire"' || bad "anthropic-wire replay: name absent"
  printf '%s\n' "$at" | grep -qF '"stop_reason":"EndTurn"'     || bad "anthropic-wire replay: stop_reason wrong"

  local p
  p="$(JACK_PROVIDER=openai-compat "$bin" --replay-provider "$FIX/plain-stream.response.http" 2>&1 || true)"
  printf '%s\n' "$p" | grep -qF '"provider":"openai-compat"' || bad "openai replay(stream): name absent"
  printf '%s\n' "$p" | grep -qF '"text":"Alright"'           || bad "openai replay(stream): text wrong"

  local n
  n="$(JACK_PROVIDER=openai-compat "$bin" --replay-provider "$FIX/plain-nonstream.response.http" 2>&1 || true)"
  printf '%s\n' "$n" | grep -qF '"text":"Okay."'    || bad "openai replay(nonstream): text wrong"
  printf '%s\n' "$n" | grep -qF '"input_tokens":36' || bad "openai replay(nonstream): input_tokens not surfaced"
  printf '%s\n' "$n" | grep -qF '"output_tokens":3' || bad "openai replay(nonstream): output_tokens not surfaced"

  local one
  one="$(JACK_PROVIDER=openai-compat "$bin" --replay-provider "$FIX/tool-one.response.http" 2>&1 || true)"
  printf '%s\n' "$one" | grep -qF '"name":"get_weather"' || bad "openai replay(tool-one): tool name absent"
  printf '%s\n' "$one" | grep -qF '"stop_reason":"ToolUse"' || bad "openai replay(tool-one): stop_reason wrong"

  local two ntwo
  two="$(JACK_PROVIDER=openai-compat "$bin" --replay-provider "$FIX/tool-two.response.http" 2>&1 || true)"
  printf '%s\n' "$two" | grep -qF '"stop_reason":"ToolUse"' || bad "openai replay(tool-two): stop_reason wrong"
  ntwo="$(printf '%s' "$two" | grep -o '"type":"tool_use"' | wc -l | tr -d ' ')"
  [ "$ntwo" = "2" ] || bad "openai replay(tool-two): expected TWO parallel tool calls, got $ntwo"

  if [ "$fail" -eq 0 ]; then
    note "GREEN — both adapters named, with their distinct auth (Bearer vs x-api-key), and both replay their captures."
    return 0
  fi
  echo "openai-adapter-gate: RED — a shipped adapter assertion failed." >&2
  return 1
}

# ---- self-test: the RED branch must be reachable, or a GREEN means nothing --------------------
# Run in a subshell so a precondition refusal (`exit 2`) cannot tear down the self-test itself.
_scan() { ( gate "$1" ) >/dev/null 2>&1; }  # 0 PASS / non-zero FAIL/refuse

# A stand-in "binary" driven by the same env/flags the real one reads, so the gate's questions are
# answerable and a planted defect turns it RED.
write_fake() {
  local path="$1" openai_auth="$2"
  cat > "$path" <<FAKE
#!/usr/bin/env bash
prov="\${JACK_PROVIDER:-anthropic-wire}"
mode=""; replay=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --dump-provider) mode=dump ;;
    --replay-provider) shift; mode=replay; replay="\$1" ;;
    --provider) shift; prov="\$1" ;;
  esac
  shift
done
if [ "\$mode" = dump ]; then
  case "\$prov" in
    anthropic-wire) printf 'provider: anthropic-wire\nurl: http://localhost/v1/messages?beta=true\nauth: x-api-key: probe-key\nbody: {"max_tokens":16}\n' ;;
    openai-compat)  printf 'provider: openai-compat\nurl: http://localhost/v1/chat/completions\nauth: ${openai_auth}\nbody: {"max_tokens":16}\n' ;;
  esac
elif [ "\$mode" = replay ]; then
  case "\$prov" in
    anthropic-wire) printf '{"provider":"anthropic-wire","stop_reason":"EndTurn","blocks":[{"type":"text","text":"ok"}]}\n' ;;
    openai-compat)
      case "\$replay" in
        *plain-stream*)    printf '{"provider":"openai-compat","stop_reason":"EndTurn","input_tokens":null,"output_tokens":null,"blocks":[{"type":"text","text":"Alright"}]}\n' ;;
        *plain-nonstream*) printf '{"provider":"openai-compat","stop_reason":"EndTurn","input_tokens":36,"output_tokens":3,"blocks":[{"type":"text","text":"Okay."}]}\n' ;;
        *tool-one*)        printf '{"provider":"openai-compat","stop_reason":"ToolUse","blocks":[{"type":"tool_use","name":"get_weather"}]}\n' ;;
        *tool-two*)        printf '{"provider":"openai-compat","stop_reason":"ToolUse","blocks":[{"type":"tool_use","name":"get_weather"},{"type":"tool_use","name":"get_weather"}]}\n' ;;
      esac ;;
  esac
fi
FAKE
  chmod +x "$path"
}

do_self_test() {
  local tmp; tmp="$(mktemp -d)"; trap 'rm -rf "${tmp:-}"' EXIT
  local fails=0
  ok()  { echo "  ok:   $1"; }
  bad() { echo "  FAIL: $1" >&2; fails=$((fails + 1)); }

  # (a) a faithful fake → the gate PASSES (the assertions are answerable).
  write_fake "$tmp/jack-good" "authorization: Bearer probe-key"
  if _scan "$tmp/jack-good"; then ok "faithful fake -> PASS"; else bad "faithful fake must PASS"; fi

  # (b) the same fake with the WRONG per-adapter auth (Bearer for anthropic) → the gate FAILS.
  write_fake "$tmp/jack-bad-auth" "x-api-key: probe-key"
  if _scan "$tmp/jack-bad-auth"; then bad "wrong openai auth must go RED"; else ok "wrong openai auth -> RED"; fi

  # (c) a non-executable path → usage/precondition refusal (exit 2), never a vacuous PASS.
  if _scan "$tmp/does-not-exist"; then bad "a missing binary must never PASS"; else ok "missing binary -> refuse"; fi

  if [ "$fails" -eq 0 ]; then
    echo "openai-adapter-gate: self-test OK"
    return 0
  fi
  echo "openai-adapter-gate: self-test FAILED" >&2
  return 1
}

case "${1:-}" in
  --self-test) do_self_test ;;
  ""|-*) refuse "usage: ops/openai-adapter-gate.sh <binary> | --self-test" ;;
  *) gate "$1" ;;
esac
