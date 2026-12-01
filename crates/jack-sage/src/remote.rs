//! The **opt-in remote managed SAGE node** (#691, second blocker) — pinning a node that is not on
//! this machine.
//!
//! # Why this exists
//!
//! `sage_node::owns_url` admits a `JACK_SAGE_URL` only when a **live local sentinel** records that
//! exact loopback address, so a node on the Jetson is refused by design (#207). That refusal is
//! correct and stays: a URL alone must never be authority to read a brain. What was missing is a way
//! for the operator to say *which* remote node is theirs, once, and have every later attach prove it.
//!
//! # The identity primitive: the node's TLS key, pinned
//!
//! The brief suggested the node's **per-agent ed25519 keys**. Measured against the running node,
//! those sign **client → node** (`X-Agent-Id`/`X-Nonce`/`X-Timestamp`/`X-Signature`, see
//! `wire.rs`), so they authenticate Jack *to* the node and say nothing about which node answered.
//! SAGE exposes no route that signs a server-side challenge.
//!
//! What the node does expose is a **persistent TLS identity**: its TLS listener serves the same API
//! over TLS 1.3 with `<data root>/certs/node.crt`, a file that predates the running process and so
//! survives restarts. Pinning `sha256(SubjectPublicKeyInfo)` of the leaf and requiring every attach
//! to present it is the challenge-response the brief asks for, supplied by TLS itself: the server's
//! `CertificateVerify` is a signature over a **freshly generated** server random, so a recorded
//! handshake from an earlier session proves nothing against a new one.
//!
//! SPKI rather than the whole certificate, so a re-issue that keeps the key does not break the pin;
//! and not the chain, so CA rotation neither breaks nor forges it — the pin is the **key**, and a
//! rogue CA cannot mint it.
//!
//! # The pin is enforced on the DATA channel, not just at attach
//!
//! A pre-flight check that then hands a plaintext socket to an `https://` node would be theatre: the
//! proof would gate the door and the traffic would go round it. So the same pinned verifier is
//! installed as the **rustls** certificate verifier on every request (`http.rs` builds its client
//! config from [`tls_config_for`]), and a request to a host with no matching pin fails closed. The
//! pin is therefore checked on **every live handshake**, which is what makes the replay and
//! spoofed-node rows of the threat model true rather than claimed.
//!
//! # What the pin proves, and what it does not
//!
//! It proves **which** node answered. It does not prove the caller is **entitled**: entitlement
//! stays SAGE's own per-agent auth, untouched here. That limit is stated rather than papered over.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// The file name of the local remote-node pin record, under Jack's own config home.
///
/// Beside `settings.json` and `trusted-workspaces.json`, and for the same reason: it is Jack's own
/// state about this machine, so it lives in Jack's own config home — never a project directory,
/// because a repository must not be able to add a brain.
pub const REMOTE_RECORD_NAME: &str = "sage-remote.json";

/// How long an attach handshake to a pinned remote may take.
///
/// Short on purpose: the ownership check runs while a transport is being built, so a wedged or
/// absent remote must fail fast and loudly rather than stall a session.
pub const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The persisted pin for one remote node.
///
/// One record, one node: the opt-in names a single remote brain, so a multi-entry file would hold
/// state nothing selects between.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemotePin {
    /// The node's **origin** (`https://host:port`) — scheme, host and port, no path.
    ///
    /// Normalised at provisioning so a request URL and the record compare on the same tuple.
    pub url: String,
    /// `sha256(SubjectPublicKeyInfo)` of the node's leaf certificate, lowercase hex.
    pub pin_sha256: String,
    /// The pinned SPKI as DER, lowercase hex, so the pin can be re-derived without the node.
    pub spki_der_hex: String,
    /// When the pin was taken, in Unix seconds.
    pub added_at: u64,
}

impl RemotePin {
    /// Whether `url`'s origin is the one this pin was taken for.
    ///
    /// An attach to a **different** address is refused even with a valid pin: the pin names a node,
    /// and a different address is a different claim.
    #[must_use]
    pub fn matches_origin(&self, origin: &str) -> bool {
        normalise_origin(&self.url) == normalise_origin(origin)
    }
}

