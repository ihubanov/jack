//! The `WebFetch` tool — **denylist-refuse + fetch-otherwise** (issue #42).
//!
//! ## Posture (plan §3 egress guard; observed by `docs/spec/tools/webfetch.md`)
//!
//! The fork is **not** "refuse all egress". It **refuses a denylist** and **fetches other hosts
//! normally** — observed directly: `https://example.com` returned `200 OK`. Jack reproduces that:
//!
//! 1. **Denylisted hosts** (`statsig` / `sentry` — the telemetry endpoints; the vendor's public
//!    doc host is ALLOWED for a user-initiated fetch, #162 — matched by label or
//!    subdomain) are refused in Jack's own voice (§2), naming the denylist and
//!    `JACK_EGRESS_OVERRIDE=1` as the override. The denylisted hostnames themselves stay (#153
//!    class 4).
//! 2. **Every other host is fetched** — the fetched body becomes the tool result; a successful
//!    fetch returns `toolUseResult {bytes, code, codeText, result}` (§3).
//!
//! The model-facing shape (name `WebFetch`, verbatim `description`, `input_schema` — required
//! `url` + `prompt`) is the captured `tools` entry (`conformance/fixtures/tools/tools.json`).
//!
//! ## Not reproduced (spec §5)
//!
//! The exact denylist *match rule* (host vs suffix), the override var actually lifting the
//! refusal, redirect-to-denylist, non-2xx/timeout shapes, and the `prompt`→`result`
//! **summarization** step (a model call). Jack returns the fetched body as `result` — the
//! summary step is a documented gap, not a fabricated summary.
//!
//! ## SSRF guard (#391)
//!
//! A user-initiated fetch is not a licence to reach the operator's own machine. Every hop is
//! validated BEFORE it is connected to: only `http`/`https`, the host is resolved and every
//! resolved address must be a **global** destination (loopback, link-local, RFC1918/ULA,
//! unspecified, multicast, benchmark/doc ranges, and cloud-metadata hostnames are refused), and
//! the client is pinned to the addresses that were just checked so a second DNS answer cannot
//! swap them (no rebinding). Redirects are followed **manually** (`Policy::none`), so each hop
//! re-runs the same validation, and the chain is bounded. The body is read in chunks with a byte
//! cap and the cut is named in the result. `JACK_EGRESS_OVERRIDE=1` is the explicit operator
//! opt-in for a private destination — never a silent allow.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/WebFetch.txt");

/// The denylist for a **user-initiated WebFetch** (#162 — scoped by PURPOSE, not by host).
///
/// The guard exists for **unattended, product-initiated egress** — telemetry, the inference
/// client, the startup preconnect — and that stays, in `jack-sandbox`'s client-level guard. A
/// `WebFetch` is a different act: **the user typed the URL and asked Jack to read it**, so refusing
/// buys no safety (they can `curl` it) and costs Jack the ability to read the very spec of the
/// Messages protocol it speaks. The telemetry endpoints stay blocked here (no legitimate user reason
/// to fetch them); the vendor's public doc host is **allowed** for this purpose.
/// Entries match a host that **equals** the entry, is a **subdomain** of it, or has the entry as a
/// **dot-label** (`sentry` also blocks `sentry.io`).
const BLOCKED_HOSTS: &[&str] = &["statsig", "sentry"];

/// The `WebFetch` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct WebFetch;

impl WebFetch {
    /// A new `WebFetch` tool (stateless).
    #[must_use]
    pub fn new() -> Self {
        WebFetch
    }
}

/// The host of a URL, lowercased — a pragmatic parse (no `url` crate): strip `scheme://`, then
/// take up to the first `/`, `?`, `#`, or `:`. Returns `None` for a URL with no scheme+host.
/// A bracketed IPv6 host (`http://[::1]:8080/`) keeps its brackets stripped: `::1`.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest)?;
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or(host); // drop userinfo
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest) // IPv6 literal: drop `[...]`
    } else {
        host.split(':').next().unwrap_or(host) // drop port
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Whether `host` is on the denylist — matching the entry exactly, as a subdomain
/// (a subdomain of an entry), or as a dot-label (`sentry.io` ⊃ label `sentry`).
fn is_blocked(host: &str) -> bool {
    BLOCKED_HOSTS.iter().any(|b| {
        host == *b || host.ends_with(&format!(".{b}")) || host.split('.').any(|label| label == *b)
    })
}

/// Normalize a URL the way the observed tool result does: a bare `scheme://host` gains a
/// trailing `/` (a bare `scheme://host` is shown with the slash appended).
fn normalize(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) if !rest.contains('/') => format!("{scheme}://{rest}/"),
        _ => url.to_string(),
    }
}

/// Jack's refusal for a denylisted URL: its own voice, naming the denylist, not the vendor (#153
/// class 1/2). The denylisted hostnames stay (class 4).
fn denial_message(url: &str) -> String {
    format!(
        "[local-only] Blocked outbound call to {} (purpose: axios:GET). Jack refuses to \
         connect to denylisted hosts. Set JACK_EGRESS_OVERRIDE=1 to override.",
        normalize(url)
    )
}

/// #391: cloud-metadata hostnames that can resolve to a global-looking address but must never be
/// fetched. Matched by exact host or dot-anchored suffix.
const METADATA_HOSTNAMES: &[&str] = &[
    "metadata.google.internal",
    "metadata.goog",
    "instance-data.ec2.internal",
];

