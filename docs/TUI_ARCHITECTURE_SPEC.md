# Terminal UI (TUI) Architecture — Implementation Spec

> A self-contained description of how the interactive terminal UI of a conversational coding-agent CLI
> is built and behaves. Written for a developer with **no prior context and no access to the source
> tree**. All code below is **illustrative pseudo-code** that conveys the mechanism — it is not copied
> from any codebase and does not name real files, modules, or symbols. Product and vendor names have
> been removed; the application is referred to throughout as **the CLI**, the on-screen AI as **the
> Assistant**, and the terminal-rendering layer as **the renderer**.

---

## 0. Executive summary

The CLI is a full-screen terminal application. Its UI is a **React component tree rendered to the
terminal** (the same model as a browser React app, except the "DOM" is a grid of character cells and
ANSI escape codes instead of HTML). A single long-lived screen — the **REPL** — owns the conversation
and drives one *turn* at a time:

```
user types ─▶ submit ─▶ build request ─▶ stream model output ─▶ fold deltas into state
     ▲                                                                      │
     └──────────────── turn completes, prompt re-armed ◀────────────────────┘
```

Everything the user sees — the scrolling transcript, the live-typing Assistant text, the spinner, the
permission prompts, the slash-command dropdown — is React state re-rendered on every streaming event.
The renderer diffs the component tree and repaints only the character cells that changed.

Three ideas carry most of the design:

1. **Streaming is state.** Each partial token/chunk from the model is appended to a React state value;
   the re-render shows the new text. There is no imperative "print to stdout".
2. **One turn at a time.** A concurrency guard ensures a second submission cannot start while a turn is
   streaming. Interrupts abort the in-flight turn, they do not queue a second one.
3. **The transcript is virtualized.** In full-screen mode the app takes over the alternate screen
   buffer and renders only the visible slice of a potentially enormous message list, so performance is
   independent of conversation length.

---

## 1. Rendering model & process startup

### 1.1 React-to-terminal

The UI uses a **reconciler that renders React elements to a terminal** rather than to HTML. The
primitives are not `<div>`/`<span>` but layout and text boxes:

- `<Box>` — a flexbox container (supports `flexDirection`, `padding`, `borderStyle`, `width`, etc.).
- `<Text>` — a run of styled text (`color`, `bold`, `dimColor`, `inverse`, …).

A hook, here called `useInput`, delivers raw keystrokes to components. On mount the renderer puts the
terminal into **raw mode** (so it receives every keypress, including arrows and Ctrl-combos, without
line buffering) and restores cooked mode on exit.

```tsx
// Illustrative: the two primitives and the keystroke hook
function Spinner() {
  const [frame, setFrame] = useState(0)
  useInterval(() => setFrame(f => (f + 1) % FRAMES.length), 80)
  return <Text color="accent">{FRAMES[frame]}</Text>
}

function useInput(handler: (input: string, key: KeyMeta) => void) {
  useEffect(() => {
    stdin.setRawMode(true)
    const onData = (buf: Buffer) => handler(...decodeKey(buf))
    stdin.on('data', onData)
    return () => { stdin.off('data', onData); stdin.setRawMode(false) }
  }, [handler])
}
```

> **Theming:** the whole tree is wrapped once in a `ThemeProvider` at render time, so every `<Text>`
> colour resolves against the active theme (light/dark/custom). Components ask for *semantic* colours
> (`"accent"`, `"error"`, `"dimmed"`) rather than literal ANSI codes.

### 1.2 Startup chain

```
bin entry  ─▶  CLI bootstrap  ─▶  main()  ─▶  create render root  ─▶  render(<App><REPL/></App>)
                                                                   └▶  await root.waitUntilExit()
```

`main()` parses flags, resolves the working directory and config, creates the render **root**, mounts
the tree, kicks off background prefetches (model list, auth check, MCP connections), and then simply
awaits the root's exit promise. The process stays alive for exactly as long as the React tree is
mounted.

