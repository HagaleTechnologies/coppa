# Security Policy

## Supported versions

Coppa is at an early (0.x) stage. Security fixes are applied to the latest
`main`; there are no separately maintained release branches yet.

| Version          | Supported |
|------------------|-----------|
| `main` (latest)  | ✅        |
| older commits    | ❌        |

## Reporting a vulnerability

**Please do not report security issues in public GitHub issues.**

Report vulnerabilities privately using GitHub's **"Report a vulnerability"**
button under this repository's **Security** tab (Security → Advisories). This
keeps the report private until a fix is available.

> Maintainer note: this requires *Private vulnerability reporting* to be enabled
> in **Settings → Code security and analysis**. If the button is not visible,
> open a minimal public issue asking for a private contact channel — **without
> any details** — and we'll follow up.

## Scope

Coppa is a **reference implementation**, not a hardened production modem. The
most security-relevant surfaces are:

- The host servers in `coppa-host` (VARA-style TCP, ARDOP, WebSocket, KISS datagram, AFSK TNC and AGWPE). These
  default to binding `127.0.0.1`. In `coppad`, `[host] bind_address` sets the
  address of the VARA-style, ARDOP and OFDM KISS ports. The WebSocket listener
  uses `[host] websocket_bind_address` when it is set, else `bind_address`
  (COP-303), so the dashboard can be reached from the LAN while the
  unauthenticated ports stay on loopback. A config that sets only
  `bind_address = "0.0.0.0"` still exposes every enabled listener. The packet
  TNC's AFSK KISS and AGWPE ports use its own `--bind-address` (default
  loopback); it has no WebSocket listener. The WebSocket server requires a shared-secret
  token (`[host] websocket_token`) on every handshake and refuses browser pages
  whose origin is not in `[host] websocket_allowed_origins` (COP-53). Over
  plain `ws://` that token crosses the network in clear text; there is no TLS. The
  VARA-style ports, the ARDOP ports, both KISS ports (OFDM datagrams 8100, AFSK TNC 8001) and the AGWPE port have **no authentication**. Loopback
  binding stops other hosts, not local processes. Each of these ports closes a
  connection that starts like a web request, so a page in the operator's
  browser cannot reach them (COP-269). Exposing any of them on a network is at
  the operator's risk.
- The C FFI in `coppa-ffi`.
- The frame/decode path, which parses untrusted over-the-air data.

Gated CI fuzzes production over-the-air parsers and the KISS, AGWPE, VARA, ARDOP and WebSocket/dashboard host-port parsers; see `fuzz/README.md`.

Reports against these surfaces are especially welcome.

## What to expect

This is a small, volunteer-maintained project, so response is best-effort. We
will acknowledge valid reports, work on a fix, and credit you in the disclosure
unless you prefer otherwise.
