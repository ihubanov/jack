//! #430(3): scrub token-shaped strings from tool results.
//!
//! A tool result is untrusted, model-visible text. If a tool echoes a stored credential — a file
//! dump, a verbose error, an `-x` trace that slipped past the argv guard — that string becomes
//! part of the transcript and is re-sent to the model on **every** later request. This module
//! scrubs the well-known credential SHAPES before the loop stores a result, so a leaked token
//! cannot ride the transcript.
//!
//! This is the third line of #430, not the first: `credential-argv-guard.sh` keeps a secret off
//! the command line, and `credential-file-guard.sh` keeps a read of a credential file from ever
//! happening. Redaction is defence-in-depth for whatever still reaches a result by another route.
//!
//! ## What it catches
//!
//! - provider token prefixes: `glpat-`, `ghp_`/`gho_`/`ghu_`/`ghs_`/`ghr_`, `github_pat_`,
//!   `xox[baprs]-`, `AKIA…`, `sk-`;
//! - a `PRIVATE-TOKEN:` or `Authorization: Bearer|Basic|Token` header value;
//! - a `private_token=`/`access_token=`/`client_secret=`/`api_key=`/`password=`/`secret=` value;
//! - a netrc `password <value>` line;
//! - a `scheme://user:pass@host` URL password.
//!
//! ## Declared limits
//!
//! It cannot recognize an arbitrary secret that carries no shape (a random string in an env dump
//! with no key beside it), and it does **not** scan the transcript-only payload
//! ([`crate::agent::ToolOutput::transcript`] — a document Read's pdf bytes), which is never sent
//! to the model and whose re-encoding could corrupt the file.
//!
//! ## Declared limits (the netrc rule)
//!
//! A netrc `password` value is masked only where the entry is identifiable as netrc: a
//! `machine <name>` or `login`/`account` name anchors it, or — for a bare `default` entry, which
//! has no name — the value itself carries a digit. A bare-`default` entry whose password is all
//! letters is therefore left in place, because nothing in the text separates it from a sentence
//! such as `the default password is reviewed`. Prose is never masked: the word `password` alone
//! is not an entry (the #500 bug).

//! ## Declared limits (the `key: value` form)
//!
//! A JSON object writes a quoted key — `"password": "x"` — and that IS masked when the quote opens
//! an object key: a `{` or `,` before the opening quote and a `:` after the closing one. The same
//! word inside a quoted *value* (`{"msg": "the password is in the vault"}`) is not a key, and stays
//! byte-identical.
//!
//! Two JSON shapes stay out of reach. A value whose text carries spaces is masked only up to its
//! first space, and a value that is not a string — a nested object or a number — is left alone
//! rather than have its punctuation removed.
use serde_json::Value;

/// The replacement written in place of a scrubbed secret. Left un-prefixed so a reader can see a
/// value was removed without the original leaking through the label.
const MASK: &str = "[REDACTED]";

/// Scrub every recognized credential shape from `input`.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let mut s = scrub_known_prefixes(input);
    s = scrub_url_userinfo(&s);
    s = scrub_headers(&s);
    s = scrub_assignments(&s);
    scrub_netrc_password(&s)
}

/// Redact a tool output's **model-visible** surfaces: the `content` string, the `blocks` array when
/// present, and the per-tool structured `outcome` when present (#283: Bash's `stdout`/`stderr` reach
/// a `PostToolUse` child hook, so they are an egress surface exactly like `content`). The
/// transcript-only `transcript` payload is left intact (see module limits).
#[must_use]
pub fn redact_tool_output(mut out: crate::agent::ToolOutput) -> crate::agent::ToolOutput {
    out.content = redact_secrets(&out.content);
    if let Some(blocks) = out.blocks.take() {
        out.blocks = Some(redact_value(&blocks));
    }
    if let Some(outcome) = out.outcome.take() {
        out.outcome = Some(redact_value(&outcome));
    }
    out
}

