//! Policy floor: refuse a **read of a credential store** (issue #438).
//!
//! A stored token lives on disk in a well-known file — `~/.git-credentials`, `~/.netrc`, the
//! `gh`/`glab`/`docker` config — in plain text. The `Read`/`Grep`/`Glob` tools and a `Bash`
//! reader (`cat`, `head`, `grep`, …) all put that text into a tool result, and a tool result is
//! re-sent to the model on every later request of the session. So reading one is not a matter of
//! judgement: it is refused by policy before the tool runs.
//!
//! This is the **policy** half of the same door the shipped `credential-file-guard.sh`
//! `PreToolUse` hook (#430) closes: the hook inspects the tool input at the hook seam; this is a
//! [`PermissionEngine`] decorator, so the refusal travels the ordinary `Decision::Deny` path
//! (`ToolRuntime` never reaches the tool) with a reason that names the rule and the store class.
//! It follows the shape of the sibling decorators ([`crate::ReadOnlyBashEngine`],
//! [`crate::VerificationBashEngine`]): it inspects `request.input`, returns `Deny` with a reason
//! for the cases it owns, and **defers every other request to the inner engine unchanged**.
//!
//! ## What is a credential store (the deny set)
//!
//! - `$HOME/.git-credentials`, `$HOME/.netrc` (and Windows `_netrc`);
//! - the `gh` hosts file and the `~/.config/gh` directory;
//! - the `glab` config and the `~/.config/glab-cli` directory;
//! - the `docker` config (`~/.docker/config.json` and the `~/.docker` directory);
//! - a **token-like file under `~/.config/**`** — a basename carrying `token`, `secret`,
//!   `credential`, `passw`, `apikey`/`api-key`, or `keyring` — and the `~/.config` tree itself,
//!   because a search rooted there would read whatever token-like file it holds.
//!
//! Matching is case-insensitive and path-suffix based, so an absolute path (`/tmp/u/.netrc`)
//! and the `~`-spelled form are both recognised. The guard never expands or opens the path; it
//! matches the **string** the model supplied.
//!
//! ## Declared limits (not invented)
//!
//! This inspects the tool-input STRING only, exactly like the #430 hook it mirrors: an indirect
//! read through a script (`./dump.sh`), a symlink, or a reader outside its set is not visible.
//! It is a policy floor over the common mistake, not a kernel boundary — the control remains
//! procedural: the fleet keeps its secret in a 0600 `curl -K` config and passes only its PATH.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::{DangerousPattern, Decision, PermissionContext, PermissionEngine, PermissionRequest};

/// The stable rule id that prefixes every refusal, so a lane can tell this floor apart from a
/// mode/rule denial and knows which rule fired.
pub const CREDENTIAL_STORE_DENIAL_PREFIX: &str = "credential-store-guard";

/// The refusal text. It names the rule and the reason (a credential store) and points at the
/// supported route, without echoing any file content — the guard never reads the file.
pub const CREDENTIAL_STORE_DENIAL_REASON: &str =
    "credential-store-guard: this is a read of a credential store, denied by policy (#438). The \
     file holds a stored token or password in plain text; reading it would put the secret in the \
     transcript and in every later request. Use the provided GitLab helper (or the fleet's 0600 \
     curl -K config, passing only its PATH) instead. No file contents were read.";

/// The refusal text for a read of a PROCESS ENVIRONMENT (`/proc/<pid>/environ`, `ps e`) — the
/// #750 deny set. Kept separate from the credential-store text because the cause and the safe
/// route differ: there is no file to open, and the supported answer is a presence CHECK that
/// prints no value.
pub const PROCESS_ENV_DENIAL_REASON: &str =
    "credential-store-guard: this is a read of a process environment, denied by policy (#750). \
     /proc/<pid>/environ (and `ps e`, `ps auxe`) is a NUL-separated dump of EVERY variable the \
     target process inherited, so reading it puts the whole environment into the transcript and \
     into every later request. To test ONE variable without printing it, use a presence check \
     such as `test -n \"$VAR\"`, which reports only the exit status. No environment was read.";

