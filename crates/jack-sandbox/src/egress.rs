//! The egress guard — a **client-level** denylist refusal (issue #95).
//!
//! Observed (`docs/spec/sandbox/egress-guard.md`, `docs/spec/tools/webfetch.md`): Jack refuses a
//! **denylist** (`anthropic.com` / `statsig` / `sentry`) at the **HTTP client**, *below any tool*
//! — a WebFetch call, the model/inference call, and the startup preconnect are all refused the
//! same way, differing only in a `purpose`/call-site **tag**. Other hosts are **not** refused
//! (fetch-otherwise). The denylisted HOSTNAMES themselves are load-bearing (they exist to BLOCK
//! those hosts — #153 class 4) and stay.
//!
//! Two message shapes, both prefixed `[local-only]`:
//!
//! - **Long** (per request): `[local-only] Blocked outbound call to <url> (purpose: <tag>). Jack
//!   refuses to connect to denylisted hosts. Set JACK_EGRESS_OVERRIDE=1 to override.`
//! - **Short** (preconnect): `[local-only] Blocked egress <url> (<tag>)`
//!
//! **Held — not reproduced** (spec §4): the exact denylist **match rule** (host vs subdomain vs
//! suffix) and the full member set; every call site beyond the three tagged ones; whether the
//! override env actually lifts the refusal. This guard is a pure decision + message builder: it
//! does not itself open sockets, so the wiring (which caller tags which call) stays with the
//! caller that owns the transport.

/// The observed denylisted hosts (the full set was not established — see spec §4).
pub const DENYLIST: &[&str] = &["anthropic.com", "statsig.com", "sentry.io"];

/// `[local-only]` — the prefix on every refusal.
pub const PREFIX: &str = "[local-only]";

/// The env var named by the refusal as the override (Jack's own name — the legacy
/// `CLAUDE_LOCAL_ALLOW_ANTHROPIC` was removed, #153 class 2).
pub const OVERRIDE_ENV: &str = "JACK_EGRESS_OVERRIDE";

/// The `purpose` tag for a WebFetch call (spec §3; also `docs/spec/tools/webfetch.md`).
pub const PURPOSE_AXIOS_GET: &str = "axios:GET";

/// The `purpose` tag for the model/inference client.
pub const PURPOSE_INFERENCE: &str = "inference:anthropic-sdk-client";

/// The tag for the startup API preconnect (short form).
pub const TAG_API_PRECONNECT: &str = "apiPreconnect:HEAD";

/// The guard's verdict for a URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Egress {
    /// Not on the denylist — the caller may proceed.
    Allowed,
    /// On the denylist — the caller must refuse before connecting.
    Blocked,
}