```tsx
// Illustrative bootstrap
async function main(argv) {
  const ctx = await resolveRuntimeContext(argv)      // cwd, config, model, flags
  const root = await createRenderRoot(ctx.renderOptions)
  root.render(
    <App {...appProps}>
      <REPL {...replProps} />
    </App>,
  )
  startBackgroundPrefetches(ctx)                      // non-blocking
  await root.waitUntilExit()                          // resolves when the UI unmounts
}
```

### 1.3 The root `App` component

`App` is deliberately thin: it is **only a provider stack** and holds no conversation state. It wires up
the cross-cutting contexts and renders its children (the REPL):

```tsx
function App({ children }) {
  return (
    <FpsMetricsProvider>        {/* frame timing / render cost */}
      <StatsProvider>           {/* token + cost counters */}
        <AppStateProvider>      {/* tasks, permission context, misc app-wide state */}
          {children}
        </AppStateProvider>
      </StatsProvider>
    </FpsMetricsProvider>
  )
}
```

---

## 2. The REPL and the turn loop

The **REPL** is the single large interactive screen. It owns the conversation and the machinery that
turns one user submission into one streamed Assistant response.

### 2.1 State the REPL owns

```ts
// Illustrative REPL state
const [messages, setMessages]             = useState<Message[]>([])   // the committed transcript
const [streamingText, setStreamingText]   = useState<string | null>(null)   // Assistant text, mid-stream
const [streamingToolUses, setStreamingToolUses] = useState<ToolUseBlock[]>([]) // tool calls, mid-stream
const [streamingThinking, setStreamingThinking] = useState<string | null>(null)
const [streamMode, setStreamMode]         = useState<StreamMode>('idle') // 'responding' | 'tool-input' | ...
const [isLoading, setIsLoading]           = useState(false)
const [screen, setScreen]                 = useState<'prompt' | 'transcript'>('prompt')
const [inputMode, setInputMode]           = useState<'prompt' | 'bash'>('prompt')

const abortControllerRef = useRef<AbortController | null>(null)
const messagesRef        = useRef(messages)       // stable read inside async loops
const apiMetricsRef      = useRef<ApiMetrics>()   // tokens, TTFT, tokens/sec
const loadingStartRef    = useRef<number>()
```

Note the split between **committed** state (`messages`) and **in-flight** state (`streamingText`,
`streamingToolUses`, `streamingThinking`). The live text is kept separate while it is still arriving;
when the turn completes it is flushed into `messages` as a normal, memoized message.

### 2.2 The loop

```tsx
// Illustrative: the heart of a turn
async function runTurn(userInput: string) {
  if (queryGuard.isBusy()) return            // one turn at a time — refuse re-entry
  queryGuard.begin()

  const abort = new AbortController()
  abortControllerRef.current = abort
  setIsLoading(true)
  loadingStartRef.current = Date.now()

  const request = await buildRequest({
    messages: messagesRef.current,
    systemPrompt,                            // assembled elsewhere (see the Agent-Prompts spec)
    userContext, systemContext,
    canUseTool,                              // permission bridge, see §8
    signal: abort.signal,
  })

  try {
    for await (const event of query(request)) {
      onQueryEvent(event)                    // folds each event into React state (see §4)
    }
  } finally {
    resetLoadingState()                      // clear spinner, flush streaming → messages
    queryGuard.end()
    onTurnComplete?.(messagesRef.current)
  }
}
```

`query(...)` is an **async generator**: it performs the model call, parses the streamed response, runs
any tool calls the model requests (pausing for permission via `canUseTool`), appends tool results, and
loops until the model stops asking for tools. Each yielded `event` is one incremental update. The UI
never blocks: it renders whatever state exists and re-renders as each event lands.

```
query() yields, in order, events like:
  stream_request_start
  stream_event { text_delta }        × many   ──▶ append to streamingText
  stream_event { input_json_delta }  × many   ──▶ merge into a streamingToolUses block
  assistant_message (final)                    ──▶ commit to messages[]
  tool_use_start / tool_result                 ──▶ commit tool rows
  (loop if the model asked for a tool)
  turn_done
```

---

## 3. Input capture

### 3.1 The prompt component

