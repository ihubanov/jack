# Provenance — dynmem — install-time judge wiring and the bundle session smoke (#272)

**Ported from the operator's own install + judge code; there is no reference observation to pin.**
The Hunch judge is operator-authored (see `224-judge-mode.md`), and the install layout is Jack's
own bundle contract (#269), so nothing here needs a reference-CLI fixture. What #272 adds is the
**seam between three shipped pieces** — the installed binary, the bundled judge child, and the
bundled SAGE node — plus the smoke that can go red when that seam is broken.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **The install writes the managed judge config.** `install.sh` creates `<prefix>/etc/jack/judge-managed.json` as `{}` when absent, beside the already-installed `bin/jack-hunch` shim. It never invents a model or a ref (behaviour is filled at spawn, #224) and **never replaces an existing file** — an existing managed config is the user's. | The #272 wiring gap (a shipped child that no managed config names), graded by `ops/bundle-session-smoke.sh` arm 6 on a real bundle; unit rows below cover the resolution, not the write. | — (operator-authored install) | — (CI smoke arm) |
| 2026-10-22 | **Provision paths default exe-relative, and only when the files exist.** `JudgeProvision::from_env` reads `JACK_JUDGE_*` first, then fills what the environment did not name with `<exe_dir>/jack-hunch` and `<exe_dir>/../etc/jack/judge-managed.json`. A default is adopted only when `is_file()`, so a tree with no bundled judge keeps the HTTP default instead of naming a phantom child; an explicit path always wins. | #272's "the install must wire itself" + the fail-open floor (#224); graded by `judge_child::tests::exe_relative_defaults_are_adopted_only_when_the_files_exist` and `judge_child::tests::an_explicit_path_wins_and_a_named_but_absent_path_is_not_available`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-22 | **`is_available` means present ON DISK, not named.** A half-provisioned or dangling pair is absent, so the library transport stays fail-open rather than dying inside a spawn on a path that was named but never installed. | The #224 half-pair rule, tightened at #272; graded by `judge_child::tests::an_explicit_path_wins_and_a_named_but_absent_path_is_not_available`. | — | — (unit fixtures) |
| 2026-10-22 | **The effective mode: explicit wins, else an installed child selects `Library`.** `JudgeConfig::mode_explicit` (true only when `JACK_JUDGE_MODE`/`HUNCH_MODE` was set) wins; otherwise an available provision selects `Library` and its absence leaves the fail-safe `Http`. Without the second rule an install that ships both files would only use them if the user exported a knob — the product's own wiring would be inert. | #272 defect statement; graded by `thread_judge::tests::an_installed_child_selects_library_unless_the_mode_was_named`. | — | — (unit fixtures) |
| 2026-10-22 | **The bundle session smoke emits machine tokens, and its sixth arm (the install's own judge wiring) is RED BY DESIGN.** Every verdict is one line `SMOKE …` (`PASS`, `ARM <n> PASS\|FAIL\|REFUSED`, `PREFLIGHT REFUSED`), appended to `$SMOKE_TOKEN_LOG` FIRST and to stderr second, so a SIGKILL job timeout keeps the oracle. The installed-judge arm asserts that the `install.sh`-installed product reaches its own judge child; it is expected red until this commit's install wiring ships. | #270/#272 acceptance sentence ("jack runs a real session with SAGE + Hunch judge"); the token contract is consumed by the `bundle-session-smoke` CI job (architect-owned block) and graded by that job's last-`^SMOKE` classification. | — | — (CI arm) |

**Observed vs unobserved (#272).** *Observed*: the resolution rules and `is_available` on real
temporary files (unit), and the install-time defaults on a real bundle (CI arm 6). *Unobserved*: the
seam as a **green** — arm 6 is red by design on the pre-fix bundle, so the first genuine green is
the CI row after the fix lands; and a spawn against a **real** provisioned `hunch.pyz` under the
installed prefix was not driven outside CI.
