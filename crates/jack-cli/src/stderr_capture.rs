//! fd-2 capture while the TUI owns the terminal (#791, layer 2).
//!
//! #791 layer 1 routed the reasoning module's directive lines through
//! [`jack_core::diag`], so those specific lines are fixed. This is the belt to that braces: while
//! the renderer owns the terminal, **any** `eprintln!` — from a crate that never heard of this
//! issue, from a dependency, from a `dbg!` left in a hot path — lands on a pipe instead of the
//! tty, and the pipe's reader turns each line into a session notice.
//!
//! ## Why fd 2 and not the call sites
//!
//! stderr is a process-wide fd. A layer below the renderer cannot know whether a screen is being
//! drawn; it opens `eprintln!` because that is what its headless path needs, and it is right about
//! that. Redirecting the fd is the only place the question can be answered for *all* of them at
//! once, and it is why layer 1 has a bounded scope: routing each site by hand fixes today's list
//! and nothing about tomorrow's.
//!
//! ## Why it corrupts the screen at all
//!
//! The renderer draws into the alternate screen from its own buffer. Bytes written to the tty
//! directly are outside that buffer, so ratatui never repaints the cells they covered (it only
//! sends rows whose buffer value changed) and the text survives until Ctrl+L. The operator's own
//! words in #791 are the symptom: "output breaks from time to time... I need Ctrl+L to redraw."
//!
//! ## Shape and lifetimes
//!
//! Installed immediately after the renderer attaches — the same instant, and for the same reason,
//! as the `notice_sink` (#746) — and restored on every exit path: `Drop`, the panic hook, and the
//! signal handler. So `restore` is written with **async-signal-safe** calls only (`dup2`/`close`,
//! both on POSIX's list), and the fds it needs live in atomics because a signal handler cannot lock
//! or allocate. That is the same split [`crate::interactive`] already makes for the termios restore.
//!
//! At-most-once via a sentinel of `-1`, so a panic hook followed by the `Drop` of the unwinding
//! frame cannot redirect fd 2 back onto a closed number.
//!
//! ## Deliberately not a general-purpose tee
//!
//! Restoring fd 2 while the pipe still has a writer leaves the reader blocked; restoring while
//! writers remain would silently swallow their next line. Both are handled by closing the write end
//! the moment it is duplicated onto fd 2, so the reader sees EOF as soon as fd 2 stops being the
//! pipe. Nothing is bounded in time: a line written after the restore goes to the tty, which is the
//! correct surface again by then.
//!
//! Windows has no `dup2`, so [`install`] answers `false` there and [`restore`] is a no-op: the
//! layer-1 routing already covers the reasoning lines on that platform.

use jack_tui::Backend;
use std::sync::Arc;

/// The fd 2 that was in place before the capture, or `-1` when no capture is installed.
///
/// An atomic rather than a field because [`restore`] runs from a signal handler and the panic hook,
/// neither of which can reach a value owned by the `run_interactive` frame.
#[cfg(unix)]
static SAVED_STDERR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The pipe's read end, also closed by [`restore`]. Atomic for the same reason as
/// [`SAVED_STDERR`].
#[cfg(unix)]
static READ_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Cap on one buffered line, so a writer that never emits a newline cannot grow the accumulator
/// without bound. A longer line is flushed in pieces, which keeps the text rather than dropping it.
#[cfg(unix)]
const MAX_LINE: usize = 8 * 1024;

