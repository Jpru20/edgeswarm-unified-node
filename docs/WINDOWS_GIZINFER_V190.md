# Windows x64 Qwen4 35B eligibility

The node evaluates installed physical RAM and dedicated GPU memory separately. It chooses the largest supported discrete adapter by dedicated capacity. It never sums cards or counts shared memory. An integrated GPU, an unknown adapter or an unsuccessful probe leaves the normal llama.cpp selection in place.

| First matching rule | Minimum installed RAM | Minimum dedicated VRAM on one card | Model ID |
| --- | ---: | ---: | --- |
| Standard FP4 | 32 GiB | 8 GiB | `gizinfer:qwen4-35b-a3b-nv4` |
| Compact CB3 | 16 GiB | 12 GiB | `gizinfer:qwen4-35b-a3b-cb3` |

Both variants use the Level 5 routing class `Neural-Inference-30B`. A hardware match adds a `windowsGizInferCandidateV190` hint to the existing model recommendation request. It grants no capacity, payment or download approval.

## Activation

1. A new node first establishes a certified llama.cpp model for recovery. On a subsequent provider start, the worker checks the signed registry for a production-approved Windows x64 profile matching the chosen variant, exact adapter name and CUDA or HIP backend. It checks available RAM and GPU memory separately against the signed limits.
2. Enrollment uses an exact model recommendation and the existing signed node control protocol. A stored signed control snapshot keeps the worker on that protocol across restarts. Fresh authorization remains mandatory. Only an authorized idle refresh may stage a new pack.
3. The signed file list identifies the Windows launcher at `.giz/bin/giz.exe`, its runtime dependencies under `.giz/`, and model artifacts under `model/` including the main weights and n-gram table. The worker checks payload hashes, queries the packaged runtime for the corresponding GPU, and requires a matching GPU startup message and context. Ambiguous GPU names prevent activation.
4. The worker qualifies one local text slot using the existing streaming checks and rechecks the signed approval before advertising capacity. The hardware hint alone never enters the ready model list. A failed qualification leaves the model unavailable. Existing backend release and paid assignment rules still apply.

## Validation and release

The existing `scripts/check-windows-v190.ps1` runs the eligibility fixtures and prints `WINDOWS_35B_CANDIDATE` using the local development probe. A value of `null` means the computer has no eligible candidate. The probe does not download weights or run inference.

No Windows GizInfer runtime, weights, keys or approval profiles ship in this change. Before rollout, validate each Windows artifact and GPU combination. Place approved Windows profiles in the optional `windowsEngineProfilesV190` list within the existing signed payload. Released Mac and Linux clients ignore this key and continue validating `engineProfilesV190` as Linux profiles. Mixing Windows entries into the Linux list can invalidate the registry for those clients.
