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

Only devices with the room code can join, and people must accept a warning first.

A room is for people who trust each other. Programs from other devices in the room run under your own Windows account and are not sandboxed: they can open your files and use your network. While one of your programs runs on another device, that device can read this one's files, except Windows' own, known places for passwords and keys, and personal folders the program does not work in.