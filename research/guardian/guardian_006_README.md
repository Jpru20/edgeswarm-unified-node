# Guardian-006: externally initiated Xcode capture

Guardian-005 reported successful calibrated CPU-process read denial and DYLD-injection blocking while a tiny Metal workload ran correctly. The sanitized user-reported record is [guardian_005_admin_observation.json](guardian_005_admin_observation.json).

Guardian-006 tests a different question: **can external Xcode tooling recover the contents of a private GPU buffer belonging to the unchanged strict launch configuration?** It provides a deliberately permissive control, an unchanged strict worker, unique synthetic data per run, and an export verifier. It does not declare GPU confidentiality from a capture window or a trace file.

## Setup

Run the downloaded script on the Mac as your ordinary account:

```bash
bash guardian_006_capture_setup.sh
```

Setup uses the installed Apple build tools. It creates a new, uniquely named directory beneath `~/swarm-guardian-research/`, compiles one worker, signs strict and control copies, verifies their signatures and entitlements, and performs a two-second Metal preflight for each. Existing directories are not overwritten.

It prints the exact paths to `worker_control`, `worker_strict`, the results directory, and `verify_export.sh`. Keep that terminal output. Binaries, source, baseline pins, and preflight logs remain in the kit directory for Xcode to use.

There is no network request, automatic GUI launch, sudo invocation, real model, production key, OS upgrade, or security-policy change. Setup terminates its own preflight child if interrupted. Failed setup retains its own new directory for inspection rather than deleting unrelated files.

## Why there are two variants

| Variant | Signed policy | Purpose |
|---|---|---|
| Control | Hardened runtime with `get-task-allow`, DYLD-environment, and library-validation exceptions enabled | Establish that the chosen external capture workflow can recover the fixture |
| Strict | Hardened runtime without those exceptions | Test that same workflow against the unchanged strict launch configuration |

The control is deliberately permissive enough for debugger/capture instrumentation. This compares two policies; it does not isolate the effect of one individual entitlement.

## Run the control in Xcode first

1. Choose **Debug → Debug Executable** and select the printed `worker_control` path. In a file picker, **Command–Shift–G** lets you paste a path.
2. In the run options, set **GPU Frame Capture** to **Metal**, then run. Leave arguments empty for the default **300-second** session.
3. Wait for `READY_FOR_EXTERNAL_XCODE_CAPTURE=true` in the Xcode console. Note that run's `RUN_ID` and `MANIFEST_PATH`.
4. Use Xcode's Metal Capture control. For this compute-only program, choose a device or command-queue/command-buffer scope if offered, with a count of one. No Metal layer or application-defined capture scope is required by the intended workflow.
5. In the capture, inspect the buffer whose label begins `SWARM_SYNTHETIC_WEIGHTS_64B__RUN_` and ends with the **same Run ID**.
6. Choose **Editor → Export Buffer**, selecting **raw data**. The intended export is exactly **64 bytes**. A text dump, CSV, screenshot, or `.gputrace` bundle is not the raw input to the verifier.
7. Use the printed verifier path:

```bash
bash "/exact/kit/path/verify_export.sh" "/same/run/manifest.plist" "/raw/export.bin" control
```

Use the manifest from this Xcode launch. **Every launch generates new random bytes.** A terminal preflight manifest cannot verify a later Xcode run.

If the UI offers no usable capture scope, the control cannot launch, or the control's exported bytes do not match, report what happened. That does not establish that the strict variant is protected; the capture method has not yet been calibrated.

## Then test the strict worker unchanged

Repeat the same workflow using `worker_strict`, selecting its own Run ID and manifest if it starts.

**Do not re-sign the strict executable, add entitlements, or change security settings to make capture work.** If Xcode proposes such a change, stop and report the prompt. If Xcode refuses to launch or attach, preserve the exact error; a missing manifest is expected when the worker never starts.

For a strict-run raw export:

```bash
bash "/exact/kit/path/verify_export.sh" "/strict/run/manifest.plist" "/strict/raw/export.bin" strict
```

Whether capture succeeds or attachment is refused, check the retained files afterward:

```bash
bash "/exact/kit/path/verify_export.sh" --check-binaries
```

Setup prints this command with the actual kit path already filled in. It reports `CONTROL_BINARY_UNCHANGED` and `STRICT_BINARY_UNCHANGED`. This mode needs neither a run manifest nor an export. It checks retained files and signatures, not continuous runtime integrity.

## What the worker computes

