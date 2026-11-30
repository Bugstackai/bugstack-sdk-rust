# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability, please report it responsibly:

**Email:** security@bugstack.ai

Please do **not** open a public GitHub issue for security vulnerabilities.

We will respond within 48 hours.

## Supported Versions

| Version | Supported |
|---------|-----------|
| 1.x     | Yes       |

## Security Design

- One HTTP dependency (`ureq` with rustls); the `axum` feature adds the axum and tower traits.
- What is sent: a panic's message and backtrace, or an error's type, message and source chain, and for a
  request its route template, method and status. Never the URL, headers,
  cookies, the request body, the client's address or any user data.
- `before_send` lets you change or drop every event before it leaves your app.
- Without an API key nothing is sent.
- The SDK never panics into your program.
- The default endpoint is HTTPS.
