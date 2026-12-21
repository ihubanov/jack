//! #709 — update on launch: a restart runs the NEWEST signed build, in the same launch.
//!
//! The operator ask is "I just want to have updated jack on restart", on every install, with no
//! polling. The launch seam therefore fetches the signed manifest with a short timeout BEFORE the
//! session starts, downloads and verifies a newer build the way `jack update` does, flips `current`
//! and RE-EXECS into it — so THIS launch runs the new binary — and fails open on anything that goes
//! wrong (offline, a stalled mirror, a bad signature, a failed smoke test).
//!
//! Every signature is REAL (same helpers as `update_299.rs` / `update_unattended_299.rs`): the
//! committed fixture key, never the release secret. A stubbed verifier would keep the bad-signature
//! case green through a verifier that accepted anything.
//!
//! The "new build" is a shell script, not a Jack ELF: `smoke` runs it with `--version` and checks
//! that the parenthesised commit stamp is the manifest's sha, and every other invocation prints
//! `NEW-BUILD-RAN` on stderr. That marker on the launch's OWN stderr is the proof that the re-exec
//! happened inside this launch rather than at the next one.

#![cfg(any(feature = "live-transport", feature = "tui"))]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use blake2::digest::consts::U64;
use blake2::{Blake2b, Digest as _};
use ed25519_dalek::Signer as _;

// ---------------------------------------------------------------------------------------------
// The fixture key and signing helpers (copied from update_unattended_299.rs)
// ---------------------------------------------------------------------------------------------

const FIXTURE_KEY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/update/jack-update-fixture.key"
);
const FIXTURE_PUB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/update/jack-update-fixture.pub"
);

fn key_parts() -> (Vec<u8>, Vec<u8>) {
    static PARTS: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    PARTS
        .get_or_init(|| {
            let text = fs::read_to_string(FIXTURE_KEY).expect("fixture key");
            let bytes = B64
                .decode(text.lines().nth(1).expect("key payload"))
                .unwrap();
            (bytes[54..62].to_vec(), bytes[62..94].to_vec())
        })
        .clone()
}

fn fixture_public_key() -> String {
    let text = fs::read_to_string(FIXTURE_PUB).expect("fixture pub");
    B64.encode(
        B64.decode(text.lines().nth(1).expect("pub payload"))
            .unwrap(),
    )
}

fn sign_with(keyid: &[u8], seed: &[u8], data: &[u8]) -> String {
    let key: [u8; 32] = seed.try_into().expect("32-byte seed");
    let sk = ed25519_dalek::SigningKey::from_bytes(&key);
    let digest = Blake2b::<U64>::new().chain_update(data).finalize();
    let sig = sk.sign(&digest[..]).to_bytes();
    let trusted = "jack update-on-launch test fixture";
    let global = sk.sign(&[&sig[..], trusted.as_bytes()].concat()).to_bytes();
    let mut first = b"ED".to_vec();
    first.extend_from_slice(keyid);
    assert_eq!(keyid.len(), 8, "a minisign key id is 8 bytes");
    first.extend_from_slice(&sig);
    format!(
        "untrusted comment: signature from jack update fixture key\n{}\ntrusted comment: {trusted}\n{}\n",
        B64.encode(&first),
        B64.encode(global)
    )
}

fn slug() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-arm64"
    } else {
        "macos-arm64"
    }
}

/// A throwaway `$HOME`, removed on drop.
struct Home {
    dir: tempdir::TempDir,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempdir::TempDir::new("jack-launch-709").expect("temp home"),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn prefix(&self) -> PathBuf {
        self.path().join(".local")
    }

    fn current(&self) -> PathBuf {
        self.prefix().join("opt/jack/current")
    }

    fn current_version(&self) -> Option<String> {
        let target = fs::read_link(self.current()).ok()?;
        target.file_name().map(|n| n.to_string_lossy().into_owned())
    }

    fn version_dir(&self, v: &str) -> PathBuf {
        self.prefix().join("opt/jack/versions").join(v)
    }
}

static HOME_LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Tarballs and the signed mirror
// ---------------------------------------------------------------------------------------------

