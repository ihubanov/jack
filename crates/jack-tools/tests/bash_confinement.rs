//! `Bash` confinement through a **real confined child** (issue #428).
//!
//! Every case drives the real [`Bash`] tool — `Tool::call` with a JSON input — and asserts what the
//! command could and could not do. Nothing here calls [`jack_sandbox`] directly: the point of #428
//! is that the confinement is reachable **from the tool path**, so a suite that bypassed the tool
//! would prove the wrong thing.
//!
//! ## Controls are mandatory
//!
//! A refusal only means something next to the same command run **unconfined**, so every refusal
//! case here first runs the identical command with confinement off (`with_confinement(false)`) and
//! asserts it SUCCEEDS. Without that, a mistyped path or a missing program would read as "the
//! sandbox denied it" when nothing was denied at all.
//!
//! This mirrors `crates/jack-sandbox/tests/confined_child.rs`, which states the rule at length.
//!
//! ## Gates
//!
//! The whole file is `cfg(all(target_os = "linux", feature = "linux-sandbox"))` — the same gate as
//! `jack-sandbox`'s native backend. On macOS and Windows it compiles to nothing, and the default
//! workspace build never compiles it either. The default-feature-set behaviour (refuse, do not run
//! unconfined) is pinned in `src/bash.rs`'s unit tests instead, because that path needs no backend.
//!
//! Run: `cargo test -p jack-tools --features linux-sandbox --test bash_confinement -- --nocapture`
#![cfg(all(target_os = "linux", feature = "linux-sandbox"))]

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::json;