The bottom-of-screen prompt is a composite: a bordered `<Box>` containing a **text field**, a **mode
indicator** on the left, and a **footer** (hints, token stats, suggestion dropdown) below. The text
field delegates editing to a cursor/edit hook.

```tsx
// Illustrative prompt shell
function PromptInput({ onSubmit, mode }) {
  const [value, setValue] = useState('')
  const { onInput, renderedWithCursor } = useTextInput({
    value, onChange: setValue, multiline: true,
    onSubmit: () => { onSubmit(value); setValue('') },
  })
  useInput(onInput)                          // feed keystrokes to the editor
  return (
    <Box borderStyle="round" borderColor={mode === 'bash' ? 'bashBorder' : 'promptBorder'}>
      <ModeIndicator mode={mode} />          {/* "! " for bash, a pointer glyph otherwise */}
      <Text>{renderedWithCursor}</Text>
    </Box>
  )
}
```

### 3.2 The editing engine

A hook owns a **cursor model** over the current string: insertion, deletion, and the usual readline
motions. It supports multiline input and emacs-style kill operations.

```ts
// Illustrative cursor operations the editor exposes
cursor.insert(str)
cursor.deleteBackward() / cursor.deleteForward()
cursor.deleteToLineStart() / cursor.deleteToLineEnd()
cursor.deleteWordBefore()
cursor.moveLeft() / moveRight() / moveWordLeft() / moveWordRight()
cursor.moveToLineStart() / moveToLineEnd()
```

Submission is **Enter** on a single logical line; a trailing backslash or an explicit modifier inserts a
newline instead of submitting (multiline). The editor exposes an `onSubmit` callback the prompt wires to
the turn loop.

### 3.3 Input history (Up / Down)

A separate hook tracks previously submitted prompts and maps **Up/Down** to older/newer entries, but
**only while the composer is non-empty**. On an empty composer, Up/Down scroll the transcript instead
(reading), so the keys are state-dependent: **empty = scroll, non-empty = history** (#215 — the shipped
rule). History navigation is **suppressed while a multi-item suggestion dropdown is open** (there,
Up/Down move the selection instead).

> **Shipped rule.** The unconditional default map in §10 (captured as `up: historyPrev` /
> `down: historyNext`) is superseded by #215's composer-state classifier. The mechanism below is
> unchanged; its `enabled` predicate gains the non-empty-composer term.

```ts
// Illustrative
const { onHistoryUp, onHistoryDown, resetHistory } = useArrowKeyHistory({
  entries: submittedPrompts,
  onPick: text => setValue(text),
  enabled: value.length > 0 && !(suggestions.open && suggestions.count > 1),
})
```

### 3.4 Paste handling

The terminal's **bracketed-paste** mode is enabled, so a paste arrives wrapped in sentinel escape
sequences and can be distinguished from typing. Large pastes are **not inlined** into the visible input;
they are stored as referenced blobs and shown as a compact placeholder, keeping the prompt readable:

