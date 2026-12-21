//! #299 gap 4 — the unattended self-update: background stage, next-launch flip, rollback.
//!
//! The stage side is driven through the shipped binary over a real signed `file://` mirror (the
//! committed fixture key from `tests/fixtures/update/`, never the release secret). The flip side
//! seeds a staged version tree directly under the throwaway `$HOME` and then launches the binary
//! normally: the flip happens BEFORE the session starts, so `-p` with an unreachable gateway is
//! enough to exercise it — the provider error comes later and is not asserted.
//!
//! Every signature is REAL (same helpers as `update_299.rs`): a stubbed verifier would keep this
//! case green through a verifier that accepted anything.

#![cfg(any(feature = "live-transport", feature = "tui"))]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use blake2::digest::consts::U64;
use blake2::{Blake2b, Digest as _};
use ed25519_dalek::Signer as _;

// ---------------------------------------------------------------------------------------------
// The fixture key and signing helpers (copied from update_299.rs)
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
    let trusted = "jack unattended update test fixture";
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
            dir: tempdir::TempDir::new("jack-unattended-299").expect("temp home"),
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

fn good_tarball() -> Vec<u8> {
    tarball(&[(
        "bin/jack",
        &fs::read("/bin/true").expect("/bin/true"),
        0o755,
    )])
}

