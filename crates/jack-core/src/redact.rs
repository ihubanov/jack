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

//! ## The debug-log excerpt (`redact_for_log`, #680)
//!
//! [`redact_secrets`] answers "what does the MODEL see"; [`redact_for_log`] answers "what may the
//! OPERATOR's `--debug` file see", and the operator's file is the stricter surface because it
//! outlives the session and is read by whoever collects the log. Two extra rules apply there.
//!
//! **Any credential NOUN, not a fixed key list.** An env-style command spells the same secret with
//! an arbitrary prefix (`API_KEY=`, `MY_API_KEY=`, `AWS_SECRET_ACCESS_KEY=`, `GH_TOKEN=`,
//! `DB_PASSWORD=`), and the fixed `key` list in [`redact_secrets`] misses every one of those. A
//! word ending in `key`/`token`/`secret`/`password`/`passwd` before a `=` is masked whatever comes
//! in front of it. This over-redacts (`monkey=banana` is masked), which is the intended bias: on a
//! log excerpt a lost non-secret costs legibility, a leaked one costs a credential.
//!
//! **Truncate at a token boundary, and redact after truncating.** A cut at a fixed character count
//! can land INSIDE a credential and leave `AWS_SECRET_ACCESS_KEY=ab` — no longer a complete
//! assignment, so no redactor can recognize it. [`redact_for_log`] therefore drops the whole token
//! that straddles the cap, redacting a complete token list and never a partial value. A single
//! token longer than the cap is dropped whole, leaving the tokens before it and the ellipsis.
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
    // #750: mask `NAME=value` where NAME is an ALL-CAPS environment-variable name carrying a
    // secret marker (`DEEPSEEK_API_KEY=`, `GITLAB_TOKEN=`, `PGPASSWORD=`). The fixed key list above
    // refuses a match preceded by `_`, so it misses every prefixed env name — exactly the shape a
    // process-environment dump has. The #680 noun rule is NOT used here: it masks any `...key=`
    // word, and tool output carries SOURCE CODE, where `sort_key=` must stay readable.
    s = scrub_env_assignments(&s);
    scrub_netrc_password(&s)
}

/// The cap on a redacted command excerpt, in CHARACTERS, and why that number.
///
/// A `--debug` line is a human diagnostic: one record per call, greppable, and read by an operator
/// trying to tell a build from a training run from a download. In this fleet's own transcripts a
/// `Bash` command is normally well under 100 characters (`cargo test --workspace`, `git status`,
/// `python3 -m pytest tests/`), and 200 keeps a whole realistic invocation legible — flags, a
/// path, a target — while still bounding what one call can add to the file. It is a CAP, not a
/// window: a short command is emitted byte-identical to what the model sent, and a long one is cut
/// at a token boundary (see [`redact_for_log`]) rather than mid-word.
pub const LOG_COMMAND_CAP: usize = 200;

/// Characters that end a shell token for the purpose of a SAFE cut.
///
/// `=` and `:` are here for one reason: a truncation must never leave `API_KEY=ab`, and a cut that
/// backs off to the separator drops the whole `=ab…` tail instead. Quoting characters are here so
/// a quoted value is not left open, and the rest are ordinary shell separators.
fn is_token_separator(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t'
            | '\n'
            | '\r'
            | '='
            | ':'
            | ','
            | ';'
            | '&'
            | '|'
            | '"'
            | '\''
            | '('
            | ')'
            | '<'
            | '>'
            | '{'
            | '}'
            | '['
            | ']'
    )
}