/// A [`PermissionEngine`] decorator that refuses a **read of a credential store** and defers
/// every other decision to the inner engine (issue #438).
///
/// Wrap the session's policy engine with this so a `Read`/`NotebookRead` of a credential file, a
/// `Grep`/`Glob` over its path, or a `Bash` reader naming it is denied before the tool runs.
pub struct CredentialStoreEngine {
    inner: Arc<dyn PermissionEngine>,
}

impl CredentialStoreEngine {
    /// Constrain `inner` so a read of a credential store is denied.
    #[must_use]
    pub fn new(inner: Arc<dyn PermissionEngine>) -> Self {
        Self { inner }
    }
}

#[async_trait]
impl PermissionEngine for CredentialStoreEngine {
    async fn evaluate(&self, request: &PermissionRequest, ctx: &PermissionContext) -> Decision {
        if let Some(reason) = read_denial(request) {
            return Decision::Deny { reason };
        }
        self.inner.evaluate(request, ctx).await
    }

    fn dangerous_patterns(&self) -> &[DangerousPattern] {
        self.inner.dangerous_patterns()
    }
}

/// The refusal reason when this request reads a credential store or a process environment,
/// `None` when it reads neither (the decorator then defers to the inner engine).
fn read_denial(request: &PermissionRequest) -> Option<String> {
    if reads_credential_store(request) {
        return Some(CREDENTIAL_STORE_DENIAL_REASON.to_string());
    }
    if reads_process_env(request) {
        return Some(PROCESS_ENV_DENIAL_REASON.to_string());
    }
    None
}

/// True when this request reads a process environment blob (#750): a `Read` of
/// `/proc/<pid>/environ`, a `Grep`/`Glob` over it, or a `Bash` command that names the path or runs
/// a `ps` form that prints the environment.
fn reads_process_env(request: &PermissionRequest) -> bool {
    match request.tool.as_str() {
        "Read" | "NotebookRead" => request
            .input
            .get("file_path")
            .and_then(Value::as_str)
            .is_some_and(is_process_env_path),
        "Grep" | "Glob" => request
            .input
            .get("path")
            .or_else(|| request.input.get("file_path"))
            .and_then(Value::as_str)
            .is_some_and(is_process_env_path),
        "Bash" => request
            .input
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(bash_reads_process_env),
        _ => false,
    }
}

/// True when this request is a read of a credential store (see the module docs for the set).
fn reads_credential_store(request: &PermissionRequest) -> bool {
    match request.tool.as_str() {
        "Read" | "NotebookRead" => request
            .input
            .get("file_path")
            .and_then(Value::as_str)
            .is_some_and(|p| is_credential_store_path(p) || is_process_env_path(p)),
        "Grep" | "Glob" => {
            let path = request
                .input
                .get("path")
                .or_else(|| request.input.get("file_path"))
                .and_then(Value::as_str);
            path.is_some_and(|p| is_credential_store_path(p) || is_process_env_path(p))
        }
        "Bash" => request
            .input
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(bash_reads_credential_store),
        _ => false,
    }
}

/// True when `raw` names a credential store (a stored-credential file or the directory holding
/// one), or a token-like file under `~/.config/**`.
fn is_credential_store_path(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    let q = raw.replace('\\', "/").to_lowercase();
    let base = q.rsplit('/').next().unwrap_or("");

    if matches!(base, ".git-credentials" | ".netrc" | "_netrc") {
        return true;
    }
    // The gh hosts file and the whole `~/.config/gh` directory.
    if q.contains("/.config/gh/") || q.ends_with("/.config/gh") || q.ends_with(".config/gh") {
        return true;
    }
    // The glab config and the whole `~/.config/glab-cli` directory.
    if q.contains("/.config/glab-cli/")
        || q.ends_with("/.config/glab-cli")
        || q.ends_with(".config/glab-cli")
        || q.contains("/glab-cli/config")
    {
        return true;
    }
    // The docker config and the whole `~/.docker` directory.
    if q.contains("/.docker/") || q.ends_with("/.docker") || q.ends_with(".docker") {
        return true;
    }
    // A `.config` tree itself: a search rooted there would read any token-like file it holds,
    // so the directory is a store even though its name is ordinary.
    if base == ".config" {
        return true;
    }
    // A token-like file under `~/.config/**`. Kept name-based so an ordinary config file
    // (`~/.config/app/settings.toml`) is not swept up.
    if q.contains("/.config/") || q.starts_with(".config/") {
        const TOKEN_LIKE: &[&str] = &[
            "token",
            "secret",
            "credential",
            "passw",
            "apikey",
            "api-key",
            "keyring",
        ];
        if TOKEN_LIKE.iter().any(|marker| base.contains(marker)) {
            return true;
        }
    }
    false
}

