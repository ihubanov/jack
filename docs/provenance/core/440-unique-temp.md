# Provenance — core — #440 a unique temp name beside the target, never a fixed `jack.new`/`current.new`

**Provenance class: `own design` (no reference source).** The observation is the #440 low finding from
the #439/#441 updater-containment audit: `link_launcher` and `point_current` in
`crates/jack-cli/src/update.rs` used the fixed temp names `jack.new` and `current.new` in the shared
`<prefix>/bin` and under `<prefix>/opt/jack`, and unconditionally `fs::remove_file`d them before
creating the symlink. No reference source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-16 | **The observed fault: an existing `jack.new` / `current.new` in the target directory is deleted.** Before this fix `link_launcher` built `.../bin/jack.new`, called `let _ = fs::remove_file(&tmp);`, then `symlink` + `rename`; `point_current` likewise built `<root>/current.new` and removed it first. Any unrelated file already holding that name in the shared bin or the install root was destroyed before being replaced. | Pre-fix `link_launcher` and `point_current` in `crates/jack-cli/src/update.rs` (fixed `jack.new` / `current.new` with `let _ = fs::remove_file(&tmp)` ahead of `symlink`) | — (audit finding) | — |
| 2026-12-16 | **The fix: a unique temp name claimed with `create_new` (`O_EXCL`), and only the path this call created is ever removed.** `create_unique_symlink(parent, stem, target)` claims `.{stem}.tmp.{pid}.{seq}` with `OpenOptions::new().write(true).create_new(true).open(&candidate)`, retrying up to 64 sequence numbers on `AlreadyExists`; it then removes only that freshly claimed placeholder and creates the symlink at the same path, returning it. On `rename` failure the caller removes only the returned unique path. A pre-existing `jack.new` or `current.new` is never a candidate name and is left byte-identical. Both `link_launcher` and `point_current` now use this helper. | `create_unique_symlink`, `link_launcher`, `point_current` in `crates/jack-cli/src/update.rs` | — (unit gate; no reference fixture is owed) | `crates/jack-cli/src/update.rs` (`a_preexisting_jack_new_and_current_new_survive_the_launcher_and_flip`, `no_fixed_temp_name_is_left_behind_after_a_successful_link`) |
| 2026-12-16 | **The regression gate.** `a_preexisting_jack_new_and_current_new_survive_the_launcher_and_flip` seeds `<prefix>/bin/jack.new` and `<prefix>/opt/jack/current.new` with operator bytes, then runs `point_current` and `link_launcher`, and asserts both files still hold their original bytes while the launcher is the symlink to `../opt/jack/current/bin/jack`. `no_fixed_temp_name_is_left_behind_after_a_successful_link` asserts no `.tmp.` litter remains beside either target after a successful link and flip. | `crates/jack-cli/src/update.rs` unit tests | — (the tests are the observation) | `crates/jack-cli/src/update.rs` |

**Scope, stated as a limit.** This pins that the updater's symlink publish step never deletes or
overwrites a file at a name it did not create, in the shared `<prefix>/bin` or under
`<prefix>/opt/jack`. It does not change the flip's locking or the `current` atomicity guarantee:
`current` and `bin/jack` still swap by one `rename` over the target.
