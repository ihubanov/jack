//! #299 — the unattended self-update, driven end to end through the shipped binary.
//!
//! ## Why every signature is REAL
//!
//! The updater's whole claim is "a build someone else substituted is refused". A stub that made
//! `verify` return `Ok` would stay green through a verifier that accepted anything, so these tests
//! sign for real: a committed fixture key (`fixtures/update/`) is handed in through
//! `JACK_UPDATE_PUBLIC_KEY` and each manifest/tarball is signed the way minisign signs. A good
//! signature then verifies through the very same `minisign-verify` call the release build makes, and
//! a bad one is refused by it — no `minisign` binary, no release secret, nothing to install in CI.
//!
//! The `Ed`/`ED` distinction is load-bearing and is pinned by
//! [`the_shipped_verifier_rejects_a_legacy_signature_the_updater_does_not_ask_for`]: modern minisign
//! signs the BLAKE2b-64 pre-hash (`ED`), and the updater asks for `allow_legacy = false`, so a
//! legacy full-payload signature (`Ed`) is refused exactly as it would be in a real update.
//!
//! ## Why one `$HOME` per test
//!
//! `Layout::default_prefix` is `$HOME/.local` and `$HOME` is process-wide, so two tests in this
//! binary share a prefix the moment they overlap — and `install_and_flip` returns early, *without
//! error*, when the version is already current, so the clash shows up as a silently skipped update
//! rather than a red test. Every test gets its own `$HOME` and they take turns on a mutex.
//!
//! ## What is NOT covered here, and why
//!
//! * **`bin/jack` -> `current`.** `link_launcher` bakes the relative path
//!   `../opt/jack/current/bin/jack`, which only resolves when the prefix really is `~/.local`. These
//!   temp prefixes cannot resolve it, so the tests address `opt/jack/current/bin/jack` directly;
//!   launcher resolution keeps its own unit test in `update.rs`.
//! * **`JACK_AUTO_UPDATE`, throttling, the stale-session notice.** Those are PR C.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use blake2::digest::consts::U64;
use blake2::{Blake2b, Digest as _};
use ed25519_dalek::Signer as _;

// ---------------------------------------------------------------------------------------------
// The fixture key
// ---------------------------------------------------------------------------------------------

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/update");
/// As `minisign -G -W` lays a secret key out: 54 bytes of KDF header, then the key id at 54 and the
/// ed25519 seed at 62. [`the_fixture_key_layout_is_what_the_signer_reads`] pins those offsets so a
/// re-generated key cannot shift them and fail three tests away from the cause.
const FIXTURE_KEY: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/update/jack-update-fixture.key"
);
const FIXTURE_PUB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/update/jack-update-fixture.pub"
);

/// The fixture secret's `(key id, seed)`, parsed once per process.
///
/// The file is read, base64-decoded and sliced on every call here; three tests parse it, and a
/// shared `OnceLock` keeps the failure (if a re-generated key is malformed) to the first caller.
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

/// The fixture public key's base64 payload — the second line's payload, not the whole file, since
/// `JACK_UPDATE_PUBLIC_KEY` takes the payload alone.
fn fixture_public_key() -> String {
    let text = fs::read_to_string(FIXTURE_PUB).expect("fixture pub");
    B64.encode(
        B64.decode(text.lines().nth(1).expect("pub payload"))
            .unwrap(),
    )
}

/// Sign `data` the way minisign 2 does over a pre-hash: `ED` ‖ key id ‖ sig, plus a global signature
/// over `sig ‖ trusted comment`. The pre-hash is BLAKE2b-64, which is what the verifier recomputes.
fn sign_with(keyid: &[u8], seed: &[u8], data: &[u8]) -> String {
    let key: [u8; 32] = seed.try_into().expect("32-byte seed");
    let sk = ed25519_dalek::SigningKey::from_bytes(&key);
    let digest = Blake2b::<U64>::new().chain_update(data).finalize();
    let sig = sk.sign(&digest[..]).to_bytes();
    let trusted = "jack update test fixture";
    let global = sk.sign(&[&sig[..], trusted.as_bytes()].concat()).to_bytes();
    let mut first = b"ED".to_vec();
    first.extend_from_slice(keyid);
    // `decode` requires exactly 74 bytes of payload, so `74 - 2 - 64` = 8 is a hard constraint —
    // a wrong-width key id here would otherwise surface as an opaque "InvalidEncoding".
    assert_eq!(keyid.len(), 8, "a minisign key id is 8 bytes");
    first.extend_from_slice(&sig);
    format!(
        "untrusted comment: signature from jack update fixture key\n{}\ntrusted comment: {trusted}\n{}\n",
        B64.encode(&first),
        B64.encode(global)
    )
}

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

/// The slug the manifest must key on. Mirrors `update::platform_slug`, which the test binary cannot
/// import (jack-cli has no lib target); a copy that drifted would quietly exercise the "no artifact
/// for this platform" path instead of an update.
fn slug() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-arm64"
    } else {
        "macos-arm64"
    }
}

