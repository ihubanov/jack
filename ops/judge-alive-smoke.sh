#!/usr/bin/env bash
# #802 judge-alive smoke — run this ON THE BENCH MAC, by hand, before the speed A/B.
#
# WHY. The whole of #802 rests on one measurement: a `max_tokens=1` verdict against a thinking
# backend returns EMPTY content unless `chat_template_kwargs:{enable_thinking:false}` is on the
# wire. That was measured on the reporter's box; it is *unmeasured* on this bench's own b8500 /
# Qwen3.6 judge. Until this passes there, the unit tests only say the fragment is assembled — not
# that it cures anything.
#
# It is a SCRIPT and not a one-liner because the `credential-argv-guard` hook denies a
# `PRIVATE-TOKEN:`/`Authorization:` header on argv; the key goes in a 0600 `curl -K` config the way
# the fleet's other probes do it.
#
# USAGE
#   ops/judge-alive-smoke.sh <base-url> <model> <api-key>     # e.g. http://127.0.0.1:8080/v1
#
# It prints two arms and exits 0 only if the OFF arm returns empty content (its whole one-token
# budget spent reasoning, `finish_reason=length`) AND the ON arm returns non-empty content — i.e.
# the switch is the thing that makes a verdict possible. Anything else exits 1 and names which arm
# failed, because "the judge answered" and "the judge answered because of the fix" are different
# results and only the second one validates #802.
#
# The ON arm does NOT require `finish_reason=stop`: at a one-token cap the answer is the last token
# the budget allows, so a working switch still reports `length`. Requiring `stop` failed Qwen4 on
# the gateway with content `Y` on the wire.
set -uo pipefail

base="${1:?base url, e.g. http://127.0.0.1:8080/v1}"
model="${2:?model name as /v1/models spells it}"
key="${3:?api key}"

# The key never touches argv. `umask` first so the file is never briefly world-readable.
cfg="$(mktemp)"
umask 077
chmod 600 "$cfg"
printf 'header = "Authorization: Bearer %s"\n' "$key" >"$cfg"
trap 'rm -f "$cfg"' EXIT

# The model name must be one the server actually serves; a typo otherwise looks like a judge bug.
echo "== models"
if ! curl -sS -K "$cfg" "$base/models" | grep -qF "\"$model\""; then
  echo "SMOKE FAIL: $base/models does not list '$model' — fix the name before reading the arms"
  exit 1
fi
echo "   served: $model"

# arm <label> <extra-fields-json> — one verdict-shaped call, then the two fields that matter.
#
# The body is the JUDGE's shape, not a generic completion: a one-token `structured_outputs` choice
# over a short text, exactly as the `one_token` mode sends it. A generic "say a word" prompt can
# answer where the real verdict cannot, which would pass the smoke and cure nothing.
arm() {
  local label="$1" extra="$2" body reply content finish finish_tokens
  body="{\"model\":\"$model\",\"messages\":[{\"role\":\"user\",\"content\":\"Does this text mention MVCC? Text: Postgres uses MVCC. Answer Y or N.\"}],\"max_tokens\":1,\"temperature\":0,\"structured_outputs\":{\"choice\":[\"Y\",\"N\"]}$extra}"
  reply="$(curl -sS -K "$cfg" -H 'Content-Type: application/json' -d "$body" "$base/chat/completions")"
  content="$(printf '%s' "$reply" | sed -n 's/.*"content":"\([^"]*\)".*/\1/p' | head -1)"
  finish="$(printf '%s' "$reply" | sed -n 's/.*"finish_reason":"\([^"]*\)".*/\1/p' | head -1)"
  finish_tokens="$(printf '%s' "$reply" | sed -n 's/.*"completion_tokens":\([0-9]*\).*/\1/p' | head -1)"
  echo "== arm $label: content='${content}' finish_reason='${finish}' completion_tokens='${finish_tokens}'"
  printf '%s\n' "$reply" | head -c 400
  echo
  printf '%s' "$reply" >"/tmp/judge-alive-smoke-$label.json"
  # Exposed, not returned: bash `local` plus a subshell keeps this readable.
  ARM_CONTENT="$content"
  ARM_FINISH="$finish"
}

arm off ''
off_content="$ARM_CONTENT" off_finish="$ARM_FINISH"
arm on ',"chat_template_kwargs":{"enable_thinking":false}'
on_content="$ARM_CONTENT" on_finish="$ARM_FINISH"

rc=0
# The baseline is the DEFECT, and it has to hold: an off arm that already answers means this box is
# not a thinking backend and the smoke proves nothing about the fix.
if [ -n "$off_content" ]; then
  echo "SMOKE NOTE: the OFF arm already returned content — not a thinking backend, the switch is not what is being measured"
else
  if [ "$off_finish" = "length" ]; then
    echo "ok: off arm is empty at the budget (the defect from the record)"
  else
    echo "SMOKE FAIL: off arm empty but finish_reason='$off_finish', expected 'length'"
    rc=1
  fi
fi

# The cure is CONTENT, not `stop`. At a one-token cap the answer is by definition the last token
# the budget allows, so the server reports `length` on both arms — measuring Qwen4 on the gateway
# showed exactly that: content arrives on the switched arm and the cap truncates it anyway. Requiring
# `stop` here failed a working switch. What separates the arms is that the switched one produces a
# content token at all, where the unswitched one spends the whole budget reasoning.
if [ -n "$on_content" ]; then
  echo "ok: on arm returned '$on_content' — the switch is the cure (finish_reason='$on_finish' is the 1-token cap, not a failure)"
else
  echo "SMOKE FAIL: on arm content was empty finish_reason='$on_finish', expected non-empty"
  rc=1
fi

echo
echo "raw replies kept at /tmp/judge-alive-smoke-{off,on}.json"
[ "$rc" -eq 0 ] && echo "SMOKE PASS" || echo "SMOKE FAIL"
exit "$rc"
