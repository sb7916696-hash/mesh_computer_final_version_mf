# Security Policy

## Supported Versions

| Version | Supported |
|---|---|
| 0.1.x (main) | Yes |

## Reporting a Vulnerability

Please report security issues privately via email to the maintainers rather than opening a public issue. Include:

- Affected component and version
- Reproduction steps or proof of concept
- Impact assessment

We aim to acknowledge within 72 hours and provide a fix or mitigation within 30 days for critical issues.

## Scope

In scope: mesh-daemon, mesh-cli, crates/*, discovery/pairing, transport security, storage.

Out of scope: third-party sidecars (Ollama, Prima.cpp, etc.), OS-level vulnerabilities, physical access.

## Security Defaults

Mesh-Compute ships secure defaults: authenticated workers required, user consent required, untrusted execution disabled. Do not disable these in production without review.