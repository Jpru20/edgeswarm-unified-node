# Blackwell managed-runtime physical smoke — 2026-12-11

## Evidence boundary

Results reported by the operator from Blackwell, instance-20261102-084156. This records the successful physical smoke of the development probe, not certification for customer execution or a change to any production manifest.

- Probe source: 54efc3f41f710934d57f4339c578a2a5d35c5d05
- CI: https://github.com/Jpru20/edgeswarm-unified-node/actions/runs/48773292170 (all three OS jobs passed).
- Probe binary SHA256: 5db02345fa7db4b169aafea2f977d2d2997e51cc97e4bee62d88c2bf5fe4ba0e
- Probe installed in the existing isolated lab directory; access under both dedicated lab users reported PASS.
- Blackwell mock runtime self-test reported PASS; the signed-control/quarantine line was clipped to PAS in the pasted output.
- Zinc executable SHA256: b940924064fd2c20244445c68f6baff0d201d4d54a7f6a9ec7505a49e8476b14
- GizInfer launcher SHA256: 72558c03e1c5544b8ad535d3bc495c5b5b8ac13522c4933161efb539f096aa1c

## Physical runtime results

| Runtime | systemd exit status | Wall time |
| --- | --- | --- |
| Zinc | 0 | 37.628s |
| GizInfer | 0 | 7.728s |

The original probe's real() function returns successfully only after managed startup, expected nonstreaming answer, complete SSE answer, cancellation observation, and owned-process stop succeed. Its main() exits nonzero on errors. Thus the reported exit status supports those functional checks for the tested lab profiles. Per-stage stdout and token counts were not retained in the pasted batch log. These timings include lifecycle operations and are not throughput benchmarks.

The operator explicitly approved a temporary Jev pause. The wrapper emitted a malformed transient-unit section warning and escaped a literal dollar sign in child unit names; both child units nevertheless returned success. Use a proper script or explicit arguments instead of multiline shell embedded in systemd-run for future runs. The production Swarm health endpoint returned ok during preflight and after the batch. The wrapper reported JEV_RESTORE=PASS and both Jev services were active at final inspection. The immediately subsequent GPU memory reading was 72150 MiB free, so Jev model readiness still requires a read-only confirmation; service active alone does not establish inference readiness.

## Release gate

- Real Linux/Blackwell managed-runtime smoke: PASS (operator-reported exit status; not a repeat intelligence benchmark).
- macOS retirement reconciliation at 19a899e451729edf1731d670f6315ddff01f4b52: all three headless native CI jobs passed, https://github.com/Jpru20/edgeswarm-unified-node/actions/runs/48773988638.
- Full desktop release certification, physical consumer-device resource profiles, signed runtime/model approval and licensing, funding-compatible generation, live task-loop wiring, recovery/settlement and actual backend staging remain pending. The prototype was not registered as a production node. Do not advertise new engine capabilities or enroll production devices from these results. The GizInfer license and Zinc quantization/provenance concerns remain unresolved. No additional full Blackwell benchmarking required merely to repeat this smoke.

The development sources retain the existing production inference path. No application release or live routing/database change is authorized by this evidence.
