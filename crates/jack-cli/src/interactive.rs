//! The interactive (no-`-p`) launch (#81): construct the ratatui `TuiUi` and drive the agent
//! loop through it.
//!
//! `jack` with no prompt starts an interactive session (`docs/spec/core/cli-surface.md` §1).
//! This module is the *launch wiring*: jack-cli owns it (not jack-tui). It
//!
//! 1. resolves the live provider **first**, so a session that cannot run fails cleanly on the
//!    ordinary screen instead of painting a frame it cannot use (#128),
//! 2. takes the terminal (alternate screen) and constructs the renderer with
//!    [`TuiUi::crossterm`],
//! 3. reads terminal keys into the composer — echoing each edit to the renderer so the user sees
//!    what they type (#132) — the `❯` line (§4; `Enter` submits, the one composer binding
//!    observation pinned, `docs/spec/tui/interactive.md` §6), and
//! 4. for each submitted prompt runs one agent turn over the live provider, pushing the turn's
//!    text and tool lifecycle to the renderer as [`UiEvent`]s, until the process is ended.
//!
//! ## Scope, honestly
//!
//! This is launch wiring, not TUI parity. Streaming *animation*, the model picker, the full
//! status line, the permission dialogs and the observed keybindings beyond `Enter` are the
//! TUI widgets' (#75–#77) and are **not** invented here. The permission seam
//! ([`jack_tui::Ui::request_permission`]) is deliberately left to #75: every observed mode runs
//! a safe command, and interactive ask/block semantics were not pinned.
//!
//! The live key reader lives here rather than in `jack-tui` because jack-cli owns the launch;
//! `TuiUi`'s `next_input`/`queue_input` remain the scripted, non-interactive seam used by tests.
//!
//! ## Clean-room note
//!
//! The launch is Jack's own wiring; the interactive behaviors it targets are reproduced only
//! from `docs/spec/tui/interactive.md`. No reference source is read.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use async_trait::async_trait;
use jack_core::session::{Session, SessionPlan, SessionStore};
use jack_core::{
    agent_tool_definition, Agent, AgentConfig, NotificationChannel, ToolOutput, ToolRunner,
    TurnOutcome,
};
use jack_perm::{PermissionEngine, WorkspaceTrust};
use jack_provider::{AnthropicWire, ContentBlock, Message, Role, ToolDefinition};
use jack_tools::{Tool as _, ToolContext};
use jack_tui::{InputEvent, MouseHint, StopReason, TuiUi, Ui, UiEvent};
use serde_json::Value;

/// Takes over the terminal for the interactive session: enables raw mode, switches to the
/// alternate screen, and hides the cursor (#128, #132). Dropping it restores the terminal, so
/// every normal exit path is clean. The `\u{1b}[?1049h` it writes is the observable marker that
/// the TUI has taken the screen; the startup gate asserts its ABSENCE in captured stdout when the
/// provider cannot be resolved.
///
/// The TUI turns `ECHO`/`ICANON` off (so it can draw the composer itself) and never put them back
/// (#132): a run that exited via `Ctrl-C` left the tty with `-echo -icanon`, breaking the shell.
/// The restore therefore also runs from a **signal** handler, which is the path a `Drop` cannot
/// reach.
struct Screen {
    /// Whether stdout is a terminal. When it is not, the alternate screen and mouse reporting are
    /// never emitted (#200) — a redirected run must not hijack or track a non-terminal.
    is_tty: bool,
}

