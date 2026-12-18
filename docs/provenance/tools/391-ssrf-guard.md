# #391 — WebFetch refuses non-global destinations (SSRF guard)

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **`WebFetch` validates every hop's destination before connecting.** Only `http`/`https`. The host is resolved (`tokio::net::lookup_host`) and every resolved address must be a **global** destination — loopback, link-local (incl. `169.254.169.254`), RFC1918 private, unique-local, unspecified, multicast, broadcast, `0.0.0.0/8`, CGNAT, benchmarking, reserved, documentation, and any IPv6 embedding a refused IPv4 are refused. Cloud-metadata hostnames (`metadata.google.internal`, `metadata.goog`, `instance-data.ec2.internal`) and the metadata IP are refused **even with `JACK_EGRESS_OVERRIDE=1`**; the override only lifts the ordinary private-range refusal. The client is pinned to the checked addresses via `resolve_to_addrs` (no DNS rebinding). Redirects are followed manually (`Policy::none`) with per-hop re-validation and a 5-hop cap. The body is read in chunks with a 4 MiB cap, and the cut is named (`truncated: true`). The scheme + metadata-host + literal-IP checks also run in the **default build** (no `webfetch` feature), so `WebFetch::call` refuses a loopback literal before any HTTP client exists. | `precheck_destination`, `is_global_destination`, `validate_destination` in `crates/jack-tools/src/webfetch.rs`; tests `loopback_target_is_refused` (asserts the watcher saw NO connection), `metadata_address_is_refused`, `non_global_literals_and_bad_schemes_are_refused`, `classifier_refuses_every_non_global_range` run in the default build; `redirect_to_metadata_is_refused` and `oversized_body_is_capped_and_named` under `--features webfetch` | `#391` | `crates/jack-tools/src/webfetch.rs` |

## Observation

Originally `WebFetch` passed any non-denylisted URL straight to `reqwest` (with its default
redirect policy and `resp.text()`), so a URL could reach loopback, the LAN, or a cloud metadata
endpoint and a redirect could hop there too; nothing checked the resolved address.

## Load-bearing details

- `host_of` now strips brackets on an IPv6 literal (`http://[::1]:8080/` → `::1`) so the literal
  classifier sees the address.
- `is_global_destination` is unconditional so the classifier is testable in the default build.
- `precheck_destination` runs in `call()` in every build; `validate_destination` (feature-gated)
  adds the DNS-resolved check and the connection pinning.
- `Cargo.toml` adds the `net` feature to the optional `tokio` dep for `lookup_host`.