fn redact_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_value(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn is_alnum_us(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_alnum_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn is_upper_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

/// A token prefix and the alphabet + minimum body length that make the run a credential.
struct PrefixRule {
    prefix: &'static str,
    min_body: usize,
    allowed: fn(u8) -> bool,
}

/// Provider prefixes observed in this fleet and the wider ecosystem. Each keeps its recognizable
/// prefix (which is not itself secret) and masks the body.
const PREFIX_RULES: &[PrefixRule] = &[
    PrefixRule {
        prefix: "glpat-",
        min_body: 20,
        allowed: is_alnum_dash,
    },
    PrefixRule {
        prefix: "ghp_",
        min_body: 36,
        allowed: is_alnum,
    },
    PrefixRule {
        prefix: "gho_",
        min_body: 36,
        allowed: is_alnum,
    },
    PrefixRule {
        prefix: "ghu_",
        min_body: 36,
        allowed: is_alnum,
    },
    PrefixRule {
        prefix: "ghs_",
        min_body: 36,
        allowed: is_alnum,
    },
    PrefixRule {
        prefix: "ghr_",
        min_body: 36,
        allowed: is_alnum,
    },
    PrefixRule {
        prefix: "github_pat_",
        min_body: 22,
        allowed: is_alnum_us,
    },
    PrefixRule {
        prefix: "xoxb-",
        min_body: 10,
        allowed: is_alnum_dash,
    },
    PrefixRule {
        prefix: "xoxp-",
        min_body: 10,
        allowed: is_alnum_dash,
    },
    PrefixRule {
        prefix: "xoxa-",
        min_body: 10,
        allowed: is_alnum_dash,
    },
    PrefixRule {
        prefix: "xoxr-",
        min_body: 10,
        allowed: is_alnum_dash,
    },
    PrefixRule {
        prefix: "xoxs-",
        min_body: 10,
        allowed: is_alnum_dash,
    },
    PrefixRule {
        prefix: "AKIA",
        min_body: 16,
        allowed: is_upper_digit,
    },
    PrefixRule {
        prefix: "sk-",
        min_body: 20,
        allowed: is_alnum,
    },
];

/// True when `b` begins a plausible word, so a short prefix like `sk-` does not fire mid-word.
fn at_word_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')
}

fn scrub_known_prefixes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        let mut matched = false;
        if at_word_boundary(bytes, i) {
            for rule in PREFIX_RULES {
                if !s[i..].starts_with(rule.prefix) {
                    continue;
                }
                let mut j = i + rule.prefix.len();
                while j < bytes.len() && (rule.allowed)(bytes[j]) {
                    j += 1;
                }
                if j - (i + rule.prefix.len()) >= rule.min_body {
                    out.push_str(rule.prefix);
                    out.push_str(MASK);
                    i = j;
                    matched = true;
                    break;
                }
            }
        }
        if matched {
            continue;
        }
        let ch = s[i..].chars().next().expect("index is a char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redact a `scheme://user:pass@host` password. The user part is preserved (it is not secret); a
/// bare `scheme://token@host` masks the whole userinfo.
fn scrub_url_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find("://") {
        let (before, after_scheme) = rest.split_at(idx + 3);
        out.push_str(before);
        let end = after_scheme
            .find(|c: char| {
                matches!(
                    c,
                    '@' | '/'
                        | '?'
                        | '#'
                        | '"'
                        | '\''
                        | ' '
                        | '\t'
                        | '\n'
                        | '\r'
                        | '<'
                        | '>'
                        | ';'
                        | ','
                        | ')'
                        | '}'
                        | ']'
                        | '|'
                )
            })
            .unwrap_or(after_scheme.len());
        let userinfo = &after_scheme[..end];
        if after_scheme[end..].starts_with('@') {
            match userinfo.find(':') {
                Some(colon) => {
                    out.push_str(&userinfo[..colon + 1]);
                    out.push_str(MASK);
                }
                None => out.push_str(MASK),
            }
            rest = &after_scheme[end..];
            continue;
        }
        out.push_str(userinfo);
        rest = &after_scheme[end..];
    }
    out.push_str(rest);
    out
}

fn is_value_terminator(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'&' | b',' | b';' | b')' | b'>' | b'<'
    )
}

fn skip_spaces(bytes: &[u8], mut p: usize) -> usize {
    while p < bytes.len() && (bytes[p] == b' ' || bytes[p] == b'\t') {
        p += 1;
    }
    p
}

