use super::*;
use crate::{NoticeLevel, StopReason, ToolOutcome, Ui, UiEvent};
use ratatui::backend::TestBackend;
use serde_json::json;

const LONG_CMD: &str = "cargo test --workspace --all-features --no-fail-fast -- --nocapture \
     --test-threads=1 a_very_long_filter_name_that_goes_past_any_ordinary_terminal_width_END_OF_CMD";
const LONG_PATH: &str =
    "/srv/projects/some/very/deeply/nested/directory/tree/that/keeps/going/for/a/while/yes/it/does/target_file.rs";
const USER: &str = "Please fix the config loader. It drops the last key when the file has no \
     trailing newline, and I need the reason explained, not only the patch. USER_TAIL";

fn screen(ui: &TuiUi<TestBackend>) -> String {
    ui.draw();
    let term = ui.terminal.lock().unwrap();
    let buf = term.backend().buffer();
    let area = buf.area;
    (0..area.height)
        .map(|y| {
            let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
            format!("{}\n", row.trim_end())
        })
        .collect()
}

fn rows(ui: &TuiUi<TestBackend>) -> Vec<String> {
    let t = ui.transcript.lock().unwrap();
    assert_eq!(
        t.len(),
        ui.fold_rows.lock().unwrap().len(),
        "fold table drifted"
    );
    t.iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

async fn say(ui: &TuiUi<TestBackend>, text: &str) {
    ui.emit(UiEvent::AssistantTextDelta {
        turn: 1,
        text: text.into(),
    })
    .await;
    ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
}

async fn think(ui: &TuiUi<TestBackend>, text: &str) {
    ui.emit(UiEvent::ThinkingDelta {
        turn: 1,
        text: text.into(),
    })
    .await;
    ui.emit(UiEvent::ThinkingDone { turn: 1 }).await;
}

async fn call(ui: &TuiUi<TestBackend>, id: &str, name: &str, input: Value, outcome: ToolOutcome) {
    ui.emit(UiEvent::ToolCallRequested {
        turn: 1,
        call_id: id.into(),
        name: name.into(),
        input,
    })
    .await;
    ui.emit(UiEvent::ToolCallFinished {
        call_id: id.into(),
        outcome,
    })
    .await;
}

fn ok(content: String) -> ToolOutcome {
    ToolOutcome::Ok {
        content,
        data: None,
    }
}

async fn end(ui: &TuiUi<TestBackend>) {
    ui.emit(UiEvent::TurnFinished {
        turn: 1,
        stop_reason: StopReason::EndTurn,
        detail: None,
    })
    .await;
}

fn body(tag: &str) -> String {
    (0..40)
        .map(|n| format!("{tag}_{n} some output\n"))
        .collect()
}

/// A user message, two thoughts, two pieces of narration, three calls with long arguments and long
/// results (one failing), and a final answer.
async fn turn(ui: &TuiUi<TestBackend>) {
    ui.emit(UiEvent::UserTurn {
        turn: 1,
        text: USER.into(),
    })
    .await;
    think(
        ui,
        "The loader splits on newlines. That is where a key could go.\nTHINK_ONE_DETAIL",
    )
    .await;
    say(
        ui,
        "Let me look at the loader first. NARR_ONE_REST\n\n```rust\nlet narrated = 1;\n```\n",
    )
    .await;
    call(
        ui,
        "a",
        "Read",
        json!({ "file_path": LONG_PATH }),
        ok(body("READ")),
    )
    .await;
    think(
        ui,
        "I will run the tests instead of guessing. THINK_TWO_REST",
    )
    .await;
    call(
        ui,
        "b",
        "Bash",
        json!({ "command": LONG_CMD }),
        ok(body("BASH")),
    )
    .await;
    say(ui, "Now the fix itself. NARR_TWO_REST").await;
    call(
        ui,
        "c",
        "mcp__db__run",
        json!({ "limit": 5, "query": "select * from t", "nested": { "raw": true } }),
        ToolOutcome::Error {
            message: "Exit code 7\nBOOM_REASON".into(),
        },
    )
    .await;
    say(
        ui,
        "The loader dropped the key.\n\nANSWER_SECOND_PARAGRAPH\n\n```rust\nlet answer = 2;\n```\n",
    )
    .await;
    end(ui).await;
}

fn count(rows: &[String], needle: &str) -> usize {
    rows.iter().filter(|r| r.contains(needle)).count()
}

#[tokio::test]
async fn every_event_is_one_unwrapped_row_and_the_ends_stay_full() {
    for width in [40u16, 80, 120] {
        let ui = TuiUi::new(TestBackend::new(width, 60));
        ui.set_quiet(true);
        turn(&ui).await;
        let shown = screen(&ui);
        let rows = rows(&ui);
        for (needle, what) in [
            ("\u{2714} Read ", "Read"),
            ("\u{2714} Bash ", "Bash"),
            ("\u{2718} mcp__db__run select", "MCP"),
            ("\u{25b8} The loader splits", "thought 1"),
            ("\u{25b8} I will run the tests", "thought 2"),
            ("\u{25b8} Let me look at", "narration 1"),
            ("\u{25b8} Now the fix", "narration 2"),
        ] {
            assert_eq!(count(&rows, needle), 1, "{what} at {width}:\n{shown}");
            let row = rows.iter().find(|r| r.contains(needle)).unwrap();
            assert!(
                text_width(row) <= width as usize,
                "{what} wraps at {width}: {row:?}"
            );
        }
        for hidden in [
            "READ_",
            "BASH_",
            "BOOM",
            "THINK_ONE",
            "THINK_TWO",
            "NARR_",
            "END_OF_CMD",
            "\"raw\"",
            "narrated",
        ] {
            assert_eq!(count(&rows, hidden), 0, "{hidden} leaked:\n{shown}");
        }
        // A path keeps the end that names the file.
        assert_eq!(count(&rows, "target_file.rs"), 1, "{shown}");
        assert!(
            shown.contains("USER_TAIL"),
            "the user message is full:\n{shown}"
        );
        assert!(shown.contains("The loader dropped the key."), "{shown}");
        assert!(shown.contains("ANSWER_SECOND_PARAGRAPH"), "{shown}");
        assert!(shown.contains("let answer = 2;"), "{shown}");
    }
}

#[tokio::test]
async fn switching_on_and_off_gives_back_exactly_the_same_rows() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    turn(&ui).await;
    turn(&ui).await;
    let before = rows(&ui);
    let folds = ui.fold_rows.lock().unwrap().clone();
    let code: Vec<CodeBlock> = ui.code_blocks.lock().unwrap().clone();
    ui.set_quiet(true);
    let quiet = rows(&ui);
    assert!(quiet.len() < before.len() && count(&quiet, "NARR_") == 0);
    // Leave some rows open, so the way back starts from a mixed state.
    let anchors = ui.quiet_anchors();
    // A standalone thought is the exception: opened is opened in both layouts, as `ctrl+r` is.
    let mut opened = 0;
    for (_, _, which) in &anchors {
        if !matches!(which, BlockRef::Think(_)) {
            assert!(ui.toggle_quiet(*which));
            opened += 1;
        }
    }
    assert!(opened > 4);
    ui.set_quiet(false);
    assert_eq!(rows(&ui), before);
    assert_eq!(*ui.fold_rows.lock().unwrap(), folds);
    assert_eq!(*ui.code_blocks.lock().unwrap(), code);
}