/// A throwaway `$HOME`, removed on drop so a failing assertion cannot strand it.
struct Home {
    dir: tempdir::TempDir,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempdir::TempDir::new("jack-update-299").expect("temp home"),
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

/// `$HOME` is process-wide, so the tests take turns. Poisoning is expected when an assertion fails
/// while the guard is held, and is recovered rather than spread to every later test.
static HOME_LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A gzipped tarball holding each `(entry, contents, mode)`.
///
/// NOTE on the binaries used: Ubuntu's coreutils are *multi-call* — they dispatch on `argv[0]`. Copied
/// in as `bin/jack` they therefore answer "unknown program 'jack'" and exit non-zero, which is fine
/// for [`failing_tarball`] but would make a keeper exit instantly. `bin/jack` is always `/bin/true`
/// (a standalone `gnutrue`, exits 0), and the live-process test adds a `sleep`-named copy that
/// really stays alive.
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
        use std::io::Write as _;
        let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();
    }
    gz
}

/// A tarball of a real binary that fails `--version` — the smoke failure every rollback test is
/// built on. `/bin/false` copied in as `bin/jack`.
fn failing_tarball() -> Vec<u8> {
    tarball(&[(
        "bin/jack",
        &fs::read("/bin/false").expect("/bin/false"),
        0o755,
    )])
}

/// A tarball of `/bin/true`: `--version` exits 0, so the smoke test passes.
fn good_tarball() -> Vec<u8> {
    tarball(&[(
        "bin/jack",
        &fs::read("/bin/true").expect("/bin/true"),
        0o755,
    )])
}

/// A tarball whose `bin/jack` passes its smoke test and which also carries `bin/sleep`, a copy that
/// genuinely stays alive when run — the keeper the live-process test needs.
fn long_running_tarball() -> Vec<u8> {
    tarball(&[
        (
            "bin/jack",
            &fs::read("/bin/true").expect("/bin/true"),
            0o755,
        ),
        (
            "bin/sleep",
            &fs::read("/bin/sleep").expect("/bin/sleep"),
            0o755,
        ),
    ])
}

/// A tarball shaped the way `scripts/release.sh` really builds it: FLAT, `jack` at the top level,
/// because `install.sh` is its other consumer and lays the prefix out itself.
fn flat_tarball() -> Vec<u8> {
    tarball(&[("jack", &fs::read("/bin/true").expect("/bin/true"), 0o755)])
}

/// A tarball with normal members plus symlink members `(path, target)` (#441).
fn tarball_with_symlinks(files: &[(&str, &[u8], u32)], links: &[(&str, &str)]) -> Vec<u8> {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        for (entry, contents, mode) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder
                .append_data(&mut header, *entry, *contents)
                .expect("append entry");
        }
        for (path, target) in links {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header
                .set_link_name_literal(target.as_bytes())
                .expect("link target fits in a header");
            builder
                .append_data(&mut header, *path, &[][..])
                .expect("append symlink");
        }
        builder.finish().expect("finish tar");
    }
    let mut gz = Vec::new();
    {
        use std::io::Write as _;
        let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::fast());
        enc.write_all(&tar_bytes).unwrap();
        enc.finish().unwrap();
    }
    gz
}

/// Publish `tarball` and a signed manifest for `version`, returning the manifest URL.
///
/// The directory is leaked rather than dropped, because the updater fetches from it after this
/// returns. The asset name carries the version so two publishes cannot collide.
fn publish(home: &Home, version: &str, tarball: &[u8]) -> String {
    publish_from_commit(
        home,
        version,
        "0123456789abcdef0123456789abcdef01234567",
        tarball,
    )
}

/// [`publish`] with the manifest's `sha` chosen by the caller — the field that names the commit the
/// artifacts were built from, which is what #774 compares against the running build.
fn publish_from_commit(home: &Home, version: &str, commit: &str, tarball: &[u8]) -> String {
    let _ = home;
    let dir = tempdir::TempDir::new("jack-update-served").expect("served dir");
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
        "sha": commit,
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

/// The served manifest path behind a `publish` URL, for tests that edit it after signing.
fn manifest_path(manifest_url: &str) -> PathBuf {
    PathBuf::from(manifest_url.trim_start_matches("file://"))
}

/// The served asset path named inside a manifest.
fn asset_path(manifest_url: &str) -> PathBuf {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(manifest_path(manifest_url)).unwrap()).unwrap();
    PathBuf::from(
        manifest["platforms"][slug()]["url"]
            .as_str()
            .unwrap()
            .trim_start_matches("file://"),
    )
}

fn jack(home: &Home, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args)
        .env("HOME", home.path())
        .env("JACK_UPDATE_PUBLIC_KEY", fixture_public_key())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A host carrying either would otherwise steer the test at the real release.
    cmd.env_remove("JACK_UPDATE_URL");
    cmd.env_remove("JACK_AUTO_UPDATE");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// ---------------------------------------------------------------------------------------------
// The verifier itself
// ---------------------------------------------------------------------------------------------