/// `private-token` / `authorization` header values. `has_scheme` lets `Authorization: Bearer x`
/// keep the scheme and mask only the credential.
fn scrub_header_keyword(s: &str, keyword: &str, has_scheme: bool) -> String {
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    let mut search = 0;
    while let Some(rel) = lower[search..].find(keyword) {
        let kstart = search + rel;
        let after_key = kstart + keyword.len();
        let mut p = skip_spaces(bytes, after_key);
        if p >= bytes.len() || bytes[p] != b':' {
            search = after_key;
            continue;
        }
        p = skip_spaces(bytes, p + 1);
        if has_scheme {
            let word_start = p;
            while p < bytes.len() && bytes[p].is_ascii_alphabetic() {
                p += 1;
            }
            let word = &lower[word_start..p];
            if matches!(word, "bearer" | "basic" | "token") && p < bytes.len() && bytes[p] == b' ' {
                p = skip_spaces(bytes, p + 1);
            } else {
                p = word_start;
            }
        }
        let value_start = p;
        while p < bytes.len() && !is_value_terminator(bytes[p]) {
            p += 1;
        }
        let value_end = p;
        let value = &s[value_start..value_end];
        if value_end > value_start && value != MASK {
            out.push_str(&s[cursor..value_start]);
            out.push_str(MASK);
            cursor = value_end;
        }
        search = value_end.max(after_key);
    }
    out.push_str(&s[cursor..]);
    out
}

fn scrub_headers(s: &str) -> String {
    let s = scrub_header_keyword(s, "private-token", false);
    scrub_header_keyword(&s, "authorization", true)
}

/// True when the key sits where a YAML mapping key or an HTTP header name begins its line: only
/// spaces/tabs before it, a YAML flow/list indicator (`{`, `[`, `,`, `-`, `?`), or a header-name
/// prefix (`X-Api-Key` carries `api-key`) that itself begins the line.
///
/// This is what separates a real `password: hunter2` from prose such as `the password: see the
/// vault`. Both are word, colon, space, word — the separator alone cannot tell them apart, so the
/// position of the key has to.
fn at_line_or_mapping_start(bytes: &[u8], kstart: usize) -> bool {
    // A header name may carry the key behind a prefix. Walk back over that prefix, but keep it
    // only when it holds a `-`, so the plain word `the` in `the password` is not taken for one.
    let mut start = kstart;
    let mut saw_dash = false;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'-') {
        if bytes[start - 1] == b'-' {
            saw_dash = true;
        }
        start -= 1;
    }
    if !saw_dash {
        start = kstart;
    }
    let mut p = start;
    while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
        p -= 1;
    }
    if p == 0 {
        return true;
    }
    match bytes[p - 1] {
        b'\n' | b'\r' => true,
        b'{' | b'[' => true,
        // A list/flow indicator counts only when whitespace separates it from the key, so
        // `- password: x` is an item and `notes - password` stays prose.
        b',' | b'-' | b'?' => p != start,
        _ => false,
    }
}

fn scrub_kv(s: &str, key: &str) -> String {
    // `key=value` may appear anywhere: a query string, an env dump, a log line. `key: value` is
    // only masked where a YAML mapping or a header line puts the key at the start of its line —
    // otherwise ordinary prose that happens to contain `word: word` would be corrupted, which is
    // the very failure #500 was filed for.
    let s = scrub_kv_sep(s, key, b'=', false);
    scrub_kv_sep(&s, key, b':', true)
}

