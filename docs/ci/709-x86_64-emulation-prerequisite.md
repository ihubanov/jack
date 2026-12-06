# The x86_64 emulation is a HOST PREREQUISITE of the ARM64 runner, not a CI step (#709, round 5)

`build` emits an `x86_64-unknown-linux-musl` artifact on purpose, and a dozen downstream jobs
then **exec** it. Every self-hosted runner here is an ARM64 Jetson. Between those two facts sits
one piece of host state that no job can conjure for itself: a `qemu-x86_64` binfmt handler, so the
kernel can run an x86_64 ELF on an ARM64 machine at all.

This page records it as a property of the **host**. It is provisioned once, by hand, as root, and
CI only ever CHECKS for it. Nothing here is a workflow action.

## The prerequisite

A `binfmt_misc` entry named `qemu-x86_64`, registered with the kernel. It is what makes
`execve()` of an x86_64 binary succeed on this aarch64 host by handing the binary to `qemu-x86_64`
instead of failing at the ELF-machine check.

`qemu-user-static`'s **postinst performs the registration**; installing the package is the whole
of the provisioning. The `-static` variant matters: the handler runs outside the binary's own
dynamic-linker environment, so a dynamically linked qemu would itself need an x86_64 loader that
is not there yet.

## The one-time host command

On the runner host, once, as a user with sudo:

```
sudo apt-get install -y qemu-user-static
```

That is the entire host change. It is deliberately an `apt-get` on the host rather than a step in
the workflow: the runner is an unprivileged user, so a job would need `sudo` (or a write into
`/proc/sys/fs/binfmt_misc`, which is root-owned too); and the handler outlives every job anyway, so
re-installing it per job would be re-doing a one-time thing 90-odd times per pipeline.

## Verification

The handler is a file; its existence is the assertion:

```
test -f /proc/sys/fs/binfmt_misc/qemu-x86_64
```

`ops/ci-runner-env.sh` runs exactly this test on an `aarch64` host, prints
`runner-env: x86_64 emulation registered` when it passes, and otherwise prints one loud stderr line
naming the cause and the command above.

Whether that is fatal depends on the job, and the workspace already says which kind it is. A job
that never touches the artifact (lint, docs, most unit tests) gets a warning and carries on; it must
not go red for host state it never uses. A job that **did** fetch the x86_64 artifact is about to
exec it, and gets the same line followed by an immediate failure — so the run names emulation
instead of surfacing an `Exec format error` from some later line of the job's own script.

No job was given a step for this: every artifact job's `fetch the build artifact` step already runs
before the runner-env step, so the tarball on disk is the evidence. Absent is not the same as
missing, though — if the artifact downloaded but holds no `jack-*-linux-x64.tar.gz`, the job's own
`produced no artifact` message is the true one and the emulation line stays quiet.

## Why: the failure this prevents

Run **47683887922** failed across ~15 jobs with two different symptoms and no shared cause:

- `OSError: [Errno 8] Exec format error` — the literal exec failing; and
- `Syntax error: "(" unexpected` — a shell reporting *through* a binary it had already failed to
  exec, so the message names the shell and not the binary.

Each job reported its own downstream symptom. None named emulation, and the run read as fifteen
unrelated breakages rather than one host fact. A cross-**compiled** artifact is not proof of
cross-**runnable**, and only the runner-env step knows both halves.

## The end-to-end proof

The real proof is not the file test, it is executing the artifact:

```
ART=$(compgen -G 'dist/jack-*-linux-x64.tar.gz' | head -1)
D=$(mktemp -d) && tar -xzf "$ART" -C "$D"
env -i PATH=/usr/bin:/bin HOME=/tmp "$D/install.sh" --prefix /tmp/jack-smoke
env -i PATH=/usr/bin:/bin HOME=/tmp /tmp/jack-smoke/bin/jack --version    # rc=0
```

with emulation registered, `jack --version` exits 0 out of the extracted artifact. With it missing,
the same command is `Exec format error`. That is the difference the prerequisite makes, stated as a
command and an exit code rather than as prose.

## Why `build` stays x86_64 on an ARM64 host

#709 item 3 keeps the artifact `x86_64-unknown-linux-musl`. The runner's native `musl-gcc` rejects
`-m64`, so a plain native build cannot produce it; `build` cross-compiles with `cargo-zigbuild`
instead, which needs no emulation to *build* x86_64 — zig's `cc` knows the triple. Emulation is
needed only when a *later* job executes what that produced, which is a different phase with a
different requirement.

## State today

Already installed and registered on the Jetson, so **no host change is needed today**. The runner
would survive it being removed by re-running the one command above; the runner-env step would say so
on every job until it was.

## Jobs that consume the artifact, and so depend on this

All of them run the runner-env step *before* the script that execs the binary, so the check is in
place by the time the binary is touched:

`install-smoke` (the `jack --version` / `jack-hunch --version` proof above), `bundle-smoke`,
`bundle-sandbox-gate`, `bundle-session-smoke`, `sage-bundle`, `dynmem-resident-budget`,
`workspace-trust-gate`, `skills-advertised-gate`, `openai-adapter-gate`, `surface-coverage-gate`,
`vendor-voice-gate`, `release-testkit-gate`, `kanban-e2e`, `sage-url-ownership`,
`plugin-confinement`, `plugin-payload-kinds`, `fresh-node-activation-gate`, `m8-evidence-drift`,
`m8-evidence-staleness` and `publish`.

## Not claimed

- That `build` must stay x86_64. The target choice is #709 item 3's, and this page only records the
  consequence.
- Anything about `build-macos` and its `.macos-job` twins: those run on the macOS runner, which is
  arm64 end to end and needs no handler.
- That the handler is sufficient for every binary a job execs. It covers x86_64 ELF; a job needing a
  foreign *interpreter* is a separate prerequisite.
- That every job goes red on a removed handler. Only the jobs holding the x86_64 artifact do, and
  they do at the runner-env step rather than at the exec; everything else warns and proceeds.