#[tokio::test]
async fn a_session_that_started_quiet_can_be_turned_off() {
    let loud = TuiUi::new(TestBackend::new(80, 60));
    turn(&loud).await;
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    turn(&ui).await;
    ui.set_quiet(false);
    let strip = |rows: Vec<String>| -> Vec<String> {
        // Clocks and durations are the only honest differences between two runs.
        rows.into_iter()
            .map(|r| r.chars().filter(|c| !c.is_ascii_digit()).collect())
            .collect()
    };
    // Adjacency differs only through prose, which both runs saw in the same order.
    assert_eq!(strip(rows(&ui)), strip(rows(&loud)));
}

#[tokio::test]
async fn the_key_opens_and_closes_one_row_and_nothing_else() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    turn(&ui).await;
    let closed = rows(&ui);
    for (_, _, which) in ui.quiet_anchors() {
        *ui.focus.lock().unwrap() = Some(which);
        ui.toggle_row_or_transcript();
        let open = rows(&ui);
        let at = ui.block_start(which).unwrap();
        let grown = open.len() - closed.len();
        assert!(grown > 0, "{which:?} did not expand");
        assert_eq!(open[..at], closed[..at], "rows above {which:?} moved");
        assert_eq!(
            open[at + 1 + grown..],
            closed[at + 1..],
            "rows below changed"
        );
        ui.toggle_row_or_transcript();
        assert_eq!(rows(&ui), closed, "{which:?} did not collapse back");
    }
}

