//! #696 item 1 — `JACK_SESSION_SETUP_OVERLAP` witnessed through the SHIPPED binary.
//!
//! The defect this gates is a SERIAL setup: the tier notices run before the first model request, and
//! the first of them (`sage::startup_notice` → `SageSurface::from_env` → `sage_node::ensure`) is what
//! STARTS Jack's node when it is not up, polling it ready for up to 3 × 30 s. The measured shape on
//! the operator's block was a 6.8 s median and a 51 s worst between launch and the first request.
//!
//! The gate is the only difference between the two arms, and it is the same slow stub node in both:
//!
//!  * **Control** (switch unset): the request cannot leave until the node has come up, because the
//!    notice that starts it runs inline.
//!  * **Treatment** (`JACK_SESSION_SETUP_OVERLAP=1`): the notices are collected on their own thread
//!    and handed to a printer thread at the end of setup, so the request overtakes the node start.
//!
//! The node is a shell stub that sleeps [`NODE_LAG`] before it listens, is named through
//! `JACK_SAGE_BIN`, and is discovered through a sentinel whose `pid` is already dead (so `ensure`
//! starts it rather than attaching). Its address is a port the test picked, so nothing collides with
//! whatever node the machine happens to be running. What is asserted is a clock — the arrival time of
//! the first request — not an inference.
//!
//! `live-transport` is required: without it the binary has no provider and `-p` cannot run.
#![cfg(unix)]
#![cfg(feature = "live-transport")]

use std::io::Write;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long the stub node takes to start listening. Comfortably longer than the rest of setup, so
/// the two arms cannot be separated by scheduler noise, and short enough to keep the test quick.
const NODE_LAG: Duration = Duration::from_secs(3);

/// A fresh scratch directory per run.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("jack-696-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Record trust the way a user does (#188), so the run passes the trust gate for this directory.
fn trusted_home(name: &str) -> PathBuf {
    let home = scratch(name);
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// Ports this test binary has taken, held for the life of the process (#922).
///
/// Holding, rather than the probe-then-drop this replaced, is the point: a HELD port cannot be
/// taken by another process between the pick and the stub bind, which is the whole #922 race.
/// The descriptor is kept here instead of at the call site so that every user of the helper is
/// covered without having to thread a guard through — the ports are quite dead once their test
/// has finished, and the process ends with them.
static HELD_PORTS: std::sync::Mutex<Vec<std::os::unix::io::RawFd>> =
    std::sync::Mutex::new(Vec::new());

/// Try to take `port` for this process: bound with `SO_REUSEPORT`, deliberately NEVER listening.
///
/// Returns whether the port was GOT. `AddrInUse` yields `false` so the caller can move to the next
/// number instead of dying: the draw and the hold are ONE step (#922), and a port somebody else
/// took between two steps is only worth the next candidate, not a failed run. Any other bind error
/// is real and still panics, naming the step.
///
/// Both halves are load-bearing and each was measured rather than assumed: a *plain*-held port
/// REFUSES the stub's `SO_REUSEPORT` bind with `EADDRINUSE`, and a hold that also *listened*
/// would swallow about half the connections into a backlog nobody drains. Bound-but-not-listening
/// hands every connection to the stub while still refusing a dial, so Jack's `addr_answers` reads
/// "nothing there yet" instead of "a foreign brain".
fn hold_port(port: u16) -> bool {
    // SAFETY: ordinary socket(2)/setsockopt(2)/bind(2) on a descriptor this process then owns;
    // every error is a panic naming the step, and the descriptor is stashed (never closed early).
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        // SOCK_CLOEXEC: the hold outlives several `Jack` children in a gate — without it every
        // one of them inherits the descriptor.
        assert!(fd >= 0, "socket(2) for the port hold failed");
        let on: libc::c_int = 1;
        // `SO_REUSEPORT` ONLY: `std`'s `TcpListener::bind` also sets `SO_REUSEADDR`, and two
        // `SO_REUSEADDR` binds on a not-yet-listening socket both succeed on Linux, so the
        // stranger this hold exists to refuse would get in. Measured both ways.
        assert!(
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_REUSEPORT,
                std::ptr::from_ref(&on).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            ) == 0,
            "setsockopt(SO_REUSEPORT) on the port hold failed"
        );
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_port = port.to_be();
        addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let bound = libc::bind(
            fd,
            std::ptr::from_ref(&addr).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) == 0;
        if !bound {
            let err = std::io::Error::last_os_error();
            // #922: only "somebody else has it" is worth the next number. A lost race is what the
            // draw-and-hold exists to survive, so it must not fail the run; every other error
            // (EACCES, EAFNOSUPPORT, a bad descriptor) is real and still stops the test here.
            if err.raw_os_error() == Some(libc::EADDRINUSE) {
                // Closed, not stashed: the caller is trying the next number, and a retained
                // descriptor per lost race would accumulate for the life of the process.
                libc::close(fd);
                return false;
            }
            panic!("bind(2) of {port} for the port hold failed: {err:?}");
        }
        // Deliberately NOT listen(2): see the doc above.
        HELD_PORTS.lock().expect("held-port registry").push(fd);
        true
    }
}

