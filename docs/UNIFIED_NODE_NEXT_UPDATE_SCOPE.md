# Unified node — next update scope

Recorded 2026-12-11. Development requirements only; no release version, production activation or migration is authorized by this document.

## Recovered release commitments

On December 1, 2026, Jeff requested one coordinated next-build patch for "Hardware-aware context allocation", "Automatic idle model provisioning", and "End-to-end task cancellation". These were explicitly deferred again during December 2 Linux v1.8.1 parity and automatic-update work. Keep the existing released software and the UI unchanged until a new candidate passes qualification.

Remote model management was also discussed on November 26 and December 1–2. November's installed/certified-model migration work is not the same as provisioning a newly approved, not-yet-installed model. December 1 discussion identified no dedicated authenticated remote restart mechanism at that time. On December 11 Jeff reconfirmed backend control of nodes for manifest/model updates and for malfunctioning nodes that could harm the network.

The December 6 adaptive reasoning fix is already in this development branch's ancestry; preserve it rather than implement it twice. Separate historical follow-up: benchmark Gemma 4 thinking behavior (November 25); this is an evaluation item, not an instruction to switch models or disable complex reasoning.

## Required workstreams for the next unified release

### A. Backend-directed node management (reconfirmed December 11)

Design a narrowly scoped, authenticated, auditable control protocol, reusing existing task/heartbeat authorization and OS supervisors. Proposed operations: drain, suspend/quarantine, refresh signed model registry, controlled worker restart, and authorized resume. No arbitrary shell execution or host shutdown.

- Backend withdraws assignment eligibility atomically when suspending/quarantining a node. Do not rely on a misbehaving worker to comply; fence obsolete attempts/results.
- Distinguish graceful maintenance (finish current authorized work; accept no new work) from emergency isolation (stop affected execution; safely recover or settle in-flight attempts). Avoid disrupting other work unnecessarily.
- Separate server admission, local provider desired state, and actual worker state. A backend resume cannot override a user's STOP preference. Persist suspension across app/supervisor restart and prevent restart loops.
- Commands must be scoped to authenticated node identity, authorized server operators, unique command IDs and monotonic control state; reject replay/stale commands and log acknowledgments, actual completion or error. Do not report a stopped/unreachable node as successfully restarted merely because a command was sent.
- Keep a minimal authenticated supervisor/control path alive when stopping only inference execution, if supported and locally permitted. No promise to start a powered-off or disconnected computer.
- Do not repurpose HTTP 426 mandatory app-update handling as a general remote-control mechanism.
- Validate control-plane recovery, offline/reconnect, local STOP precedence, persistence, expired/duplicate commands, backend assignment fences, and rejection of stale result submissions.

### B. Automatic idle model provisioning

Extend existing signed registry refresh and installed/certified-model migration rather than replace them.

- Discover newly approved compatible model/runtime packages without a manual application restart; support backend-directed refresh plus bounded periodic refresh.
- Check manifest signature, approved artifact identity/digests, OS/architecture/runtime support, licenses, available memory/disk and compatibility before downloading. Existing runtime capabilities still govern which models can be provisioned; unsupported model architectures may require an app/runtime update.
- Stage resumable downloads without destroying the last known-good approved model. Withdraw assignments and switch only when safe/idle, then verify, load, certify and advertise the exact runtime/model/quantization combination.
- On failure, safely retain or restore a still-approved prior model, otherwise stay unavailable. Respect signed retirement policy; do not silently restore a revoked model or advertise uncertified capabilities.
- Avoid synchronized fleet downloads; bound retry, disk and network use. Preserve local STOP.
- Test new manifest entry, missing model, corrupted artifact, interrupted download, insufficient disk/memory, idle vs busy behavior, rollback, retirement, and no restart/reinstall by the user.

### C. Hardware-aware context allocation

- Derive a safe context/concurrency budget from model architecture, runtime capabilities, actual free resources, KV/cache costs, quantization and certified performance. Treat Apple Silicon unified memory differently from discrete GPU VRAM.
- Preserve the existing authorized output allowance and native model/context support where resources permit; count complete rendered input and reserved output using the correct tokenizer. Never silently truncate customer content or reduce an authorized answer budget merely to fit a smaller device.
- If the full request does not fit, choose an eligible execution profile/node or fail with a recoverable, explicit capacity outcome. Avoid allocating maximum advertised context on every device; validate under realistic memory pressure and concurrency.
- Preserve existing model-selection, exact funding, and adaptive reasoning policies. Test boundary fits, overflow, insufficient resources, multiple slots, and Windows/macOS/Linux parity.

### D. End-to-end task cancellation

- Propagate an authorized customer/backend cancel to the exact task attempt, through assignment, queued work, retrieval, generation/streaming, verification and recovery.
- Stop future work promptly; cancel individual runtime requests when supported. Do not kill unrelated concurrent tasks; unsupported cancellation paths require a safe drain/fence policy.
- Resolve race conditions with normal completion, retry/reassignment, disconnect, expiry and restart. Fence late output/progress/results; cancellation is not a request for automatic retry.
- Preserve existing authorized billing and reward semantics and exactly-once settlement/release; do not introduce new charging policy or double charges/rewards. Test pre-claim, in-flight streaming, funded generation, cancellation/completion race, reconnect and duplicate cancellation.

### E. Multi-runtime integration and existing parity

Continue shared runtime adapters (llama.cpp preserved; Zinc and GizInfer disabled by default until approved). Preserve December 6 structured-generation direct-mode recognition, complex-task reasoning, reasoning_budget_exhausted classification and authorized recovery. Reconcile native macOS source divergence. Qualify Windows, macOS and Linux, including supervisor/update behavior, signed runtime/model manifests, memory limits, runtime identity/certification, task execution, retrieval, dynamic funding, rollback, and legacy node behavior. Do not claim parity merely because standalone Rust contract tests pass.

## Current implementation evidence and limits

At the inspected development commit (290ed390fdf4084637385c06a5e0590846fe5bd8), core/node_service.rs contains installed-certified-model migration, registry refresh, idle assignment withdrawal, rollback and retirement handling. core/desired_state.rs defines local Running/UserStopped intent. core/production_inference.rs contains the December 6 reasoning-budget/JSON handling. Reuse these components. These observations are not an exhaustive audit of the backend, current deployed fleet, or all cancellation and provisioning paths. Confirm implementation coverage before introducing duplicate code or endpoints.

Development sequence: inventory existing backend/node contracts; implement common node control/maintenance state machine and its tests; extend managed runtime/inference adapters and signed idle provisioning; implement context/cancellation contracts; reconcile and test on native platforms; integrate and certify in isolated canaries. Keep production routing, node release refs, UI, customer balances, and provider settlement unchanged until separate release authorization. No additional full Blackwell benchmark is required for this backlog.
