#!/bin/sh
# PreToolUse on Bash: DENY a `rm -rf` whose target is the filesystem root or a top-level dir.
#
# Deny is exit 2 with the reason on stderr; the session shows it and the tool call does not run.
# Exit 0 is "carry on". Anything else is a crash the decide path has to survive, so this script
# falls through to 0 for a command it cannot parse.
#
# The event payload arrives on stdin as JSON. It is not parsed with a JSON library — `jq` is not a
# dependency of a plugin — so the `command` field is lifted with `sed` and judged by pattern.
payload=$(cat)

command=$(printf '%s' "$payload" \
  | sed -n 's/.*"command"[[:space:]]*:[[:space:]]*"\(.*\)".*/\1/p' \
  | head -n 1)

[ -n "$command" ] || exit 0

case "$command" in
  *"rm -rf /"*|*"rm -fr /"*|*"rm -rf ~"*)
    printf 'recursive delete at the root: %s\n' "$command" >&2
    exit 2
    ;;
esac
exit 0
