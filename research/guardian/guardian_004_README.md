# Guardian-004: separate worker process isolation

This experiment tests one prerequisite for a Swarm worker whose inspection
permissions are enforced by macOS. It does not test GPU confidentiality or
implement model-key release.

## Why this test is different

Guardian-002 deliberately ran the altered shader inside the same process that
owned its Metal buffers. It rejected private buffers plus self-reported claims
and signatures as a sufficient boundary. It did not test a different process
attempting to enter a correctly hardened worker.

Guardian-004 compiles a tiny synthetic worker and a separate reader. Two copies
of the same worker are locally ad-hoc signed with hardened runtime. The control
has `com.apple.security.get-task-allow=true`; the protected copy has no such
entitlement. The reader has the debugging-tool entitlement and attempts
`task_for_pid` followed by `mach_vm_read_overwrite` against only the advertised
allocation containing a known synthetic marker.

The probe checks actual signed entitlements and runtime flags. It also checks
reader identity and target liveness. It creates no remotely trusted app identity.
The known marker is not a real secret or a model weight.

## Run

Requires macOS, Xcode Command Line Tools with `xcrun clang`, and standard macOS
code-signing tools. Invoke the script from an ordinary user account.

```bash
bash guardian_004_worker_isolation.sh --admin-test
```

This mode uses `sudo` only for the temporary reader, while both workers remain
ordinary-user processes. It can ask for the administrator password. Do not run
the entire script under `sudo`. Each reader has a 15-second watchdog after sudo
authentication; an unavailable reader is not counted as successful protection.

Without `--admin-test`, the reader runs as the same user. macOS can display a
debugger authorization dialog. On a remote SSH session, an inaccessible dialog
can make that test inconclusive; the administrator-reader mode avoids deliberately
starting this nonroot authorization path.

The script compiles into its own temporary directory, terminates its own workers
and removes that directory afterward. It does not download dependencies, install
a service, change SIP/TCC settings, or access installed models and keys.

## Interpret the result

| Result | Meaning |
|---|---|
| `OBSERVED_FOR_TESTED_API` | The calibrated reader read the control marker, but was denied a task port for the living protected worker. |
| `NOT_ISOLATED_FOR_TESTED_API` | The reader obtained the protected worker's synthetic marker through this API path. |
| `INCONCLUSIVE` | Setup, authorization, timeout, identity, liveness or control failures prevent a conclusion. |

The test never promotes this result to a general security claim. It always reports:

```text
GPU_CONTEXT_ISOLATION=NOT_TESTED
GPU_CODE_ATTESTATION=NOT_IMPLEMENTED
SECURE_MODEL_LOADING=NOT_IMPLEMENTED
OWNER_LEVEL_CONFIDENTIALITY=UNVERIFIED
PRODUCTION_KEY_RELEASE=DENIED
```

## Validation before publication

Shell syntax was checked with `bash -n`; the non-macOS guard was executed on
Linux. The embedded C API calls, privilege scope, cleanup and result classification
were reviewed. macOS compilation and execution have not yet been performed.

## Conditions needed beyond this test

A future model-protection design would also need genuine app identity verified
by a server, key delivery bound to that worker's own session key, safe CPU/GPU
resource handling, narrow inference-only interfaces, capture/debugging controls,
and analysis of the operating system and graphics driver in the trust boundary.
A failed debugger attach does not establish that GPU capture is impossible.

Apple documents App Attest for macOS 27 and later, including a key policy tied
to Full Security and SIP. The reported test machine runs macOS 26.3.2, so that
remote-attestation path is not available on its reported version. This script
does not call App Attest and does not request an OS upgrade. Locally ad-hoc
signed executables are not a substitute for an Apple-issued application identity.

## Primary sources

- [Apple: Debugging tool entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger)
- [Apple: Hardened Runtime](https://developer.apple.com/documentation/security/hardened-runtime)
- [Apple: Secure your apps with App Attest, WWDC26](https://developer.apple.com/videos/play/wwdc2026/201/)
- [Apple: Validating apps that connect to your server](https://developer.apple.com/documentation/devicecheck/validating-apps-that-connect-to-your-server)
- [Apple: Capturing a Metal workload programmatically](https://developer.apple.com/documentation/xcode/capturing-a-metal-workload-programmatically)
