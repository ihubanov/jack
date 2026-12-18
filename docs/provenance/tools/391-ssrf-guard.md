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
- **A numeric host that is not a dotted quad is refused outright** (security review of #537,
  gap 4). `host_ip_literal` uses `IpAddr::from_str`, which accepts only a canonical dotted quad,
  so the decimal-integer (`2130706433`), octal (`0177.0.0.1`), hex (`0x7f.1`) and dotted-short
  (`127.1`) spellings of an address gave `precheck_destination` no literal to classify and it
  waved them through — while a URL parser reads every one of them as `127.0.0.1`. The guard does
  not reimplement WHATWG IPv4 canonicalisation (a mismatch between the guard's reading and the
  parser's is exactly how an SSRF guard is bypassed); instead `is_numeric_host_form` /
  `numeric_host_that_is_not_a_quad` refuse **any** numeric host form with no dotted quad behind
  it, in `precheck_destination` (default build) and again in `validate_destination` (per hop).
  The refusal is about the spelling, not the address, so a *global* address written as a
  decimal integer (`1572395042`) is refused too, and `allow_private` does not lift it. Costs one
  thing: an odd DNS name whose last label is all digits (`example.123`) is refused as well.
  Covered by one test per form — `decimal_integer_host_is_refused`, `octal_host_is_refused`,
  `hex_short_host_is_refused`, `dotted_short_host_is_refused` — each asserting through
  `precheck_destination` in every build and, under `--features webfetch`, through `fetch_with`
  with a loopback watcher that must see no connection.
- **The reviewer's belief that the fetch path already caught these was only half right.** On
  HEAD (`f5b1b2f3e`), a probe on the Jetson showed `precheck_destination` returned `Ok` for all
  four forms (`http://0177.0.0.1/`, `http://0x7f.1/`, `http://127.1/`, `http://2130706433/`)
  and `reqwest::Url::parse` canonicalised all four to `http://127.0.0.1/`, so `fetch_with`
  refused them *after* parsing — a `loopback` refusal naming `127.0.0.1`. That reliance holds
  for `reqwest`'s URL crate here but is not a contract the guard should rest on, and the precheck
  is the layer that runs in the default build (no `http` client) and before any parser touches
  the string. RED arm (HEAD + the four new tests, guard not fixed): 0 passed / 4 failed in both
  legs. GREEN arm (fix + tests, Jetson): 16 passed / 0 failed with `--features webfetch`, 14
  passed / 0 failed with default features (the `webfetch`-only tests are `cfg`-gated out).
- **The denylist is re-checked on every hop, not only on the URL the caller typed** (security
  review of #537, gap 1). `is_blocked` ran only in `WebFetch::call()`, so a non-denylisted host
  answering `302 Location: https://sentry.io` reached a denylisted host: `fetch_with` re-validated
  scheme and destination per hop but never re-ran the denylist. The check now sits at the top of
  the per-hop loop in `fetch_with`, on `current` — which is already the `current.join(location)`
  result, so a relative `Location` is checked as the URL it resolves to — and refuses in the
  denylist's own voice (`denial_message`). Covered by `redirect_to_denylisted_host_is_refused`: a
  local 302 to `https://sentry.invalid/` (RFC 2606 `.invalid`, so it matches the `sentry`
  dot-label but can never resolve), asserting the refusal names the denylist and the hop host.
  RED arm (hop check removed): the test fails with `WebFetch: could not resolve 'sentry.invalid'`
  — a connect error, which the assertion rejects.
- **The `reqwest` client is built with `.no_proxy()`** (security review of #537, gap 3). reqwest
  honours `HTTP_PROXY`/`HTTPS_PROXY` by default: with a proxy set, the TCP connection goes to the
  proxy while `resolve_to_addrs` pins a host the client never resolves — the IP connected to
  would not be the IP `validate_destination` checked. `.no_proxy()` clears the proxy list and
  turns off the automatic system-proxy pickup, so the checked address is the connected address.
  No operator-proxy allow path exists; that would be its own change. Covered by
  `proxy_env_does_not_redirect_the_fetch`: the env is process-wide and shared with other real-HTTP
  tests, so the test re-execs its own binary (`current_exe` + an inner env marker), sets
  `HTTP_PROXY`/`http_proxy` (and clears `NO_PROXY`) in that child only, and asserts a local proxy
  watcher saw no connection while the target answered. RED arm (`.no_proxy()` removed): the child
  fails — the client dials the proxy. GREEN arm (Jetson, `--features webfetch`): 18 passed /
  0 failed; default features: 14 passed / 0 failed.
- **RED evidence (Jetson, guard neutered in `precheck_destination` and in the per-hop address
  loop, tests kept, `--features webfetch`):** first run was 2 failed / 1 passed —
  `redirect_to_metadata_is_refused` was a false RED. `loopback_target_is_refused` failed with
  "the guard must refuse BEFORE connecting — a connection to the loopback server arrived" (the
  watcher observed the connection).