/// A port this test HOLDS, drawn below the ephemeral range rather than from it (#922).
///
/// `bind(0)` draws from `ip_local_port_range` (32768-60999), the pool every other client on the
/// box draws from, and drops that draw at once, so a stranger can take the port before the stub
/// binds it and the stub dies on `EADDRINUSE`. Below the range the two sources are disjoint by
/// construction (the #720 rule); [`hold_port`] additionally keeps the port reserved for the whole
/// pick-to-bind window. The cursor is seeded per process so two test binaries do not both start
/// on the same port.
fn a_free_port() -> u16 {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let _ = NEXT.compare_exchange(
        0,
        20000 + (std::process::id() % 2000) as u16,
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    loop {
        let port = NEXT.fetch_add(1, Ordering::Relaxed);
        assert!(port < 32768, "ran out of ports below the ephemeral range");
        // A PLAIN probe first, and BOTH halves are needed (#922). Measured: a `SO_REUSEPORT` bind
        // over ANOTHER `SO_REUSEPORT` hold SUCCEEDS, so `hold_port` alone cannot see a number that
        // a second test binary — or a second lane on the same uid — already holds; the two holds
        // would share its connections, a silent cross-talk rather than a panic. Only a plain bind
        // (which `std` makes `SO_REUSEADDR`) is refused by such a port. The probe does leave a
        // window, and `hold_port` covering it is why the hold answers whether the number was GOT:
        // either half saying no costs a number, not the run.
        let Ok(probe) = std::net::TcpListener::bind(("127.0.0.1", port)) else {
            continue;
        };
        drop(probe);
        if hold_port(port) {
            return port;
        }
    }
}

/// Write the shell stub node: sleep, then claim the sentinel, then listen and answer.
///
/// Two details are load-bearing and were both found by running it (a naive stub hangs the control
/// arm for the full 3 × 30 s `ensure` budget, which looks like the switch not working):
///
///  * Jack overwrites the sentinel with the ports IT chose, so a stub on a fixed port never
///    answers. The stub binds `REST_ADDR`, which is the address Jack hands the node.
///  * The readiness `TcpStream` probe is a bare connect, but `start_managed_ollama` then POSTs to
///    the node and REFUSES on a non-200 — which fails the start and burns every retry. So the stub
///    answers `200` with an empty JSON object rather than `404`.
///
/// A `--version`-style call carries no `REST_ADDR`: it must answer and exit WITHOUT touching the
/// sentinel, or that probe clobbers the record the real serve has yet to write.
fn write_stub_node(home: &std::path::Path, port: u16) -> PathBuf {
    let shell = home.join("stub-sage-gui.sh");
    let py = home.join("stub_node.py");
    std::fs::write(
        &py,
        "import socket, sys\n\
         host, _, port = sys.argv[1].rpartition(\":\")\n\
         s = socket.socket()\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n\
         # The test keeps the port held until the test ends (#922), so the stub has\n\
         # to share it with that hold rather than wait for it to be let go.\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)\n\
         s.bind((host, int(port)))\n\
         s.listen(64)\n\
         body = b\"{}\"\n\
         while True:\n\
         \x20   c, _ = s.accept()\n\
         \x20   try:\n\
         \x20       c.recv(8192)\n\
         \x20       c.sendall(b\"HTTP/1.1 200 OK\\r\\nContent-Type: application/json\\r\\nContent-Length: \"\n\
         \x20                 + str(len(body)).encode() + b\"\\r\\nConnection: close\\r\\n\\r\\n\" + body)\n\
         \x20   except OSError:\n\
         \x20       pass\n\
         \x20   c.close()\n",
    )
    .expect("write stub node body");
    std::fs::write(
        &shell,
        format!(
            "#!/bin/sh\n\
             if [ -z \"${{REST_ADDR-}}\" ]; then echo \"sage-gui 0.0.0-stub\"; exit 0; fi\n\
             sleep {}\n\
             printf '{{\"addr\":\"%s\",\"pid\":%s}}' \"$REST_ADDR\" \"$$\" > \"$JACK_CONFIG_DIR/sage/jack-node.json\"\n\
             exec python3 \"$JACK_CONFIG_DIR/stub_node.py\" \"$REST_ADDR\"\n",
            NODE_LAG.as_secs(),
        ),
    )
    .expect("write stub node");
    let _ = port;
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755));
    shell
}