/// The terminal line settings from just before raw mode was enabled — what a signal-path restore
/// returns to. Stored in atomics because a signal handler cannot lock or allocate.
static SAVED_IFLAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static SAVED_LFLAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static SAVED_SET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Restore `ECHO`/`ICANON` and leave the alternate screen, using **async-signal-safe** calls only
/// (`tcgetattr`/`tcsetattr`/`write`) so it is valid from a signal handler.
fn restore_line_settings() {
    use std::sync::atomic::Ordering;
    if !SAVED_SET.load(Ordering::SeqCst) {
        return;
    }
    unsafe {
        let mut tio: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut tio) == 0 {
            tio.c_iflag = SAVED_IFLAG.load(Ordering::SeqCst) as libc::tcflag_t;
            tio.c_lflag = SAVED_LFLAG.load(Ordering::SeqCst) as libc::tcflag_t;
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &tio);
        }
        // Disable mouse reporting, leave the alternate screen, show the cursor (#200) — exactly the
        // inverse of what `Screen::enter` sets (1000 + 1006, NO motion tracking), so the restore
        // undoes everything. A Jack that dies leaving the terminal in alt-screen with mouse
        // reporting on is worse than no TUI.
        let seq = b"\x1b[?1000l\x1b[?1006l\x1b[?1049l\x1b[?25h";
        libc::write(
            libc::STDOUT_FILENO,
            seq.as_ptr() as *const libc::c_void,
            seq.len(),
        );
    }
}

