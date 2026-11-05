# Provenance — tools — #426: the SSH egress guard

**Jack's own design; no reference behavior was observed.** Issue #426 reports a lane that read
`~/.ssh/config` to discover a host alias and then ran read-only commands over SSH on the macOS
runner. The prompt overlay already says to stay on the host the task names (`core`'s #426 row),
but prose is not a gate: the model can ignore it. This change adds the hard guard on the one path
every tool call passes through, `jack-tools::ToolRuntime::invoke`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-04 | **An SSH destination outside the allowlist, and a read of an SSH config file, are refused before the tool runs.** `jack-perm::SshPolicy` judges `Bash` / `Monitor` command strings and the `Read` / `Grep` tools' path before the permission engine is consulted, so no permission mode — including `bypassPermissions` / an allow-all engine — can grant the reach. The refusal is the existing `Outcome::Denied` shape, so it reaches the model as a denied tool call; it contains the exact phrase "ask the supervisor", names the offending host, and names the allowlist sources consulted. The allowlist is default-deny: built-in `jetson-agx-orin` (`/tmp/jack-fleet/jetson-fmt.sh:9`, `/tmp/jack-fleet/jetson-check.sh:12`) and `fdef-mac-mini` (`.gitlab-ci.yml:1911`, `docs/spec/platform/darwin-liveness.md:239`), plus loopback, extended by `JACK_SSH_ALLOW_HOSTS`. `known_hosts` is deliberately not refused (no `Host` aliases). The classifier covers `ssh`/`sftp`/`scp`/`rsync`/`ssh-keyscan`, `user@host`, `ssh://`, bracketed IPv6, `--`, env-assignment prefixes, wrapper commands, `-W host:port`, the `-J`/`ProxyJump` jump chain (each link is egress in its own right), and inline shell `-c` scripts; a command merely containing "ssh" (`grep -rn ssh src`, `git log -- ops/release.sh`) is not refused. | Unit tables in `crates/jack-perm/src/ssh_guard.rs` (`allowlisted_destinations_are_not_refused`, `unallowlisted_destinations_are_refused_and_named`, `ssh_config_reads_are_refused`, `innocuous_commands_containing_ssh_are_not_refused`); end-to-end through `ToolRuntime` in `crates/jack-tools/src/runtime.rs` (`ssh_guard_refuses_an_unallowlisted_host_before_it_runs`, `ssh_guard_allows_an_allowlisted_host`, `ssh_guard_covers_monitor_and_is_not_bypassed_by_allow_all`, `ssh_guard_refuses_ssh_config_reads`). The negative arm disables the runtime's guard call and the same tests fail, then it is restored. | `docs/AGENTIC_HARNESS_SPEC.md` §2; `docs/spec/perm/permission-model.md` | — (no reference behavior reproduced; the incident is the observation) |

**Non-coverage:** port-forward targets (`-L`/`-R`/`-D`), `ProxyCommand`, the opaque command
strings behind `scp -S` / `rsync -e`, a path assembled at runtime (a loop over `ls`, `xargs`), and
destinations hidden inside `git`'s own `sshCommand` are not inspected; `-W host:port`,
`-J host[,host]`, and `-o ProxyJump=host[,host]` are. This is a syntactic guard, not a kernel
boundary: the sandbox remains the enforcement of last resort.
