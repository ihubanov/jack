# #310 — the #305 acceptance remainder: one session, a byte bound, and a reachable load-then-call

**The three gaps.** Issue #305's acceptance set was six items; !729 landed the idle-0 eviction clause
and the shared stage-2 gate, and its `--debug` witness was two independent single-turn selectors.
Notes 15342/15350 ask for a scripted session whose advertised set moves turn by turn, a prompt-size
bound against #304's full descriptions, and a core-harness attempt at the stub → `find_tools` → call
path that note 15777 recorded unreachable **from the plain CLI surface**. #310 carries the three
remaining witnesses. No reference surface was probed for them: the session and the bound are
properties of the jack runtime implied by the spec's §7/§8 selection contract, and the load path is
the behaviour !729 fixed.

**N3 — the advertised set is a property of the SESSION.** `a_scripted_session_advertises_only_the_relevant_tools_turn_by_turn`
drives ONE `DeferredSelector` through five scripted turns (edit → web lookup → two neutral sweeps →
messaging). The eager core is present on every turn; the web tools join only the lookup turn; the
two neutral turns age them past the 3-turn idle policy, so the messaging turn advertises
`SendMessage` and neither web tool. The `--debug` sink is shared process-wide
(`debug::install` is first-wins), so the witness selects its three lines by shape — `stubs=3` for
the eager-only turn, `stubs=1`+`WebSearch` for the lookup, `stubs=2`+`SendMessage` for the
messaging — and asserts they appear in session order. The requests are deliberately token-neutral
(`queue job`, `zzz qqq`): `TokenOverlap` has no stopword list, so a function word would score and
re-load a tool the sweep is meant to age.

**D3 — the prompt is byte-exactly the eager core plus the loaded tools.** `the_advertised_prompt_is_the_eager_core_plus_only_the_loaded_tools`
builds the REAL default surface (`default_set_with_history` + `advertised_tool_definitions`, so the
#304 captured descriptions are in play), arms the selector, and measures the serialized tool array
for two turns. Before any load, every advertised name is in `EAGER_CORE` and the full catalogue is
strictly larger (the pooled description is kept out); after a load, exactly one definition joins and
the byte count equals `eager_bytes + webfetch_bytes + 1` — the element's own bytes plus the ONE
comma that joins it to the array (the enclosing brackets are unchanged, so they cancel) — measured
arithmetic, not an assertion by name only. The first draft asserted `- 1`; the hand arithmetic is
`W + 1`, and the test now pins that.

**D2 — the load-then-call path IS reachable through a real turn.** `a_real_turn_loads_the_stub_and_the_next_turn_calls_it`
drives `Agent::run_with` with a scripted `StubProvider` and a runner that dispatches through the
session's own `ToolSet`. Turn 1's request advertises `find_tools` and not `pdf_merge`; the model
calls the real loader, whose answer advertises the pooled tool; turn 2 of the same session
advertises `pdf_merge`, the model calls it, and the tool's own `Outcome` ("merged") is recorded by
the runner. This does not contradict note 15777, which scoped its finding to the plain CLI launch
surface — the fallback the issue allowed (a recorded unreachability) is therefore not needed.

**Evidence.** The witness for each row is the test's own `WITNESS #310-…` fd-2 line in the CI
trace (libtest captures the print macros for a passing test, so the writers bypass them). The rows
are green claims only once the `test` job at this branch's head says so; this fragment records the
measurement design, not a CI result.