/// Pin the fixture layout the signer hardcodes: 8-byte key id at 54, 32-byte seed at 62, and a
/// `.pub` that is genuinely that seed's public half.
#[test]
fn the_fixture_key_layout_is_what_the_signer_reads() {
    let (keyid, seed) = key_parts();
    assert_eq!(keyid.len(), 8, "8-byte key id at byte 54");
    assert_eq!(seed.len(), 32, "32-byte seed at byte 62");

    let key: [u8; 32] = seed.try_into().unwrap();
    let derived = ed25519_dalek::SigningKey::from_bytes(&key).verifying_key();
    let pub_bytes = B64
        .decode(
            fs::read_to_string(FIXTURE_PUB)
                .unwrap()
                .lines()
                .nth(1)
                .unwrap(),
        )
        .unwrap();
    // `.pub` payload is `Ed` ‖ key id ‖ key, so the key itself starts at 10.
    assert_eq!(
        derived.to_bytes().as_slice(),
        &pub_bytes[10..42],
        "the fixture .pub must be the public half of the fixture secret"
    );
    assert_eq!(
        pub_bytes[2..10],
        keyid[..],
        "the .pub must carry the same key id"
    );
}

/// The shipped verifier accepts the committed signature over the committed payload.
///
/// Alone this would also pass against a stubbed-out `verify`; the refusal below is what gives it
/// teeth.
#[test]
fn the_shipped_verifier_accepts_a_committed_signature() {
    let hello = fs::read(format!("{FIXTURES}/hello.txt")).unwrap();
    let sig = fs::read_to_string(format!("{FIXTURES}/hello.txt.minisig")).unwrap();

    let key = minisign_verify::PublicKey::from_base64(&fixture_public_key()).unwrap();
    key.verify(
        &hello,
        &minisign_verify::Signature::decode(&sig).unwrap(),
        false,
    )
    .expect("the committed signature must verify against the committed payload");
}

/// The same payload signed by another key is refused.
#[test]
fn a_signature_from_another_key_is_refused() {
    let payload = b"manifest signed with a stranger's key";
    let sig = sign_with(&[0u8; 8], &[7u8; 32], payload);

    let key = minisign_verify::PublicKey::from_base64(&fixture_public_key()).unwrap();
    let err = key
        .verify(
            payload,
            &minisign_verify::Signature::decode(&sig).unwrap(),
            false,
        )
        .expect_err("a stranger's key must not verify");
    // `UnexpectedKeyId` normally; a signature is still a refusal if the ids happened to agree.
    let shown = format!("{err:?}");
    assert!(
        shown.contains("KeyId") || shown.contains("InvalidSignature"),
        "{shown}"
    );
}

/// A LEGACY (`Ed`, whole payload) signature is refused, because the updater passes
/// `allow_legacy = false`. Modern minisign pre-hashes; a verifier that accepted legacy would be
/// checking a signature over different bytes than the ones it hands the binary.
#[test]
fn the_shipped_verifier_rejects_a_legacy_signature_the_updater_does_not_ask_for() {
    let (keyid, seed) = key_parts();
    let payload = b"legacy signed payload";
    let key: [u8; 32] = seed.try_into().unwrap();
    let sk = ed25519_dalek::SigningKey::from_bytes(&key);
    // `Ed` over the payload itself, not over its pre-hash.
    let sig = sk.sign(payload).to_bytes();
    // The global signature covers `sig ‖ trusted comment` where the comment is the text AFTER the
    // literal `trusted comment: ` prefix — the verifier strips those 17 bytes before checking, so
    // signing the whole line here would produce a signature over different bytes.
    let global = sk.sign(&[&sig[..], b"legacy"].concat()).to_bytes();
    let mut first = b"Ed".to_vec();
    first.extend_from_slice(&keyid);
    first.extend_from_slice(&sig);
    let text = format!(
        "untrusted comment: legacy\n{}\ntrusted comment: legacy\n{}\n",
        B64.encode(&first),
        B64.encode(global)
    );

    let pub_key = minisign_verify::PublicKey::from_base64(&fixture_public_key()).unwrap();
    let decoded = minisign_verify::Signature::decode(&text).expect("the legacy form still decodes");
    let legacy = pub_key.verify(payload, &decoded, true);
    let strict = pub_key.verify(payload, &decoded, false);
    assert!(
        legacy.is_ok(),
        "the legacy form must verify when allowed: {legacy:?}"
    );
    assert!(
        strict.is_err(),
        "the updater refuses legacy signatures, so this must fail"
    );
}

// ---------------------------------------------------------------------------------------------
// End to end
// ---------------------------------------------------------------------------------------------

/// A signed manifest on disk installs a runnable build and one atomic flip.
#[test]
fn a_signed_update_installs_and_flips_once() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());

    let (code, stdout, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("updated to v0.2.999"),
        "the update must be reported: {stdout}"
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.999"),
        "current must point at the installed version"
    );
    assert!(
        home.version_dir("0.2.999").join("bin/jack").is_file(),
        "the binary must be unpacked"
    );
}

/// The REAL artifact is flat, so the version directory has to be shaped from it, not unpacked
/// as-is: `scripts/release.sh` lays `jack` at the top level for `install.sh`'s benefit.
#[test]
fn a_flat_artifact_is_shaped_into_a_version_directory() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &flat_tarball());

    let (code, stdout, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    let v = home.version_dir("0.2.999");
    assert!(v.join("bin/jack").is_file(), "the binary must land in bin/");
    assert!(
        !v.join("jack").exists(),
        "the flat copy must be shaped away, not left beside bin/"
    );
    assert_eq!(home.current_version().as_deref(), Some("0.2.999"));
}

