---
name: plugin-publishing
description: Ship a plugin into the public export — the voice gate that scrubs vendor names, the allowlist pin shape, and the stamp a marketplace plugin edit invalidates.
---

# Publishing a plugin

The public export is gated. Two things bite a plugin author, and both are checkable locally.

## The voice gate scrubs vendor wording

`ops/publish-voice-gate.sh` refuses the export when publishable source names a vendor or presents a
rewrite. The denylist is case-insensitive: the `claude` vendor name — including the hyphenated
spelling a local install uses — `anthropic`, `beast`, `sharpshooter`, the bare noun plus the
article-less reveal, `reimplement*`, "parity with", "rewrite plan", `nirholas`.

```sh
ops/publish-voice-gate.sh [tree]      # scan a tree; non-zero when a hit stands
ops/publish-voice-gate.sh --list [tree]   # print `path:line:<text>` hits, do not judge
```

Run `--list` first — it prints each hit in exactly the shape a pin needs.

## Excusing a legitimate hit with a pin

A wire identifier that must keep a vendor name is excused by a pin in
`ops/publish-voice-allow.txt`:

```
<path><TAB><exact full line text><TAB><reason>
```

Three properties, all of which will redden the gate if you get them wrong:

- the pin is **exact path + exact whole line text**, no line number — so it survives edits above it;
- it excuses **one occurrence**, so two identical lines need two pins;
- a changed line is still RED, and the old pin becomes **ORPHANED**, which is itself RED.

`--list` gives you the first two fields verbatim; the reason is yours to write.

## The plugin freshness stamp

Editing anything under the marketplace plugin tree invalidates
`ops/jack-plugin.stamp` and reddens the `plugin-freshness` CI job. Never hand-edit the stamp — the
script owns the digest:

```sh
python3 ops/jack-plugin-freshness.py --stamp    # rewrite it
python3 ops/jack-plugin-freshness.py --check --no-cache   # must PASS
```

Commit the stamp in the same change as the plugin edit. A stamp left for CI to catch is a red MR.

## Before you request review

- [ ] `jack plugin validate <dir>` green.
- [ ] `ops/publish-voice-gate.sh --list` reviewed; every surviving hit is pinned.
- [ ] The freshness check passes, with the stamp committed.
