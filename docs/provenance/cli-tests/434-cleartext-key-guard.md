# Provenance — cli-tests — the vitals judge check refuses to put an API key on cleartext http:// to a non-local host (#434)

Observation-backed provenance for #434. **Jack's own design, not an observation** — no reference
execution was performed for any row.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-16 | **The judge probe refuses to send its `Authorization: Bearer` key over cleartext `http://` to a host that is neither loopback nor a private address.** `check_judge_with` now builds the request header, then checks `is_local_or_private_host` on the parsed host before calling `http_call`; a public host (or an ordinary DNS name) FAILs with `refusing to send the API key to <host> over cleartext http:// … the key was not sent`, and a fix line naming the loopback/private alternative. The guard is keyed on `cfg.api_key.is_some()` so an unkeyed endpoint is unaffected. Loopback and private ranges (RFC1918, link-local, CGNAT 100.64/10, IPv6 unique-local and link-local) still receive the key — the VPN-only gateway this probe is built for. | Read of `crates/jack-cli/src/vitals.rs`: the header is built at the `Authorization`/`Bearer` site, `http_call` reaches `parse_url`, and `parse_url` refuses `https://`; the guard runs before the call and its FAIL names the host. Graded by `vitals::tests::only_loopback_and_private_hosts_may_receive_the_key_over_http`, `vitals::tests::a_key_about_to_go_over_http_to_a_public_host_fails_before_sending`, `vitals::tests::a_key_to_a_loopback_judge_still_reaches_the_stub`, and the integration pair `crates/jack-cli/tests/vitals.rs::a_key_about_to_go_over_http_to_a_public_host_fails_without_sending` and `a_keyed_main_route_gateway_on_loopback_still_passes` | — (no reference page) | loopback HTTP stubs in `crates/jack-cli/src/vitals.rs` and `crates/jack-cli/tests/vitals.rs` |

**Observed vs unobserved (#434).** *Observed*: a keyed main-route gateway on a loopback stub still
PASSes, and a keyed gateway on the RFC 5737 TEST-NET-3 address `203.0.113.10` FAILs with the
refusal evidence before any connection is attempted. *Unobserved*: a real public gateway reachable
over the internet (the test address is documentation-only and is never contacted). *Non-coverage*:
the probe still speaks `http://` only; `https://` remains unsupported by `parse_url`, and the
managed-judge probe (which carries no key) is unchanged.