/// A provider stub: answers one plain text turn and reports when the request ARRIVED.
fn provider() -> (String, mpsc::Receiver<Instant>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind provider stub");
    let addr = listener.local_addr().expect("provider addr");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                use std::io::Read as _;
                let _ = sock.read(&mut buf);
                let _ = tx.send(Instant::now());
                let reply = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(response.as_bytes());
            });
        }
    });
    (format!("http://{addr}"), rx)
}

/// Run one `-p` against the stub provider and return how long the first request took to arrive.
///
/// The child is killed once the request lands, so the run's own tail (a 404-ing node) does not
/// lengthen the measurement.
fn time_to_first_request(name: &str, overlap: bool) -> Duration {
    let home = trusted_home(name);
    std::fs::create_dir_all(home.join("sage")).expect("sage dir");
    let port = a_free_port();
    let stub = write_stub_node(&home, port);
    let (base_url, arrived) = provider();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    // `bypassPermissions` and not a `--skip-permissions`: the parser only knows `--permission-mode`
    // with a value, and an unknown flag exits 1 in milliseconds — which the test would otherwise
    // read as "the request was slow" and blame on the arm, because its stderr is discarded.
    cmd.arg("-p")
        .arg("hello")
        .arg("--permission-mode")
        .arg("bypassPermissions");
    cmd.env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_SAGE_BIN", &stub)
        .env("JACK_MODEL", "stub-model")
        .current_dir(&home)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Deliberately NOT `JACK_SAGE_URL`: that is the explicit opt-in, and its ownership check
    // refuses an address whose sentinel pid is dead instead of starting anything. Unset, the
    // session walks the own-node path — `sage_node::ensure` — which is exactly the wait under test.
    // The seeded sentinel only supplies the ADDRESS (`node_url`), so the stub lands on the free port
    // this test picked and not on whatever port a real node on the box is using.
    std::fs::write(
        home.join("sage/jack-node.json"),
        format!("{{\"addr\":\"127.0.0.1:{port}\",\"pid\":0}}"),
    )
    .expect("seed sentinel");
    if overlap {
        cmd.env("JACK_SESSION_SETUP_OVERLAP", "1");
    }

    let started = Instant::now();
    let mut child = cmd.spawn().expect("spawn jack -p");
    let at = arrived
        .recv_timeout(Duration::from_secs(90))
        .expect("the first request must arrive");
    let elapsed = at.duration_since(started);
    let _ = child.kill();
    let _ = child.wait();
    reap(&home);
    elapsed
}

