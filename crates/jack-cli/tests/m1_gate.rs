//! M1 acceptance shape check (issue #33).
//!
//! Asserts the invariant of the captured real turn (`conformance/fixtures/e2e/m1-bash-turn.json`):
//! one `Bash` tool call, its result fed back without an error, a final assistant message, and
//! a success terminal. The capture itself is produced by running the live gate; this pins the
//! *shape* so a CI run catches a regression without needing the gateway.

use serde_json::Value;

const CAPTURE: &str = include_str!("../../../conformance/fixtures/e2e/m1-bash-turn.json");

#[test]
fn captured_turn_calls_bash_once_and_feeds_the_result_back() {
    let fixture: Value = serde_json::from_str(CAPTURE).expect("fixture parses");
    let transcript = &fixture["transcript"];

    assert_eq!(transcript["type"], "result");
    assert_eq!(transcript["subtype"], "success");
    assert_eq!(transcript["outcome"], "EndTurn");

    let messages = transcript["messages"].as_array().expect("messages array");

    // Exactly one assistant tool_use, and it is Bash.
    let tool_uses: Vec<&Value> = messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter_map(|b| b.get("ToolUse"))
        .collect();
    assert_eq!(tool_uses.len(), 1, "exactly one tool call");
    assert_eq!(tool_uses[0]["name"], "Bash");

    // Its result is fed back, matched by id, and is not an error.
    let call_id = tool_uses[0]["id"].as_str().unwrap();
    let result = messages
        .iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .find_map(|b| b.get("ToolResult"))
        .expect("a tool_result");
    assert_eq!(result["tool_use_id"], call_id);
    assert_eq!(result["is_error"], false);
    assert!(result["content"].as_str().unwrap().contains("jack-m1-gate"));

    // The transcript ends on an assistant text message.
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "assistant");
    assert!(last["content"][0].get("Text").is_some());
}