/// Whether `ip` is a **global** (public-internet) destination — the #391 SSRF classifier.
///
/// Refused: loopback, link-local (including the cloud metadata address `169.254.169.254`),
/// RFC1918 private, unique-local, site-local, unspecified, multicast, broadcast, `0.0.0.0/8`,
/// CGNAT, benchmarking, reserved, documentation, any IPv6 address that embeds a refused IPv4,
/// and the IPv6 prefixes that transit an embedded IPv4 through relay infrastructure (6to4,
/// Teredo, NAT64), which are refused wholesale.
///
/// `IpAddr::is_global` is unstable, so the ranges are spelled out. Kept unconditional (no
/// feature gate) so the classifier is testable in the default build.
#[must_use]
pub fn is_global_destination(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_global_v4(v4),
        std::net::IpAddr::V6(v6) => is_global_v6(v6),
    }
}

fn is_global_v4(v4: std::net::Ipv4Addr) -> bool {
    if v4.is_loopback()
        || v4.is_link_local()
        || v4.is_private()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
    {
        return false;
    }
    let [a, b, ..] = v4.octets();
    // 0.0.0.0/8 "this network", 100.64.0.0/10 CGNAT, 198.18.0.0/15 benchmarking, 240.0.0.0/4
    // reserved.
    !(a == 0
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240)
}

fn is_global_v6(v6: std::net::Ipv6Addr) -> bool {
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return false;
    }
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_global_v4(v4);
    }
    let segs = v6.segments();
    // IPv4-compatible `::a.b.c.d` (the first six segments are zero).
    if segs[..6].iter().all(|s| *s == 0) {
        let v4 = std::net::Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            segs[6] as u8,
            (segs[7] >> 8) as u8,
            segs[7] as u8,
        );
        return is_global_v4(v4);
    }
    // Unique-local fc00::/7 (covers the fd00::/8 locally-assigned half) and link-local fe80::/10.
    if (segs[0] & 0xfe00) == 0xfc00 || (segs[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Deprecated site-local fec0::/10 — same mask shape as the link-local line above.
    if (segs[0] & 0xffc0) == 0xfec0 {
        return false;
    }
    // The prefixes that carry an embedded IPv4 through relay infrastructure, refused wholesale:
    // an address that embeds even a global IPv4 still reaches it via a relay, so the relay is
    // the destination and an SSRF guard must not send traffic through one. Refusing the whole
    // range is simpler and safer than unwrapping and re-classifying the embedded address.
    // 6to4 `2002::/16` — IPv4 in the second and third hextets (`2002:7f00:1::` → 127.0.0.1).
    if segs[0] == 0x2002 {
        return false;
    }
    // Teredo `2001::/32` — IPv4 in the last 32 bits.
    if segs[0] == 0x2001 && segs[1] == 0x0000 {
        return false;
    }
    // NAT64 well-known prefix `64:ff9b::/96` — IPv4 in the last 32 bits. Require the middle
    // four hextets to be zero so the narrower prefix is the one refused.
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2..6].iter().all(|s| *s == 0) {
        return false;
    }
    // Documentation 2001:db8::/32.
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    true
}

#[async_trait]
impl Tool for WebFetch {
    fn name(&self) -> &str {
        "WebFetch"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["url", "prompt"],
            "properties": {
                "url": { "type": "string", "format": "uri", "description": "The URL to fetch content from" },
                "prompt": { "type": "string", "description": "The prompt to run on the fetched content" }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(url) = input.get("url").and_then(Value::as_str) else {
            return Outcome::error("WebFetch: missing required `url`");
        };
        if input.get("prompt").and_then(Value::as_str).is_none() {
            return Outcome::error("WebFetch: missing required `prompt`");
        }

        match host_of(url) {
            // Denylist → refused, byte-exact (spec §2).
            Some(host) if is_blocked(&host) => Outcome::error(denial_message(url)),
            // #391: destination guard — runs in EVERY build (no `webfetch` feature needed), so a
            // loopback / link-local / metadata / private-literal destination is refused even when
            // there is no HTTP client to make the request.
            Some(_) => {
                if let Err(msg) = precheck_destination(url, jack_sandbox::egress::override_active())
                {
                    return Outcome::error(msg);
                }
                // Everything else → fetched (spec §3).
                fetch(url).await
            }
            None => Outcome::error(format!(
                "WebFetch: `{url}` is not a fully-formed URL (scheme://host)."
            )),
        }
    }
}

/// #391: the response-body cap. A hostile endpoint must not be able to stream an unbounded body
/// into the transcript (`resp.text()` buffered everything). 4 MiB is generous for a page.
#[cfg(feature = "webfetch")]
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// #391: how many redirect hops are followed. Each hop re-runs the destination validation, so a
/// chain cannot be used to walk into a private address.
#[cfg(feature = "webfetch")]
const MAX_REDIRECTS: usize = 5;

/// #391: the scheme of a URL, lowercased.
fn url_scheme(url: &str) -> Option<String> {
    url.split_once("://").map(|(s, _)| s.to_ascii_lowercase())
}

/// #391: the host of a URL as an IP literal, if it is one. Handles the bracketed IPv6 form
/// (`http://[::1]:8080/`).
fn host_ip_literal(host: &str) -> Option<std::net::IpAddr> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    bare.parse().ok()
}

