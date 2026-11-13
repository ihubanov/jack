//! The plugin-format interop reader (#159/#160, operator ruling 2026-11-13).
//!
//! Jack installs, updates and uninstalls plugins published in the vendor plugin format, from
//! that format's marketplace sources. Spec: `docs/spec/plugins/plugin-format-interop.md`;
//! fixture: `conformance/fixtures/plugins/plugin-format-interop.txt`.
//!
//! **This module is the READ half only.** It parses a catalog and a plugin manifest, resolves the
//! version a lockfile must pin, and turns a payload into the digest the lockfile records. It writes
//! nothing and fetches nothing — [`crate::plugin_install`] owns writing.
//!
//! **The clean-room exception is confined to this reader** (spec §5): the directory and file names
//! below are the on-disk format names the reader must open to recognise a plugin or a marketplace.
//! The exception buys **names, not implementation** — nothing about how another product *behaves* is
//! claimed, and no source is consulted. Each literal is one captured identifier, defined once, so
//! the voice allowlist excuses a handful of exact lines rather than every use site.
//!
//! **Why the manifest directory constant is not redeclared here.** [`crate::plugin_cmd`] already
//! defines `PLUGIN_MANIFEST_DIR` — the same captured identifier, already allowlisted. A second
//! definition would be a second allowlist line for one concept, which is exactly what the
//! "one captured identifier per concept" rule forbids. This module reuses it.

use std::path::Path;

/// The marketplace catalog's file name, inside the manifest directory. Captured identifier.
pub const INTEROP_CATALOG_FILE: &str = "marketplace.json";

/// A plugin root's manifest file name, inside the manifest directory. Captured identifier.
pub const INTEROP_PLUGIN_FILE: &str = "plugin.json";

/// A plugin root's MCP-server declaration. Captured identifier (spec §4.4).
///
/// Gated with its only reader: MCP bridging lives in `turn.rs`, itself behind `live-transport`
/// because `jack-mcp` is an optional dependency. The identifier is still the captured one — the
/// file name that format writes is not ours to rename.
#[cfg(feature = "live-transport")]
pub const INTEROP_MCP_FILE: &str = ".mcp.json";

/// One entry of an interop marketplace catalog (`plugins[]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteropEntry {
    /// The plugin's name — the `<plugin>` half of `<plugin>:<name>` (spec §4.1).
    pub name: String,
    /// Where the payload lives, relative to the catalog document's own location (spec §2.2).
    pub source: EntrySource,
    /// The catalog's declared version, when it declares one. **Often absent** — measured 14 of 317
    /// entries carry it (spec §4.7), which is why [`resolve_version`] has a fallback chain.
    pub version: Option<String>,
    /// One line, listing only.
    pub description: Option<String>,
}

/// A catalog entry's `source`, in the two shapes the format uses (spec §4.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntrySource {
    /// A relative path inside the marketplace checkout — `"./plugin"`.
    Relative(String),
    /// A subdirectory of another git repo, pinned by `ref`/`sha`.
    Subdir {
        url: String,
        path: String,
        git_ref: Option<String>,
        sha: Option<String>,
    },
}

/// A parsed interop marketplace catalog (spec §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteropCatalog {
    /// The catalog's own name — the default source id a subscription records.
    pub name: String,
    /// Its entries, in declaration order.
    pub plugins: Vec<InteropEntry>,
}

/// A parsed plugin root manifest (spec §4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteropManifest {
    /// The `<plugin>` half of `<plugin>:<name>`.
    pub name: String,
    /// The manifest's own version, the second rung of [`resolve_version`].
    pub version: Option<String>,
    /// One line, listing only.
    pub description: Option<String>,
}

/// Why a version could not be resolved. A pin is **never** "unknown" and never a moving `HEAD`
/// (spec §4.7), so this is a refusal, not a default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionError {
    /// None of catalog version, manifest version or a pinned commit supplied one.
    Unresolvable { plugin: String },
}

impl std::fmt::Display for VersionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unresolvable { plugin } => write!(
                f,
                "cannot pin `{plugin}`: its catalog entry declares no version, its manifest \
                 declares none, and the source names no commit — refusing rather than pinning to \
                 an unknown version"
            ),
        }
    }
}