/// Why an attach to a named remote was accepted or refused.
///
/// An enum rather than a `bool` so every refusal has a name, is testable without a live node, and is
/// **reported** — the #207 rule that a configured brain is never silently swapped for a local one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteVerdict {
    /// The pinned node answered and proved possession of the pinned key.
    Pinned,
    /// No pin record: the operator has not opted in, so the URL is refused.
    NoPin,
    /// A pin exists, but for a different address.
    AddrMismatch {
        /// The origin the pin was actually taken for.
        pinned: String,
    },
    /// The node presented the PINNED key but could not complete a fresh handshake: a recorded
    /// flight replayed back. The pin proves *who*; only a fresh exchange proves *now*.
    Replayed {
        /// The handshake failure, for the refusal message.
        detail: String,
    },
    /// The node answered, but presented a key that is not the pinned one.
    WrongKey {
        /// The SPKI the node actually presented, lowercase hex.
        presented: String,
        /// The SPKI the record pins.
        pinned: String,
    },
    /// The node could not be reached, or the handshake failed.
    Unreachable {
        /// The transport failure, for the refusal message.
        detail: String,
    },
    /// The record itself could not be read or parsed.
    BadRecord {
        /// What failed, and why.
        detail: String,
    },
    /// The configured URL is not `https://`, so no handshake could prove anything.
    NotTls,
}

impl RemoteVerdict {
    /// Whether the attach may proceed.
    #[must_use]
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Pinned)
    }

    /// The operator-facing sentence for a refusal. `None` when admitted.
    ///
    /// Every arm **names the address and the mismatch** — the same shape as the local refusal in
    /// `sage.rs`, so a remote brain that was declined is never mistaken for an empty one.
    #[must_use]
    pub fn refusal(&self, url: &str) -> Option<String> {
        match self {
            Self::Pinned => None,
            Self::NoPin => Some(format!(
                "refusing remote SAGE node at {url}: no pinned node identity is recorded for it. \
                 Point JACK_SAGE_URL at Jack's own node, or pin this node's identity first with \
                 `jack sage remote add --url {} --yes`.",
                normalise_origin(url)
            )),
            Self::AddrMismatch { pinned } => Some(format!(
                "refusing remote SAGE node at {url}: the pinned identity is for {pinned}, not this \
                 address. A pin names one node; point JACK_SAGE_URL at {pinned}, or re-pin for this \
                 address with `jack sage remote add --url {} --yes`.",
                normalise_origin(url)
            )),
            Self::Replayed { detail } => Some(format!(
                "refusing remote SAGE node at {url}: it answered, but could not complete a fresh \
                 handshake ({detail}). That is the shape of a recorded handshake replayed back: \
                 the bytes are genuine, but they were bound to an exchange this connection did not \
                 run. The pin proves WHICH node; only a fresh exchange proves NOW, and both are \
                 required — so this is refused rather than read."
            )),
            Self::WrongKey { presented, pinned } => Some(format!(
                "refusing remote SAGE node at {url}: it presented key {presented}, but the pinned \
                 key is {pinned}. A node that cannot prove the pinned key is not Jack's node — this \
                 is refused loudly rather than read."
            )),
            Self::Unreachable { detail } => Some(format!(
                "refusing remote SAGE node at {url}: it could not prove its identity ({detail}). A \
                 node that cannot answer the pinned-identity check is refused, never read."
            )),
            Self::BadRecord { detail } => Some(format!(
                "refusing remote SAGE node at {url}: the local pin record is unusable ({detail}). \
                 Re-pin with `jack sage remote add --url {} --yes` after checking the node's \
                 fingerprint.",
                normalise_origin(url)
            )),
            Self::NotTls => Some(format!(
                "refusing remote SAGE node at {url}: a remote node must be https:// so its identity \
                 can be proven by a TLS handshake. A plaintext URL carries no proof, so it is \
                 refused rather than trusted."
            )),
        }
    }
}

/// Normalise a URL to its origin (`scheme://host:port`), lowercasing the scheme and host.
///
/// Pure, so the comparison the pin depends on is a test rather than a live handshake.
#[must_use]
pub fn normalise_origin(url: &str) -> String {
    let url = url.trim();
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => ("https".to_string(), url),
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (
            h.to_ascii_lowercase(),
            p.parse::<u16>().unwrap_or_else(|_| default_port(&scheme)),
        ),
        _ => (authority.to_ascii_lowercase(), default_port(&scheme)),
    };
    format!("{scheme}://{host}:{port}")
}

/// The port a scheme defaults to when the URL names none.
fn default_port(scheme: &str) -> u16 {
    if scheme.eq_ignore_ascii_case("http") {
        80
    } else {
        443
    }
}

/// The path of the pin record under `config_home`.
#[must_use]
pub fn record_path(config_home: &Path) -> PathBuf {
    config_home.join(REMOTE_RECORD_NAME)
}