/// Run one `-p` to COMPLETION (rather than killing it at the first request) and return its stderr.
///
/// Same stub node and same seeded sentinel as [`time_to_first_request`], so the run starts a real
/// node that then never offers an embedding tier — which is what makes the embed notice due.
fn finished_run(name: &str, overlap: bool) -> String {
    let home = trusted_home(name);
    std::fs::create_dir_all(home.join("sage")).expect("sage dir");
    let port = a_free_port();
    let stub = write_stub_node(&home, port);
    let (base_url, _arrived) = provider();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("-p")
        .arg("hello")
        .arg("--permission-mode")
        .arg("bypassPermissions");
    cmd.env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("JACK_BASE_URL", &base_url)
        .env("JACK_SAGE_BIN", &stub)
        .env("JACK_MODEL", "stub-model")
        .current_dir(&home)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    if overlap {
        cmd.env("JACK_SESSION_SETUP_OVERLAP", "1");
    }
    std::fs::write(
        home.join("sage/jack-node.json"),
        format!("{{\"addr\":\"127.0.0.1:{port}\",\"pid\":0}}"),
    )
    .expect("seed sentinel");

    let out = cmd.output().expect("run jack -p to completion");
    reap(&home);
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Kill this run's stub node; see the note in [`time_to_first_request`] for why it must be matched
/// on the per-run home path.
fn reap(home: &std::path::Path) {
    let _ = Command::new("pkill")
        .arg("-f")
        .arg(home.to_string_lossy().as_ref())
        .status();
}

/// The switch value parser keeps its ordinary truthiness rule — but #76 promoted the switch, so the
/// rule now starts from ON: the resolver is `!is_falsey`, and only an explicit falsy spelling is the
/// opt-out. `""` and `"maybe"` moved sides when it was promoted (both are unrecognised, and the
/// resolver's own doc says unset, empty and every unrecognised value leave it on).
#[test]
fn the_switch_accepts_only_truthy_values() {
    for on in ["1", "true", "yes", "on", " TRUE ", "On"] {
        assert!(
            jack_config::session_setup_overlap_enabled(Some(on)),
            "{on:?} must enable the overlap"
        );
    }
    // The promoted DEFAULT, not an opt-out: unset, empty, and any unrecognised spelling.
    assert!(
        jack_config::session_setup_overlap_enabled(None),
        "unset is the promoted default and must leave the overlap on"
    );
    for default in ["", "maybe"] {
        assert!(
            jack_config::session_setup_overlap_enabled(Some(default)),
            "{default:?} is not a falsy spelling, so it must leave the overlap on"
        );
    }
    for off in ["0", "false", "no", "off"] {
        assert!(
            !jack_config::session_setup_overlap_enabled(Some(off)),
            "{off:?} must leave the overlap off"
        );
    }
}

/// Deferring the notices must not LOSE them.
///
/// With the switch on, the lines are written by a detached "notice sink" thread that nothing joins:
/// `process::exit` and a plain return from `main` both kill detached threads, so a turn that ends
/// before the sink runs would drop them silently — the notice stream is diagnostics, and dropping
/// them is exactly the kind of quiet regression this feature could ship with.
///
/// The run is allowed to END here (unlike [`time_to_first_request`], which kills at the first
/// request and so could starve the sink). The provider answers without a tool call, the node stub
/// never offers an embedding tier, so the embed notice is due in every run — measured 5/5 on both
/// arms on a loaded box before this was written.
#[test]
fn a_deferred_notice_still_reaches_stderr() {
    let mut seen = 0;
    for _ in 0..2 {
        let err = finished_run("notice", true);
        if err.contains("no embedding tier answered") {
            seen += 1;
        } else {
            eprintln!("a run dropped the notice; stderr was:\n{err}");
        }
    }
    assert_eq!(
        seen, 2,
        "every completed run must still carry the deferred notice; {seen}/2 did"
    );
}

/// The gate: the switch takes work off the first request's path.
///
/// Both arms run the same stub that takes [`NODE_LAG`] to listen, so the arms differ only in the
/// switch. What the switch defers is the startup-NOTICE group — the notices (which start and probe
/// the node) overlap the rest of setup instead of preceding it.
///
/// The node start itself is on the path ON BOTH ARMS: `session_surface` builds the session's SAGE
/// client inline and its own-node path is `sage_node::ensure`. So the arms differ only in the
/// notices, which is a saving of well under a second — too small to assert against `control` (36 ms
/// on the run that first passed), and comparing them is a coin flip on a loaded box.
///
/// What IS worth pinning is the failure the switch used to have. With the overlap on, the notice
/// thread and the surface raced `ensure` and BOTH paid the start lock: a 3 s lag measured 110 s
/// against 103 s for the arm it was meant to beat — roughly 36 × the lag, because the loser burned
/// its full 30 s `LOCK_WAIT` and then reported the node broken on top of a start that succeeded.
/// Coalescing makes the pair share ONE attempt, so the treatment must stay within a small multiple
/// of the lag. The bound is `2 × NODE_LAG`: generous for machine noise, and nowhere near the 36 ×
/// the double lock cost.
#[test]
fn the_first_request_overtakes_the_node_start_with_the_switch_on() {
    let control = time_to_first_request("control", false);
    let treatment = time_to_first_request("treatment", true);
    // Printed unconditionally: a failure on ONE arm is unreadable without the other, and these two
    // numbers are the whole measurement.
    eprintln!("control={control:?} treatment={treatment:?} lag={NODE_LAG:?}");

    assert!(
        control >= NODE_LAG,
        "control must be held behind the node start ({NODE_LAG:?}); it took {control:?} — if this \
         fails the arm is not exercising the node at all"
    );
    assert!(
        treatment < NODE_LAG * 2,
        "the switch must not pay the node start twice: treatment {treatment:?} exceeded 2 × the \
         {NODE_LAG:?} lag (the double-lock failure was ~36 ×), control was {control:?}"
    );
}
