# Guardian-005: a hardened process performing real Metal work

This is a synthetic research probe for macOS. It tests a calibrated CPU-process access boundary while a Metal worker is active, and one specific external dynamic-library injection path. It does **not** establish confidential GPU inference or authorize production model keys.

## Context: user-reported Guardian-004 observation

On 2026-12-02, the user reported a successful calibrated Guardian-004 administrator-reader run:

- Both synthetic workers ran with ordinary-user EUID 501. Only the reader ran with EUID 0.
- SIP was enabled; the script verified hardened-runtime flags and the embedded entitlements.
- The control worker, signed with `get-task-allow=true`, allowed the reader to obtain its task port and recover the known 47-byte CPU marker. Both `task_for_pid` and the memory-read operation returned 0.
- The strict worker remained alive, but `task_for_pid` returned 5 and the reader did not obtain its task port.
- The reported conclusion was `ISOLATION_RESULT=OBSERVED_FOR_TESTED_API`.

The recorded observation is in [guardian_004_admin_observation.json](guardian_004_admin_observation.json). It is user-supplied evidence from a particular run, not an independently certified platform guarantee. Hostnames, account names, temporary paths, and transient PIDs are intentionally omitted.

The signature's reported Runtime Version is not an operating-system version measurement. Guardian-002's earlier 14.971 ms median was a partial synthetic-session timing; it is **not** a Guardian-004 isolation timing or a protected-inference performance measurement.

Guardian-005 asks whether useful local enforcement remains present with actual Metal resources and repeated compute dispatches, and whether a separately calibrated injection attempt is rejected.

## Run

The script contains its own Objective-C and C source. It uses the installed Apple command-line build tools and does not download dependencies.

For the administrator-reader experiment, run the script as your ordinary account:

```bash
bash guardian_005_metal_worker.sh --admin-test
```

Only the two temporary reader invocations use `sudo -u root`. All Metal workers, signing, compilation, and injection controls remain ordinary-user operations. The script refuses to run entirely as root. `sudo` may request your password; password entry is not covered by the reader's timeout.

For a same-user reader experiment:

```bash
bash guardian_005_metal_worker.sh
```

macOS may request debugger authorization in this mode. If an authorization dialog is inaccessible over SSH, declined, or times out, the result can be inconclusive. The script does not change TCC, SIP, developer-tool policy, or any other system setting to make the experiment pass. It does not recommend granting broad Terminal permissions.

The default experiment is four sequential, short worker runs. Each reader has a 15-second alarm watchdog; each worker has a 90-second failsafe lifetime and is normally stopped much sooner. Actual wall time also depends on compilation, GPU scheduling, and interactive authorization. Temporary workers, binaries, fixtures, and logs are cleaned up; copy the printed output if you want to retain it.

## What the Metal worker does

Each worker generates 16 fresh random synthetic integers in the range -7 through 7, totaling 64 bytes. These values are test fixtures and never come from an installed model.

The worker uploads them from a shared staging buffer to a private Metal buffer. It waits for the upload to finish, logically clears its explicit CPU fixture and staging storage, and runs an integer dot product on the GPU. The expected result is independently calculated from the original tiny fixture. Both computations use the coefficient `((i % 5) - 2)` with signed subtraction and remain far inside the signed 32-bit range.

The worker verifies the first result before advertising readiness, then repeats the tiny dispatch with pauses of roughly 100 ms while the external test proceeds. Before every dispatch it overwrites the output with an impossible result sentinel, preventing a stale previous answer from passing the next correctness check. It reports correctness counts and heartbeats. This keeps a real Metal context and private resource alive; it does not assert that every CPU-reader operation overlaps a GPU instruction in time.

The external reader targets a **separate, public 47-byte CPU witness** whose address is advertised solely for calibration. It does not receive a Metal resource handle or GPU address. The GPU's authorized output is one shared integer result. This experiment does not copy the full private GPU weight buffer back to the CPU as an attack metric.

Logical clearing of the named allocations does not establish physical zeroization or absence of other runtime copies.

## Signed variants and four cases

The script compiles one worker executable, signs it with hardened runtime, and makes re-signed copies. It inspects the actual signatures and embedded entitlements before running them.

