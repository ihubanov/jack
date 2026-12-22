#!/bin/sh
cd /media/data/fun-noSync/.worktrees/jack/775-sender-close || exit 1
git push -u origin by-jack/775-sender-close 2>&1 | tail -4
echo "=== PR ==="
gh pr create -R ihubanov/jack-internal \
  --base main --head by-jack/775-sender-close \
  --title "Relates to #775: release the peer sender's EOF at half-close, not after a guessed grace" \
  --label by-jack \
  --body-file pr-body.md 2>&1 | tail -4