fn publish(home: &Home, version: &str, tarball: &[u8]) -> String {
    let _ = home;
    let dir = tempdir::TempDir::new("jack-unattended-served").expect("served dir");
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
        "sha": "0123456789abcdef0123456789abcdef01234567",
        "platforms": {
            (slug()): {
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

const STAGED_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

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

/// Seed a version tree a previous background pass staged: `bin/jack` plus the `.staged` marker
/// carrying the manifest sha. `current` is NOT moved — that is what the next launch must do.
fn pre_stage(home: &Home, version: &str, sha: &str) {
    let dir = home.version_dir(version);
    install_binary(&dir.join("bin/jack"), "/bin/true");
    fs::write(dir.join(".staged"), sha).unwrap();
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn jack(home: &Home, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("JACK_CONFIG_DIR", home.path().join("config"))
        .env("JACK_UPDATE_PUBLIC_KEY", fixture_public_key())
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A host carrying any of these would otherwise steer the test at the real release or flip.
    cmd.env_remove("JACK_UPDATE_URL");
    cmd.env_remove("JACK_AUTO_UPDATE");
    cmd.env_remove("JACK_BACKGROUND_UPDATE_CHECK");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run jack");
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// Record the scratch home as trusted, exactly as a user does.
fn trust(home: &Home) {
    let _ = jack(home, &["--trust-workspace"], &[]);
}

// ---------------------------------------------------------------------------------------------
// A scripted gateway that holds the turn open long enough for the background pass to finish
// ---------------------------------------------------------------------------------------------

/// A normal text answer, copied from `empty_stream_725.rs` (inline: the `conformance/` tree is
/// pruned from the publish export).
const TEXT_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-299\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":24290,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n",
    "\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\
     \"usage\":{\"input_tokens\":24290,\"output_tokens\":3,\"cache_creation_input_tokens\":0,\
     \"cache_read_input_tokens\":2560}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// A gateway that answers every request with [`TEXT_TURN`] after `delay`, so the detached
/// background update thread has time to fetch, verify and stage before the turn ends and the
/// process exits.
fn scripted_delayed_provider(delay: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind scripted provider");
    let addr = listener.local_addr().expect("scripted provider addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let mut request = [0u8; 65536];
            let _ = sock.read(&mut request);
            std::thread::sleep(delay);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{}",
                TEXT_TURN.len(),
                TEXT_TURN
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}")
}

// ---------------------------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------------------------

/// #709 supersedes the two-launch contract this test used to pin: a launch that can REACH a newer
/// signed release now installs, flips and re-execs into it in that same launch, with no second
/// launch and no wait for the once-a-day pass. The background stage is kept ONLY as the offline
/// fallback for a launch that could not reach the mirror — its stage-then-flip half is exercised
/// by the `pre_stage` tests below, which need no network at all.
#[test]
fn a_launch_with_a_reachable_newer_release_installs_it_in_the_same_launch() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish(&home, "v99.0.0", &good_tarball());
    let base = scripted_delayed_provider(Duration::from_millis(50));

    let first = jack(
        &home,
        &["-p", "hi"],
        &[
            ("JACK_BASE_URL", base.as_str()),
            ("JACK_API_KEY", "test-key"),
            ("JACK_MODEL", "test-model"),
            ("JACK_UPDATE_URL", url.as_str()),
            ("JACK_BACKGROUND_UPDATE_CHECK", "1"),
        ],
    );
    assert_eq!(
        first.code,
        Some(0),
        "the launch must still succeed: stdout={} stderr={}",
        first.stdout,
        first.stderr
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("99.0.0"),
        "ONE launch must install and run the newer release: stdout={} stderr={}",
        first.stdout,
        first.stderr
    );
    // #714 L1: this is a `-p` launch on pipes, so the two informational lines are TTY-gated and
    // must not appear on stderr — the byte-quiet contract those consumers assert elsewhere. The
    // install is proven by `current` above and by the absence of a staged tree below; the tty arm
    // of the same gate is `on_a_tty_the_update_lines_are_printed` in `update_launch_709.rs`.
    assert!(
        !first.stderr.contains("jack: updating to"),
        "a piped launch must not print the update line: {}",
        first.stderr
    );
    assert!(
        !first.stderr.contains("jack: now on v"),
        "a piped launch must not print the flip line: {}",
        first.stderr
    );
    assert!(
        !home.version_dir("99.0.0").join(".staged").exists(),
        "an in-launch install leaves nothing staged: stdout={} stderr={}",
        first.stdout,
        first.stderr
    );

    // The rollback target was still recorded by the flip, so `--rollback` goes back.
    let rb = jack(&home, &["update", "--rollback"], &[]);
    assert_eq!(
        rb.code,
        Some(0),
        "rollback must succeed: stdout={} stderr={}",
        rb.stdout,
        rb.stderr
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "rollback must return current to the previous version"
    );
}

/// A prefix whose shared `bin/` holds a non-Jack wrapper script plus unrelated files survives an
/// unattended flip-on-launch untouched (#427): nothing is moved into the version tree, the
/// wrapper is not overwritten, and the flip is left to the user.
#[test]
fn a_shared_prefix_bin_survives_an_unattended_flip_untouched() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let wrapper =
        b"#!/bin/sh\nexport JACK_MODEL=operator\nexec /usr/local/opt/jack/bin/jack \"$@\"\n";
    fs::write(home.prefix().join("bin/jack"), wrapper).unwrap();
    fs::write(home.prefix().join("bin/herdr"), b"herdr").unwrap();
    fs::write(home.prefix().join("bin/some-pip-tool"), b"tool").unwrap();
    pre_stage(&home, "99.0.0", STAGED_SHA);

    let run = jack(&home, &["-p", "hi"], &[]);

    assert_eq!(
        fs::read(home.prefix().join("bin/jack")).unwrap(),
        wrapper,
        "the wrapper must be untouched: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(!home.prefix().join("bin/jack").is_symlink());
    assert_eq!(fs::read(home.prefix().join("bin/herdr")).unwrap(), b"herdr");
    assert_eq!(
        fs::read(home.prefix().join("bin/some-pip-tool")).unwrap(),
        b"tool"
    );
    let version_bin = home.version_dir("99.0.0").join("bin");
    assert!(
        !version_bin.join("herdr").exists() && !version_bin.join("some-pip-tool").exists(),
        "unrelated files must never be moved into a version: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "the flip must not move current under an unowned launcher: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
    assert!(
        home.version_dir("99.0.0").join(".staged").is_file(),
        "an unowned launcher leaves the flip to the user: stdout={} stderr={}",
        run.stdout,
        run.stderr
    );
}

/// Another jack process still running from the version directory `current` points at blocks the
/// flip: the staged tree stays staged for a later launch and `current` is untouched.
#[test]
fn a_live_process_keeps_the_staged_version_from_flipping() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    pre_stage(&home, "99.0.0", STAGED_SHA);

    let sleeper = home.version_dir("0.2.0").join("bin/sleep");
    install_binary(&sleeper, "/bin/sleep");
    let mut keeper = Command::new(&sleeper)
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the live process");
    std::thread::sleep(Duration::from_millis(150));

    let out = jack(&home, &["-p", "hi"], &[]);
    let _ = keeper.kill();
    let _ = keeper.wait();

    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "current must not move while a process still runs it: stdout={} stderr={}",
        out.stdout,
        out.stderr
    );
    assert!(
        home.version_dir("99.0.0").join(".staged").is_file(),
        "the staged tree must be left for a later launch"
    );
    assert!(
        out.stderr.contains("another jack process still runs 0.2.0"),
        "the skip must say why: {}",
        out.stderr
    );
}

/// `JACK_AUTO_UPDATE=0` is the off switch: a staged tree is neither flipped nor discarded.
#[test]
fn auto_update_zero_leaves_the_staged_version_unflipped() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    pre_stage(&home, "99.0.0", STAGED_SHA);

    let out = jack(&home, &["-p", "hi"], &[("JACK_AUTO_UPDATE", "0")]);
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "JACK_AUTO_UPDATE=0 must keep current where it is: stdout={} stderr={}",
        out.stdout,
        out.stderr
    );
    assert!(
        home.version_dir("99.0.0").join(".staged").is_file(),
        "the staged tree must be left for a later launch"
    );
    assert!(
        out.stderr.contains("JACK_AUTO_UPDATE=0"),
        "the skip must name the switch: {}",
        out.stderr
    );
}

/// `JACK_AUTO_UPDATE=0` also suppresses the background stage: the newer release is noticed as a
/// reminder but not downloaded into a staged version directory.
#[test]
fn auto_update_zero_skips_the_background_stage() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish(&home, "v99.0.0", &good_tarball());
    let base = scripted_delayed_provider(Duration::from_millis(2500));

    let out = jack(
        &home,
        &["-p", "hi"],
        &[
            ("JACK_BASE_URL", base.as_str()),
            ("JACK_API_KEY", "test-key"),
            ("JACK_MODEL", "test-model"),
            ("JACK_UPDATE_URL", url.as_str()),
            ("JACK_BACKGROUND_UPDATE_CHECK", "1"),
            ("JACK_AUTO_UPDATE", "0"),
        ],
    );
    assert_eq!(home.current_version().as_deref(), Some("0.2.0"));
    assert!(
        !home.version_dir("99.0.0").exists(),
        "JACK_AUTO_UPDATE=0 must not stage: stdout={} stderr={}",
        out.stdout,
        out.stderr
    );
    assert!(
        out.stderr.contains("stage skipped") || out.stderr.contains("JACK_AUTO_UPDATE=0"),
        "the skip must say why: {}",
        out.stderr
    );
}