/// A manifest edited after signing is refused and nothing is flipped.
#[test]
fn a_tampered_manifest_is_refused_and_nothing_flips() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());

    let path = manifest_path(&url);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace("\"version\":\"v0.2.999\"", "\"version\":\"v9.9.9\""),
    )
    .unwrap();

    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("manifest signature did not verify"),
        "the refusal must name the manifest: {stderr}"
    );
    assert_eq!(home.current_version(), None, "nothing may be flipped");
    assert!(!home.version_dir("9.9.9").exists());
}

/// A substituted tarball is refused on its OWN signature even when the digest matches.
///
/// The digest cannot catch this alone — the same host serves the bytes and the digest — so this
/// rewrites both and leaves only the signature disagreeing.
#[test]
fn a_tampered_tarball_is_refused_even_with_a_matching_digest() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());

    let manifest_file = manifest_path(&url);
    let asset_file = asset_path(&url);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_file).unwrap()).unwrap();

    let swapped = b"wholly different bytes".to_vec();
    fs::write(&asset_file, &swapped).unwrap();
    let sha: String = sha2::Sha256::digest(&swapped)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let platforms = manifest
        .get_mut("platforms")
        .and_then(|p| p.get_mut(slug()))
        .expect("the manifest must name this platform");
    platforms["sha256"] = serde_json::Value::String(sha);
    platforms["size"] = serde_json::Value::from(swapped.len() as u64);
    fs::write(&manifest_file, serde_json::to_vec(&manifest).unwrap()).unwrap();

    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("signature did not verify"),
        "the refusal must be the signature, not the digest: {stderr}"
    );
    assert_eq!(home.current_version(), None);
}

/// A truncated download is refused on the declared length before anything is unpacked.
#[test]
fn a_truncated_download_is_refused() {
    let _s = serial();
    let home = Home::new();
    let tarball = good_tarball();
    let url = publish(&home, "v0.2.999", &tarball);

    let asset_file = asset_path(&url);
    let truncated = &tarball[..tarball.len() / 2];
    fs::write(&asset_file, truncated).unwrap();

    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("download did not match the manifest"),
        "a short download must be refused by length: {stderr}"
    );
    assert_eq!(home.current_version(), None);
}

/// A build that fails its smoke test is marked bad, and the next run skips it without downloading.
///
/// The skip is the point of the marker: without it every launch after a broken release re-downloads,
/// re-flips and re-rolls-back.
#[test]
fn a_build_that_fails_its_smoke_test_is_marked_bad_and_skipped() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &failing_tarball());

    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("failed its smoke test"),
        "the refusal must name the smoke test: {stderr}"
    );
    assert_eq!(home.current_version(), None, "the flip must be undone");
    assert!(
        home.version_dir("0.2.999").join(".bad").is_file(),
        "the bad version must be marked"
    );

    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("marked bad"),
        "the second run must skip it: {stderr}"
    );
}

/// A failed smoke over a working install returns to the version that ran before, and records it.
///
/// Without a previous version the test above can only show "still nothing", which a `current` left
/// dangling would satisfy just as well.
#[test]
fn a_failed_smoke_rolls_back_to_the_version_that_ran_before() {
    let _s = serial();
    let home = Home::new();
    let first = publish(&home, "v0.2.998", &good_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &first)]);
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert_eq!(home.current_version().as_deref(), Some("0.2.998"));

    let second = publish(&home, "v0.2.999", &failing_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &second)]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.998"),
        "current must be back on the version that was running"
    );
    assert!(
        home.version_dir("0.2.998").is_dir(),
        "the good version is kept"
    );
    // Recorded before the swap, so `--rollback` still has somewhere to go after a crash.
    let recorded = fs::read_to_string(home.prefix().join("opt/jack/.previous")).unwrap();
    assert_eq!(recorded.trim(), "0.2.998");
}

