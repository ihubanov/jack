//! Reading an IMAGE off the clipboard and preparing it for a prompt (#740).
//!
//! Jack could already WRITE the clipboard (OSC 52 plus a tool, `jack-tui`'s `copy_to_clipboard`);
//! the operator's report was the other direction — pasting a screenshot attached nothing. This
//! module is only the READ half: find the bytes, name their media type, and make them fit.
//!
//! Three entry points, in the order the issue names them:
//!   * Wayland — `wl-paste --list-types`, then `wl-paste --type <mime>`;
//!   * X11 — `xclip -selection clipboard -t TARGETS -o`, then `xclip … -t <mime> -o`;
//!   * macOS — `pngpaste -`.
//!
//! Everything here is best-effort and silent on absence: a machine with no clipboard tool is the
//! ordinary state of a bare pty session, not an error to report. The caller decides what the
//! operator is told.
//!
//! `JACK_CLIPBOARD_IMAGE_FILE` names a file to treat as the clipboard payload. It exists so a pty
//! gate can drive the whole path — composer placeholder, submit, wire block — without a display
//! server, exactly as `JACK_BASE_URL` stubs the provider.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use jack_tui::ComposerImage;

/// The largest payload sent whole, in DECODED bytes. Provider image limits sit around a few
/// megabytes base64-encoded, and base64 inflates by ~4/3, so this is the decoded side of that.
const MAX_WHOLE_BYTES: usize = 3_750_000;

/// Past this, a payload that cannot be downscaled is REFUSED rather than sent: the request would
/// be rejected by the provider after the operator had already believed the picture was attached.
const MAX_HARD_BYTES: usize = 10_000_000;

/// The long edge a downscale targets. The vision models in use do not gain detail past this, and a
/// screenshot pasted at full retina resolution is otherwise several megabytes for no benefit.
const MAX_EDGE: u32 = 1568;

/// What a read produced: bytes already base64-encoded, plus what the caller may want to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// Base64 payload, ready for `ContentBlock::Image`.
    pub data: String,
    /// MIME type of the payload.
    pub media_type: String,
    /// Decoded size in bytes.
    pub bytes: usize,
    /// An operator-facing note when the payload was downscaled or sent larger than the target.
    pub note: Option<String>,
}

/// The result of a probe the reader ran on a worker, plus the text it should paste INSTEAD when
/// the probe found no image (#740).
///
/// A pasted path cannot be classified without reading it, and a file read must not happen on the
/// input thread — so the reader dispatches a probe and decides at its tick. Carrying the fallback
/// text in the same message is what keeps that decision single: either an image is attached or the
/// text is inserted, never both.
#[derive(Debug, Clone)]
pub struct ImageProbe {
    /// The probe's outcome, in the shape [`read_clipboard_image`] reports.
    pub outcome: Result<Option<Prepared>, String>,
    /// Text to insert when `outcome` is `Ok(None)` — the paste the operator actually made.
    /// Empty for a clipboard probe, which has no text to fall back to.
    pub fallback_text: String,
}

/// Probe a pasted PATH (#740): an image file becomes an attachment, anything else pastes as text.
#[must_use]
pub fn probe_pasted_path(path: &str, fallback_text: String) -> ImageProbe {
    let outcome = match image_file_at(Path::new(path)) {
        Some(bytes) => match detect_media_type(&bytes) {
            Some(media_type) => prepare(bytes, media_type.to_string()).map(Some),
            None => Ok(None),
        },
        None => Ok(None),
    };
    let fallback_text = if matches!(outcome, Ok(None)) {
        fallback_text
    } else {
        String::new()
    };
    ImageProbe {
        outcome,
        fallback_text,
    }
}

