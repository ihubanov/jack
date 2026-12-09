<!--
Keep this short. A reviewer reads the first paragraph, not the form.
-->

## What changed and why

## Relates to

Relates to #

<!--
Use "Relates to #N". Do NOT use a closing keyword — "Closes #N", "Fixes #N", "Resolves #N" — it
closes the issue on merge, and only maintainers close issues.
-->

## Checklist

- [ ] `cargo fmt` run
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` run
- [ ] `cargo test --workspace` run
- [ ] No closing keyword in this description or in any commit message
- [ ] One logical change (and one issue) in this pull request
- [ ] No generated or vendored files edited by hand

<!--
Generated files (anything under a `generated/` directory, and any file whose header says so) and
vendored files are produced by a tool or copied from a pinned source. Change the generator or the
pin, not the artifact. Note in the description which one you changed.

If your change touches a feature-gated path, say which feature you built with. CI runs more than
the default-feature set, and a description that names the feature saves a review round trip.
-->
