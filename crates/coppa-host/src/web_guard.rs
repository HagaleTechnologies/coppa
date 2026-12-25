//! Refuse host-port connections that start like a web request (COP-269).
//!
//! A web page in the operator's own browser can send a no-CORS `POST` to any
//! local TCP port. The VARA-style, ARDOP, KISS and AGWPE ports have no
//! password, so before this guard they read such a request as host traffic,
//! and a body line like `TUNE 1` keyed the transmitter.
//!
//! [`WebGuard`] wraps the read side of a connection and looks at its first
//! bytes only. An HTTP request line starts with a method token and a space
//! (RFC 9112 section 3). Without the server's permission a browser sends only
//! `GET`, `HEAD` or `POST` (the Fetch standard's CORS-safelisted methods), and
//! it asks for any other method with an `OPTIONS` preflight first. An
//! `https://` URL sends a TLS handshake record, which starts `0x16 0x03`.
//! A connection that starts with one of those is closed with one warning and
//! no reply. Every other connection passes through byte for byte.
//!
//! The guard never waits on a timer: a host that connects and stays silent is
//! normal. It decides from at most [`DECIDE_BYTES`] bytes, however the client
//! splits them across TCP reads, and it never looks at a later byte.

use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use tokio::io::{AsyncRead, ReadBuf};

/// The request-line starts a browser can send without the server's
/// permission. Matched at byte 0, case-sensitive, with the space.
const METHODS: [&[u8]; 4] = [b"GET ", b"HEAD ", b"POST ", b"OPTIONS "];

/// The most bytes [`classify`] needs: the longest entry in [`METHODS`].
const DECIDE_BYTES: usize = 8;

/// What a refused connection looked like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WebKind {
    /// An HTTP request line for a browser method.
    Http,
    /// A TLS handshake record.
    Tls,
}

impl WebKind {
    /// The `kind` field of the warning.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Http => "HTTP",
            Self::Tls => "TLS",
        }
    }
}

/// [`classify`]'s ruling on the first bytes of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Host traffic: hand every byte to the reader.
    Pass,
    /// Still a prefix of something refused: read more first.
    NeedMore,
    /// A web request: close the connection.
    Refuse(WebKind),
}

/// Rule on the first bytes of a connection.
///
/// Always returns [`Verdict::Pass`] or [`Verdict::Refuse`] once `first` holds
/// [`DECIDE_BYTES`] bytes.
pub(crate) fn classify(first: &[u8]) -> Verdict {
    match first {
        [] | [0x16] => return Verdict::NeedMore,
        [0x16, 0x03, ..] => return Verdict::Refuse(WebKind::Tls),
        _ => {}
    }
    let mut undecided = false;
    for method in METHODS {
        let n = first.len().min(method.len());
        if first[..n] == method[..n] {
            if first.len() >= method.len() {
                return Verdict::Refuse(WebKind::Http);
            }
            undecided = true;
        }
    }
    if undecided {
        Verdict::NeedMore
    } else {
        Verdict::Pass
    }
}

/// Where a [`WebGuard`] is in its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Reading the first bytes into `held`.
    Deciding,
    /// Ruled in: handing over `held[pos..len]` before reading again.
    Replaying(usize),
    /// Ruled in and replayed: every read goes straight to the inner reader.
    Passed,
    /// Ruled out: every read fails.
    Refused,
}

/// An [`AsyncRead`] that refuses a connection whose first bytes are a web
/// request, and otherwise passes every byte through unchanged.
///
/// A refusal logs one warning and returns an
/// [`io::ErrorKind::PermissionDenied`] error from this read and every later
/// one. Each host port already ends its read loop on a read error, which
/// closes the connection.
pub(crate) struct WebGuard<R> {
    inner: R,
    port: &'static str,
    peer: Option<SocketAddr>,
    held: [u8; DECIDE_BYTES],
    len: usize,
    state: State,
}

impl<R> WebGuard<R> {
    /// Guard `inner`, the read side of a connection from `peer` to the host
    /// port named `port` (the warning's `port` field).
    pub(crate) fn new(inner: R, port: &'static str, peer: Option<SocketAddr>) -> Self {
        Self {
            inner,
            port,
            peer,
            held: [0; DECIDE_BYTES],
            len: 0,
            state: State::Deciding,
        }
    }

    fn refuse(&mut self, kind: WebKind) -> io::Error {
        self.state = State::Refused;
        // Never log request bytes: a request target can carry a token.
        let peer = self
            .peer
            .map_or_else(|| "unknown".to_string(), |peer| peer.to_string());
        tracing::warn!(
            port = self.port,
            kind = kind.as_str(),
            peer = %peer,
            "Refused a web request; closing the connection"
        );
        refused()
    }
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "web request refused")
}

