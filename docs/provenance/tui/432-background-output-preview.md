# #432: the `^B` background list shows a live output preview

## Observation (live binary, 0.2.3963-era build)

Reproduced on a real running TUI binary on `jetson-agx-orin` (`~/Documents/tmp/src-351-tui-tgt/debug/jack`),
driven through `screen` against a local mock gateway. The lead was asked to start a background shell
(`while true; do i=$((i+1)); echo "PROOF432 tick $i"; sleep 2; done`), the session was left to settle,
then `^B` (`0x02`) was sent and the frame captured with `screen -X hardcopy`.

The job's own output file at capture time was:

    /home/sniffski/Documents/tmp/proof432/home/jobs/f514f57a-2e0b-48b9-be09-17df501e7727/shell-1.log

and it held `PROOF432 tick 1` through `PROOF432 tick 929` (one line every 2 s) — the job was printing.

The captured `^B` frame (`hard1-ctrlB.txt`) was:

    background tasks · 1 · ↑/↓ to select · ^X to stop · ^B to close
    o · proof432 ticker · bash · running · 8s
    (about twenty empty box rows — no output, no command, no enter hint)

Pressing `Enter` on the same row opened the tail view (`hard2-enter.txt`):

    shell 1/1 · proof432 ticker · tail · shift+↑/shift+↓ cycle · esc main

    PROOF432 tick 1
    PROOF432 tick 2
    ...
    PROOF432 tick 6

So the bytes were on disk the whole time; the `^B` list simply never read the row's `output_path`,
and its header never said `Enter` opens the output.

## Fix

- The `^B` panel now renders a live preview under the row list: the selected row's command (its
  `activity` line, which carries the command for monitors/watches and the latest step for a child)
  and its newest output lines, read at draw time from the same `output_path` the `Enter` tail view
  reads (bounded read from the end of the file, [TAIL_BYTES], lossy UTF-8, cut to fit the box).
  A missing or empty file shows `(no output yet)`.
- The panel header now advertises `enter: view output` (sourced from the live keymap's submit
  binding, so a rebind is named under its real key, T-50).
- A watch/monitor-typed row that is quiet prints its last verdict line in the preview — the watch
  row's `activity` is `Watch::status_line()` ("no look yet", "no new output for Ns — ...", the last
  verdict), so a print-on-change watch shows when it last ran and what it last concluded rather
  than looking dead.

## Verification

- Unit tests in `crates/jack-tui/src/tui.rs` cover the preview (selected row's last lines, command
  line, `(no output yet)` for missing/empty files, bounded to the box), the `enter: view output`
  hint (bound and rebound), and the watch-row last-verdict line.
- Re-ran the live proof after the fix on `jetson-agx-orin`: the `^B` frame now shows the selected
  job's command and its newest `PROOF432 tick` lines, matching the job's output file, and the header
  carries `enter: view output`.