/// The media type of `bytes`, from its leading magic — never from a file extension, which a
/// renamed file would contradict.
#[must_use]
pub fn detect_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    // RIFF....WEBP
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Whether `path` names a file whose CONTENTS are an image (#740: a pasted path is an attachment).
///
/// The extension is not consulted; the first bytes are, so a screenshot saved without a suffix
/// still attaches and a `.png` that is really text still pastes as text.
#[must_use]
pub fn image_file_at(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    detect_media_type(&bytes).map(|_| bytes)
}

/// Read the clipboard's image, if it holds one.
///
/// Returns `Ok(None)` when there is simply no image to be had (no tool, no display, a text-only
/// clipboard) and `Err` only when an image WAS found and cannot be attached — which the operator
/// must be told, because otherwise they believe a picture was sent that never was.
pub fn read_clipboard_image() -> Result<Option<Prepared>, String> {
    let Some((bytes, source)) = read_clipboard_bytes() else {
        return Ok(None);
    };
    let Some(media_type) = detect_media_type(&bytes) else {
        return Err(format!(
            "the clipboard ({source}) held something that is not an image format Jack can send"
        ));
    };
    prepare(bytes, media_type.to_string()).map(Some)
}

/// The raw clipboard bytes, with a name for where they came from (for a notice).
fn read_clipboard_bytes() -> Option<(Vec<u8>, String)> {
    // The stub: a file standing in for the clipboard, so a pty gate can drive this path.
    if let Some(path) = std::env::var_os("JACK_CLIPBOARD_IMAGE_FILE") {
        let path = PathBuf::from(path);
        let bytes = std::fs::read(&path).ok()?;
        return Some((bytes, "stub clipboard".to_string()));
    }
    // Wayland first: on a Wayland session an X11 tool talks to XWayland, which often has nothing.
    if command_in_path("wl-paste") {
        let types = run_output("wl-paste", &["--list-types"])?;
        let types = String::from_utf8_lossy(&types);
        for mime in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
            if types.lines().any(|line| line.trim() == mime) {
                let bytes = run_output("wl-paste", &["--type", mime, "--no-newline"])?;
                return Some((bytes, format!("wl-paste {mime}")));
            }
        }
    }
    if command_in_path("xclip") {
        let targets = run_output("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"])?;
        let targets = String::from_utf8_lossy(&targets);
        for mime in ["image/png", "image/jpeg", "image/webp", "image/gif"] {
            if targets.lines().any(|line| line.trim() == mime) {
                let bytes = run_output("xclip", &["-selection", "clipboard", "-t", mime, "-o"])?;
                return Some((bytes, format!("xclip {mime}")));
            }
        }
    }
    // macOS: `pngpaste` returns the clipboard's PNG on stdout, or nothing.
    if command_in_path("pngpaste") {
        if let Some(bytes) = run_output("pngpaste", &["-"]) {
            if detect_media_type(&bytes).is_some() {
                return Some((bytes, "pngpaste".to_string()));
            }
        }
    }
    None
}

/// Encode, and downscale when the payload is larger than one request should carry.
fn prepare(bytes: Vec<u8>, media_type: String) -> Result<Prepared, String> {
    let size = bytes.len();
    if size <= MAX_WHOLE_BYTES {
        return Ok(Prepared {
            data: base64_encode(&bytes),
            media_type,
            bytes: size,
            note: None,
        });
    }
    match downscale(&bytes, &media_type) {
        Some((small, small_type)) if small.len() < size => {
            let before = size;
            let after = small.len();
            Ok(Prepared {
                data: base64_encode(&small),
                media_type: small_type,
                bytes: after,
                note: Some(format!(
                    "image downscaled from {} to {} so the request stays within one turn's budget",
                    human_bytes(before),
                    human_bytes(after)
                )),
            })
        }
        _ if size <= MAX_HARD_BYTES => Ok(Prepared {
            data: base64_encode(&bytes),
            media_type,
            bytes: size,
            note: Some(format!(
                "image attached at {} — no downscaler found (ffmpeg or ImageMagick would shrink it)",
                human_bytes(size)
            )),
        }),
        _ => Err(format!(
            "the pasted image is {} and no downscaler is installed, so it is too large to send — \
             install ffmpeg (or ImageMagick's `convert`) and paste it again",
            human_bytes(size)
        )),
    }
}

