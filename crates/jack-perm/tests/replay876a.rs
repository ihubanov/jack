//! #876 step 2A — the same corpus replayed at EACH ROW'S OWN workspace root.
//!
//! Step 1 judged every row at one lane folder. That was wrong for rows from another project: a
//! relative operand only lands under a grant if the cwd is the cwd the call really had. Here each
//! row carries its own `cwd` (its session's workspace_root) and its own `turn` naming that folder,
//! so the replay is as close to the live call as a replay can be.
//!
//! Temporary (uncommitted): the corpus holds real paths, which must stay out of the repo.
use jack_perm::peer_origin::{
    enter, refusal, TurnOrigin, UntrustedText, UNTRUSTED_ORIGIN_REFUSAL_PREFIX,
};
use jack_perm::{PermissionContext, PermissionRequest, WorkspaceTrust};
use std::path::PathBuf;

fn ctx(root: &str) -> PermissionContext {
    PermissionContext {
        workspace_root: PathBuf::from(root),
        trust: WorkspaceTrust::Trusted,
    }
}

fn request(command: &str) -> PermissionRequest {
    PermissionRequest {
        call_id: "call-1".into(),
        tool: "Bash".into(),
        input: serde_json::json!({ "command": command }),
    }
}

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[test]
fn replay_at_own_root() {
    let Ok(path) = std::env::var("REPLAY_CORPUS") else {
        return;
    };
    let out_path = std::env::var("REPLAY_OUT").expect("REPLAY_OUT");
    let corpus = std::fs::read_to_string(&path).expect("corpus");
    let mut out = String::new();

    for line in corpus.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let raw = row["raw"].as_str().unwrap_or_default();
        let cmd = row["cmd"].as_str().unwrap_or_default();
        let cwd = row["cwd"].as_str().unwrap_or_default();
        let turn = row["turn"].as_str().unwrap_or_default();
        if cwd.is_empty() {
            continue;
        }

        let latched = UntrustedText::subtract_operator_words(
            TurnOrigin::UntrustedToolOutput,
            &UntrustedText::from_tool_output(raw),
            turn,
        );
        let latched_any = !latched.named_tokens().is_empty();
        let verdict = {
            let _scope = enter(TurnOrigin::UntrustedToolOutput, latched);
            refusal(&request(cmd), &ctx(cwd))
        };

        let (kind, reason) = match verdict {
            None if latched_any => ("allowed", String::new()),
            None => ("vacuous", String::new()),
            Some(r) => {
                let named = r.contains("named this path");
                let body = r
                    .trim_start_matches(UNTRUSTED_ORIGIN_REFUSAL_PREFIX)
                    .trim_end()
                    .to_string();
                (if named { "refused" } else { "refused-other" }, body)
            }
        };
        out.push_str(&format!(
            "{{\"kind\":\"{kind}\",\"raw\":\"{}\",\"cmd\":\"{}\",\"cwd\":\"{}\",\"reason\":\"{}\"}}\n",
            esc(raw),
            esc(cmd),
            esc(cwd),
            esc(&reason)
        ));
    }
    std::fs::write(&out_path, out).expect("write results");
}