/// Point fd 2 at a pipe and turn each line read from it into a notice through `ui`.
///
/// Answers whether the capture is now installed. Callers use that to decide nothing — the TUI is
/// already usable without it — but a `false` here is worth knowing when a screen corrupts and the
/// question is whether the belt was even on.
#[cfg(unix)]
pub(crate) fn install<B: Backend + Send + 'static>(ui: Arc<jack_tui::TuiUi<B>>) -> bool {
    use std::sync::atomic::Ordering;
    if SAVED_STDERR.load(Ordering::SeqCst) != -1 {
        return false;
    }
    // Save the real stderr first: everything below can fail, and a failure must leave fd 2 alone.
    let saved = unsafe { libc::dup(libc::STDERR_FILENO) };
    if saved < 0 {
        return false;
    }
    // #363: the saved duplicate is a tty fd, and `dup` does not set close-on-exec. Left as-is,
    // every child this session spawns (MCP servers, hooks, hunch, Bash tools) inherits it as a
    // live handle on the controlling terminal — the reported "every child inherits Jack's tty as
    // fd 13". Mark it close-on-exec so no child holds a tty fd through it.
    if unsafe { libc::fcntl(saved, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        unsafe { libc::close(saved) };
        return false;
    }
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        unsafe { libc::close(saved) };
        return false;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // #363: the pipe ends are Jack's own as well (`pipe` sets no close-on-exec). `dup2` below drops
    // the flag on fd 2 — the one descriptor a child must keep — so marking both originals here
    // stops one more leaked descriptor per child without changing what the child inherits.
    unsafe {
        libc::fcntl(read_fd, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(write_fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }
    // fd 2 now IS the write end. The original write end is closed at once so the pipe has exactly
    // one writer for its whole life — see the module note on EOF.
    if unsafe { libc::dup2(write_fd, libc::STDERR_FILENO) } < 0 {
        unsafe {
            libc::close(saved);
            libc::close(read_fd);
            libc::close(write_fd);
        }
        return false;
    }
    unsafe { libc::close(write_fd) };
    SAVED_STDERR.store(saved, Ordering::SeqCst);
    READ_FD.store(read_fd, Ordering::SeqCst);

    // The drain. Detached on purpose: it ends by itself when the write end closes, and joining it
    // at restore would need a handle in the same frame the signal path cannot see.
    std::thread::Builder::new()
        .name("jack-791-stderr".to_string())
        .spawn(move || {
            let mut buf = [0u8; 4096];
            let mut line: Vec<u8> = Vec::new();
            loop {
                let got = unsafe {
                    libc::read(read_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                };
                // 0 is EOF — the pipe has no writer left, so the capture was restored. Any error
                // is also a reason to stop rather than spin on a dead fd.
                if got <= 0 {
                    break;
                }
                for byte in &buf[..got as usize] {
                    if *byte == b'\n' {
                        deliver(&ui, &line);
                        line.clear();
                    } else {
                        line.push(*byte);
                        if line.len() >= MAX_LINE {
                            deliver(&ui, &line);
                            line.clear();
                        }
                    }
                }
            }
            // A last line with no trailing newline still has to be seen: a writer that dies
            // mid-line must not lose it.
            deliver(&ui, &line);
        })
        .ok();

    true
}

/// `install` on a platform without `dup2`.
#[cfg(not(unix))]
pub(crate) fn install<B: Backend + Send + 'static>(_ui: Arc<jack_tui::TuiUi<B>>) -> bool {
    false
}

/// Hand one raw captured line to the transcript as a notice.
///
/// Invalid UTF-8 is replaced rather than dropped: this is a diagnostic surface, and a line that
/// cannot be decoded still carries the reason someone printed it.
#[cfg(unix)]
fn deliver<B: Backend>(ui: &jack_tui::TuiUi<B>, line: &[u8]) {
    // Trailing `\r` so a CRLF writer does not leave one on the row.
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches('\r').trim();
    if text.is_empty() {
        return;
    }
    // `push_notice` is the renderer-owned, synchronous path the notice sink already uses: it takes
    // the transcript lock itself, so this thread never has to hold a UI channel open.
    ui.push_notice(text);
}

/// Give fd 2 back and let the drain end.
///
/// At-most-once: the sentinel is claimed before `dup2`, so the panic hook and the `Drop` of the
/// unwinding frame cannot both restore, and neither can restore onto a number something else has
/// since taken. Async-signal-safe by construction — `dup2` and `close` only.
///
/// Safe to call when nothing was installed, which is what lets every exit path call it blindly.
#[cfg(unix)]
pub(crate) fn restore() {
    use std::sync::atomic::Ordering;
    // Claim the slot: a racing second caller sees `-1` and returns.
    let saved = SAVED_STDERR.swap(-1, Ordering::SeqCst);
    if saved < 0 {
        return;
    }
    unsafe {
        libc::dup2(saved, libc::STDERR_FILENO);
        libc::close(saved);
    }
    // Closing the read end stops the drain. The write end is already gone (fd 2 is the tty again),
    // so the drain's `read` returns EOF and it exits on its own.
    let read_fd = READ_FD.swap(-1, Ordering::SeqCst);
    if read_fd >= 0 {
        unsafe { libc::close(read_fd) };
    }
}

/// `restore` on a platform without `dup2`.
#[cfg(not(unix))]
pub(crate) fn restore() {}
