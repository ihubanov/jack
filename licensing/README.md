# Jack — license decision (M8 / #101)

Jack is a **clean-room** reimplementation. The provenance corpus audited clean
(`docs/provenance-corpus-audit.md`; machine-checked by `conformance/gates/ip-provenance/run.sh`):
**0 of 169 rows rest on the reference source** — every behavior is pinned by an observation of the
running reference. So the code is Jack's own and can be licensed freely. What remains is a **choice of
license**, not a clearance question.

Two options are drafted **in full**, ready to apply. The operator answers with one word — `dual` or
`apache` — and nothing waits on drafting.

## Option A — `dual` : MIT OR Apache-2.0
> `licensing/dual-mit-apache-2.0/` → `LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `CONTRIBUTING.md`

The Rust-ecosystem default (Rust itself, Tokio, most of crates.io). A consumer picks **either**
license. Maximally permissive and familiar; the Apache half supplies a **patent grant** and a
trademark clause, while the MIT half maximizes adoption.

## Option B — `apache` : Apache-2.0 only
> `licensing/apache-2.0/` → `LICENSE`, `NOTICE`, `CONTRIBUTING.md`

A single, modern permissive license with an **explicit patent grant** (§3), a **trademark** clause
(§6), and explicit **contribution** terms (§5) — and it pairs cleanly with the DCO.

### Why I would argue for `apache` (Option B)
Jack exists to **reimplement wire protocols implemented by other projects** (the Anthropic Messages
API, MCP, `herdr-agent-stream/1`) and to interoperate with them. Where a project reproduces another's
protocol, a **patent grant is the material term**, and Apache-2.0 states one explicitly and
irrevocably (with a defensive-termination clause) — MIT is silent on patents. Apache-2.0's §5 also
makes the inbound=outbound contribution grant unambiguous, and §6 protects the project's name. The
cost is one longer file and a NOTICE; the benefit is clarity on the two things that actually matter
for a protocol reimplementation: patents and contributions. If ecosystem familiarity outweighs that,
`dual` is the safer-default choice.

## How to apply (once the operator answers)

```bash
licensing/apply.sh dual     # or: licensing/apply.sh apache
```

`apply.sh` copies the chosen variant's files to the repository root (`LICENSE*`, `NOTICE`,
`CONTRIBUTING.md`), and for the `dual` variant also writes a root `LICENSE` pointer (“MIT OR
Apache-2.0”). It does not commit — review, then commit.

## What this document does not decide

- The **dependency** license inventory for distributed binaries (generate with `cargo about` before a
  release; see `NOTICE`).
- Whether a **CLA** is required (this draft uses **DCO only**, no CLA).