```ts
// Illustrative paste capture
onPasteStart() { pasteBuffer = '' }
onPasteChunk(s) { pasteBuffer += s }
onPasteEnd() {
  const id = pastedContent.store(pasteBuffer)          // keep the blob out of the editable buffer
  cursor.insert(`[pasted #${id}, ${lineCount} lines] `) // user sees a placeholder, not 4000 lines
}
```

### 3.5 Double-Escape

Pressing **Esc twice quickly** clears the current input and pushes it into history. A single Esc, while
a turn is streaming, is an **interrupt** (see §9).

The cleared text is recallable — but, under §3.3's shipped classifier, not from the now-empty composer:
type any character to make the composer non-empty, then Up.

---

## 4. Streaming & incremental rendering

### 4.1 Folding deltas into state

A single stream handler turns each low-level event into a React state update. The important cases:

```ts
// Illustrative stream handler
function handleStreamEvent(ev, hooks) {
  switch (ev.type) {
    case 'text_delta':
      hooks.onStreamingText(prev => (prev ?? '') + ev.text)   // Assistant typing
      return
    case 'input_json_delta':
      hooks.onStreamingToolUses(blocks =>
        mergePartialJson(blocks, ev.toolUseId, ev.partialJson)) // a tool call's args, arriving piecemeal
      return
    case 'thinking_delta':
      hooks.onStreamingThinking(prev => (prev ?? '') + ev.text)
      return
    case 'message_stop':
      hooks.commitStreamingToMessages()                        // flush in-flight → transcript
      return
  }
}
```

### 4.2 Avoiding reflow while typing

Rendering a *growing* block of wrapped text every token would cause the whole paragraph to re-wrap and
flicker. Two mitigations:

- The visible streaming text is **clipped to its last complete line boundary** so the tail doesn't
  jitter as a word is being formed.
- The stream handler batches rapid deltas within a short window into one state update.

```ts
// Illustrative clip-to-last-complete-line
const visibleStreamingText = clipToLastNewline(streamingText) // hide the partial final line
```

### 4.3 Static vs dynamic regions, and virtual scroll

Naïvely, a terminal React app marks already-finished output as **static** (printed once, never repainted)
and keeps only the active region dynamic. This app does that for non-interactive/export paths, but for
the **interactive full-screen transcript** it does something stronger:

- It switches the terminal to the **alternate screen buffer** (the same mechanism a pager or editor
  uses) and takes over the whole window.
- It renders a **virtualized message list**: only the messages intersecting the current viewport are
  actually turned into components. Scrolling changes the visible slice.

```tsx
// Illustrative virtual list
function VirtualMessageList({ messages, viewportHeight, scrollTop }) {
  const { startIndex, endIndex, offsetY } = computeVisibleWindow(messages, viewportHeight, scrollTop)
  return (
    <Box flexDirection="column" marginTop={-offsetY}>
      {messages.slice(startIndex, endIndex).map(m => <MessageRow key={m.id} message={m} />)}
    </Box>
  )
}
```

This is why performance stays flat even after thousands of turns: render cost tracks the *viewport*, not
the *history*.

### 4.4 Bounding array growth during a turn

Progress "ticks" from a long-running tool (e.g. a build printing lines) would otherwise append thousands
of transient rows. Instead, a new tick for the *same* tool **replaces** the previous tick row rather than
appending, so the in-flight transcript stays bounded:

```ts
// Illustrative: replace-last-same-tool instead of append
setMessages(prev => upsertEphemeralProgress(prev, toolUseId, latestTickText))
```

### 4.5 Re-render control

`messages` is a large array; re-rendering every row on every token would be wasteful. The list component
uses a **custom memo comparator**: each row is memoized by message identity, and only the streaming tail
(the in-flight text and the `streamingToolUses` array) is treated as "always changed".

```tsx
const MessageRow = React.memo(MessageRowImpl, (a, b) =>
  a.message === b.message && a.width === b.width)   // committed rows reconcile only if their message changes
