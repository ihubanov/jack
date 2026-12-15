# 348 — `evidence_tag` sliced a char index into a byte offset, and panicked on any multibyte answer

**Area:** `area::core` · **Issue:** #348 · **Crash:** exit 101

## The observation

`figures()` builds `chars: Vec<(usize, char)>` from `text.char_indices()` and walks it by *index*.
Every `text[..]` slice in that function must therefore be handed a *byte* offset — `chars[i].0`,
not `i`. `start` (`:495`) and `end` (`:532`) were already right. `word_start` was not:

    let word_start = k;                 // a `chars` INDEX
    text[word_start..chars.get(k)...]   // sliced as if it were a BYTE offset

The two agree only while every preceding character is ASCII. Any multibyte character earlier in
the answer shifts the byte offset past the char index, so the slice either starts on a
non-boundary (`byte index N is not a char boundary`) or silently takes the wrong range. `§`, an em
dash, Cyrillic and emoji all do it — and a self-knowledge answer full of em dashes is the ordinary
case for this operator, not an edge case.

Crash frequency, from the #332 self-knowledge eval: **3 of 24 'before' answers**, on exactly the
self-knowledge questions, each taking `jack -p` down with exit 101. The unit lookup then never ran,
so the answers that survived are not evidence the parse was right — only that they were ASCII.

## Why the whole file was audited, not just line 527

One mismatch is a symptom: the bug is that `chars` indices and `text` offsets are the same type
(`usize`) and nothing stops them meeting. Replacing the single line fixes the reported crash but
leaves the next slice free to repeat it. Every `text[..]` in the file was enumerated and each was
classified:

- `figures()` `:529` (the unit word) — **broken**, both ends now byte offsets from `chars[..].0`.
- `figures()` `:538` (`raw`), `start` from `:495` — already bytes.
- `mark()` `:385`, `:386`, `:389`, `:392` — already bytes; `Claim.start`/`end` are byte offsets
  from `figures()`, and `mark`'s only guard compares against `text.len()` in bytes.
- `subject_before()` `:582` — already bytes; called with the byte `start`.

So the mixed pair was `word_start`/`word_end` alone, and they are now derived through
`chars.get(k).map_or(text.len(), |c| c.0)`, the same idiom `end` already used. The comment left on
the line states the rule so the next slice is written correctly.

## The tests

Three, each failing before the fix rather than only passing after it:

- `a_multibyte_char_before_a_figure_does_not_panic_and_tags_as_ascii` — the issue's own shapes:
  every one of `§ `, `— `, `обемът е `, `🚀 ` against every one of `224G`, `240 GB`, `5%`. Asserts
  it does not panic **and** tags the identical bytes as the ASCII case, so a slice that survives by
  landing on a boundary but takes the wrong range still fails.
- `a_multibyte_answer_is_remarked_at_the_same_place_as_ascii` — the same mix reached through
  `mark`, which re-emits the answer around the marks. A boundary panic here loses the reply text,
  not just a tag, so the round trip is asserted both with one figure and with a contradicting pair
  behind an em dash.
- `a_multibyte_char_against_the_figure_and_at_the_end_are_both_safe` — the two extremes where the
  char index and byte offset differ most: multibyte *adjacent* to the digits (`§224G`), trailing
  (`240 GB—`), and at end-of-text, where `chars.get(k)` is `None` and the `text.len()` arm runs.
  That `None` arm is the one the old `map_or` reached with a stale index.

## What the first test run established

The first run on the host was `1 passed; 2 failed` (`a_multibyte_char_before_a_figure_does_not_panic_and_tags_as_ascii`
green — the row that carries the fix). Both failures were assertions I had written wrong, and the
run is the observation that fixes them:

- `mark` tags **every markable figure**, not only a contradicted one. `markable()` is
  `!measured || WEAK_KINDS.contains(&kind)`, so an unmeasured `240 GB` with no second figure still
  comes back `~240 GB`. A test expecting the untouched text was wrong about the product, not the
  product wrong about the test.
- `mark` re-emits the answer around the marks: with `~` stripped, the output must equal the input
  byte for byte. That is the stronger invariant for the multibyte cases — an earlier assertion of
  `contains("GB") || contains('%')` could never hold for `§224G` (it carries neither) and would have
  passed vacuously for the others.

The assertions now read: the multibyte prefix survives intact before the mark
(`обемът е ~240 GB on disk`), and `marked.replace(CARRIED_MARK, "") == reply` for every one of
`240 GB—`, `240 GB обем`, `§224G`, `240 GB, обемът е 5%`.

## Verification

Run on the build host through `~/Documents/tmp/one-at-a-time` — only the touched module, with
`--list` first so a zero-match pass cannot read as green.

## Not established

- Nothing was run on any other platform; the emoji case in particular rides on `char_indices`
  rather than on a locale, but only this host was exercised.
- The 3-of-24 figure is quoted from the issue's eval, not re-derived here.