/// Resolve the version a lockfile must pin, by the precedence the spec fixes (spec §4.7):
///
/// 1. the catalog entry's `version` — authoritative when present, exactly as #159 §2.3 says;
/// 2. else the plugin root manifest's `version` — the 303/317 case;
/// 3. else the source's pinned commit (`sha`, else `ref`) — the only identifier an object-shaped
///    source can offer;
/// 4. else **REFUSE**, naming what was missing.
///
/// The order is the contract. Rung 1 deliberately wins over rung 2: a catalog that declares a
/// version is stating what it intends to publish, and a manifest disagreeing with it is a catalog
/// defect the fetch step refuses — not an invitation to silently prefer the manifest.
pub fn resolve_version(
    plugin: &str,
    catalog_version: Option<&str>,
    manifest_version: Option<&str>,
    pinned_commit: Option<&str>,
) -> Result<String, VersionError> {
    let pick = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    pick(catalog_version)
        .or_else(|| pick(manifest_version))
        .or_else(|| pick(pinned_commit))
        .ok_or_else(|| VersionError::Unresolvable {
            plugin: plugin.to_string(),
        })
}

/// Parse a catalog document. Strictly data: an unknown/invalid shape is an error naming the field,
/// never a best-effort parse (spec §4.1).
pub fn parse_catalog(body: &str) -> Result<InteropCatalog, String> {
    let doc: serde_json::Value =
        serde_json::from_str(body).map_err(|err| format!("catalog is not JSON: {err}"))?;
    let name = doc
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "catalog declares no `name`".to_string())?
        .to_string();
    let entries = doc
        .get("plugins")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "catalog declares no `plugins` array".to_string())?;

    let mut plugins = Vec::with_capacity(entries.len());
    let mut seen: Vec<&str> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let plugin = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| format!("plugins[{index}] declares no `name`"))?;
        // #159 §2.3: a duplicate name REFUSES the catalog. An install must resolve to exactly one
        // target, and a lockfile cannot pin "one of two" (spec §6).
        if seen.contains(&plugin) {
            return Err(format!(
                "catalog is invalid: `{plugin}` is declared more than once"
            ));
        }
        seen.push(plugin);
        let source = parse_entry_source(entry, index)?;
        plugins.push(InteropEntry {
            name: plugin.to_string(),
            source,
            version: str_field(entry, "version"),
            description: str_field(entry, "description"),
        });
    }
    Ok(InteropCatalog { name, plugins })
}

/// One entry's `source`, in either shape (spec §4.2).
fn parse_entry_source(entry: &serde_json::Value, index: usize) -> Result<EntrySource, String> {
    match entry.get("source") {
        Some(serde_json::Value::String(path)) if !path.trim().is_empty() => {
            Ok(EntrySource::Relative(path.trim().to_string()))
        }
        Some(serde_json::Value::String(_)) => Err(format!("plugins[{index}].source is empty")),
        Some(serde_json::Value::Object(map)) => {
            let url = map
                .get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .ok_or_else(|| format!("plugins[{index}].source declares no `url`"))?;
            let path = map
                .get("path")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| format!("plugins[{index}].source declares no `path`"))?;
            Ok(EntrySource::Subdir {
                url: url.to_string(),
                path: path.to_string(),
                git_ref: map
                    .get("ref")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                sha: map
                    .get("sha")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            })
        }
        _ => Err(format!(
            "plugins[{index}].source is neither a relative path nor an object"
        )),
    }
}

fn str_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// Parse a plugin root manifest. Same strictness as the catalog: a root with no `name` cannot be
/// namespaced, so it is an error rather than an unnamed plugin (spec §4.3).
pub fn parse_manifest(body: &str) -> Result<InteropManifest, String> {
    let doc: serde_json::Value =
        serde_json::from_str(body).map_err(|err| format!("manifest is not JSON: {err}"))?;
    let name = doc
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "manifest declares no `name`".to_string())?
        .to_string();
    Ok(InteropManifest {
        name,
        version: str_field(&doc, "version"),
        description: str_field(&doc, "description"),
    })
}