impl<R: AsyncRead + Unpin> AsyncRead for WebGuard<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            match this.state {
                State::Passed => return Pin::new(&mut this.inner).poll_read(cx, buf),
                State::Refused => return Poll::Ready(Err(refused())),
                State::Replaying(pos) => {
                    let rest = &this.held[pos..this.len];
                    let n = rest.len().min(buf.remaining());
                    buf.put_slice(&rest[..n]);
                    let pos = pos + n;
                    this.state = if pos == this.len {
                        State::Passed
                    } else {
                        State::Replaying(pos)
                    };
                    return Poll::Ready(Ok(()));
                }
                State::Deciding => {
                    if buf.remaining() == 0 {
                        return Poll::Ready(Ok(()));
                    }
                    let mut first = ReadBuf::new(&mut this.held[this.len..]);
                    ready!(Pin::new(&mut this.inner).poll_read(cx, &mut first))?;
                    let n = first.filled().len();
                    if n == 0 {
                        // End of stream before a ruling: hand over what is
                        // held, then the end of stream.
                        if this.len == 0 {
                            this.state = State::Passed;
                            return Poll::Ready(Ok(()));
                        }
                        this.state = State::Replaying(0);
                        continue;
                    }
                    this.len += n;
                    match classify(&this.held[..this.len]) {
                        Verdict::Refuse(kind) => return Poll::Ready(Err(this.refuse(kind))),
                        Verdict::Pass => this.state = State::Replaying(0),
                        // `classify` always rules on a full buffer; pass
                        // rather than read into an empty slice.
                        Verdict::NeedMore if this.len == DECIDE_BYTES => {
                            this.state = State::Replaying(0);
                        }
                        Verdict::NeedMore => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use tokio::io::AsyncReadExt;

    enum Step {
        Data(Vec<u8>),
        Pending,
        Eof,
    }

    /// A reader that yields a scripted sequence of reads.
    struct Scripted {
        steps: VecDeque<Step>,
        reads: usize,
    }

    impl Scripted {
        fn new(steps: Vec<Step>) -> Self {
            Self {
                steps: steps.into(),
                reads: 0,
            }
        }
    }

    impl AsyncRead for Scripted {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            this.reads += 1;
            match this.steps.pop_front() {
                None | Some(Step::Eof) => Poll::Ready(Ok(())),
                Some(Step::Pending) => {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
                Some(Step::Data(mut data)) => {
                    let n = data.len().min(buf.remaining());
                    buf.put_slice(&data[..n]);
                    if n < data.len() {
                        this.steps.push_front(Step::Data(data.split_off(n)));
                    }
                    Poll::Ready(Ok(()))
                }
            }
        }
    }

    fn guard(steps: Vec<Step>) -> WebGuard<Scripted> {
        WebGuard::new(Scripted::new(steps), "test", None)
    }

    fn whole(bytes: &[u8]) -> Vec<Step> {
        vec![Step::Data(bytes.to_vec())]
    }

    fn byte_by_byte(bytes: &[u8]) -> Vec<Step> {
        bytes.iter().map(|&b| Step::Data(vec![b])).collect()
    }

    async fn assert_refused(steps: Vec<Step>, what: &str) {
        let mut guard = guard(steps);
        let mut buf = [0u8; 64];
        let err = guard
            .read(&mut buf)
            .await
            .expect_err(&format!("{what} was not refused"));
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{what}");
    }

    async fn assert_passes(steps: Vec<Step>, expected: &[u8], what: &str) {
        let mut guard = guard(steps);
        let mut out = Vec::new();
        guard
            .read_to_end(&mut out)
            .await
            .unwrap_or_else(|e| panic!("{what} was refused: {e}"));
        assert_eq!(out, expected, "{what}");
    }

    const TLS_HELLO: [u8; 6] = [0x16, 0x03, 0x01, 0x00, 0x20, 0x01];

    fn requests() -> Vec<Vec<u8>> {
        let mut requests: Vec<Vec<u8>> = METHODS
            .iter()
            .map(|method| {
                let mut request = method.to_vec();
                request.extend_from_slice(b"/ HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\nTUNE 1\r");
                request
            })
            .collect();
        requests.push(TLS_HELLO.to_vec());
        requests
    }

    #[test]
    fn classify_rules_on_the_first_bytes() {
        assert_eq!(classify(b""), Verdict::NeedMore);
        assert_eq!(classify(&[0x16]), Verdict::NeedMore);
        assert_eq!(classify(&[0x16, 0x03]), Verdict::Refuse(WebKind::Tls));
        assert_eq!(classify(&[0x16, 0x02]), Verdict::Pass);
        assert_eq!(classify(b"G"), Verdict::NeedMore);
        assert_eq!(classify(b"OPTIONS"), Verdict::NeedMore);
        assert_eq!(classify(b"OPTIONS "), Verdict::Refuse(WebKind::Http));
        assert_eq!(classify(b"OPTIONZ"), Verdict::Pass);
        assert_eq!(classify(b"GET "), Verdict::Refuse(WebKind::Http));
        assert_eq!(classify(b"HEAD "), Verdict::Refuse(WebKind::Http));
        assert_eq!(classify(b"POST /"), Verdict::Refuse(WebKind::Http));
        assert_eq!(classify(b"CONNECT"), Verdict::Pass);
        assert_eq!(classify(b"post "), Verdict::Pass);
        assert_eq!(WebKind::Http.as_str(), "HTTP");
        assert_eq!(WebKind::Tls.as_str(), "TLS");
    }

    #[test]
    fn classify_always_rules_on_a_full_buffer() {
        // Every 8-byte string that starts with a refused prefix still gets a
        // ruling, so the guard never reads into an empty slice.
        for method in METHODS {
            let mut first = method.to_vec();
            first.resize(DECIDE_BYTES, b'x');
            assert_ne!(classify(&first), Verdict::NeedMore, "{first:?}");
            let mut near = method[..method.len() - 1].to_vec();
            near.resize(DECIDE_BYTES, b'x');
            assert_ne!(classify(&near), Verdict::NeedMore, "{near:?}");
        }
    }

    #[tokio::test]
    async fn refuses_each_browser_method_and_tls_at_byte_zero() {
        for request in requests() {
            let what = String::from_utf8_lossy(&request).into_owned();
            assert_refused(whole(&request), &what).await;
        }
    }

    #[tokio::test]
    async fn refuses_a_method_split_at_every_byte_across_reads() {
        for request in requests() {
            let prefix_len = if request[0] == 0x16 {
                2
            } else {
                request.iter().position(|&b| b == b' ').unwrap() + 1
            };
            for k in 1..prefix_len {
                let steps = vec![
                    Step::Data(request[..k].to_vec()),
                    Step::Data(request[k..].to_vec()),
                ];
                let what = format!("{:?} split at {k}", String::from_utf8_lossy(&request));
                assert_refused(steps, &what).await;
            }
            let what = format!("{:?} byte by byte", String::from_utf8_lossy(&request));
            assert_refused(byte_by_byte(&request), &what).await;
        }
    }

    #[tokio::test]
    async fn passes_host_traffic_that_shares_a_prefix() {
        let mut agwpe = vec![0u8; 36];
        agwpe[4] = b'R';
        let inputs: Vec<Vec<u8>> = vec![
            b"CONNECT W5AU K7XYZ\r".to_vec(),
            b"post 1\r".to_vec(),
            b"POSTX\r".to_vec(),
            b"GET\r".to_vec(),
            b"PO\r".to_vec(),
            vec![0x16, 0x02, 0x01, 0x00],
            b"\xC0\x00web-page-datagram\xC0".to_vec(),
            agwpe,
            b"\x00\x05hello".to_vec(),
        ];
        for input in inputs {
            let what = format!("{:?}", String::from_utf8_lossy(&input));
            assert_passes(whole(&input), &input, &what).await;
            assert_passes(
                byte_by_byte(&input),
                &input,
                &format!("{what} byte by byte"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn checks_only_the_first_bytes_of_a_connection() {
        let input = b"MYCALL N0CALL\rPOST / HTTP/1.1\r\n\r\nTUNE 1\r";
        assert_passes(whole(input), input, "legal first line").await;
        let steps = vec![
            Step::Data(b"MYCALL N0CALL\r".to_vec()),
            Step::Data(b"POST / HTTP/1.1\r\n\r\nTUNE 1\r".to_vec()),
        ];
        assert_passes(steps, input, "legal first line, then a request").await;
    }

    #[tokio::test]
    async fn eof_while_undecided_hands_over_the_held_bytes() {
        let mut guard = guard(vec![Step::Data(b"PO".to_vec()), Step::Eof]);
        let mut buf = [0u8; 64];
        let n = guard.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"PO");
        assert_eq!(guard.read(&mut buf).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn holds_undecided_bytes_across_a_pending_read() {
        assert_refused(
            vec![
                Step::Data(b"P".to_vec()),
                Step::Pending,
                Step::Data(b"OST / ".to_vec()),
            ],
            "P, pending, OST /",
        )
        .await;
        assert_passes(
            vec![
                Step::Data(b"P".to_vec()),
                Step::Pending,
                Step::Data(b"ING\r".to_vec()),
            ],
            b"PING\r",
            "P, pending, ING",
        )
        .await;
    }

    #[tokio::test]
    async fn refusal_is_sticky() {
        let mut guard = guard(whole(b"POST / HTTP/1.1\r\n\r\nTUNE 1\r"));
        let mut buf = [0u8; 64];
        let first = guard.read(&mut buf).await.unwrap_err();
        assert_eq!(first.kind(), io::ErrorKind::PermissionDenied);
        let reads = guard.inner.reads;
        let second = guard.read(&mut buf).await.unwrap_err();
        assert_eq!(second.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(guard.inner.reads, reads, "a refused guard read its socket");
    }

    #[tokio::test]
    async fn small_caller_buffers_get_every_held_byte() {
        // A reader with a 1-byte buffer still sees the held bytes in order.
        let input = b"PING\r";
        let mut guard = guard(whole(input));
        let mut out = Vec::new();
        let mut one = [0u8; 1];
        loop {
            let n = guard.read(&mut one).await.unwrap();
            if n == 0 {
                break;
            }
            out.push(one[0]);
        }
        assert_eq!(out, input);
    }
}
