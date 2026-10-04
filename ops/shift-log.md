- 06:23Z BLOCKER FOUND + FIXED: all 5 sessions shared ONE working tree and branch
  (repo was sitting on jack-tui/ui-trait because one `git checkout -b` switches it for everyone).
  The plan mandates worktree isolation (section 11) and I had not set it up. Created
  /media/data/fun-noSync/tools/jack-wt/{jack-spec,jack-core,jack-tools,jack-tui} on branches
  wt/<role>; launcher now cds into the session's worktree. jack-architect stays in the main
  tree (board work, not code). jack-tui's 3 in-flight files preserved and restored.