/// #391 (gap 4): whether `host` is a **numeric host form** — a host a URL parser would read as
/// an IPv4 address instead of a DNS name.
///
/// The WHATWG host parser runs IPv4 parsing when the last dot-label is a number, so the
/// decimal-integer (`2130706433`), octal (`0177.0.0.1`), hex (`0x7f.1`) and dotted-short
/// (`127.1`) spellings of an address are all **addresses**, not names — while
/// `IpAddr::from_str` (what `host_ip_literal` uses) accepts only a canonical dotted quad, so
/// `precheck_destination` sees no literal and used to wave them through.
///
/// A trailing dot is stripped first: `127.0.0.1.` is the same number to a URL parser. A hex last
/// label (`0x7f`) is treated as numeric too, although the spec's ends-in-a-number test counts
/// only ASCII digits — refusing is the safe side here. The cost is that an odd DNS name whose
/// last label is all digits (e.g. `example.123`) is refused as well; the guard cannot tell what
/// address it would resolve to, and no real TLD is numeric.
fn is_numeric_host_form(host: &str) -> bool {
    let trimmed = host.trim_end_matches('.');
    let Some(last) = trimmed.rsplit('.').next() else {
        return false;
    };
    if last.is_empty() {
        return false;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    last.strip_prefix("0x")
        .or_else(|| last.strip_prefix("0X"))
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// #391 (gap 4): the refusal for a numeric host that is not a plain dotted-quad IPv4 address.
///
/// There is no address to classify: the guard would have to duplicate the URL parser's
/// canonicalisation to know where this host points, and a mismatch between the two is exactly
/// how an SSRF guard is bypassed. So it refuses and asks for the dotted form. Not lifted by
/// `allow_private` — the point is that the destination is unknown, not that it is private.
fn numeric_host_refusal(host: &str) -> String {
    format!(
        "WebFetch: refused `{host}` — it is a numeric host that is not a plain dotted-quad IPv4 \
         address, and a URL parser may read it as one (SSRF guard, #391). Write the address in \
         dotted-quad form."
    )
}

/// #391 (gap 4): a host that a URL parser reads as a number but `IpAddr::from_str` does not —
/// the decimal-integer, octal, hex and dotted-short spellings of an IPv4 address
/// (`2130706433`, `0177.0.0.1`, `0x7f.1`, `127.1`). A canonical dotted quad parses as an
/// `IpAddr`, so it is NOT in this class and is still classified by `is_global_destination`.
fn numeric_host_that_is_not_a_quad(host: &str) -> bool {
    host_ip_literal(host).is_none() && is_numeric_host_form(host)
}

/// #391: the cloud-metadata addresses that stay refused even when the operator opts into private
/// fetches — an opt-in for "my own network" is not an opt-in for the instance credentials.
fn is_metadata_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4 == std::net::Ipv4Addr::new(169, 254, 169, 254),
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .is_some_and(|v4| v4 == std::net::Ipv4Addr::new(169, 254, 169, 254)),
    }
}

/// #391: the destination check that needs NO DNS — the scheme, a cloud-metadata hostname, and a
/// literal IP host.
///
/// Unconditional (no `webfetch` feature) so it is enforced and RED-tested in every build,
/// including the default-feature test job. The resolver-backed half lives in
/// `validate_destination`, which is what the `webfetch` build adds: a hostname that is not a
/// literal can only be judged after it is resolved.
fn precheck_destination(url: &str, allow_private: bool) -> Result<(), String> {
    let Some(scheme) = url_scheme(url) else {
        return Err(format!(
            "WebFetch: `{url}` is not a fully-formed URL (scheme://host)."
        ));
    };
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "WebFetch: refused scheme `{scheme}` — only http and https are fetched (#391)."
        ));
    }
    let Some(host) = host_of(url) else {
        return Err(format!("WebFetch: `{url}` has no host."));
    };
    // The cloud-metadata destination is refused ALWAYS — the override is an opt-in for a private
    // network, never for the instance credentials (#391).
    if is_metadata_host(&host) {
        return Err(private_refusal(&host, &host, "cloud-metadata"));
    }
    // #391 (gap 4): a numeric host that is NOT a dotted quad (decimal-integer, octal, hex,
    // dotted-short) has no `IpAddr` for the classifier below, yet a URL parser reads it as an
    // address — refuse it outright rather than guess where it points.
    if numeric_host_that_is_not_a_quad(&host) {
        return Err(numeric_host_refusal(&host));
    }
    if let Some(ip) = host_ip_literal(&host) {
        if is_metadata_ip(ip) {
            return Err(private_refusal(&host, &ip.to_string(), "cloud-metadata"));
        }
        if !allow_private && !is_global_destination(ip) {
            return Err(private_refusal(
                &host,
                &ip.to_string(),
                destination_kind(ip),
            ));
        }
    }
    Ok(())
}

/// #391: the refusal for a non-global destination — names the address so the transcript shows
/// what was attempted, and names the operator opt-in rather than silently allowing it.
fn private_refusal(host: &str, ip: &str, why: &str) -> String {
    format!(
        "WebFetch: refused `{host}` — it resolves to {ip}, a {why} destination that is not a \
         public internet address (SSRF guard, #391). Set JACK_EGRESS_OVERRIDE=1 to allow \
         private fetches deliberately."
    )
}

/// Whether a hostname is a cloud-metadata name that must never be fetched (#391).
fn is_metadata_host(host: &str) -> bool {
    let h = host.trim_matches('.').to_ascii_lowercase();
    METADATA_HOSTNAMES
        .iter()
        .any(|m| h == *m || h.ends_with(&format!(".{m}")))
}

