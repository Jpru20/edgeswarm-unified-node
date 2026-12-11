# Multi-runtime v1 — development contract (2026-12-11)

Status: development only. No production authorization, runtime installation, billing, model advertisement or release changes. Keep existing llama.cpp and the unified React/Tauri UI intact.

## Pinned baseline

- Development base: `19b036ef489376d2345d736a5ba8bac10c86d2c4` (December 6 adaptive reasoning).
- Linux v1.8.1: `570f66743aae01219d19f5cceeb8692e64e60028` — ancestor.
- Windows v1.8.0: `8221fe3a41d080ca7b164eb42e7bc1e4a0ecdd23` — ancestor.
- macOS v1.8.0 RC1: `2de61aff1a5d8ba3256ab4d0d752b578e5912822` — diverged.
- Common Mac ancestor: `2febdd9e0b346acd949c86552e586c0e5257f31d`.
- Three-way blob comparison: 2 Mac-only, 28 base-side-only, 8 identical changed, 14 differing changes on both sides. These are file classifications, not proven merge conflicts.

Mac-only files to account for:
- packaging/model-migration/MACOS_MODEL_RETIREMENT_V177.md
- src-tauri/src/core/macos_model_retirement_v177.rs

Both sides changed:
- package-lock.json
- package.json
- packaging/runtime/llama-runtime-v1.json
- src-tauri/Cargo.lock
- src-tauri/Cargo.toml
- src-tauri/src/core/dynamic_funding_v176.rs
- src-tauri/src/core/mod.rs
- src-tauri/src/core/model_provisioning.rs
- src-tauri/src/core/node_service.rs
- src-tauri/src/core/production_heartbeat.rs
- src-tauri/src/core/production_inference.rs
- src-tauri/src/core/signed_model_registry.rs
- src-tauri/src/core/web_retrieval_tool_v1.rs
- src-tauri/tauri.conf.json

Do not merge indiscriminately or change existing release refs. Resolve native model retirement, dynamic funding, signed registry, retrieval, dependency and release configuration differences with platform tests before any shared release. Preserve current Mac release behavior.

## First implementation

`src-tauri/src/runtime/multi_runtime_v1.rs` contains a dependency-free draft of the protocol/layout and bounded synthetic-lab request contract, plus Linux launch argument vectors reproducing the December 11 final lab's Zinc hybrid and GizInfer standard one-slot profiles. It is included only by Rust test builds. It does not spawn processes, make requests or implement a production authorization boundary. No runtime is enabled by it.

Test directly without downloading crates or building Tauri:
```sh
rustc --edition=2021 --test src-tauri/src/runtime/multi_runtime_v1.rs -o /tmp/swarm-multi-runtime-contract-test
/tmp/swarm-multi-runtime-contract-test
```

Authoring status: Rust compilation and execution pending on a host with a compiler. No full application build or native candidate certification claimed.

## Next implementation gates

1. Confirm this contract compiles and its tests pass; review macOS source differences independently.
2. Introduce a shared managed-process interface preserving legacy llama.cpp commands, identity, readiness, shutdown, supervision and native platform behavior. New candidates require verified artifacts, resource budgets, isolated process ownership and model-ID readiness, not just HTTP success.
3. Reuse the production HTTP transport and SSE parser through runtime-specific request/response normalization. Preserve authoritative generation budgets, token accounting, cancellation, retries, tool/vision/LoRA gates and funding controls. No unbounded requests or funded customer tasks on an uncertified candidate. Do not equate protocol compatibility with feature parity.
4. Extend signed runtime/model manifests and package fingerprints. Certify the exact engine build, backend, OS/architecture, model revision, quantization and supported request features. Never reuse a llama.cpp certificate for a different engine or accept the experimental checkpoint as approved model provenance.
5. Native Windows, macOS (Apple Silicon and supported Intel configurations), Linux x64/ARM64 and headless tests; unsupported profiles retain existing llama.cpp. No WSL requirement for providers. Test physical consumer hardware, memory pressure, lifecycle, signing/updating and rollback. 
6. GizInfer commercial redistribution/security review and Zinc quantization gate/model provenance remain blockers. Speculation is disabled in this initial profile; prior screening did not prove quality preservation. All runtime routing remains unchanged pending explicit production approval.