/// Fold ASCII control characters to spaces: one debug record must stay ONE line, and a command with
/// an embedded newline would otherwise forge a second, un-prefixed record in the operator's file.
fn fold_control_chars(input: &str) -> String {
    input
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

/// Mask a value that follows a credential NOUN, whatever the key's prefix is (#680).
///
/// [`redact_secrets`] masks a fixed set of key names (`api_key`, `access_token`, `password`, …).
/// An env-style command line spells the SAME secret with an arbitrary prefix — `API_KEY=`,
/// `MY_API_KEY=`, `AWS_SECRET_ACCESS_KEY=`, `GH_TOKEN=`, `DB_PASSWORD=` — and the fixed list misses
/// every one of those. This rule is name-free: the word immediately before the `=` only has to
/// END in `key`, `token`, `secret`, `password` or `passwd`, so any prefix is covered.
///
/// Deliberate over-redaction: `monkey=banana` is masked too. This runs only on a debug-log excerpt,
/// where losing the odd non-secret value costs a little legibility and missing one costs a
/// credential, so the bias is the safe way. The value is scanned inside quotes when it opens with
/// one — `API_KEY="abc"` would otherwise be read as an empty value and leak `abc` unmasked.
fn scrub_credential_assignments(s: &str) -> String {
    const NOUNS: &[&str] = &["key", "token", "secret", "password", "passwd"];
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < bytes.len() {
        // `=` anywhere; `:` only for a PREFIXED credential noun (#526). See `credential_key`.
        let sep = bytes[i];
        if sep != b'=' && sep != b':' {
            i += 1;
            continue;
        }
        // The key-ish word that ends at this `=` / `:`.
        let mut start = i;
        while start > 0
            && (bytes[start - 1].is_ascii_alphanumeric()
                || bytes[start - 1] == b'_'
                || bytes[start - 1] == b'-')
        {
            start -= 1;
        }
        let word = &lower[start..i];
        // `=` masks ANY credential noun, bare or prefixed (`password=x`, `DB_PASSWORD=x`). The `:`
        // arm is narrower: only a PREFIXED noun (`DB_PASSWORD: x`, `my_api_key: x`), because a
        // bare `password: see the vault` is prose and `redact_secrets` already owns the bare
        // line-start mapping form (#526). A prefix is what tells an entry from a sentence.
        let credential_key = word.len() >= 3
            && NOUNS
                .iter()
                .any(|noun| word.ends_with(noun) && (sep == b'=' || word.len() > noun.len()))
            && (start == 0 || !bytes[start - 1].is_ascii_alphanumeric());
        if !credential_key {
            i += 1;
            continue;
        }
        let mut p = skip_spaces(bytes, i + 1);
        // A quoted value carries its closing quote where the terminator rule would stop, so scan
        // inside the quotes instead of reading the opening quote as an empty value.
        let quote = match bytes.get(p) {
            Some(&b @ (b'"' | b'\'')) => Some(b),
            _ => None,
        };
        if quote.is_some() {
            p += 1;
        }
        let value_start = p;
        while p < bytes.len()
            && match quote {
                Some(q) => bytes[p] != q,
                None => !is_value_terminator(bytes[p]),
            }
        {
            p += 1;
        }
        let value_end = p;
        let value = &s[value_start..value_end];
        if value_end > value_start && value != MASK {
            out.push_str(&s[cursor..value_start]);
            out.push_str(MASK);
            cursor = value_end;
        }
        i = value_end.max(i + 1);
    }
    out.push_str(&s[cursor..]);
    out
}

/// Redact a command for a `--debug` line: scrub the credential shapes, then truncate at a TOKEN
/// boundary so a cut can never show half a secret (#680).
///
/// ## Why not a plain `&command[..200]`
///
/// A byte (or even char) cut lands wherever the model happened to put the 200th character, which
/// can be INSIDE a credential: `export AWS_SECRET_ACCESS_KEY=abc…` sliced at an arbitrary point
/// leaves `AWS_SECRET_ACCESS_KEY=ab`, and redaction never sees that because it is no longer a
/// complete assignment. So the rule here is **whole tokens only**: the cut backs off to the last
/// token separator at or before the cap ([`is_token_separator`]), which means every token that
/// survives is complete — and was therefore redacted as a whole — while every token that straddles
/// the boundary is dropped WHOLE rather than shown in part.
///
/// A single token longer than the cap (a 4 KB base64 argument, a 300-character `glpat-` token) is
/// dropped whole and not one byte of it is emitted. The tokens BEFORE it still survive — `curl -d`
/// stays legible while the blob after it is replaced by the ellipsis — so the excerpt still says
/// what was run even when most of its length was one argument.
///
/// Order matters and is deliberate: fold control characters (one record per line), truncate to a
/// token boundary, and only then redact — so redaction always sees a complete token list and can
/// never be handed a half-value to fail to recognize.
///
/// The ellipsis is appended only when something was dropped, so a short ordinary command comes out
/// byte-identical to what the model sent — which keeps the debug line readable for the common case.
#[must_use]
pub fn redact_for_log(input: &str) -> String {
    let mut text = fold_control_chars(input);
    let truncated = text.chars().count() > LOG_COMMAND_CAP;
    if truncated {
        let cut = text
            .char_indices()
            .nth(LOG_COMMAND_CAP)
            .map_or(text.len(), |(index, _)| index);
        // Bound to an OWNED string before the assignment: the slice below borrows `text`, and
        // reassigning `text` while a borrow of it is still live would not compile.
        let kept = {
            let head = &text[..cut];
            head.rfind(is_token_separator)
                .map_or("", |index| &head[..index])
                .to_string()
        };
        text = kept;
    }
    let mut out = scrub_credential_assignments(&redact_secrets(&text));
    if truncated {
        out.push('\u{2026}');
    }
    out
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
        // `-` is in the body alphabet because the real shape is hyphenated — `sk-ant-api03-…` —
        // and `is_alnum` alone stopped at the first inner hyphen, so the body was the 3-character
        // `ant` and never reached `min_body`. A genuinely `sk-`-prefixed key therefore went out
        // unmasked, which is what the #810 body-excerpt test found.
        prefix: "sk-",
        min_body: 20,
        allowed: is_alnum_dash,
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
    // The bare noun these are built from. `access_token=`/`private_token=` were listed and
    // `token=` was not, so a free-text field carrying `token=supersecretvalue` reached the model
    // unmasked (the `self_map_tool` live overlay found it, and its test refused to pass). The
    // word-boundary rule keeps this narrower than the noun rule in `redact_for_log`: a prefixed
    // `GH_TOKEN=` is preceded by `_`, so it is left to that stricter pass and is NOT widened here.
    "token",
    "client_secret",
    "api_key",
    "api-key",
    "password",
    "passwd",
    "secret",
];

/// The markers that make an ALL-CAPS identifier a secret-bearing environment variable (#750):
/// `FOO_SECRET`, `DEEPSEEK_API_KEY`, `PGPASSWORD`, `GITLAB_TOKEN`, `SAGE_HMAC_KEY`.
const ENV_SECRET_MARKERS: &[&str] = &["SECRET", "TOKEN", "PASSWORD", "PASSWD", "KEY", "CREDENTIAL"];

/// Mask `NAME=value` where `NAME` is an environment-variable-shaped secret (#750).
///
/// [`scrub_assignments`] masks a fixed list of lowercase keys and, by design, refuses a match whose
/// first character is preceded by `_` (see `at_word_boundary`) — so it masks `token=` but NOT
/// `GITLAB_TOKEN=` or `DEEPSEEK_API_KEY=`, which is exactly the shape a process-environment dump or
/// an `env` listing has. This pass closes that hole with an env-NAME rule instead of a key list:
/// the identifier must be ALL CAPS, digits and underscore, and must contain one of
/// [`ENV_SECRET_MARKERS`].
///
/// The ALL-CAPS requirement is what makes this safe on TOOL OUTPUT, which carries source code: it
/// masks `SORT_KEY=` (harmless to mask) while leaving `sort_key=` readable. The broader noun rule
/// (`scrub_credential_assignments`) is kept for the `--debug` log line, where over-masking costs
/// only legibility.
///
/// The value scan stops at NUL as well as at the ordinary terminators: the incident this issue was
/// filed for was a NUL-SEPARATED blob, where a value that only stopped at whitespace would run on
/// and leave the following variables unmasked.
fn scrub_env_assignments(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'=' {
            i += 1;
            continue;
        }
        // The identifier is the maximal run of [A-Za-z0-9_] before the `=`.
        let mut start = i;
        while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            start -= 1;
        }
        let name = &s[start..i];
        let shaped = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && ENV_SECRET_MARKERS.iter().any(|m| name.contains(m));
        if !shaped {
            i += 1;
            continue;
        }
        let mut p = skip_spaces(bytes, i + 1);
        // A quoted value is scanned to its closing quote: `"` is an ordinary terminator, so
        // stopping there would mask nothing but the opening quote.
        let quote = match bytes.get(p) {
            Some(&b @ (b'"' | b'\'')) => Some(b),
            _ => None,
        };
        if quote.is_some() {
            p += 1;
        }
        let value_start = p;
        match quote {
            Some(q) => {
                while p < bytes.len() && bytes[p] != q && bytes[p] != b'\n' {
                    p += 1;
                }
            }
            None => {
                while p < bytes.len() && bytes[p] != 0 && !is_value_terminator(bytes[p]) {
                    p += 1;
                }
            }
        }
        let value_end = p;
        if value_end > value_start && &s[value_start..value_end] != MASK {
            out.push_str(&s[cursor..value_start]);
            out.push_str(MASK);
            cursor = value_end;
        }
        i = value_end.max(i + 1);
    }
    out.push_str(&s[cursor..]);
    out
}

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

    /// #905: `redact_for_log` must TERMINATE on the exact command texts and deny reasons the hang
    /// notes record. The tag is the point: a loop that stops advancing repeats one push forever, so
    /// the failure is not a wrong string but a test that never finishes (and, live, 5 GB of it in
    /// 40 s before the cgroup OOM).
    ///
    /// Every string below is copied verbatim from notes 45838/45839/45849 — the shapes that wedged
    /// three lanes: a pipeline feeding stdin into ssh, the `<` form, and a deny reason naming the
    /// local `/work` path. The suite has no per-test timeout, so termination is the assertion.
    #[test]
    fn log_redaction_terminates_on_the_905_command_shapes() {
        let cases = [
            "cd /work/project && git archive HEAD 2>/dev/null | \
             ssh -o ConnectTimeout=10 example-host 'cat > /work/x.tar'",
            "cd /work/838-r && cat \
             crates/jack-core/src/agent.rs | ssh example-host \
             'cat > ~/Documents/tmp/838-r/crates/jack-core/src/agent.rs && ls -l' | grep -v \
             '^total'",
            "ssh example-host 'cat > file' < localfile",
            "guard: do not pipe stdout into a build host that mounts /work",
            // The separator/quote/assignment alphabets `is_token_separator` and the value scanners
            // walk, in the combination the pipeline commands produce.
            "a|b>c<d&&e;f=g h:i,j'k\"l(m)n{o}p[q]r",
        ];
        for case in cases {
            let out = redact_for_log(case);
            assert!(!out.is_empty(), "redaction emptied {case:?}");
        }
        // Idempotence: a second pass over already-redacted text must also terminate and must not
        // re-expand. This is the shape a repeat pushes forever.
        for case in cases {
            let once = redact_for_log(case);
            let twice = redact_for_log(&once);
            assert_eq!(once, twice, "redaction is not idempotent for {case:?}");
        }
    }

    /// #905: the deny REASON is what a hook-blocked call returns, and it reaches
    /// [`redact_tool_output`] → [`redact_secrets`] — the UNCAPPED path. The sibling test above uses
    /// `redact_for_log`, which truncates to `LOG_COMMAND_CAP` (200 chars) FIRST, so a scan bug that
    /// only bites past 200 characters is invisible to it. That is why this test exists separately and
    /// why its inputs are long.
    ///
    /// A watchdog thread runs each case and the test fails rather than hangs: an un-terminating scan
    /// shows up live as a spinning thread that allocates until the cgroup OOM (5 GB in 40 s, #905),
    /// never as a wrong string, so a plain assertion would never return to report it.
    #[test]
    fn tool_output_redaction_terminates_on_the_905_deny_reasons() {
        let long_path = "/work/project";
        let cases: Vec<String> = vec![
            // The exact command texts and deny reasons the #905 notes record.
            format!(
                "cd {long_path} && git archive HEAD 2>/dev/null | \
                 ssh -o ConnectTimeout=10 example-host 'cat > /work/x.tar'"
            ),
            format!(
                "cd {long_path} && cat crates/jack-core/src/agent.rs | ssh example-host \
                 'cat > ~/Documents/tmp/905/crates/jack-core/src/agent.rs && ls -l' | grep -v '^total'"
            ),
            "ssh example-host 'cat > file' < localfile".to_string(),
            "main-protect: refusing to push to main/master. Push a feature branch and open an MR."
                .to_string(),
            format!("guard: do not pipe stdout into a build host that mounts {long_path}"),
            // Scan terminations that a step-wise scanner gets wrong: a trailing escape, an
            // unterminated `${`, a `$` that is not a variable, and a bare `://` with no userinfo.
            format!("{long_path} && cat f | ssh host 'cat > x' \\"),
            format!("{long_path} && echo ${{UNCLOSED and $ and ${{"),
            "https://".to_string(),
            "ssh://host/x cat".to_string(),
            "a|b>c<d&&e;f=g h:i,j'k\"l(m)n{o}p[q]r".to_string(),
            // The credential shapes, which stop mid-value: an empty quoted value, an `=` at the very
            // end, and NETRC keywords with no value to follow them.
            format!("{long_path} TOKEN= KEY=\"\" password: machine default password"),
            format!("{long_path} password="),
        ];
        for case in cases {
            let text = case.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(redact_secrets(&text));
            });
            let out = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("redaction did not terminate within 10s for {case:?}"));
            assert!(!out.is_empty(), "redaction emptied {case:?}");
            // A second pass runs over text the first pass already rewrote, which is the shape a
            // repeat pushes forever if the mask is re-read as a value.
            let (tx, rx) = std::sync::mpsc::channel();
            let for_second = out.clone();
            std::thread::spawn(move || {
                let _ = tx.send(redact_secrets(&for_second));
            });
            let twice = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap_or_else(|_| {
                    panic!("the second redaction pass did not terminate for {case:?}")
                });
            assert_eq!(twice, out, "redaction is not idempotent for {case:?}");
        }
    }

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

    /// The bare noun `token` followed by `=` is masked, while a PREFIXED key is deliberately NOT
    /// (#314). `access_token`/`private_token` were listed and the bare `token` was not, so a
    /// free-text field carrying one reached the model unmasked — the `self_map_tool` live overlay
    /// found it and refused to pass. The fix is the one list, not a new rule: this pass stays a
    /// fixed-key scrubber, and the word-boundary test keeps it narrower than the noun rule that
    /// `redact_for_log` applies.
    #[test]
    fn a_bare_token_assignment_is_masked() {
        let secret = "supersecretvalue";
        let out = redact_secrets(&format!("summary: token={secret}"));
        assert!(!out.contains(secret), "{out:?}");
        assert!(out.contains(MASK), "{out:?}");

        // #750 deliberately changed this case: an ALL-CAPS env name in TOOL OUTPUT is now masked
        // too, by `scrub_env_assignments`, because that is the shape a process-environment dump
        // has. The two surfaces stay distinct all the same: the #680 noun rule still owns the
        // `--debug` line and still over-masks any `...key=` word, while this rule demands an
        // ALL-CAPS name, so source code (`sort_key=`) stays readable.
        let prefixed = "GH_TOKEN=gh-token-value-here git push";
        assert_eq!(
            redact_secrets(prefixed),
            format!("GH_TOKEN={MASK} git push")
        );
    }

    // ---- #750: secret-looking environment assignments ----

    #[test]
    fn env_secret_assignments_are_masked() {
        for name in [
            "GITLAB_TOKEN",
            "DEEPSEEK_API_KEY",
            "PGPASSWORD",
            "AWS_SECRET_ACCESS_KEY",
            "SAGE_HMAC_KEY",
            "SERVICE_ACCOUNT_CREDENTIAL",
        ] {
            let secret = "a-real-secret-value";
            let out = redact_secrets(&format!("{name}={secret}"));
            assert!(!out.contains(secret), "{name} leaked: {out:?}");
            assert_eq!(out, format!("{name}={MASK}"), "{name}: {out:?}");
        }
    }

    /// A process-environment dump is NUL-separated, so the value scan must stop at NUL as well as
    /// at whitespace — otherwise one value swallows every variable after it.
    #[test]
    fn nul_separated_env_dump_masks_every_secret() {
        let raw =
            "PATH=/usr/bin\0DEEPSEEK_API_KEY=sk-live-1\0PGPASSWORD=hunter2psql\0HOME=/home/u\0";
        let out = redact_secrets(raw);
        assert!(!out.contains("sk-live-1"), "{out:?}");
        assert!(!out.contains("hunter2psql"), "{out:?}");
        // The non-secret neighbours survive, so the dump stays diagnosable.
        assert!(out.contains("PATH=/usr/bin"), "{out:?}");
        assert!(out.contains("HOME=/home/u"), "{out:?}");
    }

    /// Tool output carries SOURCE CODE. The env rule must demand an ALL-CAPS name, so a lowercase
    /// SQL or Rust identifier is left readable — the reason the broader #680 noun rule stays on the
    /// `--debug` surface only.
    #[test]
    fn lowercase_source_identifiers_are_not_masked() {
        for text in [
            "let sort_key = compute();",
            "monkey=banana",
            "rest_key=x",
            "SELECT token FROM t;",
        ] {
            assert_eq!(
                redact_secrets(text),
                text,
                "source must stay readable: {text:?}"
            );
        }
    }

    #[test]
    fn env_assignment_masking_is_idempotent() {
        let once = redact_secrets("GITLAB_TOKEN=abc123 next=keep");
        let twice = redact_secrets(&once);
        assert_eq!(once, twice, "a second pass must not change the text");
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
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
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

    // #680, the acceptance criterion the supervisor named: `API_KEY=abc` must never log `abc`.
    // `redact_secrets` alone MISSES the PREFIXED forms — `at_word_boundary` rejects a key preceded
    // by an alphanumeric or `_`, so `MY_API_KEY=` and `SERVICE_ACCOUNT_SECRET=` slip through. The
    // bare `api_key=` case it already masks (that name is in its fixed list), so this test pins the
    // credential-NOUN rule that covers every prefix, rather than restating the existing case.
    #[test]
    fn a_prefixed_env_assignment_never_logs_its_value() {
        for (command, secret) in [
            ("API_KEY=abc cargo test", "abc"),
            ("MY_API_KEY=abc cargo test", "abc"),
            (
                "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI0K7MDENG cargo run",
                "wJalrXUtnFEMI0K7MDENG",
            ),
            (
                "GH_TOKEN=gh-token-value-here git push",
                "gh-token-value-here",
            ),
            ("DB_PASSWORD=hunter2psql psql -f load.sql", "hunter2psql"),
            (
                "export SERVICE_ACCOUNT_SECRET=s3cr3tvalue ./deploy.sh",
                "s3cr3tvalue",
            ),
        ] {
            let out = redact_for_log(command);
            assert!(!out.contains(secret), "{secret} leaked in {out:?}");
            assert!(out.contains(MASK), "nothing was masked in {out:?}");
        }
        // The quoted form is the one a naive terminator scan turns into an EMPTY value and then
        // leaves the secret in place after the quotes — pinned separately because it fails
        // differently from the unquoted arms above.
        let quoted = redact_for_log(r#"API_KEY="abc" cargo test"#);
        assert!(!quoted.contains("abc"), "{quoted:?}");
    }

    // #526: the credential-NOUN rule only walked `=`; the `:` mapping form was rejected at the
    // word boundary (`bytes[2] == '_'`) and `scrub_env_assignments` scans `=` only, so
    // `DB_PASSWORD: hunter2` reached the --debug file through BOTH redactors.
    #[test]
    fn a_prefixed_mapping_assignment_never_logs_its_value() {
        for (command, secret) in [
            ("DB_PASSWORD: hunter2", "hunter2"),
            ("db_password: hunter2", "hunter2"),
            ("my_api_key: abc123", "abc123"),
            ("service_token: tok-abcdef123", "tok-abcdef123"),
        ] {
            let out = redact_for_log(command);
            assert!(!out.contains(secret), "{secret} leaked in {out:?}");
            assert!(out.contains(MASK), "nothing was masked in {out:?}");
        }
        // Idempotence: re-reading the debug file must not re-mask or un-mask.
        for command in ["DB_PASSWORD: hunter2", "db_password: hunter2"] {
            let once = redact_for_log(command);
            assert_eq!(redact_for_log(&once), once, "second pass changed {once:?}");
        }
        // The prose guard must still hold on the log path: a bare word followed by prose is a
        // sentence, not a mapping entry.
        for text in ["password: see the vault", "hunter2: not a credential noun"] {
            assert_eq!(redact_for_log(text), redact_secrets(text), "{text:?}");
        }
    }

    // The negative control: the noun rule must not swallow an ordinary command. The debug line has
    // to stay readable for the case it exists for.
    #[test]
    fn an_ordinary_command_survives_redaction_byte_identical() {
        for command in [
            "cargo test --workspace",
            "git status --porcelain",
            "python3 -m pytest tests/ -k network",
            "grep -rn 'fn main' crates/",
            "make -j4 release",
        ] {
            assert_eq!(
                redact_for_log(command),
                command,
                "an ordinary command was altered: {command:?}"
            );
        }
    }

    // A secret that straddles the cap must not be shown in part: the cut backs off to the last
    // token separator, so the whole `…KEY=<value>` token is dropped rather than sliced.
    #[test]
    fn truncation_cannot_slice_a_secret_in_half() {
        let padding = "echo ".to_string() + &"a".repeat(LOG_COMMAND_CAP - 20);
        let command = format!("{padding} API_KEY=abcdefghijklmnopqrstuvwxyz");
        let out = redact_for_log(&command);
        assert!(
            !out.contains("abcdef"),
            "a sliced secret was emitted: {out:?}"
        );
        assert!(
            out.ends_with('\u{2026}'),
            "a truncated excerpt must say so: {out:?}"
        );
        // The part before the credential is kept, so the line is still useful.
        assert!(out.starts_with("echo "), "{out:?}");
    }

    // A single token longer than the cap contributes nothing but its own omission: no partial
    // value, and no prefix of a 4 KB base64 blob. The tokens before it survive, so the line still
    // says what was run.
    #[test]
    fn an_over_long_single_token_is_dropped_whole() {
        let blob = "QUJD".repeat(LOG_COMMAND_CAP);
        let out = redact_for_log(&format!("curl -d {blob} https://example.invalid"));
        assert!(
            !out.contains("QUJD"),
            "a partial token was emitted: {out:?}"
        );
        assert_eq!(out, "curl -d\u{2026}", "unexpected excerpt: {out:?}");
    }

    // One debug record must stay ONE line: an embedded newline would forge a second, un-prefixed
    // record in the operator's file.
    #[test]
    fn a_multiline_command_logs_as_one_line() {
        let out = redact_for_log("cd /tmp\necho one\nAPI_KEY=abc echo two");
        assert!(!out.contains('\n'), "a newline survived: {out:?}");
        assert!(!out.contains("abc"), "the secret leaked: {out:?}");
        assert!(out.contains("cd /tmp echo one"), "{out:?}");
    }

    // The two shapes the brief names explicitly, through the LOG path (not just `redact_secrets`).
    #[test]
    fn a_credentialed_url_and_an_authorization_header_are_masked_for_the_log() {
        let url = redact_for_log("git clone https://user:ghp-secretpw@gitlab.invalid/x.git");
        assert!(!url.contains("ghp-secretpw"), "{url:?}");
        assert!(url.contains(&format!("user:{MASK}@")), "{url:?}");

        let header = redact_for_log(
            "curl -H 'Authorization: Bearer tok-abcdef123' https://gitlab.invalid/api",
        );
        assert!(!header.contains("tok-abcdef123"), "{header:?}");
        assert!(header.contains(&format!("Bearer {MASK}")), "{header:?}");
    }

    // Re-running the log redactor over its own output must not change it: the debug file can be
    // re-read and re-processed, and a value that kept mutating would be un-greppable.
    #[test]
    fn log_redaction_is_idempotent() {
        let long = "echo ".repeat(80);
        for command in [
            "API_KEY=abc cargo test",
            "git clone https://user:ghp-secretpw@gitlab.invalid/x.git",
            long.as_str(),
        ] {
            let once = redact_for_log(command);
            assert_eq!(redact_for_log(&once), once, "second pass changed {once:?}");
        }
    }
}
