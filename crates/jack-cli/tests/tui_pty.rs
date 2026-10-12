//! In-tree pty gate for the interactive TUI (issue #132).
//!
//! The TUI is unusable in a real terminal: typing produces nothing (no echo) and the renderer
//! positions-and-writes but never erases, so a shorter line leaves the previous line's tail
//! behind — the character-interleaving in the operator's screenshot. A pipe takes a different
//! code path, so this drives the **shipped binary** through a real pseudo-terminal (`forkpty`)
//! and asserts on the emitted **bytes** (rendered into a small grid), not on a screenshot.
//!
//! Four gates, each asserted on the byte stream / rendered grid:
//!   1. typing N characters echoes them into the composer;
//!   2. the session emits `ESC[?1049h` at start and `ESC[?1049l` at exit (alternate screen);
//!   3. no residue survives from a long line that the TUI then overwrites (it must erase);
//!   4. `EndTurn` (a `StopReason` Debug value) never appears in the emitted bytes.
//!
//! Feature-gated on `tui` (no interactive path otherwise). Run with
//! `cargo test -p jack-cli --features tui --test tui_pty`.

#![cfg(feature = "tui")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A captured SSE text turn (`ASSISTANT` says `ok`, `stop_reason: end_turn`), replayed by the
/// mock gateway so a completed turn fires `TurnFinished` — which is what exercises gate 4.
const TEXT_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-text-turn.sse");

/// A long line the shell prints into the primary screen *before* the TUI starts — the operator's
/// situation (their terminal already had content). Gate 3 asserts the TUI leaves no residue of it.
const PREEXISTING: &str = "ZZPREEXISTINGZZ0123456789012345678901234567890123456789";
/// The substring to search for in the grid. The pane's left border overwrites the marker's first
/// column, so the needle starts a couple of characters in — a distinct token, not the full line.
const RESIDUE: &str = "PREEXISTINGZZ0123456789";

const COLS: u16 = 120;
const ROWS: u16 = 40;

/// Serve the captured SSE turn on every connection until the test process exits.
fn serve_text_turns() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                TEXT_TURN.len(),
                TEXT_TURN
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
                        // Enter the alternate screen: a fresh surface, exactly what the operator's
                        // shell-content-free alt buffer is. On leave we keep the content (the test
                        // reads the TUI's final grid, not the shell's restored one).
                        b'h' if private && params.contains(&1049) => self.clear(),
                        _ => {}
                    }
                    i = j + 1;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b']' {
                    // OSC: skip to BEL or ST.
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

        if pid == 0 {
            // Child: the slave is already our controlling terminal (stdin/stdout/stderr). Print a
            // long line (pre-existing screen content), then exec jack in place.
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

/// Serialize the four sessions: `forkpty` from a concurrently-forking test harness is fragile, so
/// one pty runs at a time (poisoning tolerated — a failed gate must not block the others).
fn pty_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Boot the shipped TUI under a pty (mock gateway + scratch home) and wait until the composer is
/// up. Each gate runs its own session so a failure in one cannot mask another.
fn boot() -> Session {
    let base_url = serve_text_turns();
    let sess = Session::start(&base_url, &temp_home());
    assert!(
        sess.wait_for(10, |s| s.grid_text().contains("? for shortcuts")),
        "the composer never appeared:\n{}",
        sess.grid_text()
    );
    sess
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
    // Confirm the key reader is in raw mode before Ctrl-C: otherwise the pty's line discipline
    // turns 0x03 into SIGINT (terminating the child without running its restore guard). A echoed
    // keystroke proves raw mode is live.
    sess.send(b"x");
    assert!(
        sess.wait_for(4, |s| s.composer_row().contains('x')),
        "raw mode was not active (no echo); composer row = {:?}",
        sess.composer_row()
    );
    sess.send(&[0x03]); // Ctrl-C → Quit → the Screen guard restores the terminal
    assert!(
        sess.wait_for(6, |s| contains(&s.raw_bytes(), b"\x1b[?1049l")),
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
                      // Wait for a completed turn: on the fixed binary the status row reads `end_turn`; on the bug
                      // it reads `EndTurn`. Wait for either, so the assertion below is about the mapping, not timing.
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

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}
