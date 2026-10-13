# Provenance — beast — #147 SAGE node isolation

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-13 | SAGE exposes a documented **"Node isolation"** interface — `SAGE_HOME` (data directory), `REST_ADDR`, `SAGE_TLS_ADDR`, `SAGE_CMT_RPC_ADDR`, `SAGE_CMT_P2P_ADDR` — so a second local node runs without competing with another node's data dir or ports. | Learned from **SAGE's public source/docs** (`l33tdawg/sage`, a **third-party** project — `cmd/sage-gui/command_help.go` and `config.go`), **not** the reference; and by running `sage-gui serve` once, whose startup banner prints `data_dir` and `rest_addr`. No reference source read. (Plan §2 rule 7: a claim resting on a third party's public source must say so.) | #147 | — |
| 2026-10-13 | Jack's own node binds a **Jack-specific** address (`127.0.0.1:8097`) and data root (`<config home>/sage`, e.g. `~/.jack/sage`), and records the node it started in a sentinel under that root, so attach-or-start can never reach another project's brain. | Jack's own design (#147); the isolation environment variables it sets are SAGE's documented interface (row above). | #147 | — |