fn scrub_kv_sep(s: &str, key: &str, sep: u8, mapping_only: bool) -> String {
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    let mut search = 0;
    while let Some(rel) = lower[search..].find(key) {
        let kstart = search + rel;
        let after_key = kstart + key.len();
        if !at_word_boundary(bytes, kstart) {
            search = after_key;
            continue;
        }
        let json_key = is_json_object_key(bytes, kstart, after_key);
        // `key=value` applies anywhere, so it would reach a JSON object key `"password": "x"` and
        // read the key's own closing `"` as the value. The `:` arm owns the JSON form.
        if sep == b'=' && json_key {
            search = after_key;
            continue;
        }
        if mapping_only && !json_key && !at_line_or_mapping_start(bytes, kstart) {
            search = after_key;
            continue;
        }
        let mut p = skip_spaces(bytes, after_key);
        // A quoted key carries its closing quote between the key and the separator.
        if p < bytes.len() && bytes[p] == b'"' {
            p = skip_spaces(bytes, p + 1);
        }
        if p >= bytes.len() || bytes[p] != sep {
            search = after_key;
            continue;
        }
        p = skip_spaces(bytes, p + 1);
        // A JSON object key's value is a quoted string: scan INSIDE the quotes, because `"` is a
        // value terminator and leaving it in place would stop the scan on the opening quote and
        // mask nothing. Any other value kind is left alone rather than mask its punctuation.
        if json_key {
            if p >= bytes.len() || bytes[p] != b'"' {
                search = after_key;
                continue;
            }
            p += 1;
        }
        let value_start = p;
        // Already masked: `MASK` is `[REDACTED]`, whose own `]` is a mapping terminator, so a
        // second pass would otherwise read `[REDACTED` as the value, mask it again and append a
        // stray `]`. Recognise the mask whole and step over it.
        if s[value_start..].starts_with(MASK) {
            search = value_start + MASK.len();
            continue;
        }
        // A flow mapping closes on `}`/`]`. Those are not delimiters for `key=value` or for a
        // header value, where widening the stop would leave a tail of the secret in place, so the
        // mapping form carries its own end-of-value rule rather than changing the shared helper.
        let closes_mapping = |b: u8| mapping_only && (b == b'}' || b == b']');
        while p < bytes.len() && !is_value_terminator(bytes[p]) && !closes_mapping(bytes[p]) {
            p += 1;
        }
        let value_end = p;
        if mapping_only && !ends_the_line_after_value(bytes, value_end) {
            // `password: see the vault` — a bare word followed by more prose is a sentence, not a
            // mapping entry. A real entry's value is the last thing on the line (or is followed
            // only by a `#` comment).
            search = value_end.max(after_key);
            continue;
        }
        let value = &s[value_start..value_end];
        if value_end > value_start && value != MASK {
            out.push_str(&s[cursor..value_start]);
            out.push_str(MASK);
            cursor = value_end;
        }
        search = value_end.max(after_key);
    }
    out.push_str(&s[cursor..]);
    out
}

/// True when only spaces/tabs and, optionally, a `#` comment follow `p` before the line ends.
fn ends_the_line_after_value(bytes: &[u8], p: usize) -> bool {
    let mut q = p;
    while q < bytes.len() && (bytes[q] == b' ' || bytes[q] == b'\t') {
        q += 1;
    }
    if q >= bytes.len() {
        return true;
    }
    matches!(bytes[q], b'\n' | b'\r' | b'#' | b',' | b'}' | b']' | b'"')
}

/// True when the word at `kstart..after_key` is a JSON **object key**: a `"` opens it, a `"` closes
/// it, a `{` or `,` stands before that opening quote, and a `:` follows the closing one.
///
/// Both halves are required. In `{"note": "password"}` the word sits inside a quoted *value*, where
/// the opening quote follows a `:` rather than a `{`/`,`, and in `{"msg": "password: hunter2"}` a
/// whole `word: value` sits inside such a value, where no `:` follows the closing quote. Neither is
/// a key, so neither is masked.
fn is_json_object_key(bytes: &[u8], kstart: usize, after_key: usize) -> bool {
    if kstart == 0 || bytes[kstart - 1] != b'"' {
        return false;
    }
    let quote_end = skip_spaces(bytes, after_key);
    if quote_end >= bytes.len() || bytes[quote_end] != b'"' {
        return false;
    }
    let mut open = kstart - 1;
    while open > 0 && matches!(bytes[open - 1], b' ' | b'\t' | b'\n' | b'\r') {
        open -= 1;
    }
    if open == 0 || !matches!(bytes[open - 1], b'{' | b',') {
        return false;
    }
    let colon = skip_spaces(bytes, quote_end + 1);
    colon < bytes.len() && bytes[colon] == b':'
}

const ASSIGNMENT_KEYS: &[&str] = &[
    "private_token",
    "access_token",
    "client_secret",
    "api_key",
    "api-key",
    "password",
    "passwd",
    "secret",
];

fn scrub_assignments(s: &str) -> String {
    let mut out = s.to_string();
    for key in ASSIGNMENT_KEYS {
        out = scrub_kv(&out, key);
    }
    out
}

