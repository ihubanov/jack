# Provenance — perm / an `ssh` probe is a read (#9)

Observation-backed provenance for the `ssh` arm in the read-only classifier
(`crates/jack-perm/src/readonly.rs`) and in the read-budget counter
(`crates/jack-core/src/read_budget.rs`). **Jack's own design, not a reference observation** — the
fault is an observation from the fleet's own debug sinks; the fix has no reference counterpart.

The #907 note left `ssh` deliberately out of scope, on the grounds that allowing it is a decision
about what a reader may *do*, not about what a redirect *is*. This is that decision.

The fault as observed, over the same 24 h corpus: **1 162 `failure=confinement` refusals**, of which
**158 are `ssh`** — the second-largest class left after #907 closed the redirect family, behind only
`git -C` (#9's larger half). Every refused payload in the corpus was a throwaway liveness probe:

```
ssh -o BatchMode=yes -o ConnectTimeout=8 buildhost uptime
ssh buildhost 'uname -m; ls ~/work'
ssh -o BatchMode=yes host git -C /repo log -1 --oneline
```

Not one was a build, a write or a deploy. `ssh` was absent from `READ_ONLY_COMMANDS`, so the fence
refused the call before looking at anything after the destination — the payload never mattered.

Two independent conditions now have to hold, because an `ssh` command can execute a program in two
different places:

1. **Locally.** The option walk admits only options that cannot run a local program. `-o` is an
   ALLOWLIST of inert keys (`BatchMode`, `ConnectTimeout`, `IdentitiesOnly`, `LogLevel`, `Port`,
   `ProxyJump`, `ServerAlive*`); `ProxyCommand`, `LocalCommand` and `KnownHostsCommand` name programs
   and so are refused by omission. Two allowlisted keys are inert only at one value, which is what
   the pair is for: `UserKnownHostsFile` is allowed only as `/dev/null`, and `StrictHostKeyChecking`
   only as `yes` — every other spelling either prompts or writes a host key. Beyond the options, a
   whole class of letters is refused outright because each does more than read: `-I` loads a PKCS#11
   library (native code, in this process); `-L`/`-R`/`-D`/`-w`/`-W` forward ports and leave a tunnel
   that outlives the call; `-f`/`-N` background the process, which is the tunnel's usual spelling;
   `-M`/`-S`/`-O` are connection-master control, and `-O exit`/`stop`/`forward`/`cancel` act on an
   existing master rather than a new connection. `-F` refuses because it swaps the whole config,
   which may carry a `ProxyCommand`; `-E` refuses because it appends a client log, which writes.
2. **Remotely.** The payload after the destination is judged by `is_read_only_command` itself, so
   `ssh h 'git commit -m x'` is refused by the identical rules a local `git commit` would be. A bare
   `ssh host` is refused: ssh then opens an interactive session whose contents cannot be seen.
   `ssh -V`, `-G` and `-Q` connect to nothing and are allowed.

The corpus payloads also needed the probe verbs: `hostname`, `uptime`, `ps`, `pgrep`, `fuser`,
`nproc`, `free`, `getconf`, `locale` and `date` join `READ_ONLY_COMMANDS`. None of them touches a
file.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **An `ssh` call is a read only when it executes nothing locally and its remote payload is itself a read.** The option walk skips only inert options (`-o` = ALLOWLIST of the keys above, plus `--`); `REFUSED_SSH_LETTERS` refuses `-I` (a local PKCS#11 library), the forwarding letters `-L`/`-R`/`-D`/`-w`/`-W`, the backgrounding `-f`/`-N` and the master-control `-M`/`-S`/`-O`, and `-F`/`-E` refuse; `-o` allows `UserKnownHostsFile` only as `/dev/null` and `StrictHostKeyChecking` only as `yes`, the two spellings that write no host key; `-V`/`-G`/`-Q` are allowed because no connection is made; a bare `ssh host` is refused. The payload is sliced from the RAW segment (not the token vec, which is dequoted and loses the payload's own separators) with one layer of ssh's surrounding quotes stripped, then passed back through `is_read_only_command`, so nesting costs no second rule set. `HARMLESS_SSH_OPTION_KEYS`, `REFUSED_SSH_LETTERS` and `ssh_is_read_only` in `crates/jack-perm/src/readonly.rs`, exported like `git_is_read_only`. | Replaying all 158 refused `ssh` commands from the corpus: **19 of the 20 distinct shapes** now classify as reads and the one left is the deliberate bare-`ssh host` case. | `docs/spec/perm/permission-model.md` §3.3 | `crates/jack-perm/tests/fixtures/readonly-redirect.tsv` (46 `allow`, 66 `deny`); `the_shared_redirect_fixture_holds`, `the_shared_redirect_fixture_holds_here_too` |
| 2026-12-14 | **The budget defers ssh to the fence, whole.** `read_budget`'s splitter cuts on a quote-blind `\|`, so an escaped pipe inside a quoted payload (`ssh h 'grep "^fn \|x"'`) tore the command into pieces whose first token was regex, not a program. An ssh command now goes to `jack_perm::is_read_only_command` (quote-aware `scan`) before that split, and its `segment_is_read_only` arm calls the exported `ssh_is_read_only`. Same treatment `git` already gets, for the same anti-drift reason. | `the_shared_redirect_fixture_holds_here_too` on the pre-fix tree, reding on the escaped-pipe row. | `docs/spec/perm/permission-model.md` §3.3 | `crates/jack-core/src/read_budget.rs` |

**Not claimed.** The payload is judged syntactically, so a remote write hidden from the syntax
(`ssh h 'awk ... > f'`, a `$( … )` in the payload) is refused — the safe direction. Nothing here
inspects the *host*: `ssh_guard`'s allowlist already refuses an unallowlisted destination before the
fence runs, and this change does not widen it, so an allowed judgement still requires an allowed
host. `gh` (95 refusals) is the other large class and remains outstanding.

**Discrimination.** The fixture rows red on the pre-fix tree both ways: the `allow` rows
(`ssh somehost -- uptime`, an option after the destination, a quote-bearing payload carrying `\|`)
because nothing was allowlisted, and the `deny` rows because a naive "ssh is a read" would have
allowed writes or local execution. The refuse set is carried per reason, so no letter is covered by
another: `-I` (a library), `-L`/`-R`/`-D`/`-w`/`-W` (forwarding), `-N`/`-f`/`-fN` (backgrounding),
`-M`/`-S`/`-O exit`/`-O forward` (master control), `-o UserKnownHostsFile=<path>` and
`-o StrictHostKeyChecking=accept-new`/`=no` (a written host key), `ProxyCommand`, `LocalCommand`,
`-E`, `-F`, a remote `echo x > f` and a bare `ssh host`. The one `allow` row that pins a value pair
(`-o UserKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes`) reds if either key is gated on
presence alone instead of on its inert value.