```

---

## 5. Message rendering

Each message has a **type**, and a dispatcher maps it to a per-type renderer:

| Message kind                | Rendered as |
|-----------------------------|-------------|
| user text                   | the user's prompt, indented, in a neutral colour |
| assistant text              | markdown-rendered prose (see §6) |
| assistant thinking          | dimmed, collapsible reasoning block |
| assistant tool-use          | a one-line "calling *tool*(args)" header + a tool-specific preview |
| tool result                 | the tool's output, often diff/code-highlighted, truncated with a "+N lines" footer |
| plan / approval             | a boxed, highlighted block awaiting a decision |
| system / error notices      | a coloured banner |

```tsx
// Illustrative dispatcher
function MessageRow({ message, width }) {
  switch (message.kind) {
    case 'user_text':        return <UserText {...message} />
    case 'assistant_text':   return <Markdown width={width}>{message.text}</Markdown>
    case 'thinking':         return <ThinkingBlock {...message} />
    case 'tool_use':         return <ToolUseHeader {...message} />
    case 'tool_result':      return <ToolResult {...message} width={width} />
    case 'plan':             return <PlanApproval {...message} />
    default:                 return <Notice {...message} />
  }
}
```

The live, still-streaming Assistant text is rendered by a **streaming markdown** variant just below the
committed list, so the user sees it type; on `message_stop` it becomes a committed `assistant_text` row
and the streaming region empties.

### 5.1 Quiet mode

Quiet mode (`--quiet`, `/quiet [on|off]`, `ui.quiet` in settings; off by default) is a second **layout**
over the same stored messages. The flag outranks the setting. No content is dropped, so switching the
mode re-lays the whole transcript in either direction.

| Message kind                         | Quiet layout |
|--------------------------------------|--------------|
| user text, queued prompts            | in full |
| the answer                           | in full |
| replies to slash commands and `!`    | in full |
| tool call, running or finished       | one row: state marker, tool name, primary target |
| thinking                             | one row: its first sentence |
| narration (prose before a tool call) | one row: its first sentence |
| notices, messages from peer sessions | one dim row |
| warnings / errors                    | one orange / red row |

- A row is elided to the pane width and never wraps. A path loses its head, anything else its tail.
- Prose is **narration** when a tool call follows it in the same turn. It therefore streams in full and
  collapses when the call arrives. The last prose of a turn is always the answer, even if a call came
  after it.
- `ctrl+o` toggles one row in place: the focused row, else the row it last opened, else the newest one
  with more to show. A scrolled view stays on the line it was showing.
- A running call's live output is hidden until the call finishes and its row is expanded.
- Headless output (`-p`) is not affected.

---

## 6. Markdown & syntax highlighting

### 6.1 Markdown

Assistant prose is Markdown. A lexer tokenizes the text and a renderer maps tokens to `<Text>`/`<Box>`:
headings (bold/underline), lists (bullet glyphs + indent), block quotes, inline code (inverse/dim),
links, and tables (a dedicated table renderer that measures column widths).

Two performance notes that matter for a live stream:

- A **fast-path check** (`hasMarkdownSyntax`) skips the lexer entirely for plain text.
- Parsed tokens are **cached** keyed by the source string, so re-rendering an unchanged block during
  streaming doesn't re-lex it.

```tsx
// Illustrative
function Markdown({ children: src, width }) {
  if (!hasMarkdownSyntax(src)) return <Text>{src}</Text>     // cheap path
  const tokens = tokenCache.get(src) ?? tokenCache.set(src, lex(src))
  return renderTokens(tokens, width)
}
```

### 6.2 Code blocks & diffs

Fenced code blocks and file diffs are **syntax-highlighted** against the active theme. A highlighter
turns source + language into coloured spans; a diff renderer additionally paints added/removed lines and
can show structured (side-by-side or inline) diffs. Long blocks are given a horizontal-scroll container
and/or truncated with a footer.

```tsx
// Illustrative highlighted code
function HighlightedCode({ code, language, width }) {
  const colored = highlight(code, language, theme)   // array of {text, color} spans per line
  return (
    <Box flexDirection="column">
      {colored.map((line, i) => (
        <Text key={i}>{line.map(span => <Text color={span.color}>{span.text}</Text>)}</Text>
      ))}
    </Box>
  )
}
```

---

## 7. Status, spinner & statusline

### 7.1 The working spinner

While a turn streams, a spinner shows next to a **verb** ("Thinking", "Working", …) and a compact live
readout: elapsed time, output tokens, and tokens/sec. The verb is chosen once per turn (so it doesn't
flicker between words); the frame animates on a timer. The spinner's *label* reflects `streamMode`
(`responding`, `tool-input`, etc.), which the stream handler sets.

A turn's verb is a claim about what the **model** is doing, and that claim is false while a tool call
executes: a foreground command leaves the model idle for its whole duration. The verb is therefore
**state-first**: while a call is in flight the row says **`Running`** (an executor is running, not a
model thinking), and reverts to the turn's own verb when the last call returns. It is set from the
tool-call start/finish events, so it is still stable for the whole call and never flickers between
words — the per-turn stability above is preserved, not replaced.

The same silence has a second consequence, and it is the reason this row needs a tick: the renderer
owns no clock of its own beyond the turn's start, so it repaints only when something arrives. A
foreground command is silent by nature (`ToolCallStarted` … `ToolCallFinished`, nothing between), so
without a tick the elapsed cell is never recomputed and the row freezes on a stale figure. The driver
therefore repaints the live row on a short tick **while a call is in flight** — the one state whose
silence is expected. A streaming model keeps its event-driven frames.

```tsx
// Illustrative
function SpinnerWithVerb({ mode, startedAt, metrics, toolRunning }) {
  const turnVerb = useMemo(() => pickVerb(), [])      // stable for this turn
  const verb = toolRunning ? 'Running' : turnVerb     // state-first, still stable per call
  const frame = useSpinnerFrame()
  const elapsed = useElapsed(startedAt)               // ticked while toolRunning
  return (
    <Text>
      <Text color="accent">{frame}</Text> {verb}…{'  '}
      <Text dimColor>{elapsed}s · {metrics.outputTokens} tok · {metrics.tps} tok/s</Text>
    </Text>
  )
}
```

When idle, the spinner is replaced by a terse idle status line (e.g. a hint about how to exit or switch
modes).

### 7.2 The statusline

Separately from the on-screen footer, the app can emit a **statusline payload** that a user-provided
script formats (model name, workspace, cost, context-window %, rate-limit state, current mode/agent).
This is a structured object handed to an external formatter, not a fixed on-screen widget:

```ts
// Illustrative statusline payload
{
  model: 'the configured model',
  workspace: { cwd, projectName },
  cost: { totalUsd },
  context_window: { used, max, pct },
  rate_limits: { ... },
  mode: 'default' | 'acceptEdits' | 'plan' | 'bypass',
}
```

---

## 8. Permission prompts (tool approval)

When the model asks to use a tool, the turn loop does **not** run it blindly. A bridge callback,
`canUseTool`, decides: allow silently (rule already permits it), reject (rule forbids it), or **ask the
user**. When it must ask, it surfaces a confirmation object and the UI renders a prompt.

```ts
// Illustrative permission bridge
async function canUseTool(tool, input, { signal }): Promise<Decision> {
  const ruled = rules.evaluate(tool, input)
  if (ruled === 'allow')  return { behavior: 'allow' }
  if (ruled === 'deny')   return { behavior: 'deny', message: 'blocked by rule' }
  // otherwise, ask — resolves when the user answers the on-screen prompt
  return await askUser({ tool, input, signal })
}
```

### 8.1 The prompt UI

A dispatcher picks a **per-tool request component** (a file-edit approval shows a diff; a shell approval
shows the command; a fetch approval shows the URL; a plan-exit approval shows the plan). Each renders a
small **select** with the standard options and an optional free-text feedback field:

```tsx
// Illustrative permission prompt
function PermissionPrompt({ title, preview, options, onSelect }) {
  return (
    <Box flexDirection="column" borderStyle="round" borderColor="warning">
      <Text bold>{title}</Text>
      {preview}                                   {/* diff / command / url, tool-specific */}
      <Select
        options={options}                         // e.g. Yes · Yes, and don't ask again · No (give feedback)
        onSelect={(value, feedback) => onSelect(value, feedback)}
      />
    </Box>
  )
}
```

Typical options: **Yes** (once), **Yes, and don't ask again for this kind** (writes a rule), **No** (and
optionally type feedback that is returned to the model as the tool result). The prompt also binds the
**interrupt** key (Ctrl-C) to "reject", so an impatient Ctrl-C answers *no* rather than killing the app.

### 8.2 Where it appears

The prompt is rendered as an **overlay / sticky footer** above the input line, so it is visible without
scrolling. Long previews (e.g. a full plan) are pinned as a sticky region so the decision options stay on
screen.

---

## 9. Modes, interrupts & exit

### 9.1 Permission modes (Shift+Tab cycles)

A **permission mode** governs how freely tools run. Pressing the mode-cycle key steps through them:

| Mode              | Behaviour |
|-------------------|-----------|
| default           | ask for anything not already ruled allowed |
| accept-edits      | auto-approve file edits, still ask for riskier tools |
| plan              | the Assistant may only read/plan; no mutating tools until the plan is approved |
| bypass            | run everything without asking (guarded by an explicit opt-in dialog) |

The current mode is shown in the prompt's border/indicator, and entering the most permissive mode
requires confirming a one-time dialog.

### 9.2 Input modes

A leading character switches the *input* mode for that submission:

- normal prompt → sent to the Assistant.
- `!` prefix → **shell mode**: the line is run as a shell command in the session and its output is
  inserted into the conversation (the prompt border/colour changes to signal this).

```ts
// Illustrative
function getModeFromInput(text) {
  if (text.startsWith('!')) return { mode: 'bash', body: text.slice(1) }
  return { mode: 'prompt', body: text }
}
```

### 9.3 Plan mode

In plan mode the Assistant investigates and then presents a **plan block** for approval. Approving exits
plan mode (optionally into accept-edits) and lets implementation proceed; rejecting keeps it read-only.
The plan and its approval are rendered as dedicated, highlighted message rows.

### 9.4 Transcript screen

A key toggles between the `prompt` screen and a full-screen **transcript** scrollback view for reading
back long histories without the prompt in the way. The key is `ctrl+o` (`toggle-transcript`), or
`ctrl+f` (`full-transcript`) in either layout. In quiet mode `ctrl+o` toggles one row instead (§5.1).

### 9.5 Interrupt (Esc) and exit (Ctrl-C ×2 / Ctrl-D)

- **Esc** while streaming aborts the in-flight turn via its `AbortController`. With an empty prompt it
  can also step back out of a transient mode (e.g. leave shell mode).
- **Ctrl-C** is a **double-press to exit**: the first press shows "Press Ctrl-C again to exit"; a second
  within a short window (~800 ms) unmounts the app. During an active turn, Ctrl-C first **interrupts**.
- **Ctrl-D** on an empty prompt exits.

```ts
// Illustrative double-press exit
const pressExit = useDoublePress(
  () => showHint('Press Ctrl-C again to exit'),  // first press
  () => root.exit(),                              // second press within the window
  800,
)
```

---

## 10. Key bindings

Key handling is **config-driven**, not a scatter of `if (key === 'ctrl+c')`. A table maps key
combinations to **action IDs**, resolved per **context** (a prompt-focused binding differs from a
confirmation-focused one). User overrides are merged over defaults.

```ts
// Illustrative default bindings
const defaults = {
  'ctrl+c':    'app:interrupt',
  'ctrl+d':    'app:exit',
  'shift+tab': 'chat:cycleMode',
  // Shipped rule (#215): resolved only while the composer is non-empty; an empty
  // composer scrolls the transcript instead. See §3.3.
  'up':        'input:historyPrev',
  'down':      'input:historyNext',
  'escape':    'app:cancelOrBack',
}