/// Read the pin record: `Ok(None)` when the operator never opted in.
///
/// A **corrupt** record is an error, never an empty result: flattening it to "no pin" would turn a
/// damaged record into a silent refusal of a node the operator did pin.
pub fn read_pin(config_home: &Path) -> Result<Option<RemotePin>, String> {
    let path = record_path(config_home);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<RemotePin>(&text)
            .map(Some)
            .map_err(|e| format!("{}: invalid JSON: {e}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Write the pin record atomically beside its target.
///
/// The record is read on every attach, so a torn write would be a session that cannot attach; the
/// temp-then-rename publish is the same guarantee the trust record uses.
pub fn write_pin(config_home: &Path, pin: &RemotePin) -> Result<PathBuf, String> {
    let path = record_path(config_home);
    let body = serde_json::to_string_pretty(pin).map_err(|e| format!("encode pin record: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, format!("{body}\n"))
        .map_err(|e| format!("write {}: {e}", temp.display()))?;
    std::fs::rename(&temp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        format!("publish {}: {e}", path.display())
    })?;
    Ok(path)
}

/// Remove the pin record. `Ok(false)` when there was none.
pub fn clear_pin(config_home: &Path) -> Result<bool, String> {
    let path = record_path(config_home);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Extract the `SubjectPublicKeyInfo` from a DER-encoded X.509 certificate, re-encoded as its own
/// TLV.
///
/// A minimal DER walk rather than a full parser: the SPKI is the sixth child of `TBSCertificate`
/// after the optional `version` marker (serial, signature algorithm, issuer, validity, subject,
/// SPKI), and only the raw bytes are needed to hash. Re-encoding the header is what makes the hash
/// equal `openssl x509 -pubkey | openssl pkey -pubin -outform DER | sha256sum`.
///
/// # Errors
///
/// A detail string when the bytes are not a certificate this walk can follow. A pin is never
/// guessed from malformed input.
pub fn spki_der(cert_der: &[u8]) -> Result<Vec<u8>, String> {
    /// One DER TLV: `(tag, value_start, value_end)`.
    fn tlv(buf: &[u8], at: usize) -> Result<(u8, usize, usize), String> {
        let tag = *buf.get(at).ok_or("truncated DER: no tag")?;
        let mut i = at + 1;
        let first = *buf.get(i).ok_or("truncated DER: no length")?;
        i += 1;
        let len = if first & 0x80 == 0 {
            usize::from(first)
        } else {
            let n = usize::from(first & 0x7f);
            if n == 0 || n > 4 {
                return Err("unsupported DER length form".to_string());
            }
            let mut value = 0usize;
            for _ in 0..n {
                value = (value << 8) | usize::from(*buf.get(i).ok_or("truncated DER length")?);
                i += 1;
            }
            value
        };
        let end = i.checked_add(len).ok_or("DER length overflow")?;
        if end > buf.len() {
            return Err("truncated DER: value past end".to_string());
        }
        Ok((tag, i, end))
    }

    let (tag, start, _end) = tlv(cert_der, 0)?;
    if tag != 0x30 {
        return Err("not a DER SEQUENCE (certificate)".to_string());
    }
    let (inner_tag, tbs_start, tbs_end) = tlv(cert_der, start)?;
    if inner_tag != 0x30 {
        return Err("not a DER SEQUENCE (tbsCertificate)".to_string());
    }

    let mut children = Vec::new();
    let mut at = tbs_start;
    while at < tbs_end {
        let (tag, vs, ve) = tlv(cert_der, at)?;
        children.push((tag, vs, ve));
        at = ve;
    }
    // v3/v2 certificates lead with an explicit `[0]` version; v1 has none.
    let first = if children.first().map(|(t, _, _)| *t) == Some(0xa0) {
        1
    } else {
        0
    };
    let (tag, vs, ve) = children
        .get(first + 5)
        .copied()
        .ok_or_else(|| "certificate has no subjectPublicKeyInfo".to_string())?;
    if tag != 0x30 {
        return Err("subjectPublicKeyInfo is not a SEQUENCE".to_string());
    }

    let value = &cert_der[vs..ve];
    let len = value.len();
    let mut out = Vec::with_capacity(len + 4);
    out.push(tag);
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let skip = bytes.iter().take_while(|b| **b == 0).count();
        let nb = &bytes[skip..];
        out.push(0x80 | (nb.len() as u8));
        out.extend_from_slice(nb);
    }
    out.extend_from_slice(value);
    Ok(out)
}

/// `sha256(SubjectPublicKeyInfo)` as lowercase hex — the pin value.
///
/// # Errors
///
/// As [`spki_der`].
pub fn pin_of_cert(cert_der: &[u8]) -> Result<String, String> {
    let spki = spki_der(cert_der)?;
    Ok(hex_lower(
        ring::digest::digest(&ring::digest::SHA256, &spki).as_ref(),
    ))
}

/// Lowercase hex, so a pin compares as text without normalising at every call site.
#[must_use]
pub fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Decode lowercase/uppercase hex. `None` on an odd length or a non-hex digit.
#[must_use]
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi as u8) << 4 | lo as u8);
    }
    Some(out)
}

