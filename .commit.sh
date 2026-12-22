#!/bin/sh
cd /media/data/fun-noSync/.worktrees/jack/775-sender-close || exit 1
rm -f .capture.py
echo "=== before ==="
git status --porcelain | head
git add crates/jack-peer/src/inbox.rs docs/provenance/peer/775-sender-close.md || exit 1
echo "=== staged ==="
git diff --cached --stat | tail -4
git commit -F .msg.txt >/dev/null 2>&1 || { echo COMMIT_FAILED; exit 1; }
echo "=== after ==="
git log --oneline -1
git status --porcelain | head
