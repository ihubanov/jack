# Provenance — sage — #393 the rustls provider is aws-lc-rs, not ring

**Provenance class: `observed` (of Jack's own build, measured in CI and on the Jetson build host).**
**Jack's own design; no reference source was read.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **The `rustls` provider is `aws-lc-rs` in `jack-sage` and `jack-sage-testkit`.** `rustls` 0.23.48 deprecated `rustls::crypto::ring::default_provider()` (`"no support for post-quantum algorithms"`), and `rustls` publishes no non-deprecated constructor for a ring-backed `CryptoProvider`: in `rustls-0.23.49/src/crypto/ring/mod.rs` the provider constructor `default_provider()` is the only public one (`:33`, carrying `#[deprecated(since = "0.23.48", …)]` at `:32`), while the pieces it assembles — `SUPPORTED_SIG_ALGS`, `hash`, `hmac`, `kx`, `quic`, `ticketer`, `tls12`, `tls13` — are `pub(crate)` and unnameable from outside. Building a provider by hand is therefore not an option `rustls` leaves open, so the call sites move to `rustls::crypto::aws_lc_rs::default_provider()` — rustls's own default provider (its `default` feature list in `rustls-0.23.49/Cargo.toml` is `["aws_lc_rs", "logging", "prefer-post-quantum", "std", "tls12"]`). The four sites are `crates/jack-sage/src/remote.rs:475`, and `crates/jack-sage-testkit/src/lib.rs:86,174,228`. The trust decision does not move: certificate and pin verification stay in `PinCheck` (`remote.rs:408`–`473`), which supplies its own `ServerCertVerifier`; the provider supplies cipher suites and signature algorithms only. Both manifests name the same feature set (`aws-lc-rs`, `std`, `tls12`, `logging`) so the two crates build one provider. | `cargo clippy -p jack-sage -p jack-sage-testkit --all-targets -- -D warnings` on the Jetson AGX Orin (aarch64, rustc 1.100.1), under `~/Documents/tmp/one-at-a-time` with `CARGO_BUILD_JOBS=2`: `CLIPPY_RC=0` (log at `393-clippy.log`, 2026-12-19T06:17:49Z–06:19:09Z). The run also regenerated the lockfile, adding `aws-lc-rs` 1.20.0 and `aws-lc-sys` 0.48.0 and their `cc`/`cmake`/`dunce`/`jobserver` edges, plus the `aws-lc-rs` edges on `rustls` and `rustls-webpki`; the committed lock previously had no `aws-lc-rs` and `rustls` listed only `ring`. | none — the claim is about Jack's own dependency graph and build; no reference capture exists to cite |

**Scope, stated as a limit.** The Jetson run was scoped to the two crates that name the feature, not
the whole workspace, so the other workspace members were not re-checked in that run. `ring` remains a
transitive dependency (via `reqwest` and `quinn-proto`, which select their own provider), so both
providers are compiled into the workspace binary; that is the pre-existing shape and is unchanged by
this diff.