/// Two launches overlapping on one prefix leave `current` resolving, not torn.
///
/// A smoke-level check that the flip survives a second process: both take the locked rename, and
/// neither may leave a dangling link or a half-written tree.
///
/// #498: the ORDERING is forced, not hoped for. The first launch is held by the `unpack` test seam
/// (`JACK498_HOLD_UNPACK`) right after its per-process staging directory exists and
/// before any tar member is written, and the test waits for the seam's `unpack-ready` sentinel —
/// a real condition, no sleep. Only then does the second launch run to completion, which takes the
/// flip and runs `gc()`. With the race present, that `gc()` collected the first launch's staging
/// tree (its name `{version}.{pid}.tmp` was accepted by `checked_version`), and the first launch
/// then continued unpacking into a directory that no longer existed — the same race that surfaces
/// as `failed to create …/versions/0.2.999.<pid>.tmp/bin` when `gc()` lands mid-unpack rather than
/// before it. The assertion below is the violated condition itself: the winner's `gc()` must not
/// remove the loser's in-progress staging tree. The hold is then released and both launches must
/// still finish cleanly.
#[test]
fn two_launches_leave_one_untorn_current() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());

    // The seam's signalling directory, outside the install prefix so its files are not versions.
    let hold = home.path().join("hold");
    fs::create_dir_all(&hold).expect("hold dir");
    let ready = hold.join("unpack-ready");
    let go = hold.join("unpack-go");

    let mut first = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("update")
        .env("HOME", home.path())
        .env("JACK_UPDATE_PUBLIC_KEY", fixture_public_key())
        .env("JACK_UPDATE_URL", &url)
        .env("JACK498_HOLD_UNPACK", &hold)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("first launch");

    // Wait for the FIRST launch to be parked mid-unpack — the staging dir exists, empty.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let staging = loop {
        if let Ok(raw) = fs::read_to_string(&ready) {
            if !raw.trim().is_empty() {
                break PathBuf::from(raw.trim());
            }
        }
        if let Ok(Some(status)) = first.try_wait() {
            panic!("the first launch exited {status} before reaching its unpack seam");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the first launch never reached its unpack seam"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(
        staging.is_dir(),
        "the held launch's staging tree must exist: {}",
        staging.display()
    );

    // The SECOND launch runs to completion while the first is parked: it unpacks, flips, smokes,
    // and — the point of this test — runs gc() on `versions/`.
    let second = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("update")
        .env("HOME", home.path())
        .env("JACK_UPDATE_PUBLIC_KEY", fixture_public_key())
        .env("JACK_UPDATE_URL", &url)
        .output()
        .expect("second launch");
    let second_err = String::from_utf8_lossy(&second.stderr);
    assert_eq!(
        second.status.code(),
        Some(0),
        "the second launch: {second_err}"
    );

    // The violated condition. `gc()` may collect versions nobody keeps, but never another launch's
    // per-process scratch: deleting it out from under a live unpack is what produced
    // `failed to create …/versions/0.2.999.<pid>.tmp/bin`.
    //
    // Snapshot it FIRST, then release the hold before asserting, so a red run cannot leave the
    // held child parked on the seam until its own 60 s bound.
    let staging_survived = staging.is_dir();
    fs::write(&go, b"go").expect("release the hold");
    let first = first.wait_with_output().expect("first completes");
    assert!(
        staging_survived,
        "the winner's gc() deleted the loser's in-progress staging tree {}: {second_err}",
        staging.display()
    );

    for (which, out) in [("first", &first), ("second", &second)] {
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "the {which} launch: {err}");
        assert!(
            !err.contains("flip lock is held"),
            "the {which} launch waited out the lock: {err}"
        );
    }
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.999"),
        "current must resolve, not dangle"
    );
    assert!(home.prefix().join("opt/jack/current/bin/jack").is_file());
    assert!(
        !staging.exists(),
        "a launch that lost the flip must clean up its own staging tree: {}",
        staging.display()
    );
}

/// An unreachable manifest is refused promptly and leaves the install alone.
///
/// Only `curl` is in the path, so a `file://` URL to a path that does not exist *is* the offline
/// case: it fails at once rather than hanging, which is the startup-latency claim.
#[test]
fn an_offline_run_refuses_and_leaves_the_install_alone() {
    let _s = serial();
    let home = Home::new();
    let missing = format!("file://{}/nope/jack-update.json", home.path().display());

    let started = std::time::Instant::now();
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &missing)]);
    let took = started.elapsed();

    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(
        stderr.contains("download failed"),
        "an unreachable manifest must be a fetch failure: {stderr}"
    );
    assert!(
        took < std::time::Duration::from_secs(10),
        "an offline run must not hang; took {took:?}"
    );
    assert_eq!(home.current_version(), None);
}

/// A live process keeps the version its `/proc` entry names, even once it is neither `current` nor
/// the recorded previous.
///
/// The keeper executes `0.2.997/bin/sleep` itself (not `bin/jack`: a coreutils multi-call binary
/// copies as `jack` and exits at once). Two further updates then move `current` to `0.3.000` and
/// `.previous` to `0.2.999`, so only the `/proc/*/exe` rule can still be keeping `0.2.997` alive —
/// which is exactly the rule under test.
#[test]
fn a_live_process_keeps_the_version_it_is_running() {
    let _s = serial();
    let home = Home::new();
    let first = publish(&home, "v0.2.997", &long_running_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &first)]);
    assert_eq!(code, Some(0), "stderr={stderr}");

    let kept = home.version_dir("0.2.997").join("bin/sleep");
    let mut keeper = Command::new(&kept)
        .arg("300")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("keep the version alive");
    // `/proc/<pid>/exe` resolves to the path we spawned, and it stays true while the process runs.
    let exe = fs::read_link(format!("/proc/{}/exe", keeper.id())).expect("keeper exe");
    assert!(
        exe.starts_with(home.version_dir("0.2.997")),
        "the keeper must be executing the kept version: {}",
        exe.display()
    );

    for v in ["v0.2.999", "v0.3.000"] {
        let url = publish(&home, v, &good_tarball());
        let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
        assert_eq!(code, Some(0), "{v}: {stderr}");
    }
    assert_eq!(home.current_version().as_deref(), Some("0.3.000"));
    assert!(
        home.version_dir("0.2.997").is_dir(),
        "a version a live process runs must survive gc"
    );
    // And the keeper is still the same live process: this is not merely a directory that happened
    // to survive because `keep` named it.
    assert!(fs::read_link(format!("/proc/{}/exe", keeper.id()))
        .unwrap()
        .starts_with(home.version_dir("0.2.997")));

    let _ = keeper.kill();
    let _ = keeper.wait();
}