/// True when a netrc `password` value is shaped like a secret rather than an ordinary English
/// word. Consulted only when no `machine`/`login`/`account` name anchors the entry — the one case
/// where the token stream alone cannot tell `default password hunter2pw` from a sentence such as
/// `the default password is reviewed`.
///
/// The test is a digit and a minimum length, deliberately narrow: every real password observed in
/// a netrc line carries a digit, while an ordinary word after `password` in prose ("is",
/// "policy", "Manager") does not. A looser "has a capital" test would mask `The default password
/// Manager resets it.` and re-open the very bug #500 is about, so it is not used.
///
/// Declared residue: a bare-`default` entry (no `machine`, no `login`) whose password is
/// all letters is left in place, because that shape cannot be told apart from prose. This is why
/// the name anchor, not the shape, is the primary rule.
fn looks_like_a_secret(tok: &str) -> bool {
    tok.len() >= 6 && tok.bytes().any(|b| b.is_ascii_digit())
}

/// netrc is a whitespace-separated token stream: an entry opens with `machine <name>` (or a
/// bare `default`) and `login`/`account`/`password` are its attributes. Only a `password`
/// inside such an entry has its value masked, so ordinary prose that merely uses the word
/// keeps its meaning.
fn scrub_netrc_password(s: &str) -> String {
    // #500: the keyword alone was treated as a netrc line, so any word after it was masked —
    // `the account password rotates monthly` lost `rotates`. netrc is a whitespace-separated
    // token stream where an ENTRY opens with `machine <name>` (or a bare `default`) and the
    // attributes `login`/`account`/`password` belong to it. So the value is masked only while
    // an entry is open, and the entry closes on the first token that is not a netrc keyword —
    // which is what stops one stray `machine` in prose from masking the rest of a sentence.
    // `key=value` and `key: value` are not this rule's job: `scrub_kv` owns both and runs
    // before this rule, so narrowing here drops neither form.
    //
    // #500 follow-up: an open entry was not enough. `default` opens one WITHOUT a name of its
    // own, so `The default password is reviewed each quarter.` still lost `is` — the same bug,
    // one keyword over. A value is now masked only when the entry is NAMED (`machine <name>` or
    // `login <name>` appeared) or when the value is itself shaped like a secret, which keeps a
    // bare-`default` netrc line masked without reading English prose as an entry.
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    // An entry is open after `machine`/`default`. `pending` is the next token's meaning:
    // `Secret` = mask it, `SecretIfShaped` = mask it only if it looks like a credential,
    // `Name` = it is the entry's name (so a later `password` is a real attribute), `None` =
    // read it as a keyword.
    enum Pending {
        None,
        Secret,
        SecretIfShaped,
        Name,
    }
    let mut in_entry = false;
    let mut named = false;
    let mut pending = Pending::None;
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let tok_start = i;
        while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        let tok_end = i;
        // Both offsets sit on whitespace boundaries, and `to_ascii_lowercase` preserves byte
        // length, so these slices are always on char boundaries.
        let tok = &lower[tok_start..tok_end];
        match pending {
            Pending::Secret => {
                pending = Pending::None;
                if tok != MASK {
                    out.push_str(&s[cursor..tok_start]);
                    out.push_str(MASK);
                    cursor = tok_end;
                }
            }
            Pending::SecretIfShaped => {
                pending = Pending::None;
                if tok != MASK && looks_like_a_secret(tok) {
                    out.push_str(&s[cursor..tok_start]);
                    out.push_str(MASK);
                    cursor = tok_end;
                }
            }
            Pending::Name => {
                pending = Pending::None;
                named = true;
            }
            Pending::None => match tok {
                "machine" => {
                    in_entry = true;
                    pending = Pending::Name;
                }
                // `default` takes no name of its own; its attributes follow directly. It is not
                // enough on its own to make a later `password` value a secret — see above.
                "default" => {
                    in_entry = true;
                    pending = Pending::None;
                }
                "login" | "account" => {
                    if in_entry {
                        pending = Pending::Name;
                    }
                }
                "password" => {
                    pending = match (in_entry, named) {
                        (true, true) => Pending::Secret,
                        (true, false) => Pending::SecretIfShaped,
                        (false, _) => Pending::None,
                    };
                }
                // Not a netrc keyword: the entry (if any) ends here.
                _ => {
                    in_entry = false;
                    named = false;
                }
            },
        }
    }
    out.push_str(&s[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_token_prefixes_are_masked() {
        let body36 = "a".repeat(36);
        let cases = [
            format!("x glpat-{} y", "A".repeat(24)),
            format!("x ghp_{body36} y"),
            format!("x gho_{body36} y"),
            format!("x ghu_{body36} y"),
            format!("x ghs_{body36} y"),
            format!("x ghr_{body36} y"),
            format!("x github_pat_{} y", "A".repeat(30)),
            format!("x xoxb-{}-{} y", "1".repeat(12), "a".repeat(12)),
            format!("x AKIA{} y", "A".repeat(16)),
            format!("x sk-{} y", "a".repeat(24)),
        ];
        for case in cases {
            let out = redact_secrets(&case);
            assert!(out.contains(MASK), "no mask for {case:?} -> {out:?}");
        }
    }

    #[test]
    fn a_short_lookalike_prefix_is_left_alone() {
        // `sk-` mid-word and a short body must not be masked (the negative control for the rule).
        let out = redact_secrets("the task-sk-1 file and glpat-short are names");
        assert_eq!(out, "the task-sk-1 file and glpat-short are names");
    }

    #[test]
    fn header_values_are_masked() {
        let out = redact_secrets(
            "curl -H 'PRIVATE-TOKEN: abc123secret' -H 'Authorization: Bearer tok-abcdef123'",
        );
        assert!(out.contains(&format!("PRIVATE-TOKEN: {MASK}")), "{out:?}");
        assert!(out.contains(&format!("Bearer {MASK}")), "{out:?}");
        assert!(!out.contains("abc123secret"));
        assert!(!out.contains("tok-abcdef123"));
    }

    #[test]
    fn query_and_assignment_values_are_masked() {
        let out = redact_secrets(
            "url?private_token=abc123&x=1 access_token=def456 api_key=gee789 password=hunter2",
        );
        assert!(!out.contains("abc123"), "{out:?}");
        assert!(!out.contains("def456"), "{out:?}");
        assert!(!out.contains("gee789"), "{out:?}");
        assert!(!out.contains("hunter2"), "{out:?}");
    }

    #[test]
    fn netrc_password_is_masked() {
        let out = redact_secrets("machine gl login me password s3cretpass");
        assert!(!out.contains("s3cretpass"), "{out:?}");
        assert_eq!(
            out,
            format!("machine gl login me password {MASK}"),
            "{out:?}"
        );
        // The machine name and the login are not secrets and survive.
        assert!(out.contains("machine gl login me"), "{out:?}");
    }

    // #500: ordinary prose that merely uses the word must keep every word. Before the netrc rule was
    // restricted to a real entry, `rotates` was replaced by the mask and the stored fact became
    // unreadable — the exact sentence from the issue.
    #[test]
    fn prose_after_the_word_password_is_not_masked() {
        for text in [
            "The demo account password rotates on the fifteenth of each month.",
            "the password stored in the vault",
            "reset the password monthly",
            "ask the user for their password politely",
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "prose must be untouched: {text:?}"
            );
        }
    }

    // A prose sentence that happens to contain a netrc keyword as an ordinary word must not turn the
    // following words into secrets. The entry closes on the first non-keyword token.
    #[test]
    fn a_stray_netrc_word_in_prose_does_not_mask_the_sentence() {
        for text in [
            "The machine learning model stores the password safely.",
            "Our login flow asks for the password once.",
            "The account settings page shows the password field.",
            // #500: `default` opened an entry with no name of its own, so the bare word before a
            // `password` made the next word a secret. Every configuration sentence using the word
            // lost a word, exactly as the issue described for `machine` and `login`.
            "The default password is reviewed each quarter.",
            "Our default password policy rotates the value every ninety days.",
            "Don't change the default password unless the operator asks.",
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "prose must be untouched: {text:?}"
            );
        }
    }

    // Every real netrc spelling still masks: `machine`/`default`, with and without a login, tab
    // separated, case insensitive, and a second entry after the first.
    #[test]
    fn real_netrc_lines_are_still_masked() {
        let cases = [
            (
                "machine example.com login alice password s3cretpass",
                "machine example.com login alice",
            ),
            (
                "machine api.example.com password tok3nvalue",
                "machine api.example.com",
            ),
            ("default login bob password hunter2pw", "default login bob"),
            ("machine gl\tlogin me\tpassword tabbed4secret", "machine gl"),
            (
                "Machine GL Login ME Password MixedCase9",
                "Machine GL Login ME",
            ),
            (
                "machine one login a password p1vALUE machine two login b password p2vALUE",
                "machine two login b",
            ),
        ];
        for (raw, kept) in cases {
            let out = redact_secrets(raw);
            assert!(
                out.contains(kept),
                "kept part missing from {out:?} (input {raw:?})"
            );
            for secret in [
                "s3cretpass",
                "tok3nvalue",
                "hunter2pw",
                "tabbed4secret",
                "MixedCase9",
                "p1vALUE",
                "p2vALUE",
            ] {
                assert!(!out.contains(secret), "{secret} leaked in {out:?}");
            }
        }
    }

    // A bare `default` entry carries no name, so the value's own shape is the only evidence that a
    // `password` after it is a real netrc attribute and not the word in a sentence. Both halves are
    // pinned: a secret-shaped value IS masked, and prose is left byte-identical.
    #[test]
    fn a_bare_default_entry_masks_only_a_secret_shaped_value() {
        assert_eq!(
            redact_secrets("default password hunter2pw"),
            format!("default password {MASK}")
        );
        for text in [
            "The default password is reviewed each quarter.",
            "Our default password policy rotates the value every ninety days.",
            "Don't change the default password unless the operator asks.",
            "The default login is admin.",
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "prose must be untouched: {text:?}"
            );
        }
    }

    // Re-running the redactor over already-masked text must not change it again (idempotence), or a
    // stored record would keep mutating on every round trip.
    #[test]
    fn netrc_masking_is_idempotent() {
        let once = redact_secrets("machine gl login me password s3cretpass");
        let twice = redact_secrets(&once);
        assert_eq!(once, twice, "second pass changed the text");
    }

    #[test]
    fn url_userinfo_password_is_masked() {
        let out = redact_secrets("https://alice:s3cretpw@gitlab.invalid/x");
        assert!(!out.contains("s3cretpw"), "{out:?}");
        assert!(out.contains(&format!("alice:{MASK}@")), "{out:?}");
    }

    // #500 follow-up: `key: value` is a YAML mapping, a config line, or an HTTP header — none of which
    // `scrub_kv` matched before, because it only knew `key=value`. Every one of those is a real leak
    // shape, so they are masked now.
    //
    // The separator alone cannot decide: `password: hunter2` and `the password: see the vault` are the
    // same shape. Two conditions separate them — the key has to begin its line (the way a YAML key or
    // a header name does), and the value has to be the rest of that line.
    #[test]
    fn colon_form_yaml_and_header_values_are_masked() {
        // A key at the start of the text or of a line, with or without indentation.
        assert_eq!(
            redact_secrets("password: hunter2"),
            format!("password: {MASK}")
        );
        assert_eq!(
            redact_secrets("  api_key: abc123"),
            format!("  api_key: {MASK}")
        );
        // A list item.
        assert_eq!(
            redact_secrets("- password: listitem9"),
            format!("- password: {MASK}")
        );
        // A flow mapping.
        assert_eq!(
            redact_secrets("{password: flowval1}"),
            format!("{{password: {MASK}}}")
        );
        // A trailing comment is not part of the value.
        assert_eq!(
            redact_secrets("password: hunter2  # prod"),
            format!("password: {MASK}  # prod")
        );
        // A header name carries the key behind a prefix.
        assert_eq!(
            redact_secrets("X-Api-Key: abc123def"),
            format!("X-Api-Key: {MASK}")
        );
        assert_eq!(
            redact_secrets("Secret: topsecret9"),
            format!("Secret: {MASK}")
        );
        // A multi-line config: only the credential line is touched, its neighbours are not.
        let cfg = "database:\n  password: s3cret\n  host: db.internal";
        let out = redact_secrets(cfg);
        assert!(!out.contains("s3cret"), "{out:?}");
        assert!(
            out.contains("host: db.internal"),
            "non-secret line lost: {out:?}"
        );
    }

    // The prose guard: this must NOT become a false positive, and the same words must stay intact.
    #[test]
    fn colon_form_does_not_mask_prose() {
        for text in [
            "the password: see the vault",
            "password: see the vault",
            "The account password: rotates monthly",
            "- password: see the vault",
            "note that the api_key: never printed",
            "time: 12:30 and password policy: reviewed",
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "prose must be untouched: {text:?}"
            );
        }
    }

    // A non-credential key keeps its value even in a perfect YAML position — the rule keys off the
    // field name, not off the shape alone.
    #[test]
    fn colon_form_leaves_ordinary_keys_alone() {
        for text in ["host: db.internal", "retries: 3", "note: deploys on Friday"] {
            assert_eq!(
                redact_secrets(text),
                text,
                "non-secret key must be untouched: {text:?}"
            );
        }
    }

    #[test]
    fn colon_form_masking_is_idempotent() {
        let once = redact_secrets("password: hunter2");
        assert_eq!(redact_secrets(&once), once, "second pass changed the text");
    }

    // "Only when a value token follows": a bare key with no value has nothing to mask, and masking an
    // empty span would change the text for no reason.
    #[test]
    fn colon_form_with_no_value_is_left_alone() {
        for text in [
            "password:",
            "password: ",
            "api_key:\n  secret:",
            "password:  # todo",
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "empty value must not be masked: {text:?}"
            );
        }
    }

    // A JSON object key is a mapping key written with quotes. It is masked only when the quote opens
    // an object key — a `{` or `,` before it, a `:` after it.
    #[test]
    fn json_object_key_values_are_masked() {
        assert_eq!(
            redact_secrets(r#"{"password": "hunter2"}"#),
            format!(r#"{{"password": "{MASK}"}}"#)
        );
        // No space after the colon.
        assert_eq!(
            redact_secrets(r#"{"api_key":"abc123"}"#),
            format!(r#"{{"api_key":"{MASK}"}}"#)
        );
        // The key name is matched case-insensitively.
        assert_eq!(
            redact_secrets(r#"{"API_KEY": "abc123"}"#),
            format!(r#"{{"API_KEY": "{MASK}"}}"#)
        );
        // Only the credential is touched; its neighbours keep their values.
        let multi = r#"{"host": "db.internal", "password": "s3cret", "retries": 3}"#;
        let out = redact_secrets(multi);
        assert!(!out.contains("s3cret"), "{out:?}");
        assert!(out.contains(r#""host": "db.internal""#), "{out:?}");
        assert!(out.contains(r#""retries": 3"#), "{out:?}");
        // A prettified object: the key follows a `{` on an earlier line.
        let pretty = "{\n  \"db\": {\n    \"password\": \"s3cret\"\n  }\n}";
        let out = redact_secrets(pretty);
        assert!(!out.contains("s3cret"), "{out:?}");
        assert!(out.contains(r#""password": "[REDACTED]""#), "{out:?}");
    }

    // The same word inside a quoted VALUE is not a key. These must stay byte-identical.
    #[test]
    fn json_string_values_are_not_mistaken_for_keys() {
        for text in [
            r#"{"note": "password"}"#,
            r#"{"msg": "the password is in the vault"}"#,
            r#"{"msg": "password: hunter2"}"#,
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "a value must not be masked as a key: {text:?}"
            );
        }
    }

    #[test]
    fn json_form_masking_is_idempotent() {
        for text in [
            r#"{"password": "hunter2"}"#,
            r#"{"api_key":"abc123"}"#,
            r#"{"host": "db", "password": "s3cret"}"#,
        ] {
            let once = redact_secrets(text);
            assert_eq!(
                redact_secrets(&once),
                once,
                "second pass changed the text: {text:?}"
            );
        }
    }

    // Nothing to mask: a bare key, or an empty string value.
    #[test]
    fn json_key_with_no_value_is_left_alone() {
        for text in [r#"{"password": }"#, r#"{"password": ""}"#] {
            assert_eq!(
                redact_secrets(text),
                text,
                "empty value must not be masked: {text:?}"
            );
        }
    }

    #[test]
    fn ordinary_text_is_unchanged() {
        // The control that a deny/redact-only routine cannot pass by masking everything.
        let text =
            "git status\ncargo metadata --format-version 1\ncommit deadbeef1234\n\u{1F600} done";
        assert_eq!(redact_secrets(text), text);
    }

    #[test]
    fn tool_output_blocks_are_redacted() {
        let out = crate::agent::ToolOutput {
            content: "ok".into(),
            blocks: Some(serde_json::json!([
                {"type": "text", "text": "token glpat-AAAAAAAAAAAAAAAAAAAAAAAAAAAA"}
            ])),
            transcript: Some(serde_json::json!({"type": "pdf"})),
            is_error: false,
            outcome: None,
        };
        let redacted = redact_tool_output(out);
        let text = serde_json::to_string(&redacted.blocks).unwrap();
        assert!(!text.contains("AAAAAAAAAAAAAAAAAAAAAAAAAAAA"), "{text}");
        assert!(text.contains(MASK), "{text}");
    }
}