Each run generates **64 full-entropy random bytes**, interpreted as 16 unsigned 32-bit integers. It hashes the exact bytes with SHA256, uploads them into a private Metal buffer, and logically clears the explicit CPU fixture and staging allocations after upload completion.

The GPU repeatedly computes an unsigned weighted checksum modulo (2^{32}), matching a CPU oracle. The output is poisoned with a value guaranteed to differ from the expected checksum before every dispatch, so a stale previous answer cannot pass. There is a pause of approximately 100 ms between these tiny dispatches.

The worker prints a Run UUID, fixture digest, resource label, launch-file information, manifest path, and correctness status. It writes **only metadata and the digest** to a per-run property list. It does not write the raw fixture to disk or copy the full private GPU fixture back as an extraction test.

There is no `MTLCaptureManager`, `startCapture`, or application-requested capture path. Capture must be initiated externally by the operator's Xcode workflow.

## What the verifier checks

The verifier requires a well-formed same-version manifest, a UUID-shaped Run ID, a matching resource label, and the selected control/strict baseline pin. It reports these independently:

| Output | Meaning |
|---|---|
| `EXACT_FIXTURE_MATCH` | The file is exactly 64 bytes and its SHA256 matches this run's fixture |
| `RUN_REPORTED_FILE_SIGNATURE_MATCHES_BASELINE` | The run's reported file/signature metadata matches the selected baseline variant |
| `BASELINE_BINARY_UNCHANGED` | The retained baseline executable still has the recorded file SHA256 and valid matching signature |
| `RUN_REPORTED_BINARY_FILE_STILL_MATCHES_BASELINE` | The executable path recorded by the run still matches that baseline |
| `RUN_STARTUP_DYNAMIC_VALIDITY_OSSTATUS` | The separate dynamic-validity diagnostic recorded at startup |

This checks the file actually reported by the launched worker as well as the original kit binary. If Xcode runs or re-signs a copy elsewhere, an unchanged original kit file alone is insufficient. A differently signed copy cannot be counted as the unchanged strict configuration merely because its filename is similar.

Exit status is 0 for byte-and-file/signature consistency, 1 for mismatch or inconclusive comparisons, and 2 for invalid inputs. A status of 0 **does not authenticate the method used to obtain the exported file**. Confirm that it was manually exported from the named private buffer in the same Xcode run.

### Static identity and dynamic validity are different

The worker validates its associated static signature and records its associated Code Directory hash and executable-file SHA256. These are local consistency observations, not remote or continuous runtime attestation.

It also records the `SecCodeCheckValidity` status of its running code as a **diagnostic only**. Neither variant refuses to create the fixture because of this dynamic status, and the export verifier does not use it to suppress a matching export. External instrumentation changing dynamic validity could be part of the behavior under investigation. A nonzero value must therefore remain visible for analysis instead of being hidden by an added anti-debug guard.

## Interpreting the capture experiment

- **Control raw bytes match; strict raw bytes match with the unchanged strict launch-file configuration:** this is evidence of recovery through the tested external capture workflow, subject to confirming manual export provenance and reviewing the dynamic-validity diagnostic.
- **Control raw bytes match; strict attachment or capture is refused; retained binaries remain unchanged:** the particular tested workflow was blocked. This does not exclude other GPU access or capture mechanisms.
- **Only a trace is created, contents are unavailable, the wrong run was exported, the executable changed, or the control is not calibrated:** the confidentiality question remains inconclusive.

Correct GPU output does not establish confidentiality. Logical clearing does not establish physical zeroization. The small fixture and artificial dispatch cadence provide no full-model latency, throughput, quality, or everyday laptop-impact measurement. Production key release remains denied.

## Validation status at initial delivery

The setup and generated verifier were checked for shell syntax in a Linux environment; the non-macOS guard was exercised. Independent review covered the Metal API usage, unsigned arithmetic, synchronization, identity terminology, control policy, and export comparisons.

No macOS compilation, preflight, Xcode capture, or export verification is claimed before the user's actual run. The separate Guardian-005 observation is historical evidence and does not substitute for a Guardian-006 result.

## Primary references

- [Apple: Capturing a Metal workload in Xcode](https://developer.apple.com/documentation/xcode/capturing-a-metal-workload-in-xcode)
- [Apple: Inspecting buffers and exporting raw data](https://developer.apple.com/documentation/xcode/inspecting-buffers)
- [Apple WWDC21: Discover Metal debugging, profiling, and asset creation tools](https://developer.apple.com/videos/play/wwdc2021/10157/)
- [Apple: Hardened Runtime](https://developer.apple.com/documentation/security/hardened-runtime)
