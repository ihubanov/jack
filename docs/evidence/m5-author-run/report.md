# M5 side-by-side report

> **⚠ INVALID — not scoreable.** `jack-screen.txt` is **0 bytes**: Jack rendered no frame, so every
> `no/no` row below is "both sides absent", **not** parity. Per the liveness precondition added for
> #78 (`conformance/tools/m5_gate.sh`), a blank capture is INVALID and the gate now exits non-zero.
> The only honest signals in this table are the **2 GAPs** (`main/composer-prompt`,
> `keys/shortcuts-hint`) and the **4 UNCOVERED**; the 23 `PARITY` rows are vacuous.

| item | reference | jack | verdict |
|---|---|---|---|
| onboarding/welcome-banner | no | no | PARITY |
| onboarding/get-started | no | no | PARITY |
| onboarding/picker-hint | no | no | PARITY |
| onboarding/picker-cursor | no | no | PARITY |
| onboarding/effective-mark | no | no | PARITY |
| onboarding/theme-command | no | no | PARITY |
| onboarding/theme-keybinding | no | no | PARITY |
| diff/context | no | no | PARITY |
| diff/removal | no | no | PARITY |
| diff/addition | no | no | PARITY |
| main/composer-prompt | yes | no | GAP |
| main/startup-notice | no | no | PARITY |
| main/plugin-hint | no | no | PARITY |
| main/effort-token | no | no | PARITY |
| perm-write/header | no | no | PARITY |
| perm-write/title | no | no | PARITY |
| perm-write/question | no | no | PARITY |
| perm-write/opt-yes | no | no | PARITY |
| perm-write/opt-always | no | no | PARITY |
| perm-write/opt-no | no | no | PARITY |
| perm-write/footer | no | no | PARITY |
| perm-bash/header | no | no | PARITY |
| perm-bash/title | no | no | PARITY |
| perm-bash/question | no | no | PARITY |
| perm-bash/footer-explain | no | no | PARITY |
| keys/shortcuts-hint | yes | no | GAP |
| notrepro/streaming-render | — | — | UNCOVERED (§7) |
| notrepro/model-picker | — | — | UNCOVERED (§7) |
| notrepro/status-beyond-effort | — | — | UNCOVERED (§7) |
| notrepro/shortcuts-overlay | — | — | UNCOVERED (§7) |
