# Guardian: Mac owner / Windows encrypted GPU worker

This is the next bounded synthetic experiment after the Windows v6 functional
and v7 warm measurements and the Mac owner-only round trip. It evaluates
`Y = W × (3, 5)` for a fresh random 2 × 2 matrix of unsigned four-bit weights.
It is a component experiment, not full-model inference or a production
confidential-computing system.

## Observed prerequisites

The operator pasted these results into the research conversation. They are
reported observations, not independent remote attestation.

* Windows `gfx1035`: public NTT arithmetic compared 24,576 coefficients with
  zero mismatches; the encrypted component returned two correct seven-bit outputs.
* Windows warm experiment: four evaluations of one fixture all matched. First
  evaluation 13.908 seconds; three warm evaluations 8.144, 6.751, and 6.675 seconds.
  The median is 6.751 seconds. These timings do not establish full-model speed.
* Mac Apple M4: owner key generation, encryption, and decryption passed a
  16-bit local round trip with zero mismatches. Key generation 1.238 seconds,
  encryption 0.059 seconds, decryption 0.032 seconds. FP64 was not advertised.

Both hosts use NuFHE 0.0.3 plus the disclosed Swarm1 signed torus-conversion
patch, Reikna 0.8.0, NumPy 1.26.4, and PyOpenCL 2023.1.4. The OpenCL code
generator is configured before NuFHE imports. The copied adapter, circuit, and
code-generation files are byte-for-byte identical to the v6 kit used on Windows.
The adapter's historical review-status strings are not a claim that the new
cross-host workflow has already passed.

## What this kit does

1. The Mac owner generates a **fresh** key and fixture. It keeps its secret
   array and plaintext fixture in the owner's child-process memory.
2. The Mac writes one request file containing only public protocol metadata,
   evaluation-key arrays, and encrypted weights. No secret, plaintext fixture,
   expected output, or hash of plaintext is included.
3. The operator transfers that request to Windows and supplies its SHA-256 to
   the worker command through the same trusted operator workflow.
4. The Windows worker checks the bounded format, exact schemas, hashes, source
   profile, circuit, and explicit `gfx1035` GPU. It evaluates the previously
   tested portable-C circuit and writes an encrypted response. It accepts no
   secret-key argument or secret-key file and performs no decryption.
5. The operator copies the response to the exact path printed by the Mac and
   presses Enter in the still-running Mac terminal **after copying finishes**.
6. The Mac checks the request binding and admits one response to one decryption
   and comparison. Success or failure ends this disposable session.

The Mac waits at most two hours for the operator. Closing its terminal, cancelling,
or exceeding the time limit discards the session. The request cannot recover the
secret. Start a fresh session if the owner process exits before verification.
Do not press Enter while a response is still being transferred. If file validation
fails, this session stops instead of retrying decryption.

## Files and sizes

The wire format is a bounded canonical JSON header followed by fixed-size,
little-endian raw numeric arrays. It does not use pickle, generic object
deserialization, ZIP extraction, or executable content from the request.

| Payload | Raw numeric bytes |
|---|---:|
| Evaluation key | 98,574,144 |
| Encrypted weights | 32,064 |
| Complete request payload | 98,606,208 |
| Encrypted result | 28,056 |

Each bundle adds a small header. The public function, dimensions, and parameter
profile are fixed. Responses bind the request's SHA-256 and fresh UUID. File
hashes prevent accidental corruption/mixing; they do not authenticate a worker
or prove GPU execution.

Application files are written only under newly created research run directories.
The code does not write secret-key or plaintext-fixture files. OS paging, drivers,
library caches, and physical zeroization are not verified. The owner's retained
host secret array is logically cleared on the normal cleanup path; forced
termination cannot promise that cleanup completed.

## Running

Use the hash-pinned GitHub downloader supplied with this revision. It downloads
source files into a fresh directory, checks every source digest, and uses the
already qualified virtual environment. It installs no packages and changes no
production application or system security setting.

The owner entry point is `guardian_macos_handoff.py`, run with the existing Mac
virtual environment's Python and `-B -I`. It prints `REQUEST_FILE`,
`REQUEST_SHA256`, and `RESPONSE_DESTINATION`, then waits for manual confirmation.

The worker entry point is `guardian_windows_handoff.py`, also run with `-B -I`
in the existing Windows research environment. Supply `--request PATH` and
`--request-sha256 HEX`. The worker writes a response file and public local receipt.

Transfer the generated files through the operator's existing file-transfer
channel. The scripts do not start a network listener or upload research data to
GitHub. GitHub is used for pinned **code downloads** only. The Mac prints the
owner verification receipt locally; it does not send acceptance/decryption
feedback to a worker service.

## Interpretation

A Windows worker completion means an encrypted response was prepared. Correctness
is accepted only after the Mac's private comparison. An owner pass supports the
functional compatibility of Mac-produced material and an externally evaluated
response for this fresh synthetic fixture.

The two-computer separation is procedural: these scripts do not attest Windows
identity, remote GPU use, or the absence of secret material from every process on
that computer. NuFHE's cryptographic parameters and implementation are not
independently security-certified by this experiment. Full-model inference,
malicious-worker verification, production key release, physical zeroization,
and a general confidentiality guarantee remain unestablished.

## Validation before the host experiment

Repository tests cover fixed numeric serialization, request/response binding,
malformed-input rejection, owner single-attempt decisions, cleanup reporting,
worker fail-closed decisions, and the existing circuit's public truth table.
These are local CPU tests of protocol/runner logic. They do not execute OpenCL,
create genuine FHE keys, or validate Mac-to-Windows cryptographic interoperability.
That final step is the operator-run experiment this kit prepares.
