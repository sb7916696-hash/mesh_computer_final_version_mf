# Threat Model

Mesh-Compute operates a decentralized LAN compute fabric. This document identifies assets, threats, and mitigations.

## Assets

- Node identity keys and cluster certificates
- Task inputs/outputs and artifacts (may contain sensitive data)
- Telemetry and scheduling decisions
- SQLite node database
- Pairing verifier secrets

## Trust Boundaries

1. LAN network (untrusted by default; nodes must authenticate)
2. Cluster membership (authenticated nodes only)
3. Task execution sandbox (worker runs submitter code)
4. LLM harness loopback proxy

## Threats & Mitigations

| Threat | Impact | Mitigation |
|---|---|---|
| Rogue node joins cluster | High | 6-digit pairing with verifier hash + fingerprint; `require_authenticated_workers` |
| Task data exfiltration by worker | High | User consent gate; `allow_untrusted_execution=false` default; artifact SHA-256 integrity |
| Man-in-the-middle on control plane | High | gRPC over TLS; certificate pinning via fingerprint |
| Malicious task payload | Medium | Capability-based eligibility; sandboxed runtimes (WASM); resource quotas |
| Denial of service (resource exhaustion) | Medium | Pressure thresholds + hysteresis; lease expiry; max retries |
| Replay / duplicate execution | Medium | Idempotency keys; fencing tokens on leases |
| Data at rest exposure | Medium | Per-node DB; OS-level permissions; no secrets in tasks by default |
| Sidecar compromise | Low-Medium | Sidecars optional, isolated processes, no core trust |

## Out of Scope

- Physical access to nodes
- Compromised OS / root on a node
- Internet-facing deployment (LAN only)

## Security Defaults

- `require_authenticated_workers = true`
- `require_user_consent = true`
- `allow_untrusted_execution = false`