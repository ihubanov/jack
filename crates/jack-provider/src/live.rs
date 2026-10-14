//! The **live HTTP transport** for [`AnthropicWire`](crate::AnthropicWire) (issue #27; plan §6.1).
//!
//! [`ReqwestTransport`] implements [`Transport`] over `reqwest` + `rustls`, so the adapter
//! streams a real turn against the gateway at `JACK_BASE_URL` (the legacy `ANTHROPIC_BASE_URL`
//! fallback was removed — #153 class 2).
//!
//! ## Why a dedicated thread
//!
//! [`Transport::send`] is **synchronous** — it returns a reader the adapter decodes frame by
//! frame — while `reqwest` is async, and the agent loop already runs inside a `tokio`
//! runtime. Calling `block_on` there would panic, so the request runs on its own thread with
//! its own current-thread runtime and streams the response body into a channel-backed reader.
//! Setup failures (connect, non-2xx) are reported back before the reader is returned; a
//! mid-stream failure surfaces as an `io::Error` from the reader, which the decoder maps to a
//! [`ProviderError`](crate::ProviderError).

use std::io::{self, BufRead, Read};
use std::sync::mpsc::{self, Receiver};

use crate::wire::{AnthropicWire, Transport, WireRequest};
use crate::ProviderError;

/// A [`Transport`] that speaks HTTP to the Anthropic Messages endpoint via `reqwest`.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Build a transport with a default `reqwest` client (rustls).
    ///
    /// # Errors
    ///
    /// [`ProviderError::Transport`] if the client cannot be constructed.
    pub fn new() -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .build()
            .map_err(|e| ProviderError::Transport(format!("reqwest client: {e}")))?;
        Ok(Self { client })
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        let client = self.client.clone();
        let request = request.clone();
        let (body_tx, body_rx) = mpsc::channel::<io::Result<Vec<u8>>>();
        // Reports the setup outcome (headers received / connect failed) back to this thread.
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), ProviderError>>();

        std::thread::spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(ProviderError::Transport(format!("runtime: {e}"))));
                    return;
                }
            };
            runtime.block_on(async move {
                let mut builder = client.request(reqwest::Method::POST, &request.url);
                for (name, value) in &request.headers {
                    builder = builder.header(name.as_str(), value.as_str());
                }
                let resp = match builder.body(request.body.clone()).send().await {
                    Ok(resp) => resp,
                    Err(e) => {
                        let _ = ready_tx.send(Err(ProviderError::Transport(e.to_string())));
                        return;
                    }
                };
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    let _ = ready_tx.send(Err(ProviderError::Transport(format!(
                        "HTTP {status}: {body}"
                    ))));
                    return;
                }
                // Headers are in; the reader may now be handed out and stream the body.
                let _ = ready_tx.send(Ok(()));

                let mut resp = resp;
                loop {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            if body_tx.send(Ok(chunk.to_vec())).is_err() {
                                break; // reader dropped; stop reading
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = body_tx.send(Err(io::Error::other(e.to_string())));
                            break;
                        }
                    }
                }
            });
        });

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Box::new(ChannelReader::new(body_rx))),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(ProviderError::Transport(
                "transport thread exited before responding".into(),
            )),
        }
    }
}

impl AnthropicWire {
    /// Build the live provider: the `JACK_BASE_URL` chain (plan §4.4) plus a real
    /// `reqwest`+`rustls` transport.
    ///
    /// This is the **startup preconnect** call site of the client-level egress guard (#102): when
    /// the base URL is denylisted, the observed short-form refusal
    /// `[local-only] Blocked egress <url> (apiPreconnect:HEAD)` is written to stderr — then the
    /// constructor still succeeds, so the inference call reaches [`AnthropicWire::stream`] and is
    /// refused in turn with the long form (the reference emits both, in this order). The guard
    /// opens no socket; an allowed host emits nothing here.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] if the variable is unset/empty; [`ProviderError::Transport`]
    /// if the HTTP client cannot be constructed.
    pub fn live_from_env() -> Result<Self, ProviderError> {
        let wire = Self::from_env(Box::new(ReqwestTransport::new()?))?;
        if let Some(line) = wire.preconnect() {
            eprintln!("{line}");
        }
        Ok(wire)
    }
}

/// A [`BufRead`] over a channel of body chunks: the bridge from the async response to the
/// adapter's synchronous SSE decoder. `Ok(empty)` (sender dropped) is EOF.
struct ChannelReader {
    rx: Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
    done: bool,
}

impl ChannelReader {
    fn new(rx: Receiver<io::Result<Vec<u8>>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
            done: false,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for ChannelReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.pos >= self.buf.len() {
            if self.done {
                return Ok(&[]);
            }
            match self.rx.recv() {
                Ok(Ok(chunk)) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Ok(Err(e)) => {
                    self.done = true;
                    return Err(e);
                }
                Err(_) => {
                    self.done = true;
                    return Ok(&[]);
                }
            }
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, amt: usize) {
        self.pos = (self.pos + amt).min(self.buf.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::AnthropicWire;
    use crate::{ContentBlock, Provider, Request, StopReason, TurnAssembler};
    use std::io::Write;
    use std::net::TcpListener;

    const TEXT_TURN: &str =
        include_str!("../../../conformance/fixtures/provider/sse-text-turn.sse");

    /// Serve one HTTP response with `body` as the SSE payload, on a background thread; return
    /// the bound address. A real TCP round-trip — no external egress.
    fn serve_once(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        });
        format!("http://{addr}")
    }

    #[test]
    fn reqwest_transport_streams_a_live_turn_over_tcp() {
        let base_url = serve_once(TEXT_TURN);
        let wire =
            AnthropicWire::with_transport(base_url, Box::new(ReqwestTransport::new().unwrap()));
        let request = Request {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            max_tokens: 16,
            stream: true,
            effort: None,
        };

        // The returned stream polls the channel reader synchronously, so a runtime drives it.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let turn = rt.block_on(async {
            let mut stream = wire.stream(request).unwrap();
            let mut asm = TurnAssembler::new();
            while let Some(frame) = futures_util::StreamExt::next(&mut stream).await {
                asm.push(&frame.unwrap());
            }
            asm.finish()
        });

        assert_eq!(turn.stop_reason, Some(StopReason::EndTurn));
        assert_eq!(turn.blocks, vec![ContentBlock::Text { text: "ok".into() }]);
    }

    #[test]
    fn non_success_status_is_a_setup_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut request = [0u8; 8192];
            let _ = sock.read(&mut request);
            let _ = sock.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom");
        });

        let transport = ReqwestTransport::new().unwrap();
        let wire = AnthropicWire::with_transport(format!("http://{addr}"), Box::new(transport));
        let request = Request {
            model: "m".into(),
            system: None,
            messages: vec![],
            tools: vec![],
            max_tokens: 16,
            stream: true,
            effort: None,
        };
        let err = match wire.stream(request) {
            Ok(_) => panic!("expected a setup error, got a stream"),
            Err(e) => e,
        };
        assert!(matches!(err, ProviderError::Transport(_)), "got {err:?}");
    }
}
