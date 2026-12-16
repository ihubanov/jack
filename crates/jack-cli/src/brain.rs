//! `/brain` — open the node's own brain view in a browser (#89).
//!
//! **Operator-specified, not observed.** The route is not hard-coded because it is not ours to
//! hard-code: the node is a separate binary and the view path has already moved once (the issue
//! says `/brain`; the shipped node serves `/ui/brain`, with the MRI mode at `/ui/mri`). So the
//! candidates are probed against the live node and the first that answers is the one opened —
//! verified at run time, per the issue.
//!
//! The node URL comes from [`crate::sage_node::live_node_url`], which asks the ownership question
//! (`docs/spec/sage/sage-ownership.md`): a foreign node answering on Jack's port is not opened,
//! and with memory off there is no view to show at all.
//!
//! **No token is printed.** The dashboard answers `/ui/*` unauthenticated (checked against the
//! bundled node: `200`, `<title>CEREBRUM — Your SAGE Brain`), so nothing has to be lifted out of
//! the transcript.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;

/// The view the command opens, most specific first.
///
/// `/ui/brain` is the brain view; `/ui/mri` is its 3D mode. Both are listed so a node that ships
/// one and not the other still opens something real instead of a 404.
pub const VIEW_PATHS: &[&str] = &["/ui/brain", "/ui/mri"];

/// The federation connections page `/links` opens (issue §2, the #866 alias).
pub const LINKS_PATHS: &[&str] = &["/ui/links", "/ui/federation"];

/// A browser to open the view with, honouring the same override the node does
/// (`SAGE_BROWSER_OPEN_BIN`), then the platform opener.
fn opener() -> Option<String> {
    if let Some(bin) = std::env::var("SAGE_BROWSER_OPEN_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(bin);
    }
    // `open` on macOS, `xdg-open` here. First one on PATH wins; both take the URL as an argument.
    ["xdg-open", "open"]
        .into_iter()
        .find(|bin| command_in_path(bin))
        .map(str::to_string)
}

/// Whether `cmd` is an executable file on `PATH`.
fn command_in_path(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(cmd);
                std::fs::metadata(&candidate).is_ok_and(|m| m.is_file())
            })
        })
        .unwrap_or(false)
}

/// Fetch `path` from the node, returning the status code, `None` on any transport failure.
///
/// Deliberately a bare std TCP request rather than the sage client: this runs once on a keystroke,
/// and the view is a GET with no body and no auth. Time-bounded so a wedged node cannot hang the
/// composer.
fn probe(base: &str, path: &str) -> Option<u16> {
    let authority = base.split("://").nth(1).unwrap_or(base);
    let authority = authority.trim_end_matches('/');
    let mut stream = TcpStream::connect(authority).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nAccept: text/html\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).ok()?;
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).ok()?;
    let line = String::from_utf8_lossy(&buf[..n]);
    // `HTTP/1.1 200 OK` — the code is the second token of the status line.
    line.split_whitespace().nth(1)?.parse().ok()
}

/// The first candidate path that answers `200` on `base`, or the first candidate if none does.
///
/// Falling back to the first candidate rather than failing keeps the command useful on a node that
/// serves the view behind a redirect, and the caller says which path it opened either way.
pub fn resolve_view(base: &str, candidates: &[&'static str]) -> &'static str {
    candidates
        .iter()
        .copied()
        .find(|path| probe(base, path) == Some(200))
        .unwrap_or(candidates.first().copied().unwrap_or("/ui/brain"))
}

/// What `/brain` reports: the line to show, one per outcome.
pub enum Opened {
    /// The URL was handed to a browser.
    Browser(String),
    /// There is no node to look at.
    NoNode,
    /// There is no browser to open.
    NoBrowser(String),
    /// The opener itself failed.
    Failed(String, String),
}

impl Opened {
    /// The one-line reply for the transcript.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Browser(url) => format!("opened {url}"),
            Self::NoNode => "no live node to open (memory is off, or the node is down)".into(),
            Self::NoBrowser(url) => {
                format!("no browser opener found; the view is at {url}")
            }
            Self::Failed(url, why) => format!("could not open {url}: {why}"),
        }
    }
}

/// Open `candidates` (see [`VIEW_PATHS`] / [`LINKS_PATHS`]) against Jack's live node.
///
/// The URL is resolved and verified before a browser is asked for it, so a stale route on a newer
/// node surfaces as the fallback that answers rather than as a 404 in the user's window.
pub fn open(candidates: &[&'static str]) -> Opened {
    let Some(base) = crate::sage_node::live_node_url() else {
        return Opened::NoNode;
    };
    let url = format!(
        "{}{}",
        base.trim_end_matches('/'),
        resolve_view(&base, candidates)
    );
    let Some(bin) = opener() else {
        return Opened::NoBrowser(url);
    };
    match Command::new(&bin)
        .arg(&url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(_) => Opened::Browser(url),
        Err(err) => Opened::Failed(url, err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brain_view_is_the_first_candidate_and_mri_is_the_fallback() {
        // Order is the contract: the view, then its 3D mode.
        assert_eq!(VIEW_PATHS[0], "/ui/brain");
        assert_eq!(VIEW_PATHS[1], "/ui/mri");
    }

    #[test]
    fn links_prefers_the_connections_page() {
        assert_eq!(LINKS_PATHS[0], "/ui/links");
    }

    #[test]
    fn an_unreachable_node_falls_back_to_the_first_candidate() {
        // Port 1 has nothing on it, so every probe fails and the fallback is exercised.
        assert_eq!(resolve_view("http://127.0.0.1:1", VIEW_PATHS), "/ui/brain");
        assert_eq!(resolve_view("http://127.0.0.1:1", LINKS_PATHS), "/ui/links");
    }

    #[test]
    fn a_failed_resolve_reports_the_reason_and_the_url() {
        let line = Opened::Failed("http://x/ui/brain".into(), "boom".into()).message();
        assert!(line.contains("http://x/ui/brain"), "url is named: {line}");
        assert!(line.contains("boom"), "cause is named: {line}");
    }

    #[test]
    fn no_node_says_so_rather_than_naming_a_url() {
        assert!(Opened::NoNode.message().contains("no live node"));
    }

    #[test]
    fn a_missing_browser_still_tells_the_user_where_the_view_is() {
        let line = Opened::NoBrowser("http://x/ui/brain".into()).message();
        assert!(line.contains("http://x/ui/brain"), "{line}");
    }
}