/// `--rollback` returns to the recorded previous version, and the record is consumed.
#[test]
fn rollback_returns_to_the_previous_version() {
    let _s = serial();
    let home = Home::new();
    for v in ["v0.2.998", "v0.2.999"] {
        let url = publish(&home, v, &good_tarball());
        let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
        assert_eq!(code, Some(0), "{v}: {stderr}");
    }
    assert_eq!(home.current_version().as_deref(), Some("0.2.999"));

    let (code, stdout, stderr) = jack(&home, &["update", "--rollback"], &[]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("rolled back to 0.2.998"), "{stdout}");
    assert_eq!(home.current_version().as_deref(), Some("0.2.998"));

    let (code, _, stderr) = jack(&home, &["update", "--rollback"], &[]);
    assert_eq!(code, Some(1), "stderr={stderr}");
    assert!(stderr.contains("no previous version"), "{stderr}");
}

/// The version token the shipped binary's `--version` prints: `0.2.3933` from
/// `jack 0.2.3933 (unknown)`.
///
/// The `--check` report must name the SAME build version (gap 3); reading it from the binary
/// rather than assuming `CARGO_PKG_VERSION` is what lets the test tell the two apart whenever the
/// build carries a derived stamp (for example a `JACK_BUILD_VERSION` invocation).
fn stamped_version() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--version")
        .output()
        .expect("run jack --version");
    assert!(out.status.success(), "`jack --version` failed");
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    assert!(
        version.split('.').count() == 3 && version.chars().all(|c| c.is_ascii_digit() || c == '.'),
        "`--version` must print `jack MAJOR.MINOR.PATCH ...`, got {text:?}"
    );
    version
}

/// `version` with its PATCH field bumped by one: a version that is strictly newer than the build
/// regardless of what stamp `--version` carries. Every field is numeric because `stamped_version`
/// asserted the derived shape.
fn one_patch_newer(version: &str) -> String {
    let mut parts: Vec<u64> = version
        .split('.')
        .map(|p| p.parse().expect("numeric patch"))
        .collect();
    assert_eq!(parts.len(), 3, "derived version is MAJOR.MINOR.PATCH");
    *parts.last_mut().unwrap() += 1;
    format!("{}.{}.{}", parts[0], parts[1], parts[2])
}

/// The `jack: running <version>` line a `--check` report prints.
fn running_line(stdout: &str) -> &str {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("jack: running "))
        .unwrap_or_default()
}

/// `--check` reports the layout and never installs.
#[test]
fn check_reports_without_installing() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());

    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("no versioned install yet"), "{stdout}");
    assert!(
        !home.version_dir("0.2.999").exists(),
        "--check must not install"
    );
    assert_eq!(home.current_version(), None);
}

/// #299 gap 2: `--check` with a validly signed manifest advertising a NEWER version says so —
/// naming the version — and still installs nothing.
#[test]
fn check_reports_a_newer_version_as_available_without_installing() {
    let _s = serial();
    let home = Home::new();
    let newer = one_patch_newer(&stamped_version());
    let url = publish(&home, &format!("v{newer}"), &good_tarball());

    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("newer") && stdout.contains(&newer),
        "the check must name the newer version {newer}: {stdout}"
    );
    assert!(stdout.contains("available"), "{stdout}");
    assert!(
        !home.version_dir(&newer).exists(),
        "--check must not install the newer version"
    );
    assert_eq!(
        home.current_version(),
        None,
        "--check must not flip current"
    );
}

/// #299 gap 2: a signed manifest that is NOT newer than the running build reports up to date, not
/// an update — `v0.0.1` is older than any derived build.
#[test]
fn check_reports_an_older_manifest_as_up_to_date() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.0.1", &good_tarball());

    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("up to date"),
        "an older manifest must read as up to date: {stdout}"
    );
    assert!(
        !stdout.contains("newer") || !stdout.contains("0.0.1 available"),
        "an older manifest must not be offered: {stdout}"
    );
    assert!(!home.version_dir("0.0.1").exists());
}

/// #299 gap 2: a manifest at the SAME version as the running build is up to date.
#[test]
fn check_reports_the_same_version_as_up_to_date() {
    let _s = serial();
    let home = Home::new();
    let running = stamped_version();
    let url = publish(&home, &format!("v{running}"), &good_tarball());

    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("up to date"),
        "the same version must read as up to date: {stdout}"
    );
    assert_eq!(home.current_version(), None);
}

