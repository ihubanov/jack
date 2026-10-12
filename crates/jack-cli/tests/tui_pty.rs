//! In-tree pty gate for the interactive TUI (issue #132, and the shell-side symptoms the
//! operator measured on 2026-10-12).
//!
//! The TUI was unusable in a real terminal: typing produced nothing (no echo), the renderer
//! positioned-and-wrote but never erased (so a shorter line left the previous line's tail), and
//! the exit left the tty with `-echo -icanon` (breaking the operator's shell). A pipe takes a
//! different code path, so this drives the **shipped binary** through a real pseudo-terminal
//! (`forkpty`) and asserts on the emitted **bytes** (rendered into a small grid) and on the tty's
//! line settings — never on a screenshot.
//!
//! Gates (each shown failing on the un-fixed binary first):
//!   1. typing N characters echoes them into the composer;
//!   2. the session enters (`ESC[?1049h`) and leaves (`ESC[?1049l`) the alternate screen;
//!   3. the renderer erases — no residue of overwritten lines survives in the grid;
//!   4. `EndTurn` (a `StopReason` Debug value) never appears — a completed turn shows the display
//!      mapping (`end_turn`);
//!   5. the session exits on `Ctrl-C` without an external signal;
//!   6. the tty's `ECHO`/`ICANON` are restored on exit;
//!   7. the assistant's reply is rendered into the transcript after a completed turn.
//!
//! Feature-gated on `tui`. Run with `cargo test -p jack-cli --features tui --test tui_pty`.

#![cfg(feature = "tui")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A long line the shell prints into the primary screen *before* the TUI starts — the operator's
/// situation (their terminal already had content). Gate 3 asserts the TUI leaves no residue of it.
const PREEXISTING: &str = "ZZPREEXISTINGZZ0123456789012345678901234567890123456789";
/// The substring to search for in the grid. The pane's left border overwrites the marker's first
/// column, so the needle starts a couple of characters in — a distinct token, not the full line.
const RESIDUE: &str = "PREEXISTINGZZ0123456789";
/// A distinctive assistant reply so gate 7 can assert the reply text reached the grid.
const REPLY: &str = "ASSISTANT_REPLY_ZZZ";

const COLS: u16 = 120;
const ROWS: u16 = 40;

/// Serve a one-text-delta Messages SSE turn (`reply`, `stop_reason: end_turn`) on every connection
/// until the test process exits. A real TCP round-trip — no external egress.
fn serve_sse(reply: &str) -> String {
    let body = format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":\"{reply}\"}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

/// A minimal ANSI grid: enough to render ratatui's output — absolute cursor positioning (CUP),
/// SGR (ignored), line/display erase, and the alternate-screen switch. It emulates a terminal,
/// so "residue in the rendered grid" is a property of this grid, not of the raw byte offsets.
struct Grid {
    w: usize,
    h: usize,
    cells: Vec<char>,
    row: usize,
    col: usize,
}

impl Grid {
    fn new() -> Self {
        Self {
            w: COLS as usize,
            h: ROWS as usize,
            cells: vec![' '; COLS as usize * ROWS as usize],
            row: 0,
            col: 0,
        }
    }

    fn clear(&mut self) {
        self.cells.iter_mut().for_each(|c| *c = ' ');
        self.row = 0;
        self.col = 0;
    }

    fn put(&mut self, ch: char) {
        if self.row < self.h && self.col < self.w {
            self.cells[self.row * self.w + self.col] = ch;
        }
        self.col += 1;
    }

    fn text(&self) -> String {
        (0..self.h)
            .map(|y| (0..self.w).map(|x| self.cells[y * self.w + x]).collect())
            .collect::<Vec<String>>()
            .join("\n")
    }

    /// The composer row — the one line carrying the `❯` prompt.
    fn composer_row(&self) -> String {
        self.text()
            .lines()
            .find(|l| l.contains('\u{276f}'))
            .unwrap_or("")
            .to_string()
    }

    fn feed(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == 0x1b {
                if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                    let start = i + 2;
                    let mut j = start;
                    while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j >= bytes.len() {
                        return;
                    }
                    let seq = String::from_utf8_lossy(&bytes[start..j]).into_owned();
                    let params: Vec<i64> = seq
                        .split(';')
                        .map(|p| p.trim_start_matches('?').parse().unwrap_or(0))
                        .collect();
                    let private = seq.starts_with('?');
                    match bytes[j] {
                        b'H' | b'f' => {
                            self.row = (params.first().copied().unwrap_or(1).max(1) - 1) as usize;
                            self.col = (params.get(1).copied().unwrap_or(1).max(1) - 1) as usize;
                        }
                        b'K' => {
                            let m = params.first().copied().unwrap_or(0);
                            if self.row < self.h {
                                let from = if m == 2 { 0 } else { self.col };
                                for x in from..self.w {
                                    self.cells[self.row * self.w + x] = ' ';
                                }
                            }
                        }
                        b'J' if params.first().copied().unwrap_or(0) == 2 => self.clear(),
                        // Enter the alternate screen: a fresh surface. On leave we keep the content
                        // (the test reads the TUI's final grid, not the shell's restored one).
                        b'h' if private && params.contains(&1049) => self.clear(),
                        _ => {}
                    }
                    i = j + 1;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                    let mut j = i + 2;
                    while j < bytes.len()
                        && bytes[j] != 0x07
                        && !(bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\')
                    {
                        j += 1;
                    }
                    i = if j < bytes.len() && bytes[j] == 0x1b {
                        j + 2
                    } else {
                        j + 1
                    };
                } else {
                    i += 2;
                }
            } else if b == b'\n' {
                self.row += 1;
                self.col = 0;
                i += 1;
            } else if b == b'\r' {
                self.col = 0;
                i += 1;
            } else if (0x20..0x7f).contains(&b) {
                self.put(b as char);
                i += 1;
            } else if b >= 0x80 {
                let len = if b >= 0xf0 {
                    4
                } else if b >= 0xe0 {
                    3
                } else {
                    2
                };
                if let Ok(s) = std::str::from_utf8(&bytes[i..(i + len).min(bytes.len())]) {
                    if let Some(ch) = s.chars().next() {
                        self.put(ch);
                    }
                }
                i += len;
            } else {
                i += 1;
            }
        }
    }
}