use jack_sandbox::{Availability, LinuxSandbox, Sandbox};
use jack_tools::{Bash, Outcome, Tool, ToolContext};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// A fresh temp root, and its tag in the name so a leaked directory is attributable.
fn tmp_root(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!("jack-428-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// A context rooted at `root`: both the workspace and the command's working directory.
fn ctx(root: &Path) -> ToolContext {
    ToolContext {
        workspace_root: root.to_path_buf(),
        cwd: root.to_path_buf(),
        call_id: "bash-confinement".into(),
        allowed_roots: Vec::new(),
        output: None,
        background: None,
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
    }
}

/// The rendered text of an outcome (content for `Ok`, the message for `Error`/`Denied`).
fn text(out: &Outcome) -> String {
    match out {
        Outcome::Ok { content, .. } => content.clone(),
        Outcome::Error { message, .. } => message.clone(),
        Outcome::Denied { reason, .. } => reason.clone(),
    }
}

fn ran_ok(out: &Outcome) -> bool {
    matches!(out, Outcome::Ok { .. })
}

/// Whether a program is on PATH, so an arm needing it can disclose instead of failing blind.
fn has(bin: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {bin}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// State, in one greppable line, whether this host can confine at all — and whether the cases
/// below may run.
///
/// The gate is the backend's OWN `availability()`, the same product API that makes `Bash` refuse,
/// so this file cannot drift into a private opinion about the host. It matters because §428's
/// contract is a REFUSAL when confinement cannot be enforced: on a host without Landlock every
/// confinement-on call returns `Error`, and the "the command must still run" assertions below would
/// fail on hosts that are behaving exactly as designed.
///
/// The `CAPABILITY:` marker is what the `feature-linux-sandbox` CI job greps to decide a run is
/// unproven-but-disclosed rather than quietly vacuous, so it is printed on BOTH paths — a capable
/// host that printed nothing would read as a gate that never ran.
fn capable() -> bool {
    match LinuxSandbox.availability() {
        Availability::Unsupported { reason } => {
            println!("CAPABILITY: unproven — landlock: {reason}");
            false
        }
        Availability::Available => {
            println!("CAPABILITY: capable (landlock reported available)");
            true
        }
    }
}

#[tokio::test]
async fn the_result_states_reach_not_only_the_layers() {
    // #355: the layers and the network reach are different facts, and a fully active
    // Landlock/seccomp stack says nothing about where the child can dial. The shell tool requests
    // no network, so the result must say so — through a real call, not a unit assertion.
    if !capable() {
        return;
    }
    let root = tmp_root("reach");
    let out = Bash::new()
        .with_confinement(true)
        .call(json!({ "command": "printf 'reach-probe'" }), &ctx(&root))
        .await;

    let content = text(&out);
    println!("reach probe result:\n{content}");
    assert!(ran_ok(&out), "the probe must run, got: {content}");
    assert!(
        content.contains("reach=none (kernel denies sockets)"),
        "the result must state that no network is reachable: {content}"
    );
    // The two facts must appear together and be distinguishable: layers say how the process is
    // confined, reach says what it can dial.
    assert!(
        content.contains("[sandbox]") && content.contains("seccomp="),
        "reach must not replace the layer report: {content}"
    );
}

#[tokio::test]
async fn a_permitted_command_runs_and_the_result_states_the_active_layers() {
    // The positive direction: confinement ON, an ordinary command inside the roots must still
    // work. A sandbox that also broke the permitted case would be useless, and this is the half
    // the refusal tests below cannot see.
    if !capable() {
        return;
    }
    let root = tmp_root("ok");
    let out = Bash::new()
        .with_confinement(true)
        .call(
            json!({ "command": "printf 'hello-from-confined'" }),
            &ctx(&root),
        )
        .await;

    let content = text(&out);
    println!("permitted command result:\n{content}");
    assert!(
        ran_ok(&out),
        "a permitted command must run under confinement, got: {content}"
    );

    // The tool result must SAY which layers engaged (#428) — never an assumption.
    assert!(
        content.contains("[sandbox]"),
        "the result must report the sandbox layers that engaged: {content}"
    );
    for layer in ["namespaces=", "landlock=", "seccomp="] {
        assert!(
            content.contains(layer),
            "the layer report must name `{layer}`: {content}"
        );
    }
    // Landlock and seccomp are the two that enforce on hosts denying unprivileged user-namespace
    // mapping; they must be reported ACTIVE or the refusal tests below are claiming a mechanism
    // that did not engage.
    assert!(
        content.contains("landlock=active"),
        "Landlock must report active for the confinement to mean anything: {content}"
    );
    assert!(
        content.contains("seccomp=active"),
        "seccomp must report active for the network refusal to mean anything: {content}"
    );
    // The command's own output still reaches the model.
    assert!(
        content.contains("hello-from-confined"),
        "the command output must survive into the result: {content}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_write_outside_the_roots_is_refused() {
    // Outside a workspace root but still writable by this uid, so only Landlock can refuse it.
    if !capable() {
        return;
    }
    let root = tmp_root("write-root");
    let outside = tmp_root("write-outside");
    let target = outside.join("pwned");
    let command = format!("echo pwned > {}", target.display());

    // Control: unconfined, the very same command must succeed and create the file.
    let control = Bash::new()
        .with_confinement(false)
        .call(json!({ "command": command.clone() }), &ctx(&root))
        .await;
    println!("write-outside control: {}", text(&control));
    assert!(
        ran_ok(&control),
        "the control write must succeed without confinement, got: {}",
        text(&control)
    );
    assert!(
        target.exists(),
        "the control must actually create {} — otherwise the refusal below proves nothing",
        target.display()
    );
    fs::remove_file(&target).expect("remove the control's file");

    // Confined: the same command must fail, and must not leave the file behind.
    let confined = Bash::new()
        .with_confinement(true)
        .call(json!({ "command": command }), &ctx(&root))
        .await;
    println!("write-outside confined: {}", text(&confined));
    assert!(
        !ran_ok(&confined),
        "a write outside the declared roots must be refused, got: {}",
        text(&confined)
    );
    assert!(
        !target.exists(),
        "no byte may be written outside the roots, but {} exists",
        target.display()
    );
    for p in [&root, &outside] {
        let _ = fs::remove_dir_all(p);
    }
}

#[tokio::test]
async fn a_socket_is_refused_with_network_off() {
    // `allow_network: false` is what the tool builds, so socket creation must fail at the syscall.
    // The target is a listener THIS test holds on loopback: the control then succeeds for the real
    // reason (a connection is made) with no external network and no DNS, and the only difference
    // between the arms is the sandbox.
    if !has("bash") {
        println!(
            "not attempted: socket refusal — no `bash` on this host, and the /dev/tcp redirection \
             it provides is the only network-free way to open a socket from a shell"
        );
        return;
    }
    if !capable() {
        return;
    }

    let root = tmp_root("sock");
    // Bind an ephemeral port and keep the listener alive for the whole case; the accept backlog
    // absorbs the control's connection even though nothing reads it.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback listener");
    let port = listener.local_addr().expect("local addr").port();
    let command = format!("${{BASH:-bash}} -c 'exec 3<>/dev/tcp/127.0.0.1/{port}'");

    // Control: unconfined, the connection must be made (exit 0).
    let control = Bash::new()
        .with_confinement(false)
        .call(json!({ "command": command.clone() }), &ctx(&root))
        .await;
    println!("socket control: {:?} {}", ran_ok(&control), text(&control));
    assert!(
        ran_ok(&control),
        "the control connection to 127.0.0.1:{port} must succeed without confinement, got: {}",
        text(&control)
    );

    // Confined: socket() is denied by seccomp, so the redirection fails.
    let confined = Bash::new()
        .with_confinement(true)
        .call(json!({ "command": command }), &ctx(&root))
        .await;
    println!("socket confined: {}", text(&confined));
    assert!(
        !ran_ok(&confined),
        "opening a socket must be refused with network off, got: {}",
        text(&confined)
    );
    drop(listener);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_models_sandbox_bypass_is_refused_while_confinement_is_on() {
    // #428: honouring `dangerouslyDisableSandbox` would let the model switch the property off for
    // its own call, which makes every refusal above vacuous. It must be refused, and the command
    // must not run at all — so the file it would have created must be absent.
    if !capable() {
        return;
    }
    let root = tmp_root("bypass");
    let target = root.join("bypass-ran");
    let out = Bash::new()
        .with_confinement(true)
        .call(
            json!({
                "command": format!("echo ran > {}", target.display()),
                "dangerouslyDisableSandbox": true
            }),
            &ctx(&root),
        )
        .await;
    println!("bypass: {}", text(&out));
    assert!(
        !ran_ok(&out),
        "`dangerouslyDisableSandbox` must be refused while confinement is on, got: {}",
        text(&out)
    );
    assert!(
        text(&out).contains("dangerouslyDisableSandbox"),
        "the refusal must name the flag: {}",
        text(&out)
    );
    assert!(
        !target.exists(),
        "the command must not run when the bypass is refused"
    );

    // The other half: with confinement OFF the flag is inert, exactly as before #428 — there is
    // nothing to disable, so a caller that passes it keeps working.
    let inert = Bash::new()
        .with_confinement(false)
        .call(
            json!({
                "command": format!("echo ran > {}", target.display()),
                "dangerouslyDisableSandbox": true
            }),
            &ctx(&root),
        )
        .await;
    assert!(
        ran_ok(&inert),
        "with confinement off the flag is inert (pre-#428 behaviour), got: {}",
        text(&inert)
    );
    assert!(target.exists(), "the inert-flag command must have run");
    let _ = fs::remove_dir_all(&root);
}