/// The commit every published manifest in this file names, and the one the fake builds stamp.
const MANIFEST_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn tarball(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (entry, contents, mode) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder
                .append_data(&mut header, *entry, *contents)
                .expect("append entry");
        }
        builder.finish().expect("finish tar");
    }
    let mut gz = Vec::new();
    {
        let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();
    }
    gz
}

/// A "new build" that passes smoke (`--version` answers with the manifest's own commit) and, run
/// any other way, prints `NEW-BUILD-RAN` on stderr so the re-exec is visible in the launch's stderr.
fn new_build_tarball(version: &str) -> Vec<u8> {
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"jack {version} ({MANIFEST_SHA} 2026-12-21)\"\n  exit 0\nfi\necho \"NEW-BUILD-RAN $*\" >&2\nexit 0\n"
    );
    tarball(&[("bin/jack", script.as_bytes(), 0o755)])
}

fn publish(version: &str, tarball: &[u8]) -> String {
    let dir = tempdir::TempDir::new("jack-launch-served").expect("served dir");
    let asset = dir.path().join(format!("jack-{version}.tar.gz"));
    fs::write(&asset, tarball).unwrap();
    let url = format!("file://{}", asset.display());

    let (keyid, seed) = key_parts();
    let sha: String = sha2::Sha256::digest(tarball)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let manifest = serde_json::json!({
        "version": version,
        "sha": MANIFEST_SHA,
        "platforms": {
            (slug()): {
                // The committed TARBALL path is what `verified_manifest` reaches through the signed
                // manifest, so the asset URL is inside the signed manifest too — nothing unsigned
                // steers where bytes come from.
                "url": url,
                "sha256": sha,
                "size": tarball.len(),
                "signature": sign_with(&keyid, &seed, tarball),
            }
        }
    });
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let manifest_path = dir.path().join("jack-update.json");
    fs::write(&manifest_path, &bytes).unwrap();
    fs::write(
        dir.path().join("jack-update.json.minisig"),
        sign_with(&keyid, &seed, &bytes),
    )
    .unwrap();

    let manifest_url = format!("file://{}", manifest_path.display());
    std::mem::forget(dir);
    manifest_url
}

// ---------------------------------------------------------------------------------------------
// Seeding an install and launching the shipped binary
// ---------------------------------------------------------------------------------------------

fn install_binary(dest: &Path, src: &str) {
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(
        dest,
        fs::read(src).unwrap_or_else(|e| panic!("read {src}: {e}")),
    )
    .unwrap();
    let mut perms = fs::metadata(dest).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(dest, perms).unwrap();
}

/// Seed a version tree the way an install lays it out, and point `current` at it.
fn seed_current(home: &Home, version: &str) {
    let dir = home.version_dir(version);
    install_binary(&dir.join("bin/jack"), "/bin/true");
    fs::create_dir_all(home.prefix().join("opt/jack")).unwrap();
    fs::create_dir_all(home.prefix().join("bin")).unwrap();
    let _ = fs::remove_file(home.current());
    std::os::unix::fs::symlink(Path::new("versions").join(version), home.current()).unwrap();
}

struct Run {
    stdout: String,
    stderr: String,
}

/// The shipped binary, configured the way every test in this file runs it: a throwaway `$HOME`,
/// the fixture public key, and no host env that could steer the launch at the real release.
fn jack_command(home: &Home, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("JACK_CONFIG_DIR", home.path().join("config"))
        .env("JACK_UPDATE_PUBLIC_KEY", fixture_public_key())
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A host carrying any of these would otherwise steer the test at the real release.
    cmd.env_remove("JACK_UPDATE_URL");
    cmd.env_remove("JACK_AUTO_UPDATE");
    cmd.env_remove("JACK_BACKGROUND_UPDATE_CHECK");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

fn jack(home: &Home, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut cmd = jack_command(home, args, env);
    let out = cmd.output().expect("run jack");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// Record the scratch home as trusted, exactly as a user does.
fn trust(home: &Home) {
    let _ = jack(home, &["--trust-workspace"], &[]);
}

// ---------------------------------------------------------------------------------------------
// A counting mirror: proves whether a launch made a network call at all
// ---------------------------------------------------------------------------------------------

/// A TCP listener that counts every connection it accepts and answers 404, so the fetch fails
/// after a successful connect — enough to tell "no network call" from "a call that failed".
fn counting_mirror() -> (Arc<AtomicUsize>, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind counting mirror");
    let addr = listener.local_addr().expect("mirror addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let _ = counter.fetch_add(1, Ordering::SeqCst);
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let _ = sock.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            let _ = sock.flush();
        }
    });
    (hits, format!("http://{addr}/jack-update.json"))
}