/// A running session under a pty: the master fd plus the accumulating byte stream and grid.
struct Session {
    master: c_int,
    pid: libc::pid_t,
    raw: Arc<Mutex<Vec<u8>>>,
    grid: Arc<Mutex<Grid>>,
    /// The tty's line settings captured the instant the pty was created (before jack enabled raw
    /// mode) — the pre-launch `(iflag, lflag)` a restore must return to.
    pre: Option<(libc::tcflag_t, libc::tcflag_t)>,
}

/// `(iflag, lflag)` of a tty fd.
fn tty_flags(fd: c_int) -> Option<(libc::tcflag_t, libc::tcflag_t)> {
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut tio) } == 0 {
        Some((tio.c_iflag, tio.c_lflag))
    } else {
        None
    }
}

impl Session {
    /// Fork the shipped `jack` (interactive: no prompt) under a pty, after a shell prints a long
    /// line into the primary screen (the operator's pre-existing terminal content).
    fn start(base_url: &str, home: &std::path::Path) -> Self {
        let mut master: c_int = 0;
        let mut ws = libc::winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pid = unsafe {
            libc::forkpty(
                &mut master,
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut ws as *mut libc::winsize,
            )
        };
        assert!(pid >= 0, "forkpty failed");

        // Capture the pty's line settings NOW, before the child reaches `enable_raw_mode` — this is
        // the pre-launch state the exit restore must return to.
        let pre = tty_flags(master);

        if pid == 0 {
            std::env::set_var("TERM", "xterm-256color");
            std::env::set_var("ANTHROPIC_BASE_URL", base_url);
            std::env::set_var("ANTHROPIC_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4");
            std::env::set_var("ANTHROPIC_AUTH_TOKEN", "placeholder");
            std::env::set_var("JACK_CONFIG_DIR", home);
            std::env::set_var("CLAUDE_CONFIG_DIR", home);
            std::env::set_var("HOME", home);
            let script = format!(
                "i=0; while [ $i -lt 30 ]; do printf '%s\\n' '{}'; i=$((i+1)); done; \
                 exec '{}' --dangerously-skip-permissions",
                PREEXISTING,
                env!("CARGO_BIN_EXE_jack")
            );
            let sh = std::ffi::CString::new("/bin/sh").unwrap();
            let arg1 = std::ffi::CString::new("-c").unwrap();
            let arg2 = std::ffi::CString::new(script).unwrap();
            unsafe {
                libc::execl(
                    sh.as_ptr(),
                    sh.as_ptr(),
                    arg1.as_ptr(),
                    arg2.as_ptr(),
                    std::ptr::null::<c_char>(),
                );
                libc::_exit(127);
            }
        }

        let raw = Arc::new(Mutex::new(Vec::<u8>::new()));
        let grid = Arc::new(Mutex::new(Grid::new()));
        {
            let raw = Arc::clone(&raw);
            let grid = Arc::clone(&grid);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    let n =
                        unsafe { libc::read(master, buf.as_mut_ptr() as *mut c_void, buf.len()) };
                    if n <= 0 {
                        break;
                    }
                    let chunk = &buf[..n as usize];
                    raw.lock().unwrap().extend_from_slice(chunk);
                    grid.lock().unwrap().feed(chunk);
                }
            });
        }
        Session {
            master,
            pid,
            raw,
            grid,
            pre,
        }
    }

    fn send(&self, bytes: &[u8]) {
        unsafe {
            libc::write(self.master, bytes.as_ptr() as *const c_void, bytes.len());
        }
    }

    fn raw_bytes(&self) -> Vec<u8> {
        self.raw.lock().unwrap().clone()
    }

    fn grid_text(&self) -> String {
        self.grid.lock().unwrap().text()
    }

    fn composer_row(&self) -> String {
        self.grid.lock().unwrap().composer_row()
    }

    /// A grid row whose content is exactly `REPLY` (inside the transcript pane's borders, with no
    /// residue of an overwritten line) — the assistant's reply rendered *readably*.
    fn has_clean_reply(&self) -> bool {
        self.grid_text()
            .lines()
            .any(|l| l.trim_matches(|c| c == '\u{2502}' || c == ' ') == REPLY)
    }

    /// The pty's line settings `(iflag, lflag)` — what the slave (jack) left them as.
    fn line_flags(&self) -> Option<(libc::tcflag_t, libc::tcflag_t)> {
        tty_flags(self.master)
    }

    /// Whether the child has exited, waiting up to `secs`. Reaps the child on success.
    fn wait_exit(&self, secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let mut status = 0;
            let r = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if r == self.pid {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for<F: Fn(&Self) -> bool>(&self, secs: u64, pred: F) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if pred(self) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        pred(self)
    }

    /// Confirm the key reader is in raw mode by typing a byte and awaiting the echo. Without raw
    /// mode the pty's line discipline would turn `Ctrl-C` (0x03) into SIGINT, not a key event.
    fn expect_raw_mode(&self) {
        self.send(b"x");
        assert!(
            self.wait_for(5, |s| s.composer_row().contains('x')),
            "raw mode was not active (no echo); composer row = {:?}",
            self.composer_row()
        );
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.pid, libc::SIGKILL);
            libc::close(self.master);
        }
    }
}

