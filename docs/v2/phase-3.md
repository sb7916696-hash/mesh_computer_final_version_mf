# Mesh-Compute v2 — Phase 3: Scheduler v2 & Discrete-Event Simulator

## Design Notes
- **Scheduler v2 (`crates/mesh-algorithms`):**
  - `v2_scheduler.rs`: Pure `O(N log N)` `filter -> score -> reserve -> confirm` pipeline with class-specific §10.4 weights and seeded `ChaCha8Rng` power-of-two-choices tie-breaking.
  - `ledger.rs`: Multi-dimensional `ResourceLedger` with 10 s tentative reservations and 15 s leases.
  - `cost_model.rs`: `T_total = T_wait + T_stage + T_compute + T_return`, owner-impact penalty, 30 s residency / max-2-migration hysteresis, and 3-heartbeat staleness guard.
  - `drf.rs`, `backfill.rs`, `preemption.rs`, `gang.rs`, `phi_accrual.rs`: Weighted DRF fairness, EASY backfill with +1 tier/60 s aging, HTCondor-inspired owner-first `START`/`SUSPEND`/`PREEMPT`/`KILL`, all-or-nothing gang reservations, and phi-accrual failure detection (`phi=8` suspect, `phi=12` dead).
- **Simulator (`crates/mesh-sim`):** Deterministic discrete-event replay (`engine.rs`, `trace.rs`) comparing Scheduler v2 against the v1 lowest-`estimated_ms` baseline.

## Observed Measurements & Verification
- `cargo test -p mesh-algorithms`: **57 unit tests + 5 `proptest` property tests (`v2_properties.rs`) passed** (`prop_never_overcommit_any_dimension`, `prop_task_never_granted_to_two_nodes_simultaneously`, `prop_aging_prevents_starvation`, `prop_drf_shares_converge`, `prop_placement_is_deterministic_for_seed`).
- `cargo test -p mesh-sim -- --nocapture` (`mixed-contested-seed-2026`, 36 tasks):
  - **Scheduler v2:** `completed 36/36, mean=16456.4ms, p95=31803ms, mean_wait=3524.4ms, util=0.214, jain=1.000, preempts=9, owner_disruptions=0`
  - **Baseline v1:** `completed 36/36, mean=18061.5ms, p95=78808ms, mean_wait=921.3ms, util=0.211, jain=1.000, preempts=0, owner_disruptions=2`
- `cargo clippy -p mesh-sim -- -D warnings`: **0 warnings, 0 errors**.

## Known Issues / Open Items
- `apps/mesh-daemon` still retains the v1 `Scheduler` facade for backward-compatible REST/gRPC flows; full cutover to `v2_scheduler::place` is gated behind cluster-wide `NodeAd` rollout.