#[tokio::test]
async fn a_second_press_closes_the_opened_row_even_after_new_output() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    ui.emit(UiEvent::UserTurn {
        turn: 1,
        text: "go".into(),
    })
    .await;
    think(&ui, "I should read the file before editing. OPENED_DETAIL").await;
    ui.toggle_row_or_transcript();
    assert_eq!(count(&rows(&ui), "OPENED_DETAIL"), 1);
    // The call absorbs the open thought into its run; it must stay open and stay the target.
    call(
        &ui,
        "a",
        "Read",
        json!({ "file_path": "a.rs" }),
        ok(body("READ")),
    )
    .await;
    assert_eq!(count(&rows(&ui), "OPENED_DETAIL"), 1);
    ui.toggle_row_or_transcript();
    let after = rows(&ui);
    assert_eq!(count(&after, "OPENED_DETAIL"), 0, "{after:#?}");
    assert_eq!(
        count(&after, "READ_"),
        0,
        "the newer row was opened instead"
    );
}

#[tokio::test]
async fn nothing_collapsed_is_lost() {
    let ui = TuiUi::new(TestBackend::new(80, 400));
    ui.set_quiet(true);
    turn(&ui).await;
    ui.toggle_transcript_screen();
    let full = screen(&ui);
    for kept in [
        "THINK_ONE_DETAIL",
        "THINK_TWO_REST",
        "NARR_ONE_REST",
        "NARR_TWO_REST",
        "READ_0 ",
        "READ_39",
        "BASH_39",
        "BOOM_REASON",
        "END_OF_CMD",
        "limit: 5",
        "nested: {\"raw\":true}",
        "narrated",
        "USER_TAIL",
        "ANSWER_SECOND_PARAGRAPH",
    ] {
        assert!(full.contains(kept), "{kept} is unreachable:\n{full}");
    }
}

#[tokio::test]
async fn a_turn_that_ends_on_a_call_gets_its_last_text_back() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    say(&ui, "Checking the state of things. EARLY_REST").await;
    call(&ui, "a", "Bash", json!({ "command": "ls" }), ok("x".into())).await;
    say(&ui, "Here is what I found in there. LAST_REST").await;
    call(&ui, "b", "Bash", json!({ "command": "ls" }), ok("x".into())).await;
    assert_eq!(count(&rows(&ui), "LAST_REST"), 0);
    end(&ui).await;
    let after = rows(&ui);
    assert_eq!(count(&after, "LAST_REST"), 1, "{after:#?}");
    assert_eq!(count(&after, "EARLY_REST"), 0, "{after:#?}");
}