/// #299 gap 2: a check that cannot COMPLETE — unreachable mirror or a tampered (badly signed)
/// manifest — reports the check as unverified and NEVER claims the install is up to date.
#[test]
fn check_reports_an_unreachable_manifest_as_unverified() {
    let _s = serial();
    let home = Home::new();
    let missing = format!("file://{}/nope/jack-update.json", home.path().display());

    let (code, stdout, stderr) = jack(
        &home,
        &["update", "--check"],
        &[("JACK_UPDATE_URL", &missing)],
    );
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("could not complete"),
        "an unreachable manifest must not read as an answer: {stdout}"
    );
    assert!(
        stdout.contains("unverified"),
        "the check must say its answer is unverified: {stdout}"
    );
    assert!(
        !stdout.contains("up to date"),
        "a failed check must not claim up to date: {stdout}"
    );
}

/// #299 gap 2: a tampered manifest fails the signature and `--check` calls it unverified rather
/// than trusting the version it advertises (or claiming up to date).
#[test]
fn check_reports_a_bad_signature_as_unverified() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());
    let path = manifest_path(&url);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace("\"version\":\"v0.2.999\"", "\"version\":\"v9.9.9\""),
    )
    .unwrap();

    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("could not complete") && stdout.contains("signature"),
        "a bad signature must be reported as the reason: {stdout}"
    );
    assert!(
        !stdout.contains("up to date"),
        "an unverified manifest must not read as up to date: {stdout}"
    );
    assert!(
        !stdout.contains("newer") || !stdout.contains("9.9.9"),
        "a tampered version must not be offered: {stdout}"
    );
    assert!(!home.version_dir("9.9.9").exists());
}

/// #299 gap 3: the version `--check` prints as "running" is the STAMPED build version — the same
/// token `jack --version` carries — not the frozen `CARGO_PKG_VERSION` literal.
#[test]
fn check_reports_the_stamped_build_version_not_the_manifest_literal() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.0.1", &good_tarball());
    let stamped = stamped_version();

    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert_eq!(
        running_line(&stdout),
        stamped,
        "`--check` must report the same version `--version` stamps: {stdout}"
    );
}

/// A version already current is a successful no-op — and does not re-download.
///
/// The served tarball is deleted before the second run, so succeeding proves the skip rather than
/// merely that it succeeded twice.
#[test]
fn an_already_current_version_is_a_no_op() {
    let _s = serial();
    let home = Home::new();
    let url = publish(&home, "v0.2.999", &good_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stderr={stderr}");

    fs::remove_file(asset_path(&url)).unwrap();

    let (code, stdout, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(stdout.contains("updated to v0.2.999"), "{stdout}");
}

/// A manifest OLDER than what is installed is refused rather than installed, so a stale mirror
/// cannot walk the install backwards. The refused tarball is a DIFFERENT build, so "nothing
/// happened" is proven by the version rather than by the download being reused.
#[test]
fn an_older_manifest_is_refused_as_a_downgrade() {
    let _s = serial();
    let home = Home::new();
    let newer = publish(&home, "v0.2.999", &good_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &newer)]);
    assert_eq!(code, Some(0), "stderr={stderr}");

    let older = publish(&home, "v0.2.998", &good_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &older)]);
    assert_eq!(code, Some(1), "an older manifest must fail: {stderr}");
    assert!(stderr.contains("not newer"), "{stderr}");
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.999"),
        "the installed version must not move"
    );
    assert!(
        !home.version_dir("0.2.998").exists(),
        "the older build must not be unpacked"
    );
}

/// #439: a validly signed manifest whose `version` is `..` is refused by the updater before any
/// filesystem use, so the installed version tree and `current` stay intact and nothing is deleted.
#[test]
fn a_manifest_version_that_escapes_the_version_tree_is_refused() {
    let _s = serial();
    let home = Home::new();
    let good = publish(&home, "v0.2.999", &good_tarball());
    let (code, _, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &good)]);
    assert_eq!(code, Some(0), "stderr={stderr}");
    assert_eq!(home.current_version().as_deref(), Some("0.2.999"));

    let installed = home.version_dir("0.2.999").join("bin/jack");
    assert!(
        installed.is_file(),
        "precondition: the good build is installed"
    );

    // Signed with the real fixture key, so this is not a signature failure.
    let hostile = publish(&home, "..", &good_tarball());
    let (code, _stdout, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &hostile)]);
    assert_eq!(code, Some(1), "a hostile version must fail: {stderr}");
    assert!(
        stderr.contains("invalid version"),
        "the refusal must name the invalid version: {stderr}"
    );
    assert!(
        installed.is_file(),
        "the installed version tree must not be deleted"
    );
    assert_eq!(
        home.current_version().as_deref(),
        Some("0.2.999"),
        "current must not move"
    );
    assert!(
        home.version_dir("0.2.999").is_dir(),
        "the installed version directory must survive"
    );
}

