# Executable control client and cancellation registry

The development client performs real authenticated HTTP polls, signs each poll with the existing wallet, verifies the nonce-bound response against a separately approved server signer, and persists the accepted signed state before returning it to a supervisor. Freshness uses a monotonic timer; a saved state is never permission to start. It disallows redirects and non-HTTPS production origins. Local loopback is fixture-only. No keys are persisted by this module.

Maintenance requires a fresh signed maintenanceGranted flag derived by the backend from authoritative idle checks, in addition to the local drain. This flag is signed but not a durable state revision; it must never be treated as valid after restart.

The cancellation registry matches the complete original attempt binding. A stale cancellation cannot affect a replacement attempt. The caller observes a cancellation token in retrieval/stream/generation loops. Whole-worker stop is only a permitted action for an owned, dedicated single-slot process with no unrelated active work; a shared engine needs certified exact-request abort or fence-and-drain. The action must be enforced under the real supervisor's synchronization before admitting more work.

These modules remain development-gated. Production control routes, task envelope and signature integration, actual per-request runtime cancellation, lease recovery/settlement, real signed provisioning and OS supervisor wiring still require end-to-end integration. No change to legacy release behavior.