#[tokio::test]
async fn a_pinned_view_does_not_move_when_a_row_above_it_grows() {
    let ui = TuiUi::new(TestBackend::new(80, 20));
    ui.set_quiet(true);
    for _ in 0..6 {
        turn(&ui).await;
    }
    screen(&ui);
    let first = ui.quiet_anchors()[0].2;
    ui.scroll(ScrollCmd::PageUp);
    let before = screen(&ui);
    ui.toggle_quiet(first);
    let pane = |s: &str| {
        s.lines()
            .skip(1)
            .take(10)
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(pane(&screen(&ui)), pane(&before));
    ui.toggle_quiet(first);
    assert_eq!(pane(&screen(&ui)), pane(&before));
}

#[tokio::test]
async fn expanding_while_following_the_tail_keeps_the_row_on_screen() {
    let ui = TuiUi::new(TestBackend::new(80, 16));
    ui.set_quiet(true);
    for _ in 0..3 {
        turn(&ui).await;
    }
    call(
        &ui,
        "z",
        "Bash",
        json!({ "command": "LAST_CALL" }),
        ok(body("Z")),
    )
    .await;
    let before = screen(&ui);
    assert!(!ui.is_pinned());
    ui.toggle_row_or_transcript();
    assert!(
        screen(&ui).contains("\u{2714} Bash LAST_CALL"),
        "{}",
        screen(&ui)
    );
    ui.toggle_row_or_transcript();
    assert_eq!(screen(&ui), before);
    assert!(!ui.is_pinned(), "collapsing returns to the live tail");
}

#[tokio::test]
async fn ctrl_r_reaches_every_thought_and_leaves_the_rest() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    turn(&ui).await;
    let closed = rows(&ui);
    ui.toggle_thinking();
    let open = rows(&ui);
    assert_eq!(count(&open, "THINK_ONE_DETAIL"), 1);
    assert!(count(&open, "THINK_TWO_REST") >= 1);
    assert_eq!(count(&open, "NARR_ONE_REST") + count(&open, "READ_"), 0);
    ui.toggle_thinking();
    assert_eq!(rows(&ui), closed);
}

#[tokio::test]
async fn a_resize_recuts_the_rows() {
    let ui = TuiUi::new(TestBackend::new(120, 60));
    ui.set_quiet(true);
    turn(&ui).await;
    screen(&ui);
    ui.terminal.lock().unwrap().backend_mut().resize(50, 60);
    screen(&ui);
    let row = rows(&ui)
        .into_iter()
        .find(|r| r.contains(" Bash "))
        .unwrap();
    assert!(text_width(&row) <= 50, "{row:?}");
}

#[tokio::test]
async fn with_quiet_off_the_key_is_still_the_full_transcript() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    turn(&ui).await;
    ui.toggle_row_or_transcript();
    assert!(ui.transcript_screen());
    ui.toggle_row_or_transcript();
    assert!(!ui.transcript_screen());
}

#[test]
fn a_target_is_elided_on_the_side_that_says_least() {
    let row = |name: &str, input: Value, room| QuietCall::new(name, &input).fit(room).1;
    let path = row("Read", json!({ "file_path": LONG_PATH }), 30);
    assert!(
        path.starts_with('\u{2026}') && path.ends_with("target_file.rs"),
        "{path}"
    );
    let cmd = row("Bash", json!({ "command": "make all\n  && echo done" }), 60);
    assert_eq!(cmd, "make all && echo done");
    let wide = row("Bash", json!({ "command": "\u{6f22}".repeat(50) }), 20);
    assert!(text_width(&wide) <= 15, "{wide}");
    assert_eq!(
        row("mcp__x", json!({ "deep": { "a": 1 } }), 60),
        "",
        "never raw JSON"
    );
}