/// Read and parse a catalog from `<manifest dir>/<INTEROP_CATALOG_FILE>` under `root`.
pub fn read_catalog(root: &Path) -> Result<InteropCatalog, String> {
    let path = root
        .join(crate::plugin_cmd::plugin_manifest_dir())
        .join(INTEROP_CATALOG_FILE);
    let body = std::fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    parse_catalog(&body)
}

/// Read and parse the plugin manifest of the root at `root`.
pub fn read_manifest(root: &Path) -> Result<InteropManifest, String> {
    let path = root
        .join(crate::plugin_cmd::plugin_manifest_dir())
        .join(INTEROP_PLUGIN_FILE);
    let body = std::fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    parse_manifest(&body)
}

/// The `mcpServers` object a plugin root declares in `<root>/.mcp.json` (spec §4.4).
///
/// Absence is **not** an error: a plugin need not ship an MCP server, and most do not (§4.4).
/// The document is returned as data and nothing is spawned or approved here — reading a root stays
/// side-effect free, so a listing can report what a plugin carries without starting anything.
///
/// The caller bridges these under a plugin-qualified name, `mcp__plugin_<plugin>_<server>__<tool>`
/// (§4.4), not Jack's own `mcp__<server>__<tool>`: a plugin's agents declare the qualified
/// spelling, so the unqualified one would leave every `tools:` entry unresolvable.
///
/// Gated with its only caller (`turn.rs`, behind `live-transport`): MCP bridging is not compiled
/// into a default build, where `jack-mcp` is absent, so an ungated reader would be dead code.
#[cfg(feature = "live-transport")]
pub fn read_mcp_config(root: &Path) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let path = root.join(INTEROP_MCP_FILE);
    let Ok(body) = std::fs::read_to_string(&path) else {
        return Ok(serde_json::Map::new());
    };
    let value: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| format!("cannot parse {}: {err}", path.display()))?;
    Ok(value
        .get("mcpServers")
        .and_then(serde_json::Value::as_object)
        .cloned()
        .unwrap_or_default())
}

/// `sha256:<hex>` over `bytes` — the digest a lockfile records (spec §2.1).
///
/// **Integrity, not authenticity** (spec §11): this proves the bytes on disk are the bytes that were
/// installed, and says nothing about who produced them. A plugin's `owner` is display data and never
/// a trust anchor (spec §4.1).
///
/// Implemented here rather than pulled in as a dependency: the digest is a non-security-critical
/// integrity check, and adding a crate would edit the root manifest's third-party pin set — the edit
/// that flips the m8 release-surface staleness gate. The known-answer tests below are the proof it is
/// correct, and they are why this is not an unverified stand-in.
pub fn sha256_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&sha256(bytes)))
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    // Pad: 0x80, zeros, then the bit length big-endian in the last 8 bytes.
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 32];
    for (chunk, value) in out.chunks_exact_mut(4).zip(h) {
        chunk.copy_from_slice(&value.to_be_bytes());
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
    }
    out
}

