//! #299 — the public half of the unattended update trust chain.
//!
//! The client downloads a prebuilt, signed tarball and must decide, entirely offline, whether to
//! run it. A checksum cannot answer that on its own: the digest is served by the same host as the
//! tarball, so whoever can replace one can replace the other. The signature is what binds the
//! build to the project's key, and this constant is the verifier — compiled into the binary, so it
//! cannot be swapped by the same attacker who serves the bytes.
//!
//! The secret key is an Actions secret (`secrets.JACK_UPDATE_SIGNING_KEY`, owned by the
//! supervisor); no lane ever holds it. This value is PUBLIC and safe to commit — it is the
//! minisign public-key line (`untrusted comment:` header plus the base64 key), byte-for-byte what
//! `minisign -G` writes to the `.pub` file.
//!
//! # The placeholder
//!
//! Until the supervisor fills this in, it is the [PLACEHOLDER] marker below, and every signature
//! check that runs meanwhile must fail rather than pass — an unfilled key that silently verifies
//! is worse than none. `has_real_key()` states which case a build is in so a failure says why.
//!
//! PLACEHOLDER: the release public key is filled in by the maintainer before signing is switched on.
//
// Nothing in PR A READS these yet — the verify/flip code that consumes them is PR B — so the whole
// module is allowed to be dead until then rather than each item carrying its own attribute.
#![allow(dead_code)]

/// Marker the supervisor replaces with the real minisign public key.
pub const PLACEHOLDER_KEY: &str = "PLACEHOLDER_JACK_UPDATE_PUBLIC_KEY";

// ---------------------------------------------------------------------------------------------
// PR B (client verify) consumes `public_key()`; PR A only has to establish the constant, so it is
// declared here rather than left for a later file the workflow cannot reference yet.
// ---------------------------------------------------------------------------------------------

/// The compiled-in minisign public key for the update manifest and its tarballs.
///
/// Replace the `PLACEHOLDER` value with the real key line when the signing secret is created; the
/// shape is two lines — the `untrusted comment:` header and the base64 key — exactly as minisign
/// writes them.
pub const PUBLIC_KEY: &str = PLACEHOLDER_KEY;

/// Whether this build carries a real key yet, so a verification failure can say "no key was
/// compiled in" instead of "the signature is wrong" — two very different operator actions.
#[must_use]
pub fn has_real_key() -> bool {
    PUBLIC_KEY != PLACEHOLDER_KEY
}
