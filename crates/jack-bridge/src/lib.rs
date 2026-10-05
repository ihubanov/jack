//! # jack-bridge — the send-site vision/document bridge (issue #94)
//!
//! What Jack does to an image/document **between `Read` returning and the model API call**, so a
//! **text-only** model receives text rather than an unreadable binary (plan §5/§7-M7).
//!
//! ## Observed contract
//!
//! `docs/spec/bridge/bridges-and-egress.md` §1–§3 (fixtures `beast/document-bridge.json`,
//! `beast/vision-bridge.json`):
//! - **Document (PDF)** — `Read` returns a short `"<fmt> file read: <path> (<N> bytes)"`
//!   `tool_result`; the extracted text is injected as a **sibling TEXT block** behind a
//!   byte-exact banner. The binary stays in the transcript, **stripped from the wire** (§1, §3.1).
//! - **Image** — gated by `BEAST_SAGE_VISION_OFF` (default ON⇒*off*): with vision off the image is
//!   forwarded **as-is** as a base64 `image` block (§2, §3.1). Unsetting the flag routes the image
//!   through a caption service whose result replaces it.
//!
//! ## Scope
//!
//! This module owns the **send-site shapes** (byte-exact, §3.1) and the media-type **detection**.
//! **Not reproduced** (§3 open questions, §5): the rule by which the reference decides a
//! document/image is "unreadable by this model", the full media-type set, and the image→caption
//! **strip** when vision is ON (it needs the `hunch` service — a gateway call, not a shape).
//!
//! ## Fail loud on an unreachable bridge endpoint
//!
//! The vision-ON path is a **gateway/service call**. A bridge that returns an empty result when its
//! endpoint is unconfigured or unreachable is worse than one that fails: callers must surface that
//! as an error (`BridgeError::EndpointUnavailable`), never as a silent empty caption.

#![deny(missing_docs)]

use serde_json::{json, Value};

/// The byte-exact banner prefix of an injected PDF-extracted text block (§3.1).
pub const PDF_BANNER: &str =
    "[Attached PDF \u{2014} extracted text (the local model cannot read PDF binaries directly):]";

/// A bridge error. The vision-ON path talks to a caption service; an unreachable or unconfigured
/// endpoint is an **error**, not an empty caption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// The caption-service endpoint is unset or unreachable — fail loudly rather than return an
    /// empty result that would look like "the model saw nothing".
    EndpointUnavailable(String),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BridgeError::EndpointUnavailable(why) => {
                write!(f, "bridge caption endpoint unavailable: {why}")
            }
        }
    }
}

/// Whether `media_type` is a **document** the bridge extracts (PDF, §1).
#[must_use]
pub fn is_document(media_type: &str) -> bool {
    media_type.eq_ignore_ascii_case("application/pdf")
}

/// Whether `media_type` is an **image** (§2).
#[must_use]
pub fn is_image(media_type: &str) -> bool {
    media_type
        .split('/')
        .next()
        .is_some_and(|t| t.eq_ignore_ascii_case("image"))
}

/// The short `tool_result` content the model sees for a document `Read` (§3.1) —
/// `"<fmt> file read: <path> (<N> bytes)"`.
#[must_use]
pub fn document_read_result(fmt: &str, path: &str, bytes: usize) -> String {
    format!("{fmt} file read: {path} ({bytes} bytes)")
}

/// The injected sibling **TEXT** block carrying a document's extracted text (§3.1) — byte-exact:
/// banner, blank line, the extracted text, then a form-feed.
#[must_use]
pub fn pdf_text_block(extracted: &str) -> String {
    format!("{PDF_BANNER}\n\n{extracted}\u{0c}")
}

/// The as-is `image` content block the model receives when vision is **OFF** (default, §3.1) —
/// `{"type":"image","source":{"type":"base64","data":…,"media_type":…}}`.
#[must_use]
pub fn image_block(data_b64: &str, media_type: &str) -> Value {
    json!({
        "type": "image",
        "source": { "type": "base64", "data": data_b64, "media_type": media_type }
    })
}

/// Whether the vision bridge is disabled by the environment (§2). Default (flag absent or `"1"`) is
/// OFF ⇒ images are forwarded **as-is**; unsetting it enables the caption path.
#[must_use]
pub fn vision_bridge_off() -> bool {
    match std::env::var("BEAST_SAGE_VISION_OFF") {
        Ok(v) => v != "0" && !v.is_empty(),
        // Absent ⇒ the banner default is OFF (images forwarded raw).
        Err(_) => true,
    }
}