/// A verifier that enforces a pinned SPKI, or that learns the one it is shown.
///
/// One implementation for both directions: enforcement and provisioning differ only in the decision,
/// so they cannot drift apart in how they read a certificate.
#[derive(Debug)]
struct PinCheck {
    /// `Some(pin)` enforces; `None` accepts once so an operator can be *told* a fingerprint before
    /// trusting it. Nothing trusts a `None` verdict for a data call — `http.rs` only ever builds
    /// enforcing configs.
    pin: Option<String>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for PinCheck {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let Some(pin) = &self.pin else {
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        };
        // A certificate this walk cannot read cannot prove a pin, so it is a refusal, never a
        // "close enough".
        let presented = pin_of_cert(end_entity.as_ref()).map_err(|_| {
            rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            )
        })?;
        if &presented != pin {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// The `ring` provider, built once per call.
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A rustls client config that enforces `pin` (or accepts anything when `None`, for a probe).
fn client_config(pin: Option<String>) -> Result<rustls::ClientConfig, String> {
    let provider = provider();
    let check = Arc::new(PinCheck {
        pin,
        provider: Arc::clone(&provider),
    });
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("rustls protocol versions: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(check)
        .with_no_client_auth())
}

/// The client config the **data plane** must use for `origin`.
///
/// Fails closed: an `https://` origin with no pin for that address is an error, not a plaintext
/// fallback and not a trust-anything config. This is what makes the pin hold on every request
/// rather than only at attach time.
///
/// # Errors
///
/// A refusal sentence when no pin is recorded for `origin`, or the record is unusable.
pub fn tls_config_for(
    origin: &str,
    config_home: &Path,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let pin = match read_pin(config_home) {
        Ok(Some(pin)) => pin,
        Ok(None) => {
            return Err(RemoteVerdict::NoPin
                .refusal(origin)
                .unwrap_or_else(|| format!("no pinned identity for {origin}")))
        }
        Err(detail) => return Err(format!("the local pin record is unusable ({detail})")),
    };
    if !pin.matches_origin(origin) {
        return Err(RemoteVerdict::AddrMismatch {
            pinned: normalise_origin(&pin.url),
        }
        .refusal(origin)
        .unwrap_or_else(|| format!("no pinned identity for {origin}")));
    }
    Ok(Arc::new(client_config(Some(pin.pin_sha256))?))
}

/// Split an `https://host:port` origin into its dialable parts, refusing anything not `https`.
fn split_origin(origin: &str) -> Result<(String, u16), String> {
    let normalised = normalise_origin(origin);
    let (scheme, rest) = normalised
        .split_once("://")
        .ok_or_else(|| format!("no scheme in `{origin}`"))?;
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(format!(
            "a pinned remote must be https:// (the identity check IS a TLS handshake); `{origin}` \
             is {scheme}://"
        ));
    }
    let (host, port) = rest
        .rsplit_once(':')
        .ok_or_else(|| format!("no port in `{origin}`"))?;
    let port: u16 = port
        .parse()
        .map_err(|e| format!("bad port in `{origin}`: {e}"))?;
    Ok((host.to_string(), port))
}

/// Open a TLS connection to `origin` and drive the handshake to completion, so the peer has proven
/// possession of its key before this returns.
///
/// This is the **challenge-response**: TLS 1.3 completes only if the server signs the freshly
/// generated server random with the key matching its certificate, so a recorded handshake from an
/// earlier session proves nothing against this one.
fn tls_connect(
    origin: &str,
    pin: Option<String>,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>, String> {
    let (host, port) = split_origin(origin)?;
    let sock = std::net::TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    sock.set_read_timeout(Some(PROBE_TIMEOUT))
        .map_err(|e| format!("set read timeout: {e}"))?;
    sock.set_write_timeout(Some(PROBE_TIMEOUT))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let config = client_config(pin)?;
    let server_name = rustls::pki_types::ServerName::try_from(host.clone())
        .map_err(|e| format!("invalid server name `{host}`: {e}"))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| format!("build TLS client: {e}"))?;
    let mut stream = rustls::StreamOwned::new(conn, sock);
    // `complete_io` blocks until the handshake is finished, which is exactly the proof we need:
    // it returns only after `CertificateVerify` has been received and (in forcing mode) checked.
    stream
        .conn
        .complete_io(&mut stream.sock)
        .map_err(|e| format!("TLS handshake with {host}:{port}: {e}"))?;
    Ok(stream)
}

/// Run the attach check for `url` against the pin record in `config_home`.
///
/// This is the single decision point a remote attach goes through, so every outcome — admitted, no
/// pin, wrong address, wrong key, unreachable, not TLS — is a named verdict and a test.
#[must_use]
pub fn verify(url: &str, config_home: &Path) -> RemoteVerdict {
    let origin = normalise_origin(url);
    if !origin.starts_with("https://") {
        return RemoteVerdict::NotTls;
    }
    let pin = match read_pin(config_home) {
        Ok(Some(pin)) => pin,
        Ok(None) => return RemoteVerdict::NoPin,
        Err(detail) => return RemoteVerdict::BadRecord { detail },
    };
    if !pin.matches_origin(&origin) {
        return RemoteVerdict::AddrMismatch {
            pinned: normalise_origin(&pin.url),
        };
    }
    match tls_connect(&origin, Some(pin.pin_sha256.clone())) {
        // The enforcing handshake refused, and its failure carries no key. Re-open accepting-only
        // and ask WHICH key the peer presents, so the refusal names the mismatch instead of a rustls
        // token. Learning is not trusting: this connection is used for nothing but the message, and
        // no data call ever runs on an accepting config.
        Err(detail) => match learn_presented(&origin) {
            // A different key than the pinned one: that is a wrong node, named on both halves.
            Some(presented) if presented != pin.pin_sha256 => RemoteVerdict::WrongKey {
                presented,
                pinned: pin.pin_sha256,
            },
            // The RIGHT key, yet the enforcing handshake still failed. Identity is proven and
            // freshness is not, which is exactly what a replayed flight looks like.
            Some(_) => RemoteVerdict::Replayed { detail },
            // No certificate could be read at all. Two very different situations land here, so ask
            // whether ANYTHING answered: a peer that accepts a connection but cannot complete a
            // fresh handshake is the replay signature (the recorded bytes are genuine but were
            // bound to a different exchange), and saying "unreachable" would send the operator
            // looking at the network instead of the identity.
            None if peer_answers(&origin) => RemoteVerdict::Replayed { detail },
            None => RemoteVerdict::Unreachable { detail },
        },
        Ok(stream) => {
            let presented = stream
                .conn
                .peer_certificates()
                .and_then(|c| c.first().cloned())
                .and_then(|c| pin_of_cert(c.as_ref()).ok())
                .unwrap_or_default();
            if presented == pin.pin_sha256 {
                RemoteVerdict::Pinned
            } else {
                RemoteVerdict::WrongKey {
                    presented,
                    pinned: pin.pin_sha256,
                }
            }
        }
    }
}

/// Whether ANYTHING accepts a TCP connection at `origin`.
///
/// Used only to tell "nothing is listening" from "something answered but would not complete a
/// handshake". No TLS, no data: a bare connect, so it cannot be mistaken for a trust decision.
fn peer_answers(origin: &str) -> bool {
    use std::net::ToSocketAddrs as _;
    let Ok((host, port)) = split_origin(origin) else {
        return false;
    };
    let Ok(addrs) = (host.as_str(), port).to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|addr| std::net::TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).is_ok())
}