#[test]
fn a_label_is_the_first_sentence_without_markdown() {
    let s = tool_render::first_sentence;
    assert_eq!(s("## **Plan** for `x`\nmore"), "Plan for x");
    assert_eq!(
        s("```\ncode\n```\nThen the words. And more."),
        "Then the words."
    );
    assert_eq!(
        s("See e.g. the loader in v1.2 there. Next."),
        "See e.g. the loader in v1.2 there."
    );
    assert_eq!(s("  \n---\n"), "");
}

async fn notice(ui: &TuiUi<TestBackend>, level: NoticeLevel, message: &str) {
    ui.emit(UiEvent::Notice {
        level,
        message: message.into(),
    })
    .await;
}

/// The colour of the one row holding `needle`, asserting that all its text wears it.
fn colour(ui: &TuiUi<TestBackend>, needle: &str) -> Option<Color> {
    let t = ui.transcript.lock().unwrap();
    let has = |l: &&Line<'static>| {
        let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
        text.contains(needle)
    };
    let row = t.iter().find(has).expect("the row is on screen");
    let first = row.spans[0].style.fg;
    assert!(row.spans.iter().all(|s| s.style.fg == first), "{row:?}");
    first
}

#[tokio::test]
async fn warnings_and_errors_are_one_coloured_row_that_expands() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    let long = "tail ".repeat(40);
    notice(
        &ui,
        NoticeLevel::Warn,
        &format!("disk is nearly full\n{long}\nWARN_END"),
    )
    .await;
    ui.emit(UiEvent::Error {
        message: format!("gateway refused the call\n{long}\nERR_END"),
    })
    .await;
    call(
        &ui,
        "a",
        "Bash",
        json!({ "command": "false" }),
        ToolOutcome::Error {
            message: "Exit code 1".into(),
        },
    )
    .await;
    notice(&ui, NoticeLevel::Info, "plain information").await;
    let theme = ui.theme.lock().unwrap().clone();
    let (orange, red) = (theme.resolve(Token::Warning), theme.resolve(Token::Error));
    assert_ne!(orange, red);
    assert_eq!(colour(&ui, "! disk is nearly full"), Some(orange));
    assert_eq!(colour(&ui, "\u{2718} gateway refused"), Some(red));
    assert_eq!(colour(&ui, "\u{2718} Bash false"), Some(red));
    let closed = rows(&ui);
    assert_eq!(count(&closed, "_END"), 0, "{closed:#?}");
    assert!(closed.iter().all(|r| text_width(r) <= 80), "{closed:#?}");
    for (_, _, which) in ui.quiet_anchors() {
        ui.toggle_quiet(which);
    }
    let open = rows(&ui);
    assert_eq!((count(&open, "WARN_END"), count(&open, "ERR_END")), (1, 1));
    assert_eq!(colour(&ui, "ERR_END"), Some(red));
    for (_, _, which) in ui.quiet_anchors() {
        ui.toggle_quiet(which);
    }
    assert_eq!(rows(&ui), closed);
    ui.toggle_transcript_screen();
    let full = screen(&ui);
    assert!(
        full.contains("WARN_END") && full.contains("ERR_END"),
        "{full}"
    );
}

#[tokio::test]
async fn a_retry_ladder_still_rewrites_one_row() {
    let retry = |n: u32| format!("model call failed (reset); retrying \u{2014} attempt {n} of 10");
    let ui = TuiUi::new(TestBackend::new(80, 60));
    let loud = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    for ui in [&ui, &loud] {
        for n in 1..=4 {
            notice(ui, NoticeLevel::Warn, &retry(n)).await;
        }
    }
    let quiet = rows(&ui);
    assert_eq!(count(&quiet, "model call failed"), 1, "{quiet:#?}");
    assert_eq!(count(&quiet, "attempt 4 of 10"), 1, "{quiet:#?}");
    ui.set_quiet(false);
    assert_eq!(
        rows(&ui),
        rows(&loud),
        "turning the mode off matches a session without it"
    );
}