/// #441: a signed tarball with a symlink entry pointing outside the staging tree is refused, the
/// outside target is untouched, and no version dir or `current` is created.
#[test]
fn a_tarball_with_an_escaping_symlink_is_refused() {
    let _s = serial();
    let home = Home::new();
    let outside = tempdir::TempDir::new("jack-update-outside").expect("outside dir");
    let escaped_dir = outside.path().join("escaped-dir");
    let escaped_file = outside.path().join("escaped-file");

    let evil = tarball_with_symlinks(
        &[(
            "bin/jack",
            &fs::read("/bin/true").expect("/bin/true"),
            0o755,
        )],
        &[
            ("lib/jack", escaped_dir.to_str().expect("utf-8 path")),
            ("bin/jack-hunch", escaped_file.to_str().expect("utf-8 path")),
        ],
    );
    let url = publish(&home, "v0.2.999", &evil);

    let (code, _stdout, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(1), "the escaping tarball must fail: {stderr}");
    assert!(
        stderr.contains("unsafe symlink") && stderr.contains("leaves the staging tree"),
        "the refusal must name the escaping symlink: {stderr}"
    );
    assert!(
        !escaped_dir.exists(),
        "the outside directory must not be created"
    );
    assert!(
        !escaped_file.exists(),
        "the outside file must not be created"
    );
    assert_eq!(home.current_version(), None, "nothing may be flipped");
    assert!(
        !home.version_dir("0.2.999").exists(),
        "no version directory may be published"
    );
}

/// #441: a symlink whose target stays INSIDE the staging tree is allowed, since release artifacts
/// may carry relative internal links.
#[test]
fn a_tarball_with_an_internal_symlink_is_accepted() {
    let _s = serial();
    let home = Home::new();
    let good = tarball_with_symlinks(
        &[(
            "bin/jack",
            &fs::read("/bin/true").expect("/bin/true"),
            0o755,
        )],
        &[("bin/jack-alias", "jack")],
    );
    let url = publish(&home, "v0.2.999", &good);

    let (code, stdout, stderr) = jack(&home, &["update"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    let alias = home.version_dir("0.2.999").join("bin/jack-alias");
    assert!(fs::symlink_metadata(&alias)
        .expect("internal symlink kept")
        .file_type()
        .is_symlink());
}

/// The commit this test binary's own `--version` stamp names, or `None` when it recorded none.
///
/// The stamp is a BUILD INPUT (`JACK_BUILD_COMMIT`), baked in at compile time, so a build without it
/// prints `unknown` and the commit half of #774 is untestable against it. Same extractor shape as
/// the updater's: the first parenthesised token that is all hex and long enough to be a sha.
fn stamped_commit() -> Option<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--version")
        .output()
        .expect("run jack --version");
    assert!(out.status.success(), "`jack --version` failed");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.match_indices('(')
        .filter_map(|(i, _)| text[i + 1..].split_once(')'))
        .filter_map(|(inner, _)| inner.split_whitespace().next())
        .find(|token| token.len() >= 7 && token.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
}

/// #774: the report must not call the RUNNING commit "newer" — the issue is a fresh prefix, so the
/// ledger line says `no versioned install yet` and the verdict used to say "newer" anyway.
///
/// A `main-<sha>` offer outranks every numeric version by CHANNEL alone (`is_newer`: `(true, false)
/// => true`), and a running build is always NAMED by a numeric version (#700), so re-offering the
/// commit already running read as an update. The manifest's `sha` is the field that settles it: equal
/// to the running commit is up to date, a different one is genuinely newer.
#[test]
fn check_reports_the_running_commit_offered_as_main_as_up_to_date() {
    let _s = serial();
    let home = Home::new();
    let Some(full) = stamped_commit() else {
        // Unbindable build (no `JACK_BUILD_COMMIT`): the channel verdict is the documented
        // fallback, so this asserts that half rather than silently passing on nothing.
        let url = publish_from_commit(
            &home,
            "main-c07868e852c6",
            "c07868e852c643e0d097b4eba3da0f3598b168a8",
            &good_tarball(),
        );
        let (code, stdout, stderr) =
            jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
        assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
        assert!(
            stdout.contains("newer"),
            "a build with no recorded commit keeps the channel verdict: {stdout}"
        );
        return;
    };

    // The issue's own shape: the offer carries the SHORT sha (`main-<sha12>`), the stamp the full
    // one. A prefix comparison is what has to match these.
    let short = &full[..full.len().min(12)];
    let url = publish_from_commit(&home, &format!("main-{short}"), &full, &good_tarball());
    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("no versioned install yet"),
        "precondition: this is the fresh-prefix case of the issue: {stdout}"
    );
    assert!(
        stdout.contains("up to date"),
        "the commit that is already running must read as up to date, not as an update: {stdout}"
    );
    assert!(
        !stdout.contains("available"),
        "nothing may be offered for the running commit: {stdout}"
    );
    assert_eq!(
        home.current_version(),
        None,
        "--check must still not install"
    );

    // A DIFFERENT commit on the same channel is still an offer.
    let other = "0000000000000000000000000000000000000000";
    let url = publish_from_commit(&home, "main-000000000000", other, &good_tarball());
    let (code, stdout, stderr) = jack(&home, &["update", "--check"], &[("JACK_UPDATE_URL", &url)]);
    assert_eq!(code, Some(0), "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("newer") && stdout.contains("main-000000000000"),
        "a different commit must still be offered: {stdout}"
    );
}