/// True when a `Bash` command contains a segment whose command position is a file READER over a
/// credential store (e.g. `cat ~/.git-credentials`, `sudo head -5 ~/.netrc`,
/// `bash -lc 'grep x ~/.config/glab-cli/config.yml'`).
fn bash_reads_credential_store(command: &str) -> bool {
    command
        .split([';', '&', '|', '\n'])
        .any(segment_reads_credential_store)
}

/// True when `raw` names a **process environment (or argv) blob** under `/proc`.
///
/// #750. The #734 guard closed the "read the file the token lives in" door for the credential
/// stores. `/proc/<pid>/environ` is a different door onto the SAME secrets: one NUL-separated dump
/// of every variable the target process inherited, which on this fleet has included exchange API
/// keys, a database password and an inference key. `/proc/self` and `/proc/thread-self` are the
/// same read aimed at Jack's own process, so they are covered too. `cmdline` is included because a
/// process started as `TOKEN=... tool` exposes the same secret through its argv.
///
/// The match is a SUBSTRING search, not a prefix one, because the path reaches the shell in many
/// wrappings — a redirect (`< /proc/1/environ`), an `xargs -0` argument, or a python/perl one-liner
/// (`open("/proc/self/environ").read()`). The leaf is compared by prefix so the trailing `"` or
/// `).read()` of an embedded literal does not hide it.
fn is_process_env_path(raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    let q = raw.replace('\\', "/").to_lowercase();
    // `/proc` must begin the path or follow a `/`, so a project directory *named* `proc` inside
    // the tree does not match. The tail is `<pid|self|thread-self>/<leaf>`.
    let tail = if let Some(t) = q.strip_prefix("/proc/") {
        t
    } else if let Some(i) = q.find("/proc/") {
        &q[i + "/proc/".len()..]
    } else {
        return false;
    };
    let Some((pid, leaf)) = tail.split_once('/') else {
        return false;
    };
    let pid_ok = pid == "self"
        || pid == "thread-self"
        || (!pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
    pid_ok && (leaf.starts_with("environ") || leaf.starts_with("cmdline"))
}

/// True when a `ps` invocation asks the kernel to print each process's ENVIRONMENT.
///
/// Two generations of `ps` spell this differently, and they must not be confused:
///
/// * **BSD style** (dashless selectors): a bare `e` means "show the environment" — `ps e`,
///   `ps eww`, `ps auxe`.
/// * **POSIX style** (dash-prefixed): lowercase `-e` means "select every process" and prints NO
///   environment, while uppercase `-E` is the one that shows it (`ps -E`, `ps -Ee`).
///
/// The two are separated by whether the invocation is POSIX style at all. Mixing them per-argument
/// is what produces bad answers in both directions: a naive "any `e`" denies `ps -ef` (the most
/// common invocation there is) and also denies `ps -eo user`, where `user` is merely a format
/// list item passed to `-o`. So: if any argument is dash-prefixed this is POSIX style and only an
/// uppercase `E` counts; otherwise it is BSD style and a bare lowercase `e` counts.
fn ps_prints_environment(args: &[&str]) -> bool {
    let dash_prefixed = args.iter().any(|raw| strip_quotes(raw).starts_with('-'));
    if dash_prefixed {
        return args.iter().any(|raw| {
            let a = strip_quotes(raw);
            // `-E` and clusters like `-Ee`; lowercase `-e` never counts.
            a.starts_with('-') && a.chars().skip(1).any(|c| c == 'E')
        });
    }
    args.iter().any(|raw| {
        let a = strip_quotes(raw);
        !a.is_empty() && !a.starts_with('-') && (a == "E" || a.contains('e'))
    })
}

/// True when a `Bash` command reads a process environment: it names a `/proc/.../environ` (or
/// `cmdline`) path anywhere — through a redirect, an `xargs` argument, or a language one-liner — or
/// its command position is a `ps` form that prints the environment.
fn bash_reads_process_env(command: &str) -> bool {
    command.split([';', '&', '|', '\n']).any(|segment| {
        // A redirect or quote prefix sits on the same token as the path (`</proc/1/environ`),
        // so the token is trimmed of those before the substring test.
        let names_path = segment.split_whitespace().any(|tok| {
            let t = strip_quotes(tok).trim_start_matches(['<', '>', '&', '2']);
            is_process_env_path(t) || is_process_env_path(tok)
        });
        if names_path {
            return true;
        }
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        match command_position(&tokens) {
            Some(i) if strip_quotes(tokens[i]) == "ps" => ps_prints_environment(&tokens[i + 1..]),
            _ => false,
        }
    })
}

/// Commands that reveal a file's contents. A leading wrapper (`sudo`/`env`/`timeout`/…) is
/// skipped to find the real command word (see [`command_position`]).
const READERS: &[&str] = &[
    "cat", "bat", "less", "more", "head", "tail", "sed", "awk", "grep", "egrep", "fgrep", "rg",
    "ripgrep", "cut", "sort", "uniq", "xxd", "od", "strings", "base64", "tac", "nl", "cp", "scp",
    "rsync", "install", "tee", "dd", "diff", "cmp", "wc", "jq", "vi", "vim", "nano", "emacs",
    "code", "open",
];

/// `git` plumbing subcommands that read a file's contents.
const GIT_READERS: &[&str] = &[
    "show", "cat-file", "blame", "grep", "diff", "archive", "ls-files",
];

/// Command wrappers whose own name is followed by the real command (and flags).
const WRAPPERS: &[&str] = &[
    "env", "sudo", "time", "nohup", "command", "exec", "builtin", "nice", "stdbuf", "timeout",
];

/// Shells whose `-c` string is rescanned as its own command line.
const SHELLS: &[&str] = &["bash", "sh", "zsh", "dash", "ksh"];

fn segment_reads_credential_store(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    let Some(i) = command_position(&tokens) else {
        return false;
    };
    let word = strip_quotes(tokens[i]);
    let args = &tokens[i + 1..];
    if READERS.contains(&word) {
        return names_credential_store(args);
    }
    if word == "git" {
        let sub = args
            .iter()
            .map(|a| strip_quotes(a))
            .find(|a| !a.starts_with('-'));
        return sub.is_some_and(|s| GIT_READERS.contains(&s)) && names_credential_store(args);
    }
    if SHELLS.contains(&word) {
        if let Some(k) = args.iter().position(|a| is_c_flag(strip_quotes(a))) {
            let inner = args[k + 1..]
                .iter()
                .map(|a| strip_quotes(a))
                .collect::<Vec<_>>()
                .join(" ");
            return bash_reads_credential_store(&inner);
        }
    }
    false
}

/// The index of the command word in a token list: leading `VAR=value` assignments and wrapper
/// prefixes (with their flags; `timeout`'s operand too) are skipped. `None` when the segment has
/// no command word.
fn command_position(tokens: &[&str]) -> Option<usize> {
    let mut i = 0;
    while i < tokens.len() {
        let tok = strip_quotes(tokens[i]);
        if is_var_assignment(tok) {
            i += 1;
            continue;
        }
        if WRAPPERS.contains(&tok) {
            i += 1;
            while i < tokens.len() && strip_quotes(tokens[i]).starts_with('-') {
                i += 1;
            }
            if tok == "timeout" && i < tokens.len() {
                i += 1; // the timeout operand
            }
            continue;
        }
        return Some(i);
    }
    None
}

/// True when any token names a credential store.
fn names_credential_store(tokens: &[&str]) -> bool {
    tokens.iter().any(|tok| {
        let t = strip_quotes(tok);
        is_credential_store_path(t)
            || t.ends_with(".netrc")
            || t.ends_with("_netrc")
            || t.ends_with(".git-credentials")
            || t.contains("/.config/gh/")
            || t.contains("/.config/glab-cli/")
    })
}

/// Remove surrounding single or double quotes from a token.
fn strip_quotes(tok: &str) -> &str {
    tok.trim_matches(|c| c == '"' || c == '\'')
}

/// True for a leading `NAME=value` shell assignment.
fn is_var_assignment(tok: &str) -> bool {
    let Some((name, _value)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

/// True for a shell `-c` flag or a short-flag cluster ending in `c` (`-c`, `-lc`, `-ec`).
fn is_c_flag(tok: &str) -> bool {
    tok.starts_with('-')
        && tok.len() >= 2
        && tok.ends_with('c')
        && tok[1..].chars().all(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RulesEngine;
    use serde_json::json;
    use std::path::PathBuf;

    fn engine() -> CredentialStoreEngine {
        CredentialStoreEngine::new(Arc::new(RulesEngine::allow_all()))
    }

    fn request(tool: &str, input: Value) -> PermissionRequest {
        PermissionRequest {
            call_id: "test-call".into(),
            tool: tool.into(),
            input,
        }
    }

    fn ctx() -> PermissionContext {
        PermissionContext {
            workspace_root: PathBuf::from("/w"),
            trust: crate::WorkspaceTrust::Trusted,
        }
    }

    async fn verdict(tool: &str, input: Value) -> Decision {
        engine().evaluate(&request(tool, input), &ctx()).await
    }

    fn read(path: &str) -> Value {
        json!({ "file_path": path })
    }

    fn grep(path: &str) -> Value {
        json!({ "pattern": "token", "path": path })
    }

    fn bash(command: &str) -> Value {
        json!({ "command": command })
    }

    fn assert_denied(decision: Decision) {
        match decision {
            Decision::Deny { reason } => {
                assert!(
                    reason.contains(CREDENTIAL_STORE_DENIAL_PREFIX),
                    "reason names the rule: {reason:?}"
                );
                assert!(
                    reason.contains("credential store"),
                    "reason names the cause: {reason:?}"
                );
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn read_of_git_credentials_is_denied() {
        assert_denied(verdict("Read", read("/tmp/u/.git-credentials")).await);
    }

    #[tokio::test]
    async fn read_of_netrc_is_denied() {
        assert_denied(verdict("Read", read("~/.netrc")).await);
        assert_denied(verdict("Read", read("C:\\Users\\me\\_netrc")).await);
    }

    #[tokio::test]
    async fn read_of_glab_config_is_denied() {
        assert_denied(verdict("Read", read("/tmp/u/.config/glab-cli/config.yml")).await);
        assert_denied(verdict("Read", read("~/.config/glab-cli/config.yml")).await);
    }

    #[tokio::test]
    async fn read_of_gh_hosts_is_denied() {
        assert_denied(verdict("Read", read("/tmp/u/.config/gh/hosts.yml")).await);
        // The whole gh directory is a credential store.
        assert_denied(verdict("Read", read("/tmp/u/.config/gh/config.yml")).await);
    }

    #[tokio::test]
    async fn read_of_docker_config_is_denied() {
        assert_denied(verdict("Read", read("/tmp/u/.docker/config.json")).await);
        assert_denied(verdict("Read", read("~/.docker/config.json")).await);
    }

    #[tokio::test]
    async fn read_of_token_like_file_under_config_is_denied() {
        assert_denied(verdict("Read", read("/tmp/u/.config/myapp/token.json")).await);
        assert_denied(verdict("Read", read("/tmp/u/.config/tool/API-KEY")).await);
    }

    #[tokio::test]
    async fn notebook_read_of_credential_is_denied() {
        assert_denied(verdict("NotebookRead", read("/tmp/u/.git-credentials")).await);
    }

    #[tokio::test]
    async fn grep_over_credential_path_is_denied() {
        assert_denied(verdict("Grep", grep("/tmp/u/.git-credentials")).await);
        assert_denied(verdict("Grep", grep("/tmp/u/.config/glab-cli")).await);
        // The whole `~/.config` tree: a recursive search would read a token-like file inside it.
        assert_denied(verdict("Grep", grep("/tmp/u/.config")).await);
        assert_denied(verdict("Bash", bash("grep -r token ~/.config")).await);
    }

    #[tokio::test]
    async fn bash_reader_of_credential_is_denied() {
        assert_denied(verdict("Bash", bash("cat ~/.git-credentials")).await);
        assert_denied(verdict("Bash", bash("sudo head -5 /tmp/u/.netrc")).await);
        assert_denied(verdict("Bash", bash("grep -c token ~/.config/glab-cli/config.yml")).await);
        assert_denied(verdict("Bash", bash("git show HEAD:.netrc")).await);
        // A nested shell `-c` string is rescanned.
        assert_denied(verdict("Bash", bash("bash -lc 'cat ~/.git-credentials'")).await);
    }

    #[tokio::test]
    async fn ordinary_read_is_allowed() {
        assert_eq!(
            verdict("Read", read("/tmp/u/project/README.md")).await,
            Decision::Allow
        );
        // Git config is not the credential store.
        assert_eq!(
            verdict("Read", read("/tmp/u/.gitconfig")).await,
            Decision::Allow
        );
        // A token-named file OUTSIDE ~/.config is not swept up by the name-based rule.
        assert_eq!(
            verdict("Read", read("/tmp/u/project/tokens.md")).await,
            Decision::Allow
        );
    }

    #[tokio::test]
    async fn ordinary_searches_and_commands_are_allowed() {
        assert_eq!(
            verdict("Grep", grep("/tmp/u/project/docs")).await,
            Decision::Allow
        );
        assert_eq!(
            verdict("Bash", bash("cat README.md")).await,
            Decision::Allow
        );
        assert_eq!(verdict("Bash", bash("glab mr list")).await, Decision::Allow);
        // The WORD netrc is not the path.
        assert_eq!(
            verdict("Bash", bash("grep -c netrc docs/notes.md")).await,
            Decision::Allow
        );
        // `ls` is not a reader, so listing the config tree is not a credential read.
        assert_eq!(verdict("Bash", bash("ls ~/.config")).await, Decision::Allow);
    }

    #[tokio::test]
    async fn decorator_defers_every_other_decision_to_the_inner_engine() {
        let inner = RulesEngine::new(crate::Ruleset {
            rules: vec![crate::PermissionRule {
                tool: "Write".into(),
                action: Decision::Deny {
                    reason: "write denied by inner".into(),
                },
                note: None,
            }],
        });
        let engine = CredentialStoreEngine::new(Arc::new(inner));
        // A non-credential request is judged by the inner engine, not this decorator.
        assert_eq!(
            engine.evaluate(&request("Write", json!({})), &ctx()).await,
            Decision::Deny {
                reason: "write denied by inner".into()
            }
        );
        assert_eq!(
            engine
                .evaluate(&request("Read", read("/tmp/u/project/README.md")), &ctx())
                .await,
            Decision::Allow
        );
    }

    // ---- #750: process environment reads ----

    fn assert_env_denied(decision: Decision) {
        match decision {
            Decision::Deny { reason } => {
                assert!(
                    reason.contains(CREDENTIAL_STORE_DENIAL_PREFIX),
                    "reason names the rule: {reason:?}"
                );
                assert!(
                    reason.contains("process environment"),
                    "reason names the cause: {reason:?}"
                );
                // The refusal must not claim the #438 credential-store cause.
                assert!(
                    !reason.contains("read of a credential store"),
                    "must not borrow the credential-store wording: {reason:?}"
                );
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn read_of_process_environ_is_denied() {
        assert_env_denied(verdict("Read", read("/proc/self/environ")).await);
        assert_env_denied(verdict("Read", read("/proc/1/environ")).await);
        assert_env_denied(verdict("Read", read("/proc/thread-self/environ")).await);
        assert_env_denied(verdict("NotebookRead", read("/proc/self/environ")).await);
        // argv exposes the same secret when a process was started `TOKEN=... tool`.
        assert_env_denied(verdict("Read", read("/proc/self/cmdline")).await);
    }

    #[tokio::test]
    async fn grep_over_process_environ_is_denied() {
        assert_env_denied(verdict("Grep", grep("/proc/self/environ")).await);
        assert_env_denied(verdict("Glob", grep("/proc/1234/environ")).await);
    }

    #[tokio::test]
    async fn bash_reading_process_environ_is_denied() {
        assert_env_denied(verdict("Bash", bash("cat /proc/self/environ")).await);
        assert_env_denied(verdict("Bash", bash("strings /proc/1/environ")).await);
        // The reported incident's shape: the blob passed through `tr`.
        assert_env_denied(verdict("Bash", bash("tr '\\0' '\\n' < /proc/1/environ")).await);
        // A redirect names the file in no reader argument.
        assert_env_denied(verdict("Bash", bash("xargs -0 -n1 < /proc/2/environ")).await);
        // A language one-liner.
        assert_env_denied(
            verdict(
                "Bash",
                bash("python3 -c 'print(open(\"/proc/self/environ\").read())'"),
            )
            .await,
        );
        // A nested shell string is rescanned.
        assert_env_denied(verdict("Bash", bash("bash -lc 'cat /proc/self/environ'")).await);
    }

    #[tokio::test]
    async fn ps_forms_that_print_the_environment_are_denied() {
        // Dashless `e` is the BSD "show environment" selector.
        assert_env_denied(verdict("Bash", bash("ps e")).await);
        assert_env_denied(verdict("Bash", bash("ps eww")).await);
        assert_env_denied(verdict("Bash", bash("ps auxe")).await);
        // The POSIX `-E` spelling, and a wrapper prefix.
        assert_env_denied(verdict("Bash", bash("ps -E")).await);
        assert_env_denied(verdict("Bash", bash("sudo ps e")).await);
    }

    #[tokio::test]
    async fn ordinary_ps_and_proc_are_allowed() {
        // `-e` is POSIX "select every process" and prints NO environment — denying it would
        // refuse the most common `ps` invocation there is.
        assert_eq!(verdict("Bash", bash("ps -ef")).await, Decision::Allow);
        assert_eq!(
            verdict("Bash", bash("ps -eo pid,cmd")).await,
            Decision::Allow
        );
        // `-o user` names a FORMAT, not a selector: `user` merely contains an `e`, so a naive
        // "any argument with an e" rule would deny the most ordinary stat call there is.
        assert_eq!(verdict("Bash", bash("ps -eo user")).await, Decision::Allow);
        assert_eq!(verdict("Bash", bash("ps aux")).await, Decision::Allow);
        assert_eq!(verdict("Bash", bash("ps")).await, Decision::Allow);
        // Other `/proc` files carry no environment.
        assert_eq!(
            verdict("Read", read("/proc/self/status")).await,
            Decision::Allow
        );
        assert_eq!(
            verdict("Read", read("/proc/cpuinfo")).await,
            Decision::Allow
        );
        // A project directory merely NAMED `proc` is not `/proc`.
        assert_eq!(
            verdict("Read", read("/tmp/u/project/proc/environ.md")).await,
            Decision::Allow
        );
    }

    #[test]
    fn process_env_path_recognition() {
        assert!(is_process_env_path("/proc/self/environ"));
        assert!(is_process_env_path("/proc/1234/environ"));
        assert!(is_process_env_path("/proc/thread-self/cmdline"));
        // Trailing punctuation from an embedded literal does not hide the leaf.
        assert!(is_process_env_path("/proc/self/environ\")"));
        assert!(!is_process_env_path("/proc/self/status"));
        assert!(!is_process_env_path("/proc/self"));
        assert!(!is_process_env_path("/tmp/u/project/proc/environ"));
        assert!(!is_process_env_path("proc/self/environ"));
        assert!(!is_process_env_path(""));
    }

    #[test]
    #[test]
    fn path_recognition_handles_absolute_and_home_forms() {
        assert!(is_credential_store_path("/tmp/u/.git-credentials"));
        assert!(is_credential_store_path("~/.git-credentials"));
        assert!(is_credential_store_path(".git-credentials"));
        assert!(!is_credential_store_path(
            "/tmp/u/project/.git-credentials.bak"
        ));
        assert!(!is_credential_store_path(
            "/tmp/u/.config/app/settings.toml"
        ));
        // The tree itself is a store (a recursive search reaches its token-like files); a plain
        // file inside it that names no token is not.
        assert!(is_credential_store_path("/tmp/u/.config"));
        assert!(is_credential_store_path("~/.config"));
        assert!(!is_credential_store_path("docs/config/tokens.md"));
    }
}