// Components subscribe to action IDs, not raw keys:
useKeybinding('app:interrupt', () => abortCurrentTurn(), { context: 'Chat' })
useKeybinding('app:interrupt', () => rejectPermission(), { context: 'Confirmation' })
```

A set of mounted, zero-height **handler components** (global shortcuts, scroll, cancel-request,
message-actions) live at the top of the REPL and translate resolved actions into effects. Human-readable
shortcut strings for the footer are derived from the same table, so the displayed hints always match the
active bindings.

---

## 11. Component hierarchy & data flow (reference diagram)

```
render root
└─ ThemeProvider
   └─ App  (FpsMetricsProvider › StatsProvider › AppStateProvider)   ← no conversation state
      └─ REPL                                                         ← owns the conversation
         ├─ (mounted handlers, zero height)
         │    GlobalKeybindings · ScrollKeybindings · CancelRequest · MessageActions · TerminalTitle
         └─ FullscreenLayout  (alternate-screen takeover)
              ├─ scrollable region
              │    ├─ VirtualMessageList → MessageRow → per-type renderers (§5)
              │    ├─ StreamingMarkdown (live Assistant text, §4)
              │    └─ SpinnerWithVerb / IdleStatus (§7)
              ├─ overlay: PermissionRequest → PermissionPrompt (§8)
              └─ bottom:
                   ├─ sticky permission footer (long plans)
                   └─ PromptInput (§3) + footer (hints · stats · suggestion dropdown §12)
