#!/bin/sh
# SessionStart: print one line of context so the operator can see the plugin is live.
#
# stdout of a SessionStart hook is added to the session's context, so keep it to a sentence. The
# payload is read and discarded — this hook does not branch on it, and a hook that ignores stdin
# let `cat` block is the classic way a SessionStart hook hangs a session.
cat >/dev/null
printf 'full-blown example plugin is active in this tree.\n'
exit 0