/// A manifest signed by a stranger's key is never staged: the unattended pass verifies the
/// manifest signature before it downloads anything, so a tampered release leaves no version
/// directory behind and never moves `current`.
#[test]
fn a_manifest_with_a_bad_signature_is_never_staged() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let url = publish(&home, "v99.0.0", &good_tarball());
    let manifest_file = PathBuf::from(url.trim_start_matches("file://"));
    let manifest_bytes = fs::read(&manifest_file).expect("published manifest");
    let bad_sig = sign_with(&[0u8; 8], &[7u8; 32], &manifest_bytes);
    fs::write(format!("{}.minisig", manifest_file.display()), bad_sig).expect("rewrite signature");
    let base = scripted_delayed_provider(Duration::from_millis(2500));

    let out = jack(
        &home,
        &["-p", "hi"],
        &[
            ("JACK_BASE_URL", base.as_str()),
            ("JACK_API_KEY", "test-key"),
            ("JACK_MODEL", "test-model"),
            ("JACK_UPDATE_URL", url.as_str()),
            ("JACK_BACKGROUND_UPDATE_CHECK", "1"),
        ],
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "a bad signature must not move current: stdout={} stderr={}",
        out.stdout,
        out.stderr
    );
    assert!(
        !home.version_dir("99.0.0").exists(),
        "a bad manifest signature must never stage: stdout={} stderr={}",
        out.stdout,
        out.stderr
    );
    assert!(
        !out.stderr.contains("staged 99.0.0"),
        "the debug line must not claim a stage: {}",
        out.stderr
    );
}

/// A staged build whose smoke test fails (the `--version` stamp names a different commit than the
/// manifest sha) is rolled back: `current` returns to the previous version, the staged tree is
/// marked bad and its marker consumed so no later launch retries it.
// TODO(#299): the held (`--input-format stream-json`) and interactive launches share the single
// main.rs seam this covers through `-p`; add a held-session arm if the seam is ever split.
#[test]
fn a_staged_build_that_fails_its_smoke_test_is_rolled_back_and_marked_bad() {
    let _s = serial();
    let home = Home::new();
    trust(&home);
    seed_current(&home, "0.2.0");
    let dir = home.version_dir("99.0.0");
    fs::create_dir_all(dir.join("bin")).unwrap();
    let stamped = dir.join("bin/jack");
    // A build whose `--version` exits non-zero can never pass smoke, whatever its stamp says.
    fs::write(&stamped, "#!/bin/sh\nexit 1\n").unwrap();
    let mut perms = fs::metadata(&stamped).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&stamped, perms).unwrap();
    fs::write(dir.join(".staged"), STAGED_SHA).unwrap();

    let out = jack(&home, &["-p", "hi"], &[]);
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "a failed smoke test must roll current back: stdout={} stderr={}",
        out.stdout,
        out.stderr
    );
    assert!(
        !dir.join(".staged").exists(),
        "the marker must be consumed so no later launch retries it"
    );
    assert!(
        out.stderr.contains("rolled back"),
        "the rollback must be reported: {}",
        out.stderr
    );

    let again = jack(&home, &["-p", "hi"], &[]);
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.0"),
        "a marked-bad build must not be retried: stdout={} stderr={}",
        again.stdout,
        again.stderr
    );
}