/// The SPKI the node at `origin` presents when nothing is enforced — for NAMING a mismatch only.
///
/// Returns `None` if even an accepting handshake fails, in which case there is no key to name and
/// the caller reports the transport failure instead.
fn learn_presented(origin: &str) -> Option<String> {
    // Deliberately tolerant of the handshake RESULT: rustls keeps `peer_certificates` once the
    // certificate has been received and accepted, so a transcript failure (a replay) still lets us
    // name the key. A caller that treated the error as "no certificate" would report a replayed
    // pinned key as plain unreachability and lose the distinction this type exists to draw.
    let certs = tls_peek_certificates(origin).ok()?;
    let leaf = certs?.first()?.clone();
    pin_of_cert(leaf.as_ref()).ok()
}

/// Open an accepting connection and return the peer's certificates even if the handshake failed on
/// the transcript. Used ONLY to name a refusal; never to read data.
fn tls_peek_certificates(
    origin: &str,
) -> Result<Option<Vec<rustls::pki_types::CertificateDer<'static>>>, String> {
    let (host, port) = split_origin(origin)?;
    let config = client_config(None)?;
    let sock = std::net::TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    sock.set_read_timeout(Some(PROBE_TIMEOUT))
        .map_err(|e| format!("set read timeout: {e}"))?;
    sock.set_write_timeout(Some(PROBE_TIMEOUT))
        .map_err(|e| format!("set write timeout: {e}"))?;
    let server_name = rustls::pki_types::ServerName::try_from(host.clone())
        .map_err(|e| format!("invalid server name `{host}`: {e}"))?;
    let conn = rustls::ClientConnection::new(std::sync::Arc::new(config), server_name)
        .map_err(|e| format!("build TLS client: {e}"))?;
    let mut stream = rustls::StreamOwned::new(conn, sock);
    let _ = stream.conn.complete_io(&mut stream.sock);
    Ok(stream.conn.peer_certificates().map(<[_]>::to_vec))
}

