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

/// Redact a tool output's **model-visible** surfaces: the `content` string and, when present, the
/// `blocks` array. The transcript-only `transcript` payload is left intact (see module limits).
#[must_use]
pub fn redact_tool_output(mut out: crate::agent::ToolOutput) -> crate::agent::ToolOutput {
    out.content = redact_secrets(&out.content);
    if let Some(blocks) = out.blocks.take() {
        out.blocks = Some(redact_value(&blocks));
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

fn scrub_kv(s: &str, key: &str) -> String {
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
        let mut p = skip_spaces(bytes, after_key);
        if p >= bytes.len() || bytes[p] != b'=' {
            search = after_key;
            continue;
        }
        p = skip_spaces(bytes, p + 1);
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
    // `password=value` and `password: value` are not this rule's job: `scrub_kv` owns the
    // `key=value` form and still runs, so narrowing here does not drop that coverage.
    let lower = s.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut cursor = 0;
    // An entry is open after `machine`/`default`. `pending` is the next token's meaning:
    // `Secret` = mask it, `Value` = it is a name we keep, `None` = read it as a keyword.
    enum Pending {
        None,
        Secret,
        Value,
    }
    let mut in_entry = false;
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
            Pending::Value => pending = Pending::None,
            Pending::None => match tok {
                "machine" => {
                    in_entry = true;
                    pending = Pending::Value;
                }
                // `default` takes no name of its own; its attributes follow directly.
                "default" => {
                    in_entry = true;
                    pending = Pending::None;
                }
                "login" | "account" => {
                    if in_entry {
                        pending = Pending::Value;
                    }
                }
                "password" => {
                    pending = if in_entry {
                        Pending::Secret
                    } else {
                        Pending::None
                    };
                }
                // Not a netrc keyword: the entry (if any) ends here.
                _ => in_entry = false,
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
        };
        let redacted = redact_tool_output(out);
        let text = serde_json::to_string(&redacted.blocks).unwrap();
        assert!(!text.contains("AAAAAAAAAAAAAAAAAAAAAAAAAAAA"), "{text}");
        assert!(text.contains(MASK), "{text}");
    }
}