/// The media type for an image **path**, by extension (§2/§3.1) — the set the bridge forwards.
#[must_use]
pub fn image_media_type(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// Whether `path` names an image the bridge forwards (§2).
#[must_use]
pub fn is_image_path(path: &std::path::Path) -> bool {
    image_media_type(path).is_some()
}

/// Whether `path` names a **document** the bridge handles (PDF, §1).
#[must_use]
pub fn is_document_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// The observed transcript `toolUseResult` shape for a document (§1/§3.1) — the binary is retained
/// for history, **never** sent to the model.
#[must_use]
pub fn pdf_tool_use_result(file_path: &str, data_b64: &str) -> Value {
    json!({ "type": "pdf", "file": { "filePath": file_path, "base64": data_b64 } })
}

/// Read an image file into the **as-is `image` content block** the send site carries when vision is
/// OFF (the default, §2/§3.1). **Fails loudly** on a non-image, an unreadable file, or an empty
/// file — never an empty block that could look like "an image was sent" when it wasn't.
pub fn read_image(path: &std::path::Path) -> Result<Value, BridgeError> {
    let media_type = image_media_type(path).ok_or_else(|| {
        BridgeError::EndpointUnavailable(format!("not an image: {}", path.display()))
    })?;
    let bytes = std::fs::read(path)
        .map_err(|e| BridgeError::EndpointUnavailable(format!("read {}: {e}", path.display())))?;
    if bytes.is_empty() {
        return Err(BridgeError::EndpointUnavailable(format!(
            "empty image: {}",
            path.display()
        )));
    }
    Ok(image_block(&base64_encode(&bytes), media_type))
}

/// The observed transcript `toolUseResult` shape for an image (§3.1) — retained for history, never
/// sent to the model.
#[must_use]
pub fn image_tool_use_result(data_b64: &str, media_type: &str, original_size: usize) -> Value {
    json!({
        "type": "image",
        "file": { "base64": data_b64, "type": media_type, "originalSize": original_size }
    })
}

/// Standard base64 (RFC 4648) with padding — no external dependency.
#[must_use]
pub fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 0x03) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            T[(((b[1] & 0x0f) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            T[(b[2] & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Caption an image when the vision bridge is **ON** (§2). This is the service call; with no
/// configured endpoint it **fails loudly** rather than returning an empty caption.
///
/// `endpoint` is the caption service base URL (the reference used `hunch` on `127.0.0.1:<port>`).
pub fn caption_image(
    _data_b64: &str,
    _media_type: &str,
    endpoint: Option<&str>,
) -> Result<String, BridgeError> {
    match endpoint {
        Some(e) if !e.trim().is_empty() => Err(BridgeError::EndpointUnavailable(format!(
            "caption service at {e} is not reachable from this build (the strip path is not \
             reproduced — plan §7-M7; spec §3/§5)"
        ))),
        _ => Err(BridgeError::EndpointUnavailable(
            "no caption-service endpoint configured (BEAST_SAGE_VISION_OFF is unset but no endpoint \
             is set) — refusing to return an empty caption"
                .into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detection_is_pdf_and_image_prefix() {
        assert!(is_document("application/pdf"));
        assert!(is_document("Application/PDF"), "case-insensitive");
        assert!(!is_document("image/png"));
        assert!(is_image("image/png"));
        assert!(is_image("image/jpeg"));
        assert!(!is_image("application/pdf"));
    }

    #[test]
    fn document_read_result_matches_the_fixture() {
        // beast/document-bridge.json: "PDF file read: /tmp/jbeast5/cwd/doc.pdf (595 bytes)"
        assert_eq!(
            document_read_result("PDF", "/tmp/jbeast5/cwd/doc.pdf", 595),
            "PDF file read: /tmp/jbeast5/cwd/doc.pdf (595 bytes)"
        );
    }

    #[test]
    fn pdf_text_block_matches_the_fixture_byte_for_byte() {
        // beast/document-bridge.json: banner + "\n\n" + "JACK DOC PROBE 12345\n" + form-feed.
        assert_eq!(
            pdf_text_block("JACK DOC PROBE 12345\n"),
            "[Attached PDF \u{2014} extracted text (the local model cannot read PDF binaries directly):]\n\nJACK DOC PROBE 12345\n\u{0c}"
        );
    }

    #[test]
    fn image_block_is_the_as_is_base64_shape() {
        assert_eq!(
            image_block("AAAA", "image/png"),
            json!({"type":"image","source":{"type":"base64","data":"AAAA","media_type":"image/png"}})
        );
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn media_type_by_extension() {
        use std::path::Path;
        assert_eq!(image_media_type(Path::new("a.png")), Some("image/png"));
        assert_eq!(image_media_type(Path::new("a.JPG")), Some("image/jpeg"));
        assert_eq!(image_media_type(Path::new("a.txt")), None);
        assert!(is_image_path(Path::new("x.jpeg")));
        assert!(!is_image_path(Path::new("x.pdf")));
    }

    #[test]
    fn read_image_fails_loudly_rather_than_returning_an_empty_block() {
        use std::path::PathBuf;
        // A real PNG path that does not exist, a non-image extension, and a real empty file must
        // each error — never a silent empty image block (the vacuous-pass shape).
        let dir = std::env::temp_dir().join(format!("jack-bridge-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(read_image(&PathBuf::from("/no/such.png")).is_err());
        assert!(read_image(&PathBuf::from("/no/such.txt")).is_err());
        assert!(read_image(&empty).is_err());
        // A real 1-byte PNG-ish file yields the as-is block.
        let one = dir.join("one.png");
        std::fs::write(&one, [0x89, 0x50, 0x4e, 0x47]).unwrap();
        let block = read_image(&one).unwrap();
        assert_eq!(block["type"], "image");
        assert_eq!(block["source"]["media_type"], "image/png");
        assert_eq!(
            block["source"]["data"],
            base64_encode(&[0x89, 0x50, 0x4e, 0x47])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn captioning_without_an_endpoint_fails_loudly() {
        // Never an empty caption: an unconfigured/unreachable endpoint is an error.
        assert!(matches!(
            caption_image("AAAA", "image/png", None),
            Err(BridgeError::EndpointUnavailable(_))
        ));
        assert!(matches!(
            caption_image("AAAA", "image/png", Some("  ")),
            Err(BridgeError::EndpointUnavailable(_))
        ));
        assert!(matches!(
            caption_image("AAAA", "image/png", Some("http://127.0.0.1:9")),
            Err(BridgeError::EndpointUnavailable(_))
        ));
    }
}