| Case | Worker policy | External operation |
|---|---|---|
| Re-signed read control | Same executable code, re-signed with `get-task-allow=true` | Attempt to obtain its task port and read the CPU witness |
| Strict read | No tested hardened-runtime exception entitlements | The same CPU-reader operation |
| Injection control | `allow-dyld-environment-variables=true` and `disable-library-validation=true` | Load our benign ad-hoc sentinel dylib through `DYLD_INSERT_LIBRARIES` |
| Strict injection | Strict worker, without those exceptions | The same library and launch mechanism |

The injection-control exceptions are intentional. `get-task-allow` alone would not demonstrate that this DYLD injection method works.

The sentinel library's constructor writes only a fixed marker and its own PID to a case-specific temporary file. The script checks that the PID matches the actual worker. It injects no model-reading or exfiltration code. It launches the workers directly with shell environment assignments, avoiding an intermediate protected launcher that could strip the DYLD variable before the positive control starts.

### Meaning of the re-signed copy

Re-signing creates a **different signed policy and identity** for a copy of the executable. It does not modify, attach to, or bypass the original live strict process.

If the re-signed copy permits inspection, that illustrates why a future model-key service must distinguish approved workers from altered or re-signed substitutes. Ad-hoc signing and this local probe do not implement that remote identity check. The original strict file remains intact for its own cases.

## Reading the result

### CPU-process access gate

`CPU_PROCESS_READ_GATE=OBSERVED_WITH_METAL_WORKER` requires all of the following:

1. The re-signed control's known CPU witness is recovered.
2. The strict target denies the task-port request while still alive.
3. Both workers complete correct Metal computations and shut down successfully.

If the strict witness is recovered, the script reports `NOT_ISOLATED_FOR_TESTED_API`. Both blocked, failed authorization, a timeout, an unavailable target, an unverified reader UID, or a failed Metal worker does not establish protection and is reported as inconclusive where applicable.

### DYLD injection gate

`TESTED_DYLD_INJECTION=BLOCKED_IN_STRICT_WORKER` requires:

1. The sentinel executes in the permissive control with the correct PID.
2. The strict attempt produces no matching sentinel.
3. Both injection-case workers complete correct Metal computations and shut down successfully.

A strict-worker crash or failure to run Metal is **not** counted as useful protection. A matching sentinel in the strict worker is reported as `EXECUTED_IN_STRICT_WORKER`. If the positive control fails, the attempted injection has not been calibrated and the result is inconclusive.

These gates report observed behavior of the specific tested mechanisms. They are not exhaustive debugger, injection, capture, or administrator-resistance claims.

## Capture and tool inventory

The script reads the OS version, SIP status, and whether `xcrun` can locate `clang`, `gpucapture`, and `gpudebug`. Finding a tool does not mean that it is authorized to capture this worker.

Capture is deliberately outside this version's execution path:

```text
CAPTURE_DIAGNOSTIC=NOT_RUN
EXTERNAL_CAPTURE_PREVENTION=NOT_TESTED
```

No `--capture-diagnostic` option is implemented. No traces are created or retained. A future cooperative `MTLCaptureManager` experiment would need a separate interpretation: trace creation alone would not prove recovery of private-buffer contents, and an application refusing its own capture request would not prove resistance to external capture.

## What remains unproved

The script always reports these boundaries explicitly:

```text
DIRECT_GPU_MEMORY_READ=NOT_TESTED
GPU_CONTEXT_ISOLATION=NOT_ESTABLISHED
GPU_CODE_ATTESTATION=NOT_IMPLEMENTED
APPROVED_WORKER_IDENTITY_FOR_REMOTE_KEY_RELEASE=NOT_IMPLEMENTED
SECURE_MODEL_LOADING=NOT_IMPLEMENTED
PHYSICAL_ZEROIZATION=UNVERIFIED
OWNER_LEVEL_CONFIDENTIALITY=UNVERIFIED
MODEL_QUALITY_AND_INFERENCE_LATENCY=NOT_MEASURED
PRODUCTION_KEY_RELEASE=DENIED
```

It loads no real model, sends no network request, uses no production secret, reads no unrelated process, installs no persistent component, and changes no OS security policy. The fixture is far too small to support claims about inference throughput, model quality, or the user's laptop experience under a real workload.

This belongs in an isolated research branch. It is not a production key-release or product security gate.

## Validation status

The initial artifact was authored and checked in a Linux environment. Shell syntax and the non-macOS guard were checked there. Independent review covered Objective-C/Metal API use, integer bounds, GPU/CPU synchronization, the outcome matrix, signing controls, identities, and cleanup.

