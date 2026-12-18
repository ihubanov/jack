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
- **A refusal assertion must anchor on the guard's own wording, not on the address.** `reqwest`'s
  `Error` Display appends `for url ({url})`, so a plain failed connect to `169.254.169.254`
  already satisfies `message.contains("169.254.169.254")`. In the RED arm (guard neutered) the
  first version of `redirect_to_metadata_is_refused` PASSED for that reason. Both metadata tests
  now require `contains("SSRF guard, #391") && contains("cloud-metadata")` — a connect error
  cannot produce either string, so the test is RED when the guard is gone.
- **IPv6 prefixes that relay an embedded IPv4 are refused wholesale** (security review of #537,
  gap 2). `is_global_v6` now also refuses 6to4 `2002::/16` (IPv4 in the second and third
  hextets — `2002:7f00:1::` routes toward 127.0.0.1), Teredo `2001::/32` (IPv4 in the last 32
  bits), the NAT64 well-known prefix `64:ff9b::/96` (IPv4 in the last 32 bits), and the
  deprecated site-local `fec0::/10` (`(segs[0] & 0xffc0) == 0xfec0`, the same mask shape as the
  existing `fe80::/10` line). The three relay prefixes are refused unconditionally, without
  unwrapping the embedded address: an address embedding even a *global* IPv4 still reaches it
  through a relay, so the relay is the destination and the guard should not send traffic through
  one. Covered in `classifier_refuses_every_non_global_range` with `2002:7f00:1::`, `2001::1`,
  `64:ff9b::7f00:1`, `fec0::1`, plus global-embedded `2002:808:808::` / `64:ff9b::808:808`
  (refused), `2001:db8::1` (documentation stays refused), and
  `2606:2800:220:1:248:1893:25c8:1946` (still global, so the new masks are not over-broad).
- **RED evidence (Jetson, guard neutered in `precheck_destination` and in the per-hop address
  loop, tests kept, `--features webfetch`):** first run was 2 failed / 1 passed —
  `redirect_to_metadata_is_refused` was a false RED. `loopback_target_is_refused` failed with
  "the guard must refuse BEFORE connecting — a connection to the loopback server arrived" (the
  watcher observed the connection).
