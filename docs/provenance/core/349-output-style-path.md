# Provenance — core — #349 an output-style name cannot leave `output-styles/`

**Provenance class: `observed` (of Jack's own binary).** Every cite below is written
`path:line @ 07db9547` and resolves at that rev — the fix commit on this MR's branch, rebased onto
`main` at `4e903b89`. **Jack's own design; no reference source was read.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **The configured output-style name is a single plain path component, or the style is not active.** `output_style()` read `config_home.join("output-styles").join(format!("{name}.md"))` with the name taken verbatim from `JACK_OUTPUT_STYLE` / the `output_style` setting, so `../x` read any readable `.md` into the system-prompt body. The function now refuses any name whose `Path::components()` is not exactly one `Normal` component — separator, `.`, `..`, and an absolute root all fail — and returns `("", "")`, the same shape as `default`: no body is read and no style is reported. `output_style` `crates/jack-cli/src/session_facts.rs:98–120 @ 07db9547`; the guard at `:109–114`; `is_plain_style_name` `:122–127` | `a_style_name_that_escapes_output_styles_is_refused` (`crates/jack-cli/src/session_facts.rs:337–378 @ 07db9547`): two arms in one test — the plain name `Plain` beside the planted `secret.md` still loads `"plain body"` (positive control, so the refusal arm cannot pass vacuously), then five escape shapes (`../secret`, `../../secret`, `/etc/passwd`, `.`, `sub/Plain`) each leave `facts.output_style` empty. **Measured in CI only:** the test's green row is the `test`/`msrv-floor` row of this MR's pipeline — there is no local build | none — the refusal is Jack's own input validation; there is no reference capture to cite |

**Scope, stated as a limit.** The guard covers the **path join**, not style-name *existence* or
`/output-style` selection, and it does not resolve symlinks inside `output-styles/` — a symlink
planted by the user inside that directory is still followed by `read_to_string`. Declining an
unselectable name also means a mistyped name now renders as "no style active" rather than "style
active with no body"; both surfaces were already distinct from a loaded style, and this fragment
claims nothing about which one the statusline shows (`docs/spec/tui/statusline.md:33` reports
`{ name: string }` from the same fact).
