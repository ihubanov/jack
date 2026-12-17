# Provenance — dynmem — a bearer key on cleartext http to a public host (#468)

**A tree-read plus a live stub observation.** The Hunch judge and the embedding client are
operator-authored, so the clean-room discipline is not engaged and there is no reference-CLI
behaviour to pin. What #468 records is a defect in **Jack's own** two live transports, found by
reading them against a check Jack already had.

The observation that established the behaviour: `jack vitals` refuses to send the provider/judge
API key over its own probe when the host is neither loopback nor private
(`crates/jack-cli/src/vitals.rs`, the `#434` guard calling `is_local_or_private_host`), while the
two transports that put the SAME key on the wire for real — `crates/jack-dynmem/src/judge.rs`
(`req.bearer_auth(key)` on the `client.post(&url)` request) and `crates/jack-dynmem/src/embed.rs`
(`request.bearer_auth(key.expose())` on the `client.post(&cfg.url)` request) — had no host check at
all. A gateway configured as a cleartext `http://` URL on a public host therefore received the key
in the clear during judging and embedding, while the health check that exists to vet exactly that
configuration reported the refusal. A check that is safer than the thing it checks gives false
assurance.

**Proved by a stub server, on the unfixed tree, before the fix.** A loopback `TcpListener` stub
records the raw request head it receives and answers both shapes (a judge verdict map and an
embeddings `data` array). On the unfixed tree a bearer key pointed at a refused host reached the
stub with `authorization: bearer <key>` on the head — the guard's own fixture then observed one
request instead of none. The RED arm of `crates/jack-dynmem/tests/468_http_bearer_host_guard.rs`
is that observation pinned as an assertion: a judge or embed call whose URL is cleartext `http://`
to a host that is neither loopback nor private must send NOTHING, and a loopback or private host
must still receive the key.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | **The classifier is one function, shared, and fails closed.** `is_local_or_private_host` / `is_private_v4` moved out of `vitals.rs` into `jack_config::host` alongside a `host_of_url` extractor and a `url_may_receive_bearer_key` decision, so the probe and the transports cannot disagree. The extractor drops any `userinfo@`, unbrackets an IPv6 literal, drops `:port` and lowercases — the same host a client connects to. DNS names count as public except `localhost` / `*.localhost`; `https://` is always allowed, a cleartext `http://` URL only on a loopback or private host (RFC1918 / link-local / CGNAT / IPv6 unique-local), and anything unparsable fails closed | read in-tree: the two transports attached the key with no host check (`judge.rs`, `embed.rs`), while `vitals.rs` had the check but as a private copy. Graded by `jack_config::host::tests::only_loopback_and_private_hosts_may_receive_the_key_over_http`, `host_of_url_drops_userinfo_port_and_brackets` and `url_may_receive_bearer_key_fails_closed` | — (defect fix, not a reference observation) | — (unit fixtures) |
| 2026-12-17 | **A refused key is a REPORTED refusal, never a silent downgrade.** On the judge side the transport returns a new `JudgeCall::KeyWithheld` (its own class and its own `reason=key_withheld` token) rather than `Unreachable`, so the operator is sent to the URL and not to the network; a caller that only wants a verdict collapses it to `None` exactly as `Unreachable` does. On the embed side the embed FAILS (`None`) instead of sending an unkeyed request — the endpoint would answer, and a vector obtained without the credential the operator configured would look like a healthy tier | read in-tree plus the stub observation above. Graded by the `468_http_bearer_host_guard` integration test on `jetson-agx-orin` (RED on the unfixed tree, GREEN with the guard) | — (defect fix, not a reference observation) | `crates/jack-dynmem/tests/468_http_bearer_host_guard.rs` |
| 2026-12-17 | **The withheld key is legible in the debug sink, and the key itself never is.** Both transports emit one `[dynmem] … key withheld` line through the existing `crate::debug::emit` sink, naming the HOST only — never the URL (which may carry userinfo) and never the key | the line's shape read in-tree against `crates/jack-dynmem/src/debug.rs`'s contract (`emit` is the single stamping point and appends the `seq=` field), and it is a `debug` channel that does no I/O when no sink resolves | — (defect fix, not a reference observation) | — |

**Non-coverage:** redirect following is out of scope — reqwest's default policy strips
`Authorization` on a cross-host redirect, so the transports are not exposed through a redirect hop.
The probe's own behaviour is unchanged: it still calls the same classifier and still refuses
`https://` rather than half-supporting it.