fn temp_home() -> std::path::PathBuf {
    let home = std::env::temp_dir().join(format!("jack-tui-pty-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("scratch home");
    home
}

/// Serialize the sessions: `forkpty` from a concurrently-forking test harness is fragile, so one
/// pty runs at a time (poisoning tolerated — a failed gate must not block the others).
fn pty_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Boot the shipped TUI under a pty with a mock gateway that replies `reply`, and wait until the
/// composer is up. Each gate runs its own session so a failure in one cannot mask another.
fn boot_reply(reply: &str) -> Session {
    let base_url = serve_sse(reply);
    let sess = Session::start(&base_url, &temp_home());
    assert!(
        sess.wait_for(10, |s| s.grid_text().contains("? for shortcuts")),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess
}

fn boot() -> Session {
    boot_reply("ok")
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// GATE 1 — typing N characters echoes them into the composer.
#[test]
fn gate1_typing_echoes_into_the_composer() {
    let _serial = pty_lock();
    let sess = boot();
    for ch in "hello world".bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        sess.wait_for(4, |s| s.composer_row().contains("hello world")),
        "typed characters were not echoed; composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 2 — the session enters the alternate screen at start and leaves it at exit.
#[test]
fn gate2_enters_and_leaves_the_alternate_screen() {
    let _serial = pty_lock();
    let sess = boot();
    assert!(
        contains(&sess.raw_bytes(), b"\x1b[?1049h"),
        "no alternate-screen enter (ESC[?1049h) in the emitted bytes"
    );
    sess.expect_raw_mode();
    sess.send(&[0x03]); // Ctrl-C → Quit → the Screen guard restores the terminal
    assert!(
        sess.wait_for(6, |_s| contains(&sess.raw_bytes(), b"\x1b[?1049l")),
        "no alternate-screen leave (ESC[?1049l) on exit"
    );
}

/// GATE 3 — erasing: a long line replaced by a short one leaves no residue in the grid.
#[test]
fn gate3_erases_before_writing() {
    let _serial = pty_lock();
    let sess = boot();
    // The shell's long pre-existing line must not survive under the TUI's frame: the renderer
    // must erase the screen it takes over, not draw over whatever was already there.
    assert!(
        !sess.grid_text().contains(RESIDUE),
        "the renderer left the pre-existing shell line in the grid:\n{}",
        sess.grid_text()
    );
    // And a long composer line shrunk by Backspace must leave no tail of the long line.
    for ch in "hello world".bytes() {
        sess.send(&[ch]);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        sess.wait_for(4, |s| s.composer_row().contains("hello world")),
        "precondition (echo) failed; composer row = {:?}",
        sess.composer_row()
    );
    for _ in 0.."hello world".len() {
        sess.send(&[0x7f]); // Backspace
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(
        sess.wait_for(4, |s| {
            let r = s.composer_row();
            r.trim_end() == "\u{276f}" && !r.contains("hello") && !r.contains("world")
        }),
        "the short line left residue of the long one; composer row = {:?}",
        sess.composer_row()
    );
}

/// GATE 4 — `EndTurn` (a `StopReason` Debug value) never appears; a completed turn renders the
/// display mapping (`end_turn`) instead.
#[test]
fn gate4_stop_reason_uses_the_display_mapping() {
    let _serial = pty_lock();
    let sess = boot();
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
                      // Wait for a completed turn: fixed binary → `end_turn`; bug → `EndTurn`.
    assert!(
        sess.wait_for(25, |s| {
            let g = s.grid_text();
            g.contains("end_turn") || g.contains("EndTurn")
        }),
        "the turn never completed:\n{}",
        sess.grid_text()
    );
    assert!(
        sess.grid_text().contains("end_turn"),
        "a completed turn did not render the stop-reason display mapping"
    );
    assert!(
        !contains(&sess.raw_bytes(), b"EndTurn"),
        "the StopReason Debug form `EndTurn` leaked into the emitted bytes; grid:\n{}",
        sess.grid_text()
    );
}

/// GATE 5 — the session exits on `Ctrl-C` without an external signal.
#[test]
fn gate5_exits_on_ctrl_c() {
    let _serial = pty_lock();
    let sess = boot();
    // Let the key reader settle (so raw mode is engaged and Ctrl-C is a *key*, not SIGINT) — this
    // gate measures the exit property itself, not the echo.
    std::thread::sleep(Duration::from_millis(1200));
    sess.send(&[0x03]); // Ctrl-C
    assert!(
        sess.wait_exit(6),
        "the session did not exit on Ctrl-C without an external signal"
    );
}

/// GATE 6 — the tty's `ECHO`/`ICANON` are restored when jack dies by an **external signal**
/// (the operator's shell was left `-echo -icanon`; a typed `Ctrl-C` takes the clean path and never
/// reaches this branch, so the signal must be delivered with `kill`, not typed).
#[test]
fn gate6_restores_the_tty_line_settings_on_signal() {
    let _serial = pty_lock();
    for sig in [libc::SIGINT, libc::SIGTERM] {
        let sess = boot();
        // Let raw mode engage, so we are testing the restore and not a no-op.
        std::thread::sleep(Duration::from_millis(1200));
        let (_, before) = sess.line_flags().expect("tcgetattr on the pty");
        assert!(
            before & libc::ICANON == 0 && before & libc::ECHO == 0,
            "precondition: raw mode should be ON at this point (lflag={before:#x})"
        );
        unsafe {
            libc::kill(sess.pid, sig);
        }
        assert!(
            sess.wait_exit(6),
            "the session did not exit on signal {sig}"
        );
        let (_, after) = sess.line_flags().expect("tcgetattr on the pty");
        let (_, pre) = sess.pre.expect("pre-launch termios");
        assert_eq!(
            after & (libc::ECHO | libc::ICANON),
            pre & (libc::ECHO | libc::ICANON),
            "ECHO/ICANON must match pre-launch after signal {sig}: after lflag={after:#x}, \
             pre-launch lflag={pre:#x} — the shell is left unusable"
        );
    }
}

/// GATE 7 — the assistant's reply is rendered into the transcript after a completed turn (the
/// operator saw the reply never appear: the transcript filled with repeated footer copies).
#[test]
fn gate7_assistant_reply_is_rendered() {
    let _serial = pty_lock();
    let sess = boot_reply(REPLY);
    sess.send(b"hi");
    std::thread::sleep(Duration::from_millis(80));
    sess.send(b"\r"); // submit
                      // "Never rendered" in the operator's terminal meant UNREADABLE: the reply was drawn but glued
                      // to the residue of the line it overwrote. Assert a *clean* reply row — the reply present with
                      // nothing else on that row.
    assert!(
        sess.wait_for(25, |s| s.has_clean_reply()),
        "the assistant's reply did not render cleanly (residue on its row?); grid:\n{}",
        sess.grid_text()
    );
}