/// Local day/month/year/... components for an ISO-8601 UTC stamp: `YYYY-MM-DDTHH:MM:SSZ`.
///
/// Rendered here for the same reason the digest is: no time crate is on this crate's dependency set,
/// and a lockfile timestamp is a display field, not a scheduling input.
pub fn iso_utc(now: std::time::SystemTime) -> String {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Days since 1970-01-01 → (year, month, day), Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
                                                   // Cast each arm, not the `if`: `if .. {} else {} as u32` would cast only the else branch.
    let m: u32 = if mp < 10 {
        (mp + 3) as u32
    } else {
        (mp - 9) as u32
    }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(plugins: &str) -> String {
        format!(r#"{{"name":"squire","owner":{{"name":"x"}},"plugins":[{plugins}]}}"#)
    }

    #[test]
    fn parses_the_observed_catalog_shape() {
        let body =
            catalog(r#"{"name":"squire","source":"./plugin","version":"0.9.3","description":"d"}"#);
        let parsed = parse_catalog(&body).expect("parses");
        assert_eq!(parsed.name, "squire");
        assert_eq!(parsed.plugins.len(), 1);
        assert_eq!(parsed.plugins[0].name, "squire");
        assert_eq!(parsed.plugins[0].version.as_deref(), Some("0.9.3"));
        assert_eq!(
            parsed.plugins[0].source,
            EntrySource::Relative("./plugin".to_string())
        );
    }

    #[test]
    fn parses_the_object_shaped_source() {
        let body = catalog(
            r#"{"name":"api","source":{"source":"git-subdir","url":"https://x/y.git",
                "path":"plugins/api","ref":"v1.5.5","sha":"faf53"}}"#,
        );
        let parsed = parse_catalog(&body).expect("parses");
        assert_eq!(
            parsed.plugins[0].source,
            EntrySource::Subdir {
                url: "https://x/y.git".to_string(),
                path: "plugins/api".to_string(),
                git_ref: Some("v1.5.5".to_string()),
                sha: Some("faf53".to_string()),
            }
        );
    }

    #[test]
    fn an_entry_without_a_version_is_valid() {
        // The 303/317 case: a catalog that omits `version` is well-formed. Requiring it would
        // refuse most real sources (spec §4.7).
        let parsed = parse_catalog(&catalog(r#"{"name":"p","source":"./p"}"#)).expect("parses");
        assert_eq!(parsed.plugins[0].version, None);
    }

    #[test]
    fn a_duplicate_name_refuses_the_catalog() {
        let body = catalog(r#"{"name":"p","source":"./a"},{"name":"p","source":"./b"}"#);
        let err = parse_catalog(&body).expect_err("duplicate names must refuse");
        assert!(err.contains("more than once"), "{err}");
    }

    #[test]
    fn a_catalog_without_a_name_or_plugins_refuses() {
        assert!(parse_catalog(r#"{"plugins":[]}"#).is_err());
        assert!(parse_catalog(r#"{"name":"x"}"#).is_err());
        assert!(parse_catalog("not json").unwrap_err().contains("not JSON"));
    }

    #[test]
    fn parses_the_observed_manifest_shape() {
        let manifest = parse_manifest(
            r#"{"name":"squire","description":"d","version":"0.9.3","author":{"name":"x"}}"#,
        )
        .expect("parses");
        assert_eq!(manifest.name, "squire");
        assert_eq!(manifest.version.as_deref(), Some("0.9.3"));
        assert!(parse_manifest(r#"{"description":"d"}"#).is_err());
    }

    #[test]
    fn version_precedence_is_catalog_then_manifest_then_commit() {
        assert_eq!(
            resolve_version("p", Some("1.0.0"), Some("9.9.9"), Some("abc")),
            Ok("1.0.0".to_string())
        );
        assert_eq!(
            resolve_version("p", None, Some("9.9.9"), Some("abc")),
            Ok("9.9.9".to_string())
        );
        assert_eq!(
            resolve_version("p", Some("  "), None, Some("abc")),
            Ok("abc".to_string())
        );
    }

    #[test]
    fn a_version_that_cannot_be_resolved_is_refused_not_defaulted() {
        let err = resolve_version("p", None, None, None).expect_err("must refuse");
        assert!(err.to_string().contains("cannot pin `p`"), "{err}");
        assert!(matches!(err, VersionError::Unresolvable { .. }));
    }

    #[test]
    fn sha256_matches_published_known_answers() {
        // The vector that makes this implementation checkable rather than asserted.
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 56 bytes crosses the padding boundary (the block-count edge, not a length check).
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn a_digest_carries_its_algorithm_prefix() {
        assert!(sha256_digest(b"abc").starts_with("sha256:"));
        assert_eq!(sha256_digest(b"abc").len(), "sha256:".len() + 64);
    }

    #[test]
    fn iso_utc_renders_known_instants() {
        let at = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        assert_eq!(iso_utc(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(at(1_000_000_000)), "2001-09-09T01:46:40Z");
        // A leap day, so the civil calendar is exercised rather than only 30/31-day months.
        assert_eq!(iso_utc(at(1_709_164_800)), "2024-02-29T00:00:00Z");
    }

    #[test]
    fn a_root_with_no_manifest_reads_as_an_error_naming_the_path() {
        let err = read_manifest(Path::new("/nonexistent-plugin-root-xyz"))
            .expect_err("must name the file it could not read");
        assert!(err.contains("cannot read"), "{err}");
        assert!(err.contains("plugin.json"), "{err}");
    }
}