/// Whether `host` is on the denylist.
///
/// Match rule is **best-effort** (not established — spec §4): an exact host, or a subdomain of a
/// denylisted host (`x.anthropic.com`), is refused. Case-insensitive.
#[must_use]
pub fn is_denylisted(host: &str) -> bool {
    let host = host.trim_matches('.').to_ascii_lowercase();
    DENYLIST
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// The hosts refused even for a **user-initiated WebFetch** (#162) — the telemetry endpoints, where
/// there is no legitimate user reason to fetch and it costs nothing to keep blocking. A public doc
/// host (`anthropic.com`) is NOT here: the user typed the URL, so refusing buys no safety.
pub const WEBFETCH_DENYLIST: &[&str] = &["statsig.com", "sentry.io"];

/// Whether `host` is refused for a call of the given `purpose` (#162 — scoped by PURPOSE, not host).
///
/// inference / preconnect / telemetry → the full [`DENYLIST`], unchanged — that is the guard's
/// whole point. A user-initiated **WebFetch** ([`PURPOSE_AXIOS_GET`]) → only [`WEBFETCH_DENYLIST`].
#[must_use]
pub fn is_denylisted_for(host: &str, purpose: &str) -> bool {
    let list = if purpose == PURPOSE_AXIOS_GET {
        WEBFETCH_DENYLIST
    } else {
        DENYLIST
    };
    let host = host.trim_matches('.').to_ascii_lowercase();
    list.iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Decide a URL for a call of the given `purpose` (#162) — [`check`] scoped by purpose.
#[must_use]
pub fn check_for(url: &str, purpose: &str) -> Egress {
    match host_of(url) {
        Some(host) if is_denylisted_for(&host, purpose) => Egress::Blocked,
        _ => Egress::Allowed,
    }
}

/// Extract the host from a URL, or `None` if it has no `scheme://host` form.
///
/// Deliberately minimal (no `url` dependency): takes the authority after `://`, drops any
/// `userinfo@`, and truncates at the first `/`, `?`, or `#`, then strips a `:port`.
#[must_use]
pub fn host_of(url: &str) -> Option<String> {
    let after = url.split_once("://")?.1;
    let authority = after.split(['/', '?', '#']).next().unwrap_or(after);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.split(':').next().unwrap_or(host);
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Decide a URL against the denylist (ignoring the override — see [`check_with_override`]).
#[must_use]
pub fn check(url: &str) -> Egress {
    match host_of(url) {
        Some(host) if is_denylisted(&host) => Egress::Blocked,
        _ => Egress::Allowed,
    }
}

/// Decide a URL, additionally permitting hosts the **caller declares it requires**.
///
/// **This is Jack's own design choice, NOT the reproduced reference contract** (spec
/// `docs/spec/beast/sage-client.md` §2.4). The reference guard is a **denylist only**
/// (refuse-named + fetch-otherwise), so a service on the recall path — the SAGE embedding
/// endpoint (`POST /v1/embed`) — would be `Allowed` **only by omission**: the first tightening of
/// [`DENYLIST`] would break recall **silently**, and it would read as a SAGE outage rather than an
/// egress change. To turn that silent dependency into a **declared** one, a caller names the hosts
/// it requires here; such a host is permitted *explicitly* while every other host still follows the
/// denylist. The **denylist always wins** — a declared host that is also denylisted is refused.
///
/// This keeps [`check`] a pure denylist for every other caller; the allow lives with the consumer
/// that needs it (the recall client, which passes its `SAGE_EMBEDDING_BASE_URL` host).
#[must_use]
pub fn check_allowing(url: &str, declared: &[&str]) -> Egress {
    match host_of(url) {
        // The denylist wins, even over a caller declaration.
        Some(host) if is_denylisted(&host) => Egress::Blocked,
        Some(host) if declared.iter().any(|d| host_is(&host, d)) => Egress::Allowed,
        _ => check(url),
    }
}

/// Exact host or dot-anchored subdomain match (same rule as [`is_denylisted`]).
fn host_is(host: &str, candidate: &str) -> bool {
    let c = candidate.trim_matches('.').to_ascii_lowercase();
    host == c || host.ends_with(&format!(".{c}"))
}

/// Decide a URL, honoring the override env var: if `JACK_EGRESS_OVERRIDE` is set to a truthy
/// value, nothing is refused.
///
/// **Held:** whether the override actually lifts the refusal was not exercised (spec §4); this
/// reproduces the *named* intent only.
#[must_use]
pub fn check_with_override(url: &str) -> Egress {
    if override_active() {
        return Egress::Allowed;
    }
    check(url)
}

/// Whether the override env var is set truthy (`1`/`true`).
#[must_use]
pub fn override_active() -> bool {
    matches!(
        std::env::var(OVERRIDE_ENV).ok().as_deref(),
        Some("1") | Some("true")
    )
}

/// The **long-form** refusal for `url` with `purpose`: Jack's own voice, naming the blocked
/// purpose and the denylist — not the vendor. The denylisted HOSTNAMES stay (class 4); only the
/// prose and the override env name are Jack's (#153 class 1/2).
#[must_use]
pub fn refusal_long(url: &str, purpose: &str) -> String {
    format!(
        "{PREFIX} Blocked outbound call to {url} (purpose: {purpose}). \
         Jack refuses to connect to denylisted hosts. \
         Set {OVERRIDE_ENV}=1 to override."
    )
}

/// The **short-form** preconnect refusal (spec §3).
#[must_use]
pub fn refusal_preconnect(url: &str, tag: &str) -> String {
    format!("{PREFIX} Blocked egress {url} ({tag})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_form_is_jacks_own_voice_over_the_denylist() {
        // Jack's reworded refusal (#153 class 1/2): names Jack and the denylist, not the vendor.
        // The captured reference wording lives in conformance/fixtures/egress/*.log (evidence).
        assert_eq!(
            refusal_long("https://anthropic.com", PURPOSE_INFERENCE),
            "[local-only] Blocked outbound call to https://anthropic.com \
             (purpose: inference:anthropic-sdk-client). Jack refuses to connect to \
             denylisted hosts. Set JACK_EGRESS_OVERRIDE=1 to override."
        );
    }

    #[test]
    fn long_form_matches_the_webfetch_shape() {
        // docs/spec/tools/webfetch.md §2 (note the trailing slash in the tool's URL).
        assert_eq!(
            refusal_long("https://anthropic.com/", PURPOSE_AXIOS_GET),
            "[local-only] Blocked outbound call to https://anthropic.com/ (purpose: axios:GET). \
             Jack refuses to connect to denylisted hosts. \
             Set JACK_EGRESS_OVERRIDE=1 to override."
        );
    }

    #[test]
    fn preconnect_short_form_matches() {
        assert_eq!(
            refusal_preconnect("https://anthropic.com", TAG_API_PRECONNECT),
            "[local-only] Blocked egress https://anthropic.com (apiPreconnect:HEAD)"
        );
    }

    #[test]
    fn denylist_refuses_named_hosts_and_subdomains() {
        for u in [
            "https://anthropic.com",
            "https://statsig.com/x",
            "https://sentry.io",
            "https://api.anthropic.com/v1/messages",
            "https://foo.statsig.com",
        ] {
            assert_eq!(check(u), Egress::Blocked, "{u} should be blocked");
        }
    }

    #[test]
    fn allowed_hosts_proceed() {
        // Captured: example.com was NOT blocked (provider-allowed.log).
        assert_eq!(check("https://example.com"), Egress::Allowed);
        assert_eq!(check("https://example.com/"), Egress::Allowed);
        // notanthropic.com is a different host (suffix match must be dot-anchored).
        assert_eq!(check("https://notanthropic.com"), Egress::Allowed);
    }

    #[test]
    fn host_parsing_handles_userinfo_and_port() {
        assert_eq!(
            // Uppercase host proves case-insensitive parsing (host_of lowercases it). Spelled
            // ALL-CAPS so the anthropic-trace rule B (case-sensitive whole-word `Anthropic`)
            // does not flag a test input as an emitted vendor name (#153 emptied its keep-list).
            host_of("https://user:pw@ANTHROPIC.com:443/v1").as_deref(),
            Some("anthropic.com")
        );
        assert_eq!(host_of("https://example.com"), Some("example.com".into()));
        assert_eq!(host_of("not a url"), None);
    }

    #[test]
    fn declared_host_is_explicitly_allowed_and_denylist_still_wins() {
        // A DECLARED host (the recall client's embed endpoint host) is Allowed — explicitly, by
        // the caller that requires it (spec §2.4; Jack's addition, not the reference contract).
        assert_eq!(
            check_allowing(
                "http://embed.internal:9501/v1/embeddings",
                &["embed.internal"]
            ),
            Egress::Allowed
        );
        // The same host with NO declaration still passes — but only by denylist-ABSENCE; the
        // caller path (check_allowing) is what makes the dependency explicit rather than incidental.
        assert_eq!(
            check("http://embed.internal:9501/v1/embeddings"),
            Egress::Allowed
        );
        // A subdomain of a declared host is permitted too.
        assert_eq!(
            check_allowing("http://a.embed.internal/x", &["embed.internal"]),
            Egress::Allowed
        );
        // The DENYLIST WINS: a declared host that is also denylisted is still refused.
        assert_eq!(
            check_allowing("https://anthropic.com/v1", &["anthropic.com"]),
            Egress::Blocked
        );
        // A non-declared, non-denylisted host falls back to the plain denylist (Allowed).
        assert_eq!(
            check_allowing("https://example.com", &["embed.internal"]),
            Egress::Allowed
        );
    }

    #[test]
    fn purpose_split_is_real_not_a_global_allow() {
        // #162: the split is BY PURPOSE. The SAME host is Allowed for a user-initiated WebFetch and
        // Blocked for inference — this is what proves the scope is real, not a global removal of
        // `anthropic.com`. If someone "fixes" #162 by deleting the host from DENYLIST wholesale,
        // the second assertion goes RED.
        let doc_host = "https://docs.anthropic.com/en/api/messages";
        assert_eq!(check_for(doc_host, PURPOSE_AXIOS_GET), Egress::Allowed);
        assert_eq!(check_for(doc_host, PURPOSE_INFERENCE), Egress::Blocked);
        // Bare host, same split (subdomain rule is the same in each list).
        assert_eq!(
            check_for("https://anthropic.com", PURPOSE_AXIOS_GET),
            Egress::Allowed
        );
        assert_eq!(
            check_for("https://anthropic.com", PURPOSE_INFERENCE),
            Egress::Blocked
        );
        // The preconnect purpose keeps the FULL denylist too (anthropic.com still blocked).
        assert_eq!(
            check_for("https://anthropic.com", TAG_API_PRECONNECT),
            Egress::Blocked
        );
        // The TELEMETRY hosts are refused for BOTH purposes — a WebFetch buys nothing there.
        assert_eq!(
            check_for("https://statsig.com/x", PURPOSE_AXIOS_GET),
            Egress::Blocked
        );
        assert_eq!(
            check_for("https://statsig.com/x", PURPOSE_INFERENCE),
            Egress::Blocked
        );
        assert_eq!(
            check_for("https://sentry.io/x", PURPOSE_AXIOS_GET),
            Egress::Blocked
        );
        // A non-denylisted host is Allowed for either purpose (fetch-otherwise is unchanged).
        assert_eq!(
            check_for("https://example.com", PURPOSE_AXIOS_GET),
            Egress::Allowed
        );
        assert_eq!(
            check_for("https://example.com", PURPOSE_INFERENCE),
            Egress::Allowed
        );
    }
}
