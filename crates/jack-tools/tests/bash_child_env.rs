//! #385: tool children must not inherit secret-bearing variables.
//!
//! The defect: a `Bash` child’s environment is the session’s environment, so `env` printed
//! `JACK_API_KEY`, `JACK_EMBED_API_KEY`, `SAGE_AGENT_KEY` and the signing key straight into the
//! tool result the model reads. These cases drive the real `Bash` and `Monitor` tools (`Tool::call`)
//! and assert what the child actually received.
//!
//! The default is **strip**: every secret-bearing name the parent holds is absent from the child.
//! The operator’s escape hatch is `JACK_CHILD_ENV_ALLOW=NAME,NAME2`, which lets the *named*
//! variables through and no others.
//!
//! Run: `cargo test -p jack-tools --test bash_child_env`
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use serde_json::json;

use jack_tools::{Bash, MonitorEvent, MonitorSink, MonitorTool, Outcome, Tool, ToolContext};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// Serialises the env mutations: `std::env::set_var` is process-wide and cargo runs the rows of one
/// binary in parallel, so a row that leaves `JACK_CHILD_ENV_ALLOW` set would be read by another.
///
/// A tokio lock, not a std one: the guard is held across `Tool::call`'s `.await`, and a
/// `std::sync::MutexGuard` held across an await is `clippy::await_holding_lock`.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A fresh temp root for one case.
fn tmp_root(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!("jack-385-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn ctx(root: &Path) -> ToolContext {
    ToolContext {
        workspace_root: root.to_path_buf(),
        cwd: root.to_path_buf(),
        call_id: "bash-child-env".into(),
        allowed_roots: Vec::new(),
        output: None,
        background: None,
        interviewer: None,
        cancelled: None,
        scratch_tmpdir: None,
        shim_path: None,
    }
}

fn text(out: &Outcome) -> String {
    match out {
        Outcome::Ok { content, .. } => content.clone(),
        Outcome::Error { message, .. } => message.clone(),
        Outcome::Denied { reason, .. } => reason.clone(),
    }
}

/// The secrets this session is holding — set in the parent, asserted absent from every child.
///
/// `AWS_ACCESS_KEY_ID` and `GOOGLE_APPLICATION_CREDENTIALS` are the two shapes the security review
/// of #541 found unmatched (see `child_env::is_secret_bearing`'s `_KEY_ID` / `_CREDENTIALS` rule):
/// their names carry no `_KEY` suffix and no `_`-delimited `CREDENTIAL` segment.
const SECRETS: [(&str, &str); 7] = [
    ("JACK_API_KEY", "jack-secret-value"),
    ("JACK_EMBED_API_KEY", "embed-secret-value"),
    ("JACK_UPDATE_SIGNING_KEY", "signing-secret-value"),
    ("SAGE_AGENT_KEY", "sage-secret-value"),
    ("DEEPSEEK_API_KEY", "deepseek-secret-value"),
    ("AWS_ACCESS_KEY_ID", "AKIAEXAMPLEKEYID"),
    (
        "GOOGLE_APPLICATION_CREDENTIALS",
        "/tmp/gcp-credentials-secret-value.json",
    ),
];

/// Run `env` through the real `Bash` tool and return the child's environment as text.
async fn run_env_in_bash(root: &Path) -> String {
    let out = Bash::new()
        .with_confinement(false)
        .call(json!({ "command": "env" }), &ctx(root))
        .await;
    assert!(
        matches!(out, Outcome::Ok { .. }),
        "the `env` command must run, got: {}",
        text(&out)
    );
    text(&out)
}

/// The RED case: with the secrets in the parent environment, a `Bash` child printing its
/// environment shows NONE of them.
#[tokio::test]
async fn a_bash_child_never_inherits_a_secret_bearing_variable() {
    let _guard = ENV_LOCK.lock().await;
    std::env::remove_var("JACK_CHILD_ENV_ALLOW");
    for (name, value) in SECRETS {
        std::env::set_var(name, value);
    }
    let root = tmp_root("bash-default");
    let content = run_env_in_bash(&root).await;
    for (name, value) in SECRETS {
        assert!(
            !content.contains(name),
            "the child printed {name} in its environment:\n{content}"
        );
        assert!(
            !content.contains(value),
            "the child printed the VALUE of {name} (under any name):\n{content}"
        );
    }
    // The child still needs a usable environment — the strip must not be an env_clear().
    assert!(
        content.contains("PATH="),
        "the child must keep its normal environment (PATH):\n{content}"
    );
    for (name, _) in SECRETS {
        std::env::remove_var(name);
    }
}

/// `JACK_CHILD_ENV_ALLOW=NAME` lets exactly the named variable through, and no other secret.
#[tokio::test]
async fn the_allow_list_lets_a_named_secret_variable_through() {
    let _guard = ENV_LOCK.lock().await;
    for (name, value) in SECRETS {
        std::env::set_var(name, value);
    }
    std::env::set_var("JACK_CHILD_ENV_ALLOW", "JACK_API_KEY");
    let root = tmp_root("bash-allow");
    let content = run_env_in_bash(&root).await;
    assert!(
        content.contains("JACK_API_KEY=jack-secret-value"),
        "the allow-listed variable must reach the child:\n{content}"
    );
    for (name, value) in SECRETS {
        if name == "JACK_API_KEY" {
            continue;
        }
        assert!(
            !content.contains(name),
            "the allow-list must not widen: {name} must still be stripped:\n{content}"
        );
        assert!(
            !content.contains(value),
            "the value of {name} leaked under another name:\n{content}"
        );
    }
    std::env::remove_var("JACK_CHILD_ENV_ALLOW");
    for (name, _) in SECRETS {
        std::env::remove_var(name);
    }
}

/// A `Monitor` script is a tool child too: its output file must hold no secret-bearing variable.
#[tokio::test(flavor = "multi_thread")]
async fn a_monitor_child_never_inherits_a_secret_bearing_variable() {
    let _guard = ENV_LOCK.lock().await;
    std::env::remove_var("JACK_CHILD_ENV_ALLOW");
    for (name, value) in SECRETS {
        std::env::set_var(name, value);
    }
    let root = tmp_root("monitor");

    #[derive(Default)]
    struct Collector(Mutex<Vec<MonitorEvent>>);
    impl MonitorSink for Collector {
        fn output_dir(&self) -> PathBuf {
            std::env::temp_dir().join(format!("jack-385-monitor-{}", std::process::id()))
        }
        fn event(&self, event: MonitorEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    let sink = std::sync::Arc::new(Collector::default());
    let tool = MonitorTool::new(sink.clone())
        .with_confinement(false)
        // A test does not wait the production 5 s window for each sample.
        .with_sample_interval(std::time::Duration::from_millis(50));
    let out = tool
        .call(
            json!({ "command": "env", "description": "dump env", "timeoutSeconds": 30 }),
            &ctx(&root),
        )
        .await;
    assert!(
        matches!(out, Outcome::Ok { .. }),
        "Monitor must arm, got: {}",
        text(&out)
    );

    // Wait for the terminal event, then read the job's complete output file.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut output_path: Option<PathBuf> = None;
    loop {
        if let Some(terminal) = sink.0.lock().unwrap().iter().find(|e| e.is_terminal()) {
            output_path = Some(terminal.output_path.clone());
            break;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let path = output_path.expect("the monitor job must finish within the bound");
    let content = std::fs::read_to_string(&path).expect("the job output file is readable");
    for (name, value) in SECRETS {
        assert!(
            !content.contains(name),
            "the monitor child printed {name}:\n{content}"
        );
        assert!(
            !content.contains(value),
            "the monitor child printed the value of {name}:\n{content}"
        );
    }
    assert!(
        content.contains("PATH="),
        "the child kept a usable env:\n{content}"
    );
    for (name, _) in SECRETS {
        std::env::remove_var(name);
    }
}
