# Provenance — sage — #485 a fenced submit still lands

**The observation.** #485/#532: during the 2026-12-18T02:01–02:03Z fence in core's session (pid
2703434, build 0.2.4060) the write audit recorded `confirmation=missing` for writes the node had
accepted, and the model was told "not stored … re-send it if it matters". Before merging #532 the
supervisor asked whether the writes were actually lost. Queried the store read-only
(`sqlite3 'file:…/sage/data/sage.db?mode=ro'`, no writes):

| set | ids | found | absent |
|---|---|---|---|
| ABCI-voted ids, 04:00–04:05 local (02:00–02:05Z) | 21 | 21 | 0 |
| the 02:01–02:03Z window alone | 4 | 4 | 0 |
| whole write-audit: `confirmation=missing` with an `accepted_write_id` | 396 | 396 | 0 |
| whole write-audit: `ran=false` with an id | 87 | 87 | 0 |
| control: `confirmation=committed` | 300 | 300 | 0 |

The four window ids: `5e1b1ddc-…` committed 02:01:57Z, `73e05841-…` deprecated 02:02:31Z,
`71f1c8f4-…` committed 02:03:08Z, `aa59dce0-…` committed 02:03:33Z — a lag of 40–108 s after
creation, longer than the read-back. Records created 02:00–02:06Z (19 rows: 16 committed, 3
deprecated) are all final; the only two `proposed` rows in the store date from 03:35Z, later. The
node log shows 8 `signer fenced` 503s in the window (`failed to acquire nonce lease for submit tx
… signer fenced: awaiting proof of an earlier indeterminate submission's fate`), a 202 submit after
~15–30 s, `nonce_fence event=fence_set`, then `fence_lift`.

**What that settles.** The fence does not drop writes — the accepted record commits after the
read-back has already run. So the bug is the wording/semantics of the report (a write the node
accepted but the read-back cannot yet see must not read as "not stored … re-send it"), which is
what #532 changes: `Readback::confirmation()` (`crates/jack-sage/src/write_audit.rs`) checks
`new_present`, `new_superseded`, `new_held`, then `ran`, then `accepted_unverified`; #532 makes
`accepted_unverified` outrank the `ran` arm for an indeterminate (202) submit, and a plain 2xx
whose id lookup misses still returns `Missing`.

Count posted: https://github.com/ihubanov/jack-internal/issues/485#issuecomment-7829326890
Verdict on #532: https://github.com/ihubanov/jack-internal/pull/532#issuecomment-7829329866