#[tokio::test]
async fn an_error_does_not_cost_the_turn_its_answer() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    say(&ui, "The whole answer, in full. ANSWER_REST").await;
    ui.emit(UiEvent::Error {
        message: "late failure".into(),
    })
    .await;
    end(&ui).await;
    let after = rows(&ui);
    assert_eq!(count(&after, "ANSWER_REST"), 1, "{after:#?}");
    assert_eq!(count(&after, "late failure"), 1, "{after:#?}");
}

#[tokio::test]
async fn a_warning_sent_as_information_is_still_orange() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    notice(
        &ui,
        NoticeLevel::Info,
        "warning: the companion does not own its domain",
    )
    .await;
    notice(&ui, NoticeLevel::Info, "jack ready").await;
    ui.push_notice("warning: sent straight to the renderer");
    let theme = ui.theme.lock().unwrap().clone();
    let orange = Some(theme.resolve(Token::Warning));
    assert_eq!(colour(&ui, "! warning: the companion"), orange);
    assert_ne!(colour(&ui, "jack ready"), orange);
    assert_eq!(colour(&ui, "! warning: sent straight"), orange);
}

#[test]
fn folding_breaks_at_spaces_and_keeps_every_word() {
    let text = "alpha beta gamma ".repeat(12) + &"x".repeat(70);
    let rows = fold("  > ", &text, 40);
    assert!(rows.iter().all(|r| text_width(r) <= 40), "{rows:#?}");
    let joined: String = rows
        .iter()
        .flat_map(|r| r[4..].chars())
        .filter(|c| *c != ' ')
        .collect();
    assert_eq!(joined, text.replace(' ', ""));
    assert!(rows[0].ends_with("alpha") || rows[0].ends_with("beta") || rows[0].ends_with("gamma"));
    assert_eq!(
        fold("", "\u{6f22}\u{6f22}", 1).len(),
        2,
        "a cell too narrow still advances"
    );
}