// ---------------------------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------------------------

/// #709, the headline: a launch whose mirror offers a newer signed build ends up RUNNING that build
/// inside the same launch, without a second one. RED before the fix: the launch only flipped on the
/// NEXT launch (or staged and asked for a restart), so `NEW-BUILD-RAN` never appeared here.
#[test]
fn a_launch_with_a_newer_manifest_runs_the_new_build_in_the_same_launch() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish("v99.0.0", &new_build_tarball("99.0.0"));

    let run = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);

    assert!(
        run.stderr.contains("NEW-BUILD-RAN"),
        "the new build must have been executed IN THIS LAUNCH: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    // #714 L1: this is a `-p` launch on pipes, so the two informational lines are TTY-gated and
    // must NOT be on stderr. The re-exec itself is proven by the NEW-BUILD-RAN marker above and by
    // `current` below; the tty arm of the same gate is `on_a_tty_the_update_lines_are_printed`.
    assert!(
        !run.stderr.contains("jack: updating to"),
        "a piped launch must not print the update line: {}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("jack: now on v"),
        "a piped launch must not print the flip line: {}",
        run.stderr
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("99.0.0"),
        "current must point at the new build: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
}

/// No newer version: nothing is downloaded, nothing flips, and the launch proceeds on the installed
/// build with no update line.
#[test]
fn no_newer_version_downloads_nothing_and_the_launch_proceeds() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    // `v0.1.0` is OLDER than any build that runs this test: a stale mirror must not walk the
    // install backwards, and must not download anything either.
    let url = publish("v0.1.0", &new_build_tarball("0.1.0"));

    let run = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);

    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "an older manifest must not move current: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        !home.version_dir("0.1.0").exists(),
        "no download may happen for a version that is not newer: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        !run.stderr.contains("jack: updating to"),
        "nothing newer means no update line: {}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("NEW-BUILD-RAN"),
        "nothing newer means no re-exec: {}",
        run.stderr
    );
}

/// The manifest cannot be reached at all: the launch proceeds on the installed build. Fail-open is
/// the whole contract — an offline machine must never be blocked by the updater.
#[test]
fn an_unreachable_manifest_leaves_the_installed_build_running() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = format!(
        "file://{}",
        home.path().join("no-such-dir/jack-update.json").display()
    );

    let run = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);

    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "an unreachable mirror must leave current alone: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        !run.stderr.contains("jack: updating to"),
        "nothing may be announced for a mirror that could not be read: {}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("panicked"),
        "the launch must fail open, never panic: {}",
        run.stderr
    );
}

/// A mirror that accepts the connection and then STALLS: the bounded fetch gives up and the launch
/// proceeds on the installed build, rather than sitting behind a dead mirror.
#[test]
fn a_stalled_mirror_times_out_and_the_launch_proceeds() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    // A listener that accepts and never answers: only `--max-time` ends the wait.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled mirror");
    let addr = listener.local_addr().expect("stalled mirror addr");
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(sock) = stream else { break };
            held.push(sock);
        }
    });
    let url = format!("http://{addr}/jack-update.json");

    let started = std::time::Instant::now();
    let run = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);
    let took = started.elapsed();

    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "a stalled mirror must leave current alone: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        took < Duration::from_secs(30),
        "the launch must be bounded by the fetch timeout, took {took:?}"
    );
    assert!(
        !run.stderr.contains("jack: updating to"),
        "nothing may be announced for a mirror that never answered: {}",
        run.stderr
    );
}