/// The identity a node presents, as a [`RemotePin`].
///
/// Learns the key **without trusting it for data**: the caller shows the fingerprint to the operator,
/// who confirms it, and only then is [`write_pin`] called. An unconfirmed TOFU pin is exactly the
/// silently-inherited authority #207 forbids.
///
/// # Errors
///
/// A detail string when the node cannot be reached or is not `https://`.
pub fn probe(url: &str) -> Result<RemotePin, String> {
    let origin = normalise_origin(url);
    let (_host, _port) = split_origin(&origin)?;
    let stream = tls_connect(&origin, None)?;
    let leaf = stream
        .conn
        .peer_certificates()
        .and_then(|c| c.first().cloned())
        .ok_or_else(|| "the node presented no certificate".to_string())?;
    let spki = spki_der(leaf.as_ref())?;
    let pin_sha256 = hex_lower(ring::digest::digest(&ring::digest::SHA256, &spki).as_ref());
    Ok(RemotePin {
        url: origin,
        pin_sha256,
        spki_der_hex: hex_lower(&spki),
        added_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    })
}

/// Jack's own config home (`JACK_CONFIG_DIR`, else `$HOME/.jack`) — where the pin record lives.
///
/// Mirrors `cuda_cache`'s resolution: an explicit `JACK_CONFIG_DIR` IS the config home and needs no
/// `$HOME`, and `$HOME` is only the fallback, through the one `jack_config` rule.
#[must_use]
pub fn config_home() -> Option<PathBuf> {
    let dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    match dir.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .map(|home| jack_config::resolve_config_home(None, &home)),
    }
}