/// Shrink an over-size image, using whichever tool is installed. `None` when neither is.
fn downscale(bytes: &[u8], media_type: &str) -> Option<(Vec<u8>, String)> {
    let ext = match media_type {
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let stem = std::env::temp_dir().join(format!(
        "jack-paste-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let input = stem.with_extension(ext);
    let output = stem.with_extension(format!("scaled.png"));
    std::fs::write(&input, bytes).ok()?;
    // The scale filter caps the LONG edge: `min(1568,iw)` on width and `-1` lets the height follow
    // the aspect ratio, which is what keeps a tall screenshot from being stretched.
    let ok = if command_in_path("ffmpeg") {
        run_quiet(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-y",
                "-i",
                &input.to_string_lossy(),
                "-vf",
                &format!("scale='min({MAX_EDGE},iw)':-1"),
                &output.to_string_lossy(),
            ],
        )
    } else if command_in_path("convert") {
        run_quiet(
            "convert",
            &[
                &input.to_string_lossy(),
                "-resize",
                &format!("{MAX_EDGE}x{MAX_EDGE}>"),
                &output.to_string_lossy(),
            ],
        )
    } else {
        false
    };
    let scaled = ok.then(|| std::fs::read(&output).ok()).flatten();
    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&output);
    // ffmpeg always writes PNG here, so the type follows the tool rather than the input.
    scaled.map(|bytes| (bytes, "image/png".to_string()))
}

/// Run `cmd` and return its stdout, or `None` if it could not start or exited non-zero.
fn run_output(cmd: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Run `cmd` for its side effect, discarding output. `true` only on a clean exit.
fn run_quiet(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether `cmd` is an executable file on `PATH` (the same test `jack-tui` makes before feeding a
/// clipboard tool, so the two halves agree about what "installed" means).
fn command_in_path(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let path = dir.join(cmd);
                path.metadata()
                    .map(|m| m.is_file() && is_executable(&m))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

#[cfg(unix)]
fn is_executable(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &std::fs::Metadata) -> bool {
    true
}

/// A size an operator can read at a glance.
fn human_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let n = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if n < KIB * KIB {
        format!("{:.1} KiB", n / KIB)
    } else {
        format!("{:.1} MiB", n / (KIB * KIB))
    }
}

/// Standard base64 with padding. `jack-tui` keeps its own copy for OSC 52 and `jack-bridge` for its
/// wire; this crate depends on neither, so the read path carries the one function it needs.
#[must_use]
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Build a [`ComposerImage`] from a prepared payload.
#[must_use]
pub fn composer_image(label: String, prepared: Prepared) -> ComposerImage {
    ComposerImage {
        label,
        data: prepared.data,
        media_type: prepared.media_type,
        bytes: prepared.bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_type_comes_from_magic_not_the_name() {
        assert_eq!(
            detect_media_type(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(
            detect_media_type(b"\xff\xd8\xff\xe0rest"),
            Some("image/jpeg")
        );
        assert_eq!(detect_media_type(b"GIF89a...."), Some("image/gif"));
        assert_eq!(
            detect_media_type(b"RIFF\0\0\0\0WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(detect_media_type(b"just some text"), None);
        assert_eq!(detect_media_type(b""), None);
    }

    /// A short RIFF header is not a WebP — the tag is at offset 8 and must be bounds-checked.
    #[test]
    fn a_truncated_riff_header_is_not_a_webp() {
        assert_eq!(detect_media_type(b"RIFF"), None);
        assert_eq!(detect_media_type(b"RIFF\0\0\0\0WEB"), None);
    }

    #[test]
    fn base64_matches_the_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    /// A payload that fits travels whole and carries no note.
    #[test]
    fn a_small_image_is_attached_whole() {
        let bytes = b"\x89PNG\r\n\x1a\nsmall".to_vec();
        let size = bytes.len();
        let got = prepare(bytes, "image/png".to_string()).expect("fits");
        assert_eq!(got.media_type, "image/png");
        // Derived from the literal, not restated: a hand-counted number here only records how well
        // the author counted `\x89PNG\r\n\x1a\nsmall` (13), not what the code under test does.
        assert_eq!(got.bytes, size);
        assert!(got.note.is_none());
        assert_eq!(got.data, base64_encode(b"\x89PNG\r\n\x1a\nsmall"));
    }

    /// An over-target payload with no downscaler and past the hard cap is REFUSED, not attached —
    /// sending it would fail at the provider after the operator believed it had gone.
    #[test]
    fn an_oversize_image_with_no_downscaler_is_refused() {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(MAX_HARD_BYTES + 1, 0);
        let err = prepare(bytes, "image/png".to_string()).expect_err("refused");
        assert!(err.contains("too large"), "{err}");
    }

    #[test]
    fn human_bytes_reads_at_a_glance() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
    }

    /// A pasted PATH is only an attachment when the file really holds an image.
    #[test]
    fn a_pasted_path_detaches_on_content_and_ignores_the_suffix() {
        let dir = std::env::temp_dir().join(format!("jack-740-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.dat"); // deliberately not `.png`
        std::fs::write(&png, b"\x89PNG\r\n\x1a\npayload").unwrap();
        assert!(image_file_at(&png).is_some(), "content-typed image missed");

        let text = dir.join("notes.png"); // deliberately `.png`, but not an image
        std::fs::write(&text, b"these are words").unwrap();
        assert!(
            image_file_at(&text).is_none(),
            "text was attached as an image"
        );

        assert!(image_file_at(&dir.join("missing.png")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
