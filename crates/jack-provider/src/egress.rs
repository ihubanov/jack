//! Egress-guard wiring for the **provider HTTP path** (issue #102).
//!
//! The client-level guard itself is `jack_sandbox::egress` (#95): a pure denylist decision plus
//! the byte-exact message builders. This module is the *call-site wiring* for the model client —
//! the observed "'below any tool' HTTP-client guard" as it fires on the **inference** call and
//! the **startup preconnect**.
//!
//! Observed (`docs/spec/sandbox/egress-guard.md` §1/§3; `conformance/fixtures/egress/`): with the
//! provider base URL pointed at a denylisted host, the reference emits
//!
//! 1. the startup preconnect short form `[local-only] Blocked egress <url> (apiPreconnect:HEAD)`,
//!    then
//! 2. the inference long form `[local-only] Blocked outbound call to <url>
//!    (purpose: inference:anthropic-sdk-client). This fork refuses to connect to Anthropic/Claude
//!    hosts. Set CLAUDE_LOCAL_ALLOW_ANTHROPIC=1 to override.`
//!
//! An allowed host is **not** refused (fetch-otherwise; `provider-allowed.log`). The guard opens
//! no socket, so the refusal happens before the request is encoded or sent.
//!
//! **Held — not reproduced** (spec §4): the override's actual effect. Jack calls the pure
//! [`jack_sandbox::egress::check`] decision, which refuses the denylist regardless of
//! `CLAUDE_LOCAL_ALLOW_ANTHROPIC`; the override was never observed to *lift* a refusal, so it is
//! not inferred here.

use crate::ProviderError;
use jack_sandbox::egress;

/// Refuse `base_url` when the egress denylist names it, tagged for the **model/inference** call
/// site (`inference:anthropic-sdk-client`).
///
/// This is the guard for [`AnthropicWire::stream`](crate::AnthropicWire::stream): it decides
/// against the base URL — the host the reference's refusal names — before any request is encoded
/// or sent.
///
/// # Errors
///
/// [`ProviderError::Egress`] carrying the **byte-exact** long-form refusal (spec §3).
pub fn check_inference(base_url: &str) -> Result<(), ProviderError> {
    if egress::check(base_url) == egress::Egress::Blocked {
        return Err(ProviderError::Egress(egress::refusal_long(
            base_url,
            egress::PURPOSE_INFERENCE,
        )));
    }
    Ok(())
}

/// The **startup preconnect** notice for `base_url`: the short-form refusal (spec §3) when the
/// denylist names it, or `None` when the host is allowed.
///
/// The reference performs a preconnect against the base URL at startup; Jack's guard decides
/// before opening a socket, so this returns the observed line without connecting.
#[must_use]
pub fn preconnect_notice(base_url: &str) -> Option<String> {
    (egress::check(base_url) == egress::Egress::Blocked)
        .then(|| egress::refusal_preconnect(base_url, egress::TAG_API_PRECONNECT))
}