/// Signal handler: restore the terminal, then re-raise so the exit status still reflects the signal.
extern "C" fn restore_on_signal(sig: libc::c_int) {
    restore_line_settings();
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

impl Screen {
    fn enter() -> std::io::Result<Self> {
        // Only take over a REAL terminal (#200): a redirected/piped run must not emit the
        // alternate-screen or mouse-reporting sequences, and must install no signal handler.
        if !crossterm::tty::IsTty::is_tty(&std::io::stdout()) {
            return Ok(Self { is_tty: false });
        }
        use crossterm::cursor::Hide;
        use crossterm::terminal::EnterAlternateScreen;
        // Capture the pre-launch line settings and arm the signal path before raw mode goes on.
        unsafe {
            let mut tio: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut tio) == 0 {
                SAVED_IFLAG.store(tio.c_iflag as u32, std::sync::atomic::Ordering::SeqCst);
                SAVED_LFLAG.store(tio.c_lflag as u32, std::sync::atomic::Ordering::SeqCst);
                SAVED_SET.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            libc::signal(
                libc::SIGTERM,
                restore_on_signal as *const () as libc::sighandler_t,
            );
            libc::signal(
                libc::SIGINT,
                restore_on_signal as *const () as libc::sighandler_t,
            );
        }
        crossterm::terminal::enable_raw_mode()?;
        // Take the alternate screen, hide the cursor, and enable mouse REPORTING — 1000 (button
        // press/release, incl. the wheel as buttons 64/65) + 1006 (SGR encoding) ONLY.
        //
        // Deliberately NOT crossterm's `EnableMouseCapture`, which also sets 1002/1003 (motion and
        // drag tracking) — verified: crossterm 0.29 `event.rs:325-333` emits 1000h + 1002h + 1003h
        // + 1006h. Motion tracking makes the APPLICATION the consumer of a drag and so suppresses
        // the terminal's own selection; Jack has no drag feature to gain from it, and the operator's
        // #200 complaint is precisely a lost drag-select.
        //
        // This mode/tracking choice is **Jack's own, UNPINNED**: the reference's alternate-screen
        // and mouse behaviour were NOT observed (`docs/provenance/tui.md`, the #132 row; the #200
        // DEC capture returned zero and was ruled an INDETERMINATE). Nothing here claims to match it.
        use std::io::Write as _;
        let mut out = std::io::stdout();
        crossterm::execute!(out, EnterAlternateScreen, Hide)?;
        out.write_all(b"\x1b[?1000h\x1b[?1006h")?;
        out.flush()?;
        Ok(Self { is_tty: true })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if !self.is_tty {
            return;
        }
        use crossterm::cursor::Show;
        use crossterm::terminal::LeaveAlternateScreen;
        use std::io::Write as _;
        let _ = crossterm::terminal::disable_raw_mode();
        let mut out = std::io::stdout();
        // Undo exactly what `enter` set: mouse reporting off (1000 + 1006), then leave alt-screen.
        let _ = out.write_all(b"\x1b[?1000l\x1b[?1006l");
        let _ = crossterm::execute!(out, LeaveAlternateScreen, Show);
    }
}

/// The first-run diagnostic when the provider cannot be resolved (#128).
///
/// Names **Jack's own** variable (`JACK_BASE_URL`) and shows the expected form. It never presents
/// a vendor variable as the thing to set — Jack has no vendor env surface at all (#153 class 2).
/// Only the endpoint-unset case gets this wording; any other resolution failure surfaces its own
/// cause verbatim.
fn provider_unavailable(err: &jack_provider::ProviderError) -> String {
    match err {
        jack_provider::ProviderError::Unsupported(_) => concat!(
            "error: no model gateway is configured for this session\n",
            "\n",
            "Set JACK_BASE_URL to the base URL of the local gateway serving the Messages API, ",
            "for example:\n",
            "\n",
            "    JACK_BASE_URL=http://127.0.0.1:8100"
        )
        .to_string(),
        other => format!("error: {other}"),
    }
}

/// Drive the interactive session to completion. Returns the process exit code.
///
/// `model`, `mcp_config` and `permission_mode` are the CLI's session options; `plan` is the
/// resolved session (new / resume / fork) from `main`.
#[allow(clippy::too_many_arguments)]
pub async fn run_interactive(
    model: Option<&str>,
    mcp_config: Option<&str>,
    permission_mode: Option<&str>,
    plan: &SessionPlan,
    skip_permissions: bool,
    add_dir: &[PathBuf],
    system: Option<&str>,
    allowed_tools: &[String],
    disallowed_tools: &[String],
    trust: WorkspaceTrust,
    effort: &str,
) -> ExitCode {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // 1. Resolve the provider FIRST (#128). A session with no endpoint can never run, so it must
    //    fail here — on the ordinary screen, before any terminal takeover — rather than paint a
    //    full interactive frame it cannot use and then die over it, the error mangled into the
    //    footer because the TUI already owned the screen. (Resolving *which* endpoint is the
    //    config issue's; this only reorders the failure to precede the screen grab. #127)
    // Shared so the lead and every background child talk through one live wire (#181): the
    // `Agent` tool's `run_in_background` path is wired below against this same transport.
    let provider = match AnthropicWire::live_from_env() {
        Ok(provider) => Arc::new(provider),
        Err(err) => {
            eprintln!("{}", provider_unavailable(&err));
            return ExitCode::from(1);
        }
    };

    // 1b. Announce an absent/unstartable SAGE node (#185/#147) on the ORDINARY screen, before the
    //     TUI takes over — a silently-absent brain is the same class of defect as a board that
    //     reads empty, and stderr written after the screen grab would corrupt the composer.
    if let Some(notice) = crate::sage::startup_notice() {
        eprintln!("{notice}");
    }

    // 2. Only now take the screen. Entering the alternate screen is the terminal init; the guard
    //    restores the terminal when it drops, so every later exit path is clean.
    let _screen = match Screen::enter() {
        Ok(screen) => screen,
        Err(err) => {
            eprintln!("error: could not start the interactive TUI: {err}");
            return ExitCode::from(1);
        }
    };

    // 3. The renderer. Attaching to the real terminal is the launch; a failure is fatal. Shared
    //    behind an `Arc` so the blocking key-reader thread can echo the composer as the user
    //    types (#132) while this task drives turns through the same `Ui`.
    let ui = match TuiUi::crossterm() {
        Ok(ui) => Arc::new(ui),
        Err(err) => {
            eprintln!("error: could not start the interactive TUI: {err}");
            return ExitCode::from(1);
        }
    };

    // 3b. The workspace-trust question (#202), asked THROUGH the TUI now that it owns the screen —
    //     `main` used to ask it with a bare `read_line` before the TUI existed. The answer comes
    //     from a real key capture (↑/↓ move, Enter confirms, Esc cancels — the minimal sliver of
    //     #77's input loop). FAIL CLOSED: Esc, EOF, a read error, or the terminal going away all
    //     REFUSE. The TUI-START-FAILURE case is already handled ABOVE — both `Screen::enter` and
    //     `TuiUi::crossterm` return exit 1 before reaching here — so a trust prompt can never
    //     silently become a grant.
    let trust = if trust == WorkspaceTrust::Untrusted {
        use crossterm::event::{Event, KeyCode, KeyEventKind};
        ui.render_workspace_trust(&cwd);
        let accepted = loop {
            match crossterm::event::read() {
                Ok(Event::Key(k)) => {
                    if k.kind == KeyEventKind::Release {
                        continue;
                    }
                    match k.code {
                        KeyCode::Up | KeyCode::Char('k') => ui.dialog_move(-1),
                        KeyCode::Down | KeyCode::Char('j') => ui.dialog_move(1),
                        KeyCode::Enter => break matches!(ui.dialog_selected(), 1),
                        KeyCode::Esc => break false,
                        _ => {}
                    }
                }
                // EOF, a read error, or an unhandled event: REFUSE (fail closed).
                Ok(_) | Err(_) => break false,
            }
        };
        ui.clear_dialog();
        if accepted {
            match crate::trust::TrustStore::open(&crate::config_home()).record(&cwd) {
                Ok(path) => {
                    eprintln!(
                        "jack: trusted {} (recorded in {})",
                        cwd.display(),
                        path.display()
                    );
                    WorkspaceTrust::Trusted
                }
                Err(err) => {
                    eprintln!("jack: could not record trust for {}: {err}", cwd.display());
                    return ExitCode::from(1);
                }
            }
        } else {
            eprintln!("{}", crate::trust::refusal(&cwd));
            return ExitCode::from(1);
        }
    } else {
        trust
    };

    // The same built-in tools the `-p` turn advertises, gated by the permission engine. The
    // beast/SAGE `remember_fact` record tool (#103) is advertised here too.
    let mut set = jack_tools::default_set();
    crate::sage::register(&mut set);
    // #164: `--disallowed-tools` removes the named bare tools from the session (the same removal
    // the `-p` path applies), so the two launch paths cannot drift.
    set.disallow(&crate::toolsel::denied_names(disallowed_tools));
    let mut tools: Vec<ToolDefinition> = set
        .names()
        .filter_map(|name| set.get(name))
        .map(|tool| ToolDefinition {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            input_schema: tool.schema(),
        })
        .collect();
    // The `Agent` tool (#181): advertised so the model can call `run_in_background`, with its
    // runner wired to the real dispatcher below.
    tools.push(agent_tool_definition());
    let engine: Arc<dyn PermissionEngine> = Arc::new(crate::turn::engine_from_env(
        skip_permissions,
        allowed_tools,
    ));
    let runtime = jack_tools::ToolRuntime::new(set, engine.clone(), cwd.clone(), trust);

    // `--mcp-config` servers, connected once for the session (same discovery as `-p`).
    let (mcp_tools, mcp_defs, mcp_instructions) = match mcp_config {
        None => (Vec::new(), Vec::new(), Vec::new()),
        Some(cfg) => match crate::turn::connect_mcp_servers(cfg).await {
            Ok(triple) => triple,
            Err(msg) => {
                eprintln!("error: --mcp-config: {msg}");
                return ExitCode::from(1);
            }
        },
    };
    tools.extend(mcp_defs);

    let model = crate::resolve_model(model);
    let mut agent_config = AgentConfig {
        model,
        max_turns: 8,
        ..Default::default()
    };
    // #167: the resolved `--effort` level (default `high`) rides to the provider as
    // `output_config.effort` on the interactive path too — same value the TUI could read back.
    agent_config.effort = Some(effort.to_string());
    // The system prompt a turn sends (#335): the assembled prompt from this session's resolved
    // facts, or the #155 S1 `--system-prompt` override, plus the #187 skills section — the same
    // composition the `-p` turn and `--dump-system-prompt` use (`crate::session_facts`).
    let config_home = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()))
        .home()
        .to_path_buf();
    let facts = crate::session_facts::build_facts(&crate::session_facts::SessionConfig {
        cwd: cwd.clone(),
        config_home: config_home.clone(),
        layers: jack_config::SettingsLayers::resolve(&cwd, &config_home),
        model: agent_config.model.clone(),
        extra_dirs: add_dir.iter().map(|d| d.display().to_string()).collect(),
        connected_mcp: mcp_instructions,
    });
    agent_config.system = Some(crate::session_facts::compose(
        system,
        &facts,
        &config_home,
        &cwd,
    ));
    // The free-lead wiring (#181): one channel shared by the `Agent`-tool runner (where a child's
    // report lands) and the lead (drained at the top of each turn). The interactive loop reuses one
    // `Agent` across turns, so a background report folds in on the next prompt.
    let channel = NotificationChannel::new();
    let runner = crate::subagents::agent_tool_runner(
        provider.clone(),
        agent_config.clone(),
        cwd.clone(),
        engine.clone(),
        add_dir.to_vec(),
        trust,
        // The lead's `# Environment` block for the sub-agent trailer (P-22) — the assembler's
        // render (jack-architect, P-01/P-02/P-13), reused not re-rendered here. Empty until that
        // renderer lands.
        String::new(),
        channel.clone(),
        Box::new(SessionRunner {
            runtime,
            mcp: mcp_tools,
            cwd: cwd.clone(),
            allowed_roots: add_dir.to_vec(),
        }),
    );
    let agent = Agent::new(
        crate::subagents::shared_provider(provider.clone()),
        agent_config,
    )
    .with_tools(tools, runner)
    .with_background_reports(channel);

    // Open (or copy, or create) the transcript before the first model call, as `-p` does.
    let store = SessionStore::from_env(cwd.clone())
        .unwrap_or_else(|_| SessionStore::new(cwd.clone(), cwd.clone()));
    let mut session: Option<Session> = if plan.persist {
        let opened = match &plan.resume_from {
            Some(parent) if plan.fork => store.fork(parent, &plan.id),
            Some(parent) => store.resume(parent),
            None => store.create(&plan.id),
        };
        match opened {
            Ok(session) => Some(session),
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };
    let mut history = match session.as_ref() {
        Some(session) => match session.history() {
            Ok(history) => history,
            Err(err) => {
                eprintln!("error: session: {err}");
                return ExitCode::from(1);
            }
        },
        None => Vec::new(),
    };

    // #149: render the RESTORED history so `--continue`/`--resume` shows the prior turns instead
    // of an empty transcript. Reuses `emit_messages`, so restored turns carry the same #145
    // attribution as live ones. The whole history is shown — the issue leaves "all or a tail"
    // open, and "all" is what `--continue` implies.
    emit_messages(&*ui, &history, 0).await;

    // The permission *mode* is accepted (spec cli-surface §3) and recorded for the status line
    // (#76). Enforcement of the interactive ask/block semantics is #75's; every observed mode
    // allows a safe command (spec `docs/spec/perm/permission-model.md` §1), so no mode-specific
    // engine is wired here yet.
    let _ = permission_mode;

    // 4. Read keys on a blocking thread; submit on `Enter`. The driver picks them up below. Each
    //    edit echoes the composer through the shared renderer so the user sees what they type.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<InputEvent>();
    let composer_ui = Arc::clone(&ui);
    let mouse_ui = Arc::clone(&ui);
    spawn_key_reader(
        tx,
        move |text| composer_ui.set_composer(text),
        move |hint| mouse_ui.on_mouse(hint),
    );

    // 5. One agent turn per submitted prompt.
    let mut turn: u64 = 0;
    while let Some(event) = rx.recv().await {
        match event {
            InputEvent::Submit { text } => {
                if text.trim().is_empty() {
                    continue;
                }
                turn += 1;
                ui.emit(UiEvent::TurnStarted { turn }).await;
                // Render the user's own turn before the reply (#145): without this the transcript
                // showed only the assistant's text, so the user's message was invisible and nothing
                // marked who was speaking. Emitted before `agent.run` so it precedes the reply.
                ui.emit(UiEvent::UserTurn {
                    turn,
                    text: text.clone(),
                })
                .await;

                let start = history.len();
                history.push(Message {
                    role: Role::User,
                    content: vec![ContentBlock::Text { text: text.clone() }],
                });
                if let Some(session) = session.as_mut() {
                    if let Err(err) = session.record_prompt(&text) {
                        eprintln!("error: session: {err}");
                    }
                }

                match agent.run(history.clone()).await {
                    Ok(result) => {
                        if let Some(session) = session.as_mut() {
                            for message in &result.messages[start + 1..] {
                                if let Err(err) = session.record_message(message) {
                                    eprintln!("error: session: {err}");
                                }
                            }
                            if let Err(err) = session.record_last_prompt(&text) {
                                eprintln!("error: session: {err}");
                            }
                        }
                        emit_messages(ui.as_ref(), &result.messages[start + 1..], turn).await;
                        ui.emit(UiEvent::TurnFinished {
                            turn,
                            stop_reason: stop_reason(&result.outcome),
                        })
                        .await;
                        history = result.messages;
                    }
                    Err(err) => {
                        eprintln!("error: provider: {err}");
                        ui.emit(UiEvent::Error {
                            message: format!("provider: {err}"),
                        })
                        .await;
                        ui.emit(UiEvent::TurnFinished {
                            turn,
                            stop_reason: StopReason::Error,
                        })
                        .await;
                    }
                }
            }
            // The reader only emits `Quit` (EOF/error). `Interrupt` has no observed binding
            // (#77 holds it) and is not produced; treat it as a no-op.
            InputEvent::Interrupt => {}
            InputEvent::Quit => break,
        }
    }

    ExitCode::SUCCESS
}