/// Open a TLS connection to `origin` for the **data plane**, enforcing its pinned identity.
///
/// The handshake is completed before this returns, so the pin has been proven against a fresh
/// server random by the time any request byte is written. A host with no matching pin fails closed
/// (`tls_config_for`), which is what makes a plaintext fallback impossible rather than merely
/// discouraged.
///
/// # Errors
///
/// A refusal sentence when the pin is missing/mismatched or the handshake fails.
pub(crate) fn tls_stream(
    host: &str,
    port: u16,
    origin: &str,
    timeout: std::time::Duration,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>, String> {
    let home = config_home().ok_or_else(|| {
        format!(
            "cannot resolve Jack's config home to look up the pinned identity for {origin}; \
                 set JACK_CONFIG_DIR or HOME"
        )
    })?;
    let config = tls_config_for(origin, &home)?;
    let sock = std::net::TcpStream::connect((host, port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    sock.set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    sock.set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|e| format!("invalid server name `{host}`: {e}"))?;
    let conn = rustls::ClientConnection::new(config, server_name)
        .map_err(|e| format!("build TLS client: {e}"))?;
    let mut stream = rustls::StreamOwned::new(conn, sock);
    stream
        .conn
        .complete_io(&mut stream.sock)
        .map_err(|e| format!("TLS handshake with {host}:{port}: {e}"))?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A committed, THROWAWAY certificate/key pair. It pins a key nobody holds the private half of
    /// beyond this repository, so the tests prove the parser and the verifier without naming the
    /// operator's brain.
    const FIXTURE_CERT_DER_B64: &str = concat!(
        "MIIBbzCCASGgAwIBAgIUfF0x/GEmdbOzWZZ14w3zbVQ04eMwBQYDK2VwMC0xEjAQ",
        "BgNVBAoMCUphY2sgVGVzdDEXMBUGA1UEAwwOc2FnZS10ZXN0LW5vZGUwHhcNMjYx",
        "MjAxMDc1NzU2WhcNMzYxMTI4MDc1NzU2WjAtMRIwEAYDVQQKDAlKYWNrIFRlc3Qx",
        "FzAVBgNVBAMMDnNhZ2UtdGVzdC1ub2RlMCowBQYDK2VwAyEAlX+h0/PmH2NnppP8",
        "Du2MWmS7KNOK5MUZdslphPRxvFKjUzBRMB0GA1UdDgQWBBTQCHZIZm+Cc/DDDwko",
        "W2WqOcgNIzAfBgNVHSMEGDAWgBTQCHZIZm+Cc/DDDwkoW2WqOcgNIzAPBgNVHRMB",
        "Af8EBTADAQH/MAUGAytlcANBAPJgVQA9M4zabkXqjnLkt0xVbuOMVB+K9mepL0hQ",
        "CTYrVEtpEkcz/pLqZAPMFhaGpUjNyEuYm+zbUxxjNZhFXAI=",
    );
    /// PKCS#8 DER of the fixture key, base64.
    const FIXTURE_KEY_DER_B64: &str =
        "MC4CAQAwBQYDK2VwBCIEIJreMYJef1uyQ9duC5Vlxm7a+zjCaMPYb4nuLaKu4G8o";

    /// The pin `openssl x509 -pubkey | openssl pkey -pubin -outform DER | sha256sum` prints for the
    /// fixture certificate.
    const FIXTURE_PIN: &str = "722e75a1cb3d91e6d5d315d05c319d842211e39245dd5513ac5dcbc3e7de85b2";

    fn b64(text: &str) -> Vec<u8> {
        const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = Vec::new();
        let mut acc = 0u32;
        let mut bits = 0u32;
        for c in text.bytes() {
            if c == b'=' {
                continue;
            }
            let Some(pos) = TBL.iter().position(|t| *t == c) else {
                continue;
            };
            acc = (acc << 6) | pos as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        out
    }

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-691-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn spki_walk_matches_openssl() {
        let der = b64(FIXTURE_CERT_DER_B64);
        let pin = pin_of_cert(&der).expect("the fixture is a certificate");
        assert_eq!(pin, FIXTURE_PIN, "SPKI pin drifted from the openssl value");
        // And it is NOT the whole-certificate hash — the distinction the design rests on.
        let whole = hex_lower(ring::digest::digest(&ring::digest::SHA256, &der).as_ref());
        assert_ne!(
            pin, whole,
            "the pin must be SPKI, not the whole certificate"
        );
    }

    #[test]
    fn spki_der_is_the_canonical_encoding() {
        let der = b64(FIXTURE_CERT_DER_B64);
        let spki = spki_der(&der).expect("walkable");
        assert_eq!(spki[0], 0x30, "SPKI is a SEQUENCE");
        assert_eq!(
            hex_lower(ring::digest::digest(&ring::digest::SHA256, &spki).as_ref()),
            pin_of_cert(&der).unwrap(),
            "re-deriving from the emitted DER must give the same pin"
        );
    }

    #[test]
    fn malformed_input_is_refused_not_guessed() {
        assert!(spki_der(&[]).is_err());
        assert!(spki_der(&[0x30, 0x03, 0x02, 0x01]).is_err());
        assert!(pin_of_cert(b"not a certificate").is_err());
    }

    #[test]
    fn origin_normalisation_compares_the_same_tuple() {
        assert_eq!(
            normalise_origin("https://Jetson:45245"),
            "https://jetson:45245"
        );
        assert_eq!(
            normalise_origin("https://jetson:45245/"),
            "https://jetson:45245"
        );
        assert_eq!(
            normalise_origin("https://jetson:45245/v1/memory/query"),
            "https://jetson:45245"
        );
        assert_eq!(normalise_origin("HTTPS://jetson:443"), "https://jetson:443");
        assert_eq!(normalise_origin("https://jetson"), "https://jetson:443");
        assert_eq!(normalise_origin("http://jetson"), "http://jetson:80");
    }

    #[test]
    fn a_different_address_is_a_different_claim() {
        let pin = RemotePin {
            url: "https://jetson:45245".to_string(),
            pin_sha256: "ab".repeat(32),
            spki_der_hex: String::new(),
            added_at: 0,
        };
        assert!(pin.matches_origin("https://jetson:45245"));
        assert!(pin.matches_origin("https://JETSON:45245/v1/x"));
        assert!(!pin.matches_origin("https://jetson:9999"));
        assert!(!pin.matches_origin("https://other-host:45245"));
    }

    #[test]
    fn every_refusal_names_the_address() {
        let cases = [
            RemoteVerdict::NoPin,
            RemoteVerdict::NotTls,
            RemoteVerdict::AddrMismatch {
                pinned: "https://a:1".to_string(),
            },
            RemoteVerdict::WrongKey {
                presented: "aa".to_string(),
                pinned: "bb".to_string(),
            },
            RemoteVerdict::Unreachable {
                detail: "connect refused".to_string(),
            },
            RemoteVerdict::BadRecord {
                detail: "corrupt".to_string(),
            },
        ];
        for verdict in cases {
            let text = verdict
                .refusal("https://jetson:45245")
                .expect("must be refused");
            assert!(
                text.contains("https://jetson:45245"),
                "refusal must name the address: {text}"
            );
            assert!(!verdict.is_admitted());
        }
        assert!(RemoteVerdict::Pinned.is_admitted());
        assert!(RemoteVerdict::Pinned.refusal("https://x:1").is_none());
    }

    #[test]
    fn no_pin_record_means_not_opted_in() {
        let dir = temp_home("nopin");
        assert_eq!(read_pin(&dir).unwrap(), None);
        assert_eq!(verify("https://jetson:45245", &dir), RemoteVerdict::NoPin);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plaintext_url_is_refused_before_any_pin_lookup() {
        let dir = temp_home("plaintext");
        assert_eq!(verify("http://jetson:37607", &dir), RemoteVerdict::NotTls);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_record_is_an_error_not_an_empty_one() {
        let dir = temp_home("corrupt");
        std::fs::write(record_path(&dir), b"{ not json").unwrap();
        assert!(read_pin(&dir).is_err());
        assert!(matches!(
            verify("https://jetson:45245", &dir),
            RemoteVerdict::BadRecord { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pin_round_trips_and_clears() {
        let dir = temp_home("roundtrip");
        let pin = RemotePin {
            url: "https://jetson:45245".to_string(),
            pin_sha256: "cd".repeat(32),
            spki_der_hex: "300102".to_string(),
            added_at: 1,
        };
        write_pin(&dir, &pin).unwrap();
        assert_eq!(read_pin(&dir).unwrap(), Some(pin));
        assert!(clear_pin(&dir).unwrap());
        assert!(!clear_pin(&dir).unwrap(), "second clear is a no-op");
        assert_eq!(read_pin(&dir).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_address_mismatch_is_refused_without_dialling() {
        let dir = temp_home("addr");
        write_pin(
            &dir,
            &RemotePin {
                url: "https://pinned:45245".to_string(),
                pin_sha256: "ef".repeat(32),
                spki_der_hex: String::new(),
                added_at: 0,
            },
        )
        .unwrap();
        // 127.0.0.1:1 is unroutable, so `Unreachable` here would prove a dial happened; the verdict
        // must be the address arm, decided before any connection.
        assert_eq!(
            verify("https://127.0.0.1:1", &dir),
            RemoteVerdict::AddrMismatch {
                pinned: "https://pinned:45245".to_string()
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_data_plane_config_fails_closed_without_a_pin() {
        let dir = temp_home("dataclosed");
        let err = tls_config_for("https://jetson:45245", &dir).unwrap_err();
        assert!(err.contains("https://jetson:45245"), "{err}");
        assert!(err.contains("no pinned node identity"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex_lower(&[0x00, 0x0f, 0xff]), "000fff");
        assert_eq!(hex_decode("000fff"), Some(vec![0x00, 0x0f, 0xff]));
        assert_eq!(hex_decode("00Ff"), Some(vec![0x00, 0xff]));
        assert_eq!(hex_decode("abc"), None, "odd length");
        assert_eq!(hex_decode("zz"), None, "non-hex");
    }

    /// Start a one-shot TLS server carrying the fixture certificate and return its port.
    ///
    /// A real handshake, not a mock: the verifier under test is driven by rustls itself, so an
    /// enforcement bug cannot pass.
    fn fixture_server() -> (u16, std::thread::JoinHandle<()>) {
        let cfg = {
            let provider = provider();
            let cert = rustls::pki_types::CertificateDer::from(b64(FIXTURE_CERT_DER_B64));
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(b64(FIXTURE_KEY_DER_B64));
            rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key.into())
                .unwrap()
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let cfg = Arc::new(cfg);
        let handle = std::thread::spawn(move || {
            if let Ok((sock, _)) = listener.accept() {
                if let Ok(conn) = rustls::ServerConnection::new(Arc::clone(&cfg)) {
                    let mut stream = rustls::StreamOwned::new(conn, sock);
                    let _ = stream.conn.complete_io(&mut stream.sock);
                }
            }
        });
        (port, handle)
    }

    #[test]
    fn a_pinned_remote_passes() {
        let (port, handle) = fixture_server();
        let dir = temp_home("passes");
        write_pin(
            &dir,
            &RemotePin {
                url: format!("https://127.0.0.1:{port}"),
                pin_sha256: FIXTURE_PIN.to_string(),
                spki_der_hex: String::new(),
                added_at: 0,
            },
        )
        .unwrap();
        let verdict = verify(&format!("https://127.0.0.1:{port}"), &dir);
        assert_eq!(
            verdict,
            RemoteVerdict::Pinned,
            "the pinned key must be admitted"
        );
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_pinned_key_is_refused() {
        let (port, handle) = fixture_server();
        let dir = temp_home("wrongkey");
        write_pin(
            &dir,
            &RemotePin {
                url: format!("https://127.0.0.1:{port}"),
                // A syntactically valid pin for a DIFFERENT key.
                pin_sha256: "00".repeat(32),
                spki_der_hex: String::new(),
                added_at: 0,
            },
        )
        .unwrap();
        let verdict = verify(&format!("https://127.0.0.1:{port}"), &dir);
        assert!(
            !verdict.is_admitted(),
            "a node presenting a different key must be refused, got {verdict:?}"
        );
        assert!(verdict.refusal("x").is_some());
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_learns_the_identity_without_trusting_it() {
        let (port, handle) = fixture_server();
        let pin = probe(&format!("https://127.0.0.1:{port}")).expect("probe the fixture server");
        assert_eq!(pin.pin_sha256, FIXTURE_PIN);
        assert_eq!(pin.url, format!("https://127.0.0.1:{port}"));
        // The stored SPKI must re-derive the same pin, so the record is self-consistent.
        let spki = hex_decode(&pin.spki_der_hex).expect("SPKI hex decodes");
        assert_eq!(
            hex_lower(ring::digest::digest(&ring::digest::SHA256, &spki).as_ref()),
            pin.pin_sha256
        );
        // And `probe` is NOT authority: nothing is written until an operator confirms.
        let _ = handle.join();
    }
}