/// Notices come from startup threads while the key reader toggles rows. No row may be lost or
/// covered, and no lock order may deadlock.
#[test]
fn notices_from_other_threads_race_the_toggles_safely() {
    let ui = std::sync::Arc::new(TuiUi::new(TestBackend::new(80, 24)));
    let threads: Vec<_> = (0..3)
        .map(|n| {
            let ui = std::sync::Arc::clone(&ui);
            std::thread::spawn(move || {
                for k in 0..60 {
                    match n {
                        0 => ui.push_notice(&format!("warning: W{k}_\nsecond line")),
                        1 => ui.push_notice(&format!("plain P{k}_")),
                        _ if k % 7 == 0 => ui.set_quiet(!ui.quiet()),
                        _ => ui.toggle_row_or_transcript(),
                    }
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    ui.set_quiet(false);
    let rows = rows(&ui);
    for k in 0..60 {
        assert_eq!(count(&rows, &format!("W{k}_")), 1, "W{k}: {rows:#?}");
        assert_eq!(count(&rows, &format!("P{k}_")), 1, "P{k}: {rows:#?}");
    }
}

/// Everything that is neither the operator nor Jack answering them takes one row, and each such row
/// opens to its whole text.
#[tokio::test]
async fn notices_and_peer_messages_are_one_dim_row_that_expands() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    let long = format!("child finished {} NOTE_END", "and wrote more ".repeat(12));
    notice(&ui, NoticeLevel::Info, &long).await;
    ui.emit(UiEvent::PeerTurn {
        turn: 1,
        from: "rover".into(),
        text: format!("please look {}\nPEER_SECOND", "at this ".repeat(20)),
    })
    .await;
    say(&ui, "PEER_ANSWER stays.").await;
    end(&ui).await;
    let closed = rows(&ui);
    assert_eq!(count(&closed, "\u{25b8} child finished"), 1, "{closed:#?}");
    assert_eq!(
        count(&closed, "\u{25b8} <peer:rover> please"),
        1,
        "{closed:#?}"
    );
    assert_eq!(count(&closed, "PEER_ANSWER"), 1, "{closed:#?}");
    for hidden in ["NOTE_END", "PEER_SECOND"] {
        assert_eq!(count(&closed, hidden), 0, "{hidden}: {closed:#?}");
    }
    ui.toggle_row_or_transcript();
    let open = rows(&ui);
    assert_eq!(count(&open, "\u{25be} <peer:rover>"), 1, "{open:#?}");
    assert_eq!(count(&open, "PEER_SECOND"), 1, "{open:#?}");
    assert_eq!(count(&open, "NOTE_END"), 0, "{open:#?}");
    ui.toggle_row_or_transcript();
    assert_eq!(rows(&ui), closed);
    ui.set_quiet(false);
    let loud = rows(&ui);
    assert_eq!(count(&loud, "NOTE_END"), 1);
    assert_eq!(count(&loud, "PEER_SECOND"), 1);
}

#[tokio::test]
async fn a_command_reply_stays_in_full() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    ui.reply(format!("usage {} REPLY_END", "many words ".repeat(20)));
    let r = rows(&ui);
    assert_eq!(count(&r, "REPLY_END"), 1, "{r:#?}");
    assert!(ui.quiet_anchors().is_empty());
}

/// The key goes to a row that has something to show, not to a short notice that landed after it.
#[tokio::test]
async fn ctrl_o_passes_over_a_notice_with_nothing_more_to_say() {
    let ui = TuiUi::new(TestBackend::new(80, 60));
    ui.set_quiet(true);
    call(
        &ui,
        "a",
        "Bash",
        json!({"command": "ls"}),
        ok("LS_OUT".into()),
    )
    .await;
    notice(&ui, NoticeLevel::Info, "jack ready").await;
    ui.toggle_row_or_transcript();
    let r = rows(&ui);
    assert_eq!(count(&r, "LS_OUT"), 1, "{r:#?}");
}

#[tokio::test]
async fn a_queued_notice_is_rewritten_when_its_prompt_is_delivered() {
    for quiet in [true, false] {
        let ui = TuiUi::new(TestBackend::new(80, 60));
        ui.set_quiet(quiet);
        ui.emit(UiEvent::QueuedPending {
            seq: 1,
            turn: 1,
            text: "STEER".into(),
        })
        .await;
        ui.emit(UiEvent::QueuedNotice {
            seq: 1,
            turn: 1,
            message: "queued for the next step".into(),
        })
        .await;
        assert_eq!(count(&rows(&ui), "queued for"), 1);
        ui.emit(UiEvent::QueuedDelivered {
            seq: 1,
            turn: 1,
            text: "STEER".into(),
        })
        .await;
        for on in [quiet, !quiet] {
            ui.set_quiet(on);
            let r = rows(&ui);
            assert_eq!(count(&r, "queued for"), 0, "{r:#?}");
            assert_eq!(count(&r, "delivered at"), 1, "{r:#?}");
            assert_eq!(count(&r, "STEER"), 1, "{r:#?}");
        }
    }
}

#[tokio::test]
async fn a_running_call_is_one_row() {
    let ui = TuiUi::new(TestBackend::new(80, 40));
    ui.set_quiet(true);
    ui.emit(UiEvent::ToolCallRequested {
        turn: 1,
        call_id: "a".into(),
        name: "Bash".into(),
        input: json!({"command": LONG_CMD}),
    })
    .await;
    ui.emit(UiEvent::ToolOutputDelta {
        call_id: "a".into(),
        chunk: "LIVE_OUT\n".into(),
    })
    .await;
    let (live, _) = ui.activity_lines(80);
    assert_eq!(live.len(), 1, "{live:#?}");
    let text: String = live[0].spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        text.contains(" Bash cargo test") && text.contains("0s"),
        "{text}"
    );
    assert_eq!(text_width(&text), 80, "{text}");
}