/// Map the core's [`TurnOutcome`] onto the renderer's [`StopReason`] for the status line.
///
/// Only `EndTurn` and `Aborted` have an unambiguous counterpart; the gate conditions and the
/// turn cap surface as `Error` rather than being mislabeled (the exact status tokens are #76's).
fn stop_reason(outcome: &TurnOutcome) -> StopReason {
    match outcome {
        TurnOutcome::EndTurn => StopReason::EndTurn,
        TurnOutcome::Aborted => StopReason::Interrupted,
        TurnOutcome::MaxTurns | TurnOutcome::StopCondition(_) => StopReason::Error,
    }
}

/// Replay the turn's newly-produced messages to the renderer as [`UiEvent`]s.
///
/// Granularity is per message, not per streamed delta: the streaming *animation* is explicitly
/// not covered (`docs/spec/tui/interactive.md` §7), so the assembled text is emitted whole.
async fn emit_messages<U: Ui>(ui: &U, messages: &[Message], turn: u64) {
    for message in messages {
        match message.role {
            Role::Assistant => {
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text } => {
                            ui.emit(UiEvent::AssistantTextDelta {
                                turn,
                                text: text.clone(),
                            })
                            .await;
                            ui.emit(UiEvent::AssistantTextDone { turn }).await;
                        }
                        ContentBlock::ToolUse { id, name, input } => {
                            ui.emit(UiEvent::ToolCallRequested {
                                turn,
                                call_id: id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                            })
                            .await;
                            ui.emit(UiEvent::ToolCallStarted {
                                call_id: id.clone(),
                            })
                            .await;
                        }
                        ContentBlock::ToolResult { .. } => {}
                    }
                }
            }
            Role::User => {
                for block in &message.content {
                    match block {
                        // The user's own turn, attributed (#145, #149) — needed so a RESTORED
                        // session shows the prior prompt, not just the reply.
                        ContentBlock::Text { text } => {
                            ui.emit(UiEvent::UserTurn {
                                turn,
                                text: text.clone(),
                            })
                            .await;
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        } => {
                            let outcome = if *is_error {
                                jack_tui::ToolOutcome::Error {
                                    message: display_content(content),
                                }
                            } else {
                                // The wire content may be a bare string or a block array (e.g. an
                                // image, #94); the TUI shows text and keeps the array as `data`.
                                jack_tui::ToolOutcome::Ok {
                                    content: display_content(content),
                                    data: matches!(content, Value::Array(_))
                                        .then(|| content.clone()),
                                }
                            };
                            ui.emit(UiEvent::ToolCallFinished {
                                call_id: tool_use_id.clone(),
                                outcome,
                            })
                            .await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Read terminal keys on a blocking thread, translating them into [`InputEvent`]s.
///
/// The composer is line-edited here — printable keys append, `Backspace` deletes, `Enter`
/// submits (the one composer binding pinned, spec §6). Every edit is echoed through `on_edit`
/// so the renderer redraws the composer line (#132): without this the user types blind.
/// `Ctrl-C` is Jack's own process escape, not a reproduced reference binding (its binding was
/// not observed; `#77` holds it). A read error (terminal gone) ends the session.
///
/// Raw mode is owned by [`Screen`] (enabled before this thread starts, restored on exit incl.
/// signals); this thread must not toggle it, or the restore races process exit.
fn spawn_key_reader<F, M>(
    tx: tokio::sync::mpsc::UnboundedSender<InputEvent>,
    on_edit: F,
    on_mouse: M,
) where
    F: Fn(String) + Send + 'static,
    M: Fn(MouseHint) + Send + 'static,
{
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

    std::thread::spawn(move || {
        let mut line = String::new();
        loop {
            match crossterm::event::read() {
                Ok(Event::Key(key)) => {
                    // On Unix reads are presses; ignore any release/repeat delivery.
                    if key.kind == KeyEventKind::Release {
                        continue;
                    }
                    match key.code {
                        KeyCode::Enter => {
                            let text = std::mem::take(&mut line);
                            on_edit(String::new()); // clear the composer on submit
                            if tx.send(InputEvent::Submit { text }).is_err() {
                                break;
                            }
                        }
                        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            let _ = tx.send(InputEvent::Quit);
                            break;
                        }
                        KeyCode::Char(c) => {
                            line.push(c);
                            on_edit(line.clone());
                        }
                        KeyCode::Backspace => {
                            line.pop();
                            on_edit(line.clone());
                        }
                        _ => {}
                    }
                }
                // Mouse (#200): the wheel scrolls the transcript, a left click moves the composer
                // caret. Jack enables mouse *reporting* without motion tracking (1000 + 1006), so
                // these arrive while the terminal still owns drag-selection — the operator keeps
                // his drag-select, which is the whole of #200. Reporting is on only when stdout is
                // a tty (see [`Screen`]).
                Ok(Event::Mouse(m)) => {
                    use crossterm::event::{MouseButton, MouseEventKind};
                    match m.kind {
                        MouseEventKind::ScrollUp => on_mouse(MouseHint::ScrollUp),
                        MouseEventKind::ScrollDown => on_mouse(MouseHint::ScrollDown),
                        MouseEventKind::Down(MouseButton::Left) => {
                            on_mouse(MouseHint::Click(m.column, m.row));
                        }
                        _ => {}
                    }
                }
                // Other non-key events (resize, focus) do not affect the composer.
                Ok(_) => {}
                Err(_) => {
                    let _ = tx.send(InputEvent::Quit);
                    break;
                }
            }
        }
    });
}

/// The human-readable text of a wire `tool_result` content, which may be a bare string or an
/// array of content blocks (#94). Text blocks are joined; an image-only array renders `[image]`.
fn display_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let text: String = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(
                    "
",
                );
            if !text.is_empty() {
                text
            } else if blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("image"))
            {
                "[image]".into()
            } else {
                content.to_string()
            }
        }
        other => other.to_string(),
    }
}

/// The built-in + MCP tool dispatcher for the interactive session (the `-p` `McpRunner` shape).
struct SessionRunner {
    runtime: jack_tools::ToolRuntime,
    mcp: crate::turn::McpTools,
    cwd: PathBuf,
    /// Additional readable roots (`--add-dir`, #142), carried into every tool call's scope.
    allowed_roots: Vec<PathBuf>,
}

#[async_trait]
impl ToolRunner for SessionRunner {
    async fn run(&self, tool: &str, input: &Value) -> ToolOutput {
        let ctx = ToolContext {
            workspace_root: self.cwd.clone(),
            cwd: self.cwd.clone(),
            call_id: String::new(),
            allowed_roots: self.allowed_roots.clone(),
        };
        if let Some(mcp) = self.mcp.iter().find(|t| t.name() == tool) {
            return crate::turn::tool_output(mcp.call(input.clone(), &ctx).await);
        }
        crate::turn::tool_output(self.runtime.invoke(tool, input.clone(), &ctx).await)
    }
}
