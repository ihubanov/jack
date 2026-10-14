# Provenance — tui — #189 a tool result renders whole, not just its first line

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | A tool result is rendered **in full** — every line, newlines preserved — and the `Read` line-number gutter (`     1\t…`) is stripped so the visible text is the file's content, not its numbers. The old renderer collapsed every result to `content.lines().next()` (one bare `[tool result] …` line), so a `Read` of a multi-line file showed only its first line, gutter included — the operator's report (`[tool result] 1 from calc import add, subtract, multiply…`). Graded by `crates/jack-tui/src/tui.rs::tests::a_tool_result_renders_every_line_and_strips_the_read_gutter`. **Non-coverage:** this fixes the *tool-result* half of #189 only; **markdown rendering** of assistant text (pipe tables → aligned columns, list/emphasis) is the remaining half and is not addressed here | Parity observed from an **execution** of the reference — the operator's side-by-side run (same prompts, same project, same minute) showed the reference rendering tool output whole and its two markdown tables as aligned bordered columns, where Jack printed a bare truncated first line and raw `|`/astersks. Jack's own renderer wiring (the reference's markdown renderer was not read) | `docs/spec/tui/interactive.md` (#72) | — |

## The collapsed newlines

The `multiplyThe` / `…(generated pytest state).That's` welds the operator saw are the SAME fault as
#186's missing `\n\n`: text that reaches the screen through a path that drops `\n`. #186 fixed it for
**assistant** text (`push_text` splits on `\n`); this change fixes it for **tool results**, which
never went through `push_text` at all — `summarize()` took `.lines().next()`, discarding every line
after the first. The operator's hypothesis that the two are one bug is **partially** confirmed: the
mechanism (a `\n` dropped before rendering) is shared, but they are two distinct code paths, so both
had to be changed.