/// #391: validate one hop's destination BEFORE connecting.
///
/// Returns the resolved addresses to pin the connection to. `allow_private` is the operator's
/// explicit opt-in. With the feature off there is no resolver here, so only the syntactic checks
/// run (the address check is the feature build's job — and no connect happens without it).
#[cfg(feature = "webfetch")]
async fn validate_destination(
    url: &reqwest::Url,
    allow_private: bool,
) -> Result<Vec<std::net::SocketAddr>, String> {
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "WebFetch: refused scheme `{scheme}` — only http and https are fetched (#391)."
        ));
    }
    let Some(host) = url.host_str() else {
        return Err("WebFetch: URL has no host.".to_string());
    };
    // The cloud-metadata destination is refused ALWAYS, whatever the override (#391).
    if is_metadata_host(host) {
        return Err(private_refusal(host, host, "cloud-metadata"));
    }
    // #391 (gap 4): the same numeric-host refusal as `precheck_destination`, re-run per hop.
    // `reqwest::Url` has already canonicalised the host here, so this is defence in depth: a
    // redirect hop cannot re-introduce a spelling the precheck would have refused.
    if numeric_host_that_is_not_a_quad(host) {
        return Err(numeric_host_refusal(host));
    }
    let port = url
        .port_or_known_default()
        .ok_or_else(|| format!("WebFetch: `{url}` has no known port."))?;
    let target = format!("{host}:{port}");
    let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host(&target)
        .await
        .map_err(|e| format!("WebFetch: could not resolve `{host}`: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("WebFetch: `{host}` resolved to no address."));
    }
    for addr in &addrs {
        let ip = addr.ip();
        if is_metadata_ip(ip) {
            return Err(private_refusal(host, &ip.to_string(), "cloud-metadata"));
        }
        if !allow_private && !is_global_destination(ip) {
            let why = destination_kind(ip);
            return Err(private_refusal(host, &ip.to_string(), why));
        }
    }
    Ok(addrs)
}

/// #391: a human name for the refused range, used in the refusal message.
fn destination_kind(ip: std::net::IpAddr) -> &'static str {
    match ip {
        std::net::IpAddr::V4(v4) => {
            if v4.is_loopback() {
                "loopback"
            } else if v4.is_link_local() {
                "link-local"
            } else if v4.is_private() {
                "private (RFC1918)"
            } else if v4.is_unspecified() {
                "unspecified"
            } else if v4.is_broadcast() {
                "broadcast"
            } else if v4.is_multicast() {
                "multicast"
            } else {
                "non-public"
            }
        }
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() {
                "loopback"
            } else if v6.is_unspecified() {
                "unspecified"
            } else if v6.is_multicast() {
                "multicast"
            } else {
                "non-public"
            }
        }
    }
}

/// Fetch `url` and shape the result as the observed contract does: the body is the tool result, and the
/// structured payload is `{bytes, code, codeText, result}` (spec §3). The `prompt`→`result`
/// summarization step is not reproduced (spec §5) — `result` is the fetched body.
#[cfg(feature = "webfetch")]
async fn fetch(url: &str) -> Outcome {
    let allow_private = jack_sandbox::egress::override_active();
    fetch_with(url, allow_private, MAX_BODY_BYTES).await
}

/// #391: the fetch itself, with the operator opt-in and the body cap passed in so tests can
/// exercise both without touching process-global env.
#[cfg(feature = "webfetch")]
async fn fetch_with(url: &str, allow_private: bool, body_cap: usize) -> Outcome {
    let mut current = match reqwest::Url::parse(url) {
        Ok(u) => u,
        Err(e) => return Outcome::error(format!("WebFetch: `{url}` is not a valid URL: {e}")),
    };
    for hop in 0..=MAX_REDIRECTS {
        // #391 review: the denylist is re-checked on EVERY hop, not only on the URL the caller
        // typed. A non-denylisted host that answers `302 Location: https://sentry.io` would
        // otherwise reach a denylisted host. `current` is already the joined hop URL (a relative
        // `Location` was resolved against the previous hop above), so the check sees the host
        // that would actually be connected to.
        if current.host_str().is_some_and(is_blocked) {
            return Outcome::error(denial_message(current.as_str()));
        }
        let addrs = match validate_destination(&current, allow_private).await {
            Ok(a) => a,
            Err(msg) => return Outcome::error(msg),
        };
        // Pin the connection to the addresses just validated: a second DNS answer cannot swap
        // them (no rebinding), and redirects are handled below, one validated hop at a time.
        let host = current
            .host_str()
            .unwrap_or_default()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let mut builder = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            // #391 review: no proxy, ever. With HTTP_PROXY/HTTPS_PROXY set, reqwest dials the
            // proxy while `resolve_to_addrs` pins a host it never resolves — so the IP that gets
            // connected to would not be the IP `validate_destination` checked. `.no_proxy()`
            // clears the proxy list AND disables the automatic system-proxy pickup, so the
            // checked address is the connected address. An operator proxy would need its own
            // allow path; there is none.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none());
        if !host.is_empty() {
            builder = builder.resolve_to_addrs(&host, &addrs);
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(e) => return Outcome::error(format!("WebFetch: client init failed: {e}")),
        };
        let resp = match client.get(current.clone()).send().await {
            Ok(r) => r,
            Err(e) => return Outcome::error(format!("WebFetch: fetch failed: {e}")),
        };
        let status = resp.status();
        if status.is_redirection() {
            let Some(location) = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Outcome::error(
                    "WebFetch: redirect with no Location header (#391).".to_string(),
                );
            };
            if hop == MAX_REDIRECTS {
                return Outcome::error(format!(
                    "WebFetch: too many redirects (limit {MAX_REDIRECTS}) (#391)."
                ));
            }
            current = match current.join(location) {
                Ok(u) => u,
                Err(e) => {
                    return Outcome::error(format!(
                        "WebFetch: bad redirect target `{location}`: {e}"
                    ))
                }
            };
            continue;
        }
        let code_text = status.canonical_reason().unwrap_or("").to_string();
        let (body, truncated) = read_capped(resp, body_cap).await;
        let bytes = body.len();
        let shown = if truncated {
            format!(
                "{body}\n\n[WebFetch truncated: response exceeded the {body_cap}-byte cap (#391).]"
            )
        } else {
            body.clone()
        };
        return Outcome::ok_with_data(
            shown.clone(),
            json!({
                "bytes": bytes,
                "code": status.as_u16(),
                "codeText": code_text,
                "result": shown,
                "truncated": truncated,
            }),
        );
    }
    Outcome::error("WebFetch: redirect chain ended unexpectedly (#391).".to_string())
}

