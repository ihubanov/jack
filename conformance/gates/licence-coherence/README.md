# licence-coherence gate (#114)

The machine-readable licence must be declared in **exactly one place** — the root
`[workspace.package].license` in `Cargo.toml`. Every member crate inherits it with
`license.workspace = true`. `licensing/apply.sh <dual|apache>` sets that one field from the pick.

The bug this gate closes: before #114 the manifests *hard-coded* `MIT OR Apache-2.0` in 10 crates
while the other 5 inherited the root. `apply.sh dual` agreed by accident; `apply.sh apache` would
have shipped an Apache-only `LICENSE` while all 15 manifests still granted MIT rights — silently,
because nothing checked.

## Run

```
conformance/gates/licence-coherence/run.sh              # scan the repo; exit 1 on disagreement
conformance/gates/licence-coherence/run.sh --self-test  # prove the check catches the #114 shape
```

The gate reads the effective licence of every member the way Cargo does (`cargo metadata
--no-deps --format-version 1`, field `.packages[].license`, which resolves inheritance) and fails
if any differs from the root expression — or if a crate declares none, or if no packages are found
(so it cannot pass vacuously). Stdlib-only python3; needs `cargo` on PATH.

`--self-test` exercises the pure check against positive and negative samples AND runs a real
`cargo metadata` over a temp workspace containing one inheriting crate and one hard-coded crate,
so the inheritance-resolution path and the #114 disagreement are both proven, not assumed.

## CI wiring (proposed; `.gitlab-ci.yml` is architect-owned)

```yaml
licence-coherence:
  image: rust:1-bookworm
  stage: lint
  rules:
    - changes: ["licensing/**/*", "Cargo.toml", "crates/*/Cargo.toml", "conformance/gates/licence-coherence/**/*"]
  script:
    - bash conformance/gates/licence-coherence/run.sh --self-test
    - bash conformance/gates/licence-coherence/run.sh
```