/// A manifest signed by a stranger's key is refused LOUDLY, nothing is installed, and the launch
/// proceeds on the installed build.
#[test]
fn a_bad_manifest_signature_is_refused_loudly_and_installs_nothing() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish("v99.0.0", &new_build_tarball("99.0.0"));
    let manifest_file = PathBuf::from(url.trim_start_matches("file://"));
    let manifest_bytes = fs::read(&manifest_file).expect("published manifest");
    let bad_sig = sign_with(&[0u8; 8], &[7u8; 32], &manifest_bytes);
    fs::write(format!("{}.minisig", manifest_file.display()), bad_sig).expect("rewrite signature");

    let run = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);

    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "a bad signature must not move current: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        !home.version_dir("99.0.0").exists(),
        "a bad signature must install nothing: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        !run.stderr.contains("NEW-BUILD-RAN"),
        "a bad signature must never be executed: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("signature did not verify"),
        "a bad signature must be logged loudly and say why: {}",
        run.stderr
    );
}

/// #714 review M2: a `--rollback` must not be undone by the very next launch.
///
/// The launch seam now runs on EVERY launch, so without a refusal the next launch sees the
/// rolled-back-from version still offered and still newer than `current`, re-installs it and
/// re-execs straight back into the build the operator just rejected — a rollback that survives
/// exactly one launch, and a self-reinstalling loop when the fault is one the smoke test cannot
/// catch. `--rollback` therefore marks the abandoned version bad, and the seam refuses it until a
/// newer one appears. RED before the fix: the second launch prints `NEW-BUILD-RAN` and `current`
/// goes back to 99.0.0.
#[test]
fn a_rollback_is_not_undone_by_the_next_launch() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish("v99.0.0", &new_build_tarball("99.0.0"));

    // First launch: the seam installs and re-execs into 99.0.0, recording 0.2.0 as `.previous`.
    let first = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);
    assert_eq!(
        home.current_version().as_deref(),
        Some("99.0.0"),
        "the first launch must install and run the new build: stdout={} stderr={}",
        first.stdout,
        first.stderr
    );

    // The operator rejects it.
    let rolled = jack(
        &home,
        &["update", "--rollback"],
        &[("JACK_UPDATE_URL", url.as_str())],
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "--rollback must restore the previous version: stdout={} stderr={}",
        rolled.stdout,
        rolled.stderr
    );

    // Next launch: the same manifest is still offered. It must be REFUSED, not reinstalled.
    let second = jack(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "the launch seam must not put the rejected build back: stdout={} stderr={}",
        second.stdout,
        second.stderr
    );
    assert!(
        !second.stderr.contains("NEW-BUILD-RAN"),
        "the rejected build must not be executed again: {}",
        second.stderr
    );
    assert!(
        !second.stderr.contains("jack: updating to v99.0.0"),
        "the rejected build must not be announced as an update: {}",
        second.stderr
    );
}

/// sees zero connections and nothing is installed.
///
/// The once-a-day REMINDER is a separate gate (#299's documented contract), so it is switched off
/// here: without that, a background reminder would reach the mirror and the assertion would be
/// about the wrong caller.
#[test]
fn auto_update_zero_makes_no_network_call() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let (hits, url) = counting_mirror();

    let run = jack(
        &home,
        &["-p", "hi"],
        &[
            ("JACK_UPDATE_URL", url.as_str()),
            ("JACK_AUTO_UPDATE", "0"),
            ("JACK_BACKGROUND_UPDATE_CHECK", "0"),
        ],
    );

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "JACK_AUTO_UPDATE=0 must not touch the network at all: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert_eq!(home.current_version().as_deref(), Some("0.2.0"));
}