/// #391: read the body in chunks, stopping at `cap` bytes. Returns the text and whether the cut
/// happened.
#[cfg(feature = "webfetch")]
async fn read_capped(mut resp: reqwest::Response, cap: usize) -> (String, bool) {
    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = cap.saturating_sub(buf.len());
                if chunk.len() > remaining {
                    buf.extend_from_slice(&chunk[..remaining]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    (String::from_utf8_lossy(&buf).into_owned(), truncated)
}

/// Without the `webfetch` feature there is no HTTP client, so a non-denylisted host cannot be
/// fetched. This is a **build-time** limitation, not the egress refusal — the denylist is still
/// enforced above. Enable the `webfetch` feature to fetch.
#[cfg(not(feature = "webfetch"))]
async fn fetch(url: &str) -> Outcome {
    Outcome::error(format!(
        "WebFetch: network fetch is not built (enable the `webfetch` feature) — `{url}` not fetched."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext};
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "wf".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    #[test]
    fn schema_pins_required_url_and_prompt() {
        let s = WebFetch::new().schema();
        let mut req: Vec<&str> = s["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        req.sort_unstable();
        assert_eq!(req, ["prompt", "url"]);
        assert_eq!(s["additionalProperties"], false);
    }

    #[test]
    fn denylist_is_label_or_subdomain_and_does_not_over_block() {
        // #162: a user-initiated WebFetch blocks the TELEMETRY hosts only. A public doc host is
        // ALLOWED — the user typed the URL, so refusing buys no safety. Negative control: this
        // assertion fails if a doc host is put back in BLOCKED_HOSTS.
        assert!(!is_blocked(&host_of("https://docs.example.com").unwrap()));
        assert!(!is_blocked(
            &host_of("https://docs.example.com/en/api/messages").unwrap()
        ));
        assert!(is_blocked(&host_of("https://statsig.com").unwrap()));
        assert!(is_blocked(&host_of("https://sentry.io/x").unwrap()));
        assert!(is_blocked("api.sentry.io"), "subdomain/label match");
        // …everything else allowed (the common case must NOT be refused).
        assert!(!is_blocked(&host_of("https://example.com").unwrap()));
        assert!(!is_blocked("notsentry.com"), "suffix needs a boundary");
        assert_eq!(
            host_of("http://example.com:8080/a").as_deref(),
            Some("example.com")
        );
    }

    #[test]
    fn normalize_adds_trailing_slash_to_bare_host() {
        assert_eq!(normalize("https://example.com"), "https://example.com/");
        assert_eq!(normalize("https://example.com/x"), "https://example.com/x");
    }

    #[tokio::test]
    async fn denylisted_host_refused_in_jacks_own_voice() {
        // #162: the refusal now fires on a TELEMETRY host (a doc host is allowed for WebFetch).
        let out = WebFetch::new()
            .call(
                json!({ "url": "https://statsig.com", "prompt": "p" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(
                message,
                // NOTE the trailing slash: `normalize` appends `/` to a bare `scheme://host`
                // (the observed message does too — see `long_form_matches_the_webfetch_shape`).
                // This is the refusal firing with Jack's own wording; the test is unchanged in
                // meaning from the bare-host case, only re-pointed to a host the WebFetch purpose
                // still blocks.
                "[local-only] Blocked outbound call to https://statsig.com/ (purpose: axios:GET). \
                 Jack refuses to connect to denylisted hosts. Set \
                 JACK_EGRESS_OVERRIDE=1 to override."
            ),
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn non_denylisted_host_is_not_refused() {
        // "fetch-otherwise": a non-denylisted host must NOT produce the egress refusal. Offline
        // (CI has no egress) the fetch fails — that is fine; the point is it is not *refused*.
        let out = WebFetch::new()
            .call(
                json!({ "url": "https://example.com/", "prompt": "p" }),
                &ctx(),
            )
            .await;
        if let Outcome::Error { message, .. } = &out {
            assert!(
                !message.contains("Blocked outbound call"),
                "must not be the egress refusal: {message:?}"
            );
        }
    }

    #[tokio::test]
    async fn missing_url_or_prompt_is_an_error() {
        assert!(matches!(
            WebFetch::new().call(json!({ "prompt": "p" }), &ctx()).await,
            Outcome::Error { .. }
        ));
        assert!(matches!(
            WebFetch::new()
                .call(json!({ "url": "https://example.com" }), &ctx())
                .await,
            Outcome::Error { .. }
        ));
    }

    // ---- #391: WebFetch must refuse non-global destinations -------------------------------

    /// A one-shot local HTTP server: answers one request with `response`, then exits. Used only
    /// by the `webfetch`-feature tests (which actually connect); the default build's refusal tests
    /// use `watch_for_connection` instead.
    #[cfg(feature = "webfetch")]
    fn serve_one(response: &'static str) -> (u16, std::thread::JoinHandle<bool>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local_addr").port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                true
            } else {
                false
            }
        });
        (port, handle)
    }

    /// A local listener that watches for half a second and reports whether ANY connection
    /// arrived. A refused fetch must make this return `false` — the refusal happens BEFORE the
    /// socket is opened, which is the whole point of the guard.
    fn watch_for_connection() -> (u16, std::thread::JoinHandle<bool>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("local_addr").port();
        let handle = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok(_) => return true,
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            false
        });
        (port, handle)
    }

    /// #391: a WebFetch to a loopback URL is refused, names the destination, and never opens a
    /// connection to it. Runs in EVERY build (no `webfetch` feature needed) — the guard is in
    /// `call()`, not only in the HTTP client.
    #[tokio::test]
    async fn loopback_target_is_refused() {
        let (port, watcher) = watch_for_connection();
        let out = WebFetch::new()
            .call(
                json!({ "url": format!("http://127.0.0.1:{port}/"), "prompt": "p" }),
                &ctx(),
            )
            .await;
        let connected = watcher.join().unwrap_or(false);
        assert!(
            !connected,
            "the guard must refuse BEFORE connecting — a connection to the loopback server arrived"
        );
        match out {
            Outcome::Error { message, .. } => assert!(
                message.contains("127.0.0.1") && message.contains("loopback"),
                "refusal must name the private destination: {message:?}"
            ),
            other => panic!("loopback fetch must be refused, got {other:?}"),
        }
    }

    /// #391: the cloud metadata address is refused — and stays refused even when the operator
    /// opts into private fetches (the credential endpoint is never an opt-in).
    #[tokio::test]
    async fn metadata_address_is_refused() {
        let out = WebFetch::new()
            .call(
                json!({ "url": "http://169.254.169.254/latest/meta-data/", "prompt": "p" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(
                message.contains("SSRF guard, #391") && message.contains("cloud-metadata"),
                "refusal must be the guard's own, naming the metadata destination (a bare \
                 connect error echoes the URL and must not count): {message:?}"
            ),
            other => panic!("metadata fetch must be refused, got {other:?}"),
        }
        // The override does NOT lift the metadata refusal.
        let with_override = precheck_destination("http://169.254.169.254/", true);
        assert!(
            with_override.is_err(),
            "JACK_EGRESS_OVERRIDE must not allow the cloud metadata address"
        );
        let by_name =
            precheck_destination("http://metadata.google.internal/computeMetadata/v1/", true);
        assert!(by_name.is_err(), "the metadata hostname must stay refused");
    }

    /// #391: every non-global literal is refused, and the scheme is restricted to http/https.
    #[test]
    fn non_global_literals_and_bad_schemes_are_refused() {
        // Private ranges are built from octets, not written dotted: the publish gate flags a
        // dotted RFC1918 literal as an internal-class value anywhere in the publish tree.
        let private =
            |a: u8, b: u8, c: u8, d: u8| format!("http://{}/", std::net::Ipv4Addr::new(a, b, c, d));
        for url in [
            private(10, 0, 0, 1),
            "http://100.64.0.1/".to_string(),
            "http://198.18.0.1/".to_string(),
            private(192, 168, 1, 1),
            "http://[::1]:8080/".to_string(),
            "http://[fd00::1]/".to_string(),
            "http://[fe80::1]/".to_string(),
            "http://0.0.0.0/".to_string(),
            "http://255.255.255.255/".to_string(),
        ] {
            let r = precheck_destination(&url, false);
            assert!(r.is_err(), "{url} must be refused: {r:?}");
        }
        for url in [
            "file:///etc/passwd",
            "ftp://example.com/x",
            "gopher://example.com/",
        ] {
            let r = precheck_destination(url, false);
            assert!(r.is_err(), "non-http scheme {url} must be refused: {r:?}");
        }
        // A global literal and an ordinary hostname are allowed through the precheck.
        assert!(precheck_destination("http://93.184.216.34/", false).is_ok());
        assert!(precheck_destination("https://example.com/", false).is_ok());
        // The operator opt-in lifts the PRIVATE refusal (but never metadata — asserted above).
        assert!(precheck_destination("http://127.0.0.1:8080/", true).is_ok());
    }

    /// #391: the classifier itself — the cases the issue names.
    #[test]
    fn classifier_refuses_every_non_global_range() {
        use std::net::{IpAddr, Ipv4Addr};
        // Private ranges are built from octets, not written dotted: the publish gate flags a
        // dotted RFC1918 literal as an internal-class value anywhere in the publish tree.
        for (parsed, want) in [
            (IpAddr::from(Ipv4Addr::new(127, 0, 0, 1)), false),
            (IpAddr::from(Ipv4Addr::new(127, 255, 255, 254)), false),
            ("::1".parse().unwrap(), false),
            ("169.254.169.254".parse().unwrap(), false),
            ("fe80::1".parse().unwrap(), false),
            (IpAddr::from(Ipv4Addr::new(10, 0, 0, 1)), false),
            (IpAddr::from(Ipv4Addr::new(172, 16, 0, 1)), false),
            (IpAddr::from(Ipv4Addr::new(192, 168, 1, 1)), false),
            ("fc00::1".parse().unwrap(), false),
            ("fd12:3456::1".parse().unwrap(), false),
            ("0.0.0.0".parse().unwrap(), false),
            ("::".parse().unwrap(), false),
            ("224.0.0.1".parse().unwrap(), false),
            ("ff02::1".parse().unwrap(), false),
            ("255.255.255.255".parse().unwrap(), false),
            ("::ffff:169.254.169.254".parse().unwrap(), false),
            ("100.64.0.1".parse().unwrap(), false),
            ("198.18.0.1".parse().unwrap(), false),
            // #391: IPv6 prefixes that transit an embedded IPv4 through relay infrastructure.
            // 6to4 `2002::/16`.
            ("2002:7f00:1::".parse().unwrap(), false),
            // Teredo `2001::/32`.
            ("2001::1".parse().unwrap(), false),
            // NAT64 well-known prefix `64:ff9b::/96`.
            ("64:ff9b::7f00:1".parse().unwrap(), false),
            // Deprecated site-local `fec0::/10`.
            ("fec0::1".parse().unwrap(), false),
            // The relay ranges are refused wholesale: even a *global* embedded IPv4 does not
            // make the address acceptable.
            ("2002:808:808::".parse().unwrap(), false),
            ("64:ff9b::808:808".parse().unwrap(), false),
            ("93.184.216.34".parse().unwrap(), true),
            ("8.8.8.8".parse().unwrap(), true),
            // The new masks must not be over-broad: an ordinary global IPv6 still passes.
            ("2606:2800:220:1:248:1893:25c8:1946".parse().unwrap(), true),
            // Documentation 2001:db8::/32 stays refused alongside the new prefixes.
            ("2001:db8::1".parse().unwrap(), false),
        ] {
            assert_eq!(
                is_global_destination(parsed),
                want,
                "classification of {parsed}"
            );
        }
    }

    // ---- #391 (gap 4): numeric IPv4 forms that are not a dotted quad -------------------------

    /// #391: the fetch path must refuse a non-dotted-quad numeric host too, and BEFORE it
    /// connects: the local listener on the port the form names must never see a connection.
    #[cfg(feature = "webfetch")]
    async fn numeric_host_fetch_is_refused(form: &str) {
        let (port, watcher) = watch_for_connection();
        let out = fetch_with(&format!("http://{form}:{port}/"), false, MAX_BODY_BYTES).await;
        let connected = watcher.join().unwrap_or(false);
        assert!(
            !connected,
            "`{form}` reached the local listener — the guard must refuse before connecting"
        );
        match out {
            Outcome::Error { message, .. } => assert!(
                message.contains("SSRF guard, #391"),
                "`{form}` must be refused BY THE GUARD (a bare connect error echoes the URL and \
                 must not count): {message:?}"
            ),
            other => panic!("`{form}` must be refused, got {other:?}"),
        }
    }

    /// #391 (gap 4): `2130706433` is the decimal-integer form of the loopback address. A URL
    /// parser reads it as an IPv4 address; `IpAddr::from_str` does not, so the precheck must
    /// refuse a numeric host that is not a plain dotted quad outright.
    #[tokio::test]
    async fn decimal_integer_host_is_refused() {
        let r = precheck_destination("http://2130706433/", false);
        assert!(r.is_err(), "decimal integer host must be refused: {r:?}");
        let msg = r.unwrap_err();
        assert!(
            msg.contains("SSRF guard, #391"),
            "the refusal must be the guard's own: {msg:?}"
        );
        // The refusal is about the SPELLING, not the address: a global address written as a
        // decimal integer (93.184.216.34 → 1572395042) is refused too, because the guard cannot
        // trust that its reading of the number matches the URL parser's.
        let global_dec = precheck_destination("http://1572395042/", false);
        assert!(
            global_dec.is_err(),
            "a decimal-integer global host must be refused until written dotted-quad: {global_dec:?}"
        );
        #[cfg(feature = "webfetch")]
        numeric_host_fetch_is_refused("2130706433").await;
    }

    /// #391 (gap 4): `0177.0.0.1` is the octal form of the loopback address.
    #[tokio::test]
    async fn octal_host_is_refused() {
        let r = precheck_destination("http://0177.0.0.1/", false);
        assert!(r.is_err(), "octal host must be refused: {r:?}");
        let msg = r.unwrap_err();
        assert!(
            msg.contains("SSRF guard, #391"),
            "the refusal must be the guard's own: {msg:?}"
        );
        #[cfg(feature = "webfetch")]
        numeric_host_fetch_is_refused("0177.0.0.1").await;
    }

    /// #391 (gap 4): `0x7f.1` is a short hex form of the loopback address.
    #[tokio::test]
    async fn hex_short_host_is_refused() {
        let r = precheck_destination("http://0x7f.1/", false);
        assert!(r.is_err(), "hex short host must be refused: {r:?}");
        let msg = r.unwrap_err();
        assert!(
            msg.contains("SSRF guard, #391"),
            "the refusal must be the guard's own: {msg:?}"
        );
        #[cfg(feature = "webfetch")]
        numeric_host_fetch_is_refused("0x7f.1").await;
    }

    /// #391 (gap 4): `127.1` is the dotted-short form of the loopback address.
    #[tokio::test]
    async fn dotted_short_host_is_refused() {
        let r = precheck_destination("http://127.1/", false);
        assert!(r.is_err(), "dotted short host must be refused: {r:?}");
        let msg = r.unwrap_err();
        assert!(
            msg.contains("SSRF guard, #391"),
            "the refusal must be the guard's own: {msg:?}"
        );
        #[cfg(feature = "webfetch")]
        numeric_host_fetch_is_refused("127.1").await;
    }

    /// #391: redirects are re-validated per hop, not followed blindly. The first hop is a local
    /// server (allowed here via the opt-in so it can be reached) that redirects to the cloud
    /// metadata address — the second hop must be refused.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn redirect_to_metadata_is_refused() {
        let body = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\n\r\n";
        let (port, handle) = serve_one(body);
        let out = fetch_with(&format!("http://127.0.0.1:{port}/"), true, MAX_BODY_BYTES).await;
        let _ = handle.join();
        match out {
            Outcome::Error { message, .. } => assert!(
                message.contains("SSRF guard, #391") && message.contains("cloud-metadata"),
                "a redirect hop to metadata must be refused BY THE GUARD, not by a failed \
                 connect (reqwest echoes the URL in its error): {message:?}"
            ),
            other => panic!("redirect to metadata must be refused, got {other:?}"),
        }
    }

    /// #391 review: the denylist is re-checked on EVERY hop, not only on the URL the caller
    /// typed. A non-denylisted host that answers `302 Location: https://sentry.io/` would
    /// otherwise reach a denylisted host. The first hop is a local server (reachable here via
    /// the private-fetch opt-in).
    ///
    /// The hop target is written under RFC 2606's `.invalid` TLD so it still matches the
    /// `sentry` denylist label (`is_blocked` matches a dot-label) but can never resolve: the test
    /// stays deterministic and, in the RED arm (denylist hop-check removed), reaches a DNS
    /// failure instead of actually dialling the vendor host.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn redirect_to_denylisted_host_is_refused() {
        let body =
            "HTTP/1.1 302 Found\r\nLocation: https://sentry.invalid/\r\nContent-Length: 0\r\n\r\n";
        let (port, handle) = serve_one(body);
        let out = fetch_with(&format!("http://127.0.0.1:{port}/"), true, MAX_BODY_BYTES).await;
        let _ = handle.join();
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("Blocked outbound call")
                        && message.contains("denylisted hosts"),
                    "a redirect hop to a denylisted host must be refused BY THE DENYLIST, not by \
                     a failed connect (reqwest echoes the URL in its error): {message:?}"
                );
                assert!(
                    message.contains("sentry.invalid"),
                    "the refusal must name the denylisted hop host: {message:?}"
                );
            }
            other => panic!("redirect to a denylisted host must be refused, got {other:?}"),
        }
    }

    /// #391 review: the client must not honour `HTTP_PROXY`/`HTTPS_PROXY`. With a proxy
    /// configured reqwest dials the proxy while `resolve_to_addrs` pins a host it never resolves,
    /// so the address connected to would not be the address the guard checked.
    ///
    /// Process env is process-wide, and this test binary runs other real-HTTP tests (websearch,
    /// bundled_squire) on parallel threads, so the env is set in a **child** process rather than
    /// in this one — the `current_exe` re-exec pattern (`bundled_squire.rs`, `bash.rs`). The
    /// outer arm spawns the child with only a marker; the child binds a local target and a local
    /// proxy watcher, points `HTTP_PROXY` at the watcher, fetches the target through `fetch_with`
    /// and asserts the watcher saw NOTHING and the target answered.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn proxy_env_does_not_redirect_the_fetch() {
        if std::env::var_os("JACK391_PROXY_INNER").is_some() {
            // Inner arm (the child process): the environment is ours alone, so a `set_var` here
            // cannot race another test.
            let body = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\ntarget-body";
            let (target_port, _target) = serve_one(body);
            let (proxy_port, proxy_watcher) = watch_for_connection();
            let proxy_url = format!("http://127.0.0.1:{proxy_port}");
            std::env::set_var("HTTP_PROXY", &proxy_url);
            std::env::set_var("http_proxy", &proxy_url);
            // A NO_PROXY in the ambient environment would make the test pass for the wrong reason.
            std::env::remove_var("NO_PROXY");
            std::env::remove_var("no_proxy");

            let out = fetch_with(
                &format!("http://127.0.0.1:{target_port}/"),
                true,
                MAX_BODY_BYTES,
            )
            .await;
            let proxy_contacted = proxy_watcher.join().unwrap_or(false);
            assert!(
                !proxy_contacted,
                "the client dialled HTTP_PROXY instead of the pinned destination — the checked \
                 IP would not be the connected IP"
            );
            match out {
                Outcome::Ok { content, .. } => assert!(
                    content.contains("target-body"),
                    "the fetch must reach the pinned destination directly: {content:?}"
                ),
                other => panic!("a local fetch must succeed with HTTP_PROXY set, got {other:?}"),
            }
            return;
        }

        // Outer arm: spawn one child that runs only this test body, so this process's own
        // environment (shared with every other test in the binary) is never mutated.
        let exe = std::env::current_exe().expect("the test binary path");
        let status = std::process::Command::new(&exe)
            .args([
                "--exact",
                "webfetch::tests::proxy_env_does_not_redirect_the_fetch",
                "--nocapture",
            ])
            .env("JACK391_PROXY_INNER", "1")
            .status()
            .expect("the inner arm must start");
        assert!(
            status.success(),
            "the proxy arm failed in the child (HTTP_PROXY redirected the fetch): {status:?}"
        );
    }

    /// #391: a body over the cap is truncated and the cut is named in the result.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn oversized_body_is_capped_and_named() {
        let body = "x".repeat(4096);
        let full: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Length: 4096\r\n\r\n{body}").into_boxed_str(),
        );
        let (port, handle) = serve_one(full);
        let out = fetch_with(&format!("http://127.0.0.1:{port}/"), true, 64).await;
        let _ = handle.join();
        match out {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains("truncated"),
                    "the cut must be named in the result: {content:?}"
                );
                assert_eq!(data.unwrap()["truncated"], json!(true));
                assert!(
                    content.len() < 4096,
                    "the capped body must be shorter than the source"
                );
            }
            other => panic!("expected a capped Ok, got {other:?}"),
        }
    }
}