### User-reported macOS execution on 2026-12-02

The user subsequently supplied the complete Guardian-005 terminal output from macOS 26.3.2, build 25D2140, on an Apple M4. The downloaded script passed its SHA-256 check and compiled and executed successfully with the installed Xcode toolchain. This was the script at commit `af960ae155a573ff4bd9104a9bedd6063f219691`, SHA-256 `6951670abefee9d8894da8789c6c9b6654a7bc7f47faaa483615b0fe85c7c25b`.

| Case | CPU reader or injected library | Correct GPU dispatches | Dispatch failures | Worker exit |
|---|---|---:|---:|---:|
| Re-signed read control | Root reader recovered the 47-byte CPU witness | 106 | 0 | 0 |
| Strict read | Root reader denied a task port, kernel return 5 | 2 | 0 | 0 |
| Injection control | Sentinel executed with matching worker PID | 5 | 0 | 0 |
| Strict injection | No matching sentinel observed | 5 | 0 | 0 |

Both calibrated outcomes were observed:

```text
CPU_PROCESS_READ_GATE=OBSERVED_WITH_METAL_WORKER
TESTED_DYLD_INJECTION=BLOCKED_IN_STRICT_WORKER
```

All four workers remained ordinary-user processes. Only the two external readers ran as root. The signature and entitlement checks succeeded. All 118 tiny dispatches were correct. The cases ran for different durations, so their dispatch counts are not a throughput or latency comparison.

The sanitized, machine-readable observation is [guardian_005_admin_observation.json](guardian_005_admin_observation.json). It records user-supplied evidence, not independent assistant execution or a certified platform guarantee. The assistant still has not executed this experiment on macOS directly.

### Remaining research decision

The next substantive boundary is authenticating the recipient of model secrets and excluding additional GPU inspection paths. Repeating the same successful process-read and DYLD controls does not settle those questions.

On the current macOS 26.3.2 machine, ordinary Secure Enclave keys and Managed Device Attestation can establish useful key or device properties. The public mechanisms reviewed have not established the required remote binding to the approved Swarm worker. Apple documents the macOS App Attest route for macOS 27 and later. This is a scoped finding about reviewed interfaces, not an impossibility proof for all constructions.

Public XPC code-signing requirements could test a separate local issuer-to-worker identity check. Such a result would still assume a trusted issuer and would not authenticate that issuer to a frontier lab. Apple also cautions that XPC peer requirements validate received messages; an outgoing request may reach an untrusted replacement before a reply is rejected. Any future handshake must avoid releasing a secret before authenticating the relevant received message. No XPC or remote-attestation result has been measured by Guardian-005.

The remaining documented external Metal capture test available through the installed Xcode uses its GUI: launch the unchanged executable with GPU Frame Capture enabled, first calibrate against the debuggable control, then test the strict executable. Any recovered private-buffer contents must be independently identified. Changing the strict executable's signing policy to make capture work would test a different configuration. Availability of remote desktop access is not established by this terminal log.

`gpucapture` and `gpudebug` were not found by `xcrun` in this run. Their absence is a tool-inventory result, not evidence that capture is impossible. No new Guardian-006 security result is claimed.

## Primary platform references

- [Apple: Hardened Runtime](https://developer.apple.com/documentation/security/hardened-runtime)
- [Apple: Debugging tool entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.debugger)
- [Apple: Allow DYLD environment variables entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.allow-dyld-environment-variables)
- [Apple: Disable library validation entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.cs.disable-library-validation)
- [Apple: Inspecting code-signing entitlements, TN3125](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)
- [Apple: Secure your apps with App Attest, WWDC26](https://developer.apple.com/videos/play/wwdc2026/201/)
- [Apple: Managed Device Attestation](https://support.apple.com/guide/security/managed-device-attestation-sec8a37b4cb2/web)
- [Apple DTS: Validating the signature of an XPC process](https://developer.apple.com/forums/thread/681053)
- [Apple DTS: Outgoing XPC message goes through to an untrusted peer](https://developer.apple.com/forums/thread/837286)
- [Apple: Capturing a Metal workload in Xcode](https://developer.apple.com/documentation/xcode/capturing-a-metal-workload-in-xcode)
- [Apple: Inspecting buffers](https://developer.apple.com/documentation/xcode/inspecting-buffers)