/// #714 M4: the launch check is throttled. Two launches against the same install inside the
/// interval make ONE round trip to the mirror, not one each — a burst of scripted launches no
/// longer pays ~10 s per launch behind a blackholed mirror. RED before the fix: the second launch
/// hits the mirror too (2 connections, and 4 for manifest+signature pairs).
#[test]
fn a_second_launch_inside_the_interval_does_not_reach_the_mirror() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let (hits, url) = counting_mirror();

    let env = [
        ("JACK_UPDATE_URL", url.as_str()),
        ("JACK_BACKGROUND_UPDATE_CHECK", "0"),
    ];
    let first = jack(&home, &["-p", "hi"], &env);
    let after_first = hits.load(Ordering::SeqCst);
    assert!(
        after_first >= 1,
        "the first launch must reach the mirror: stdout={} stderr={}",
        first.stdout,
        first.stderr
    );

    let second = jack(&home, &["-p", "hi"], &env);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        after_first,
        "a launch inside the throttle interval must not reach the mirror again: \
         stdout={} stderr={}",
        second.stdout,
        second.stderr
    );
    assert_eq!(home.current_version().as_deref(), Some("0.2.0"));
}

// ---------------------------------------------------------------------------------------------
// A real pty, so `is_terminal(stderr)` is TRUE — the TTY arm of the #714 L1 gate
// ---------------------------------------------------------------------------------------------

/// An (master, slave) pty pair. Writing the launch's stderr to the slave is what makes
/// `is_terminal(&stderr())` true; a pipe takes a different branch and would prove nothing.
fn open_pty() -> (std::os::unix::io::OwnedFd, std::os::unix::io::OwnedFd) {
    use std::os::unix::io::{FromRawFd, OwnedFd};
    let mut master = 0;
    let mut slave = 0;
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(rc, 0, "openpty failed");
    unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

/// Run jack with its STDERR on a pty — so the launch sees a terminal on the stream the two #714 L1
/// lines are gated on — and return everything it wrote there.
fn jack_on_tty(home: &Home, args: &[&str], env: &[(&str, &str)]) -> Run {
    use std::fs::File;
    let (master, slave) = open_pty();
    let mut cmd = jack_command(home, args, env);
    // Handing the slave fd to the child: `Command` owns the `File` for its whole life, so the
    // parent's copy of the slave must be closed explicitly after spawn — otherwise the master
    // never sees EOF (Linux EIO) and the reader below blocks forever.
    cmd.stderr(Stdio::from(File::from(slave)));
    let child = cmd.spawn().expect("spawn jack on a tty");
    drop(cmd);
    let master = File::from(master);
    let reader = std::thread::spawn(move || {
        let mut file = master;
        let mut buf = Vec::new();
        let _ = file.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });
    let out = child.wait_with_output().expect("wait for jack on a tty");
    let stderr = reader.join().expect("pty reader thread");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr,
    }
}

/// #714 L1, the TTY arm: on a terminal the operator still sees both lines, so the gate that keeps
/// `-p`/held/stream-json quiet does not silence the interactive launch.
#[test]
fn on_a_tty_the_update_lines_are_printed() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish("v99.0.0", &new_build_tarball("99.0.0"));

    let run = jack_on_tty(&home, &["-p", "hi"], &[("JACK_UPDATE_URL", url.as_str())]);

    assert!(
        run.stderr.contains("jack: updating to v99.0.0"),
        "the updating line must be printed on a tty: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("jack: now on v99.0.0"),
        "the flipped-to line must be printed on a tty: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("NEW-BUILD-RAN"),
        "the new build must have run in this launch: {}",
        run.stderr
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("99.0.0"),
        "the launch must have installed the new build: {}",
        run.stderr
    );
}

/// The positive control for the test above: with the switch UNSET the same mirror IS contacted, so
/// "zero connections" is a fact about the switch and not about a listener nothing ever reaches.
/// The background reminder is off here too, so the connection proves the LAUNCH check ran.
#[test]
fn an_enabled_launch_does_reach_the_mirror() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let (hits, url) = counting_mirror();

    let run = jack(
        &home,
        &["-p", "hi"],
        &[
            ("JACK_UPDATE_URL", url.as_str()),
            ("JACK_BACKGROUND_UPDATE_CHECK", "0"),
        ],
    );

    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "an enabled launch must reach the mirror: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    // The mirror answers 404, so this is also the offline/failed-fetch arm: the launch proceeds.
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "a failed fetch must leave current alone: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
}