```

**Data flow in one sentence:** keystrokes → `PromptInput` → `runTurn` → `query()` async generator →
stream events → `handleStreamEvent` → React `setState` → the renderer diffs the tree → only changed
character cells repaint.

**State ownership:**

- *Conversation* (`messages`, streaming tails, loading, abort controller, screen, input mode) lives in
  the **REPL**.
- *App-wide* cross-cutting state (tasks, permission context, counters, FPS) lives in the **providers**
  and is read via context hooks.
- A **concurrency guard** (`QueryGuard`) ensures exactly one turn runs at a time.

---

## 12. Slash commands & autocomplete

Typing `/` (at the start, or mid-input) opens a **fuzzy-matched** command list. A unified suggestion
engine merges several sources behind one dropdown:

- **slash commands** (fuzzy-indexed by name + description),
- **file paths** (triggered by `@` or a path-like token),
- **resources** exposed by connected tool servers,
- **sub-agent** names, and (if enabled) chat/channel mentions.

```tsx
// Illustrative suggestion wiring
const suggestions = useTypeahead({
  input: value, cursor,
  sources: [slashCommandSource, fileSource, resourceSource, agentSource],
})

// The prompt intercepts Enter / Tab while the dropdown is open:
onSubmitIntercept() {
  if (suggestions.open && suggestions.selected && suggestions.kind !== 'directory') {
    suggestions.accept()                 // Enter accepts the highlighted suggestion…
    return 'handled'
  }
  if (key === 'tab' && suggestions.kind === 'directory') { suggestions.completeDir(); return 'handled' }
  return 'passthrough'                    // …otherwise Enter submits the turn
}
```

The dropdown renders below the prompt; Up/Down move the selection (which is why history nav is suppressed
while it's open, §3.3), Tab completes directory prefixes, Enter accepts, Esc dismisses.

---

## 13. Things that commonly surprise a newcomer

1. **There is no `console.log` to the screen.** Everything is React state + re-render. To "print", you
   append to `messages` (or the streaming tail). Logging to stdout directly corrupts the frame.
2. **The transcript is virtualized and on the alternate screen.** Don't assume the whole history is laid
   out; only the viewport is. Scroll position is state.
3. **One turn at a time.** A second submit during a stream is refused by the guard; the way to "stop" is
   an interrupt, not a second prompt.
4. **Streaming text is clipped to whole lines** on purpose; the partial last line is hidden until it
   completes, to prevent wrap-jitter.
5. **Permission is a callback, not a modal return.** `canUseTool` *awaits* the user's selection; the
   turn loop is genuinely paused at that `await` until they answer (or interrupt).
6. **Keys are actions, not characters.** Bind/override behaviour through the action table and contexts,
   never by hard-coding a key in a component.
7. **Large pastes are references, not text.** The editable buffer holds a placeholder; the real blob is
   stored out of band and expanded only when the turn is built.

---

## 14. Minimal mental model to re-implement this

If you were building this from scratch, the smallest faithful version is:

1. A terminal React renderer with `<Box>`/`<Text>` and a raw-mode key hook.
2. One screen component holding `messages`, `streamingText`, `isLoading`, `abortController`.
3. A text-input component with a cursor model, multiline, history, and bracketed-paste.
4. An async-generator `query()` that streams model output and yields deltas + tool events.
5. A stream handler that folds deltas into `setStreamingText` / `setStreamingToolUses` and commits on
   stop.
6. A memoized message list (virtualize it once length hurts).
7. A `canUseTool` callback that can `await` an on-screen Yes/No/Always prompt.
8. A spinner that reads elapsed time + token metrics.
9. An action-table key-binding layer with per-context resolution and double-press exit.

Everything else (themes, syntax highlighting, slash-command fuzzy search, statusline payloads, plan
mode, alternate-screen virtual scroll) is refinement on top of those nine pieces.
