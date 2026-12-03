# Guardian-007: local XPC recipient identity

## Observed result

The user reported a successful run of script version 3 on macOS 26.3.2, build 25D2140, with SIP enabled. All five cases satisfied their expected outcomes. The structured, sanitized record is [guardian_007_reported_observation.json](guardian_007_reported_observation.json).

The tested script is pinned at commit `e1b4edc216bc8ec0621fb982185832a200561da9`; its SHA-256 is `7aa1dc45e50f2a0e517c6198d54a275c06e19b7c1f56957b2206866147d3803d`.

| Case | Local broker decision | Bytes received | Round trip, ms | Identity check, ms |
|---|---|---:|---:|---:|
| Open control, approved client | Issued | 32 | 1.511 | 1.213 |
| Open control, re-signed client | Issued | 32 | 0.916 | 0.727 |
| Pinned policy, approved client | Issued | 32 | 0.884 | 0.609 |
| Pinned policy, re-signed client | Denied requirement | 0 | 0.746 | 0.621 |
| Pinned policy, approved client after denial | Issued | 32 | 0.453 | 0.297 |

For all five requests, the broker reported successful sender-identity construction and code validity. Both re-signed cases produced requirement status `-67050`; the permissive control deliberately allowed the first, while the pinned policy denied the second. Client and broker digests matched in all four issued cases. Both temporary launchd jobs were reported removed.

These are five individual local measurements, with one sample per case. Their 0.453–1.511 ms round-trip range is not a model-inference latency estimate or a sustained-performance benchmark. There is no network call or GPU workload in this experiment.

## What this establishes

With the research broker and its configuration held trusted, the tested code distinguished the actual approved XPC sender from a re-signed sender making the same approved-code claim. The denial was accompanied by zero received secret bytes. A legitimate request still succeeded afterward.

The broker uses `SecCodeCreateWithXPCMessage` on the received message, then checks the resulting running-code identity against an exact code-directory-hash requirement. A client-supplied hash is not accepted as the authority for that decision.

This is a demonstrated use of established macOS security APIs, not a new cryptographic primitive. The plaintext sent in successful replies is a fresh 32-byte synthetic marker, not a model or a production key.

## Reproduction and corrections

Run the published [guardian_007_xpc_identity.sh](guardian_007_xpc_identity.sh) as an ordinary user. It compiles and signs research executables, creates uniquely named temporary user launchd jobs, performs five requests, and removes those jobs. Source and logs stay in its new research directory. It does not install a persistent production service or change SIP.

Version 1 failed compilation on the user's SDK because `explicit_bzero` was undeclared. Version 2 replaced that call with a volatile-byte clearing helper but stopped at the static requirement check because the inline `codesign -R` argument lacked its leading `=`. Version 3 corrected both command-line requirement arguments and requires exit status 3 for the expected static mismatch. Both earlier failures occurred before starting a broker job; neither was an identity-protection result.

The C API takes bare requirement text. The `codesign` CLI requires the literal-text marker, as in `-R '=cdhash H"..."'`. See Apple's [TN3127](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements).

## Boundaries still missing

The local broker and launcher are assumptions in this test. The launcher supplies the approved hash on the command line, and a single compiled program supports both client and broker roles. Those choices are adequate for this controlled diagnostic. They do not make that binary hash a remote certificate of one fixed role or immutable authorization policy.

A remote model owner still needs evidence, rooted outside the hostile device owner's control, that a receiving key belongs to the intended protected application. An owner-created broker can generate its own keypair and valid proofs of possession. Encrypting to that key does not establish that it belongs to Swarm.

The next remote-enrollment acceptance condition is therefore:

> An independently operated verifier must accept the intended app and recipient key, and reject an owner-created broker and recipient key even when they reproduce all public claims, fresh nonces, and cryptographic proofs of possession.

Identify the independent evidence before treating another local handshake as a solution to this condition. A conventional encrypted local session would be an additional component, with its trust assumptions still intact.

GPU confidentiality also remains separate. Guardian-006's external capture workflow was not completed; its successful Metal preflight did not establish capture prevention. App identity alone cannot be counted as evidence that the owner cannot recover GPU buffer contents after approved loading.

## Public Apple capability checkpoint

Checked against Apple's public documentation on 2026-12-03:

- Apple introduces Mac App Attest support at **macOS 27 and later** in [WWDC26 session 201](https://developer.apple.com/videos/play/wwdc2026/201/). The reported 26.3.2 installation is below that boundary.
- Apple's engineer guidance restricts Mac App Attest to a **full app running in user context**, rather than a bare command-line executable or daemon: [process eligibility](https://developer.apple.com/forums/thread/836329).
- The [server validation procedure](https://developer.apple.com/documentation/devicecheck/validating-apps-that-connect-to-your-server) checks Apple's certificate chain, freshness, attested key and relying-party identity. It also specifies the Mac key-access policy for SIP and Full Security. It does not establish arbitrary GPU-code measurement or GPU-memory confidentiality.
- Apple introduces `gpucapture` and `gpudebug` with macOS 27 in [WWDC26 session 357](https://developer.apple.com/videos/play/wwdc2026/357/). The user's earlier inventory found neither tool on this installation.

These are candidate routes to test on an eligible installation, not results from this device. No OS upgrade, profile enrollment, account enrollment, or security-setting change is performed by the script. A read-only installer inventory can establish which OS versions the host currently offers before deciding whether another test environment is available.

## Evidence status

- Local recipient identity: **observed for the five tested cases**.
- Remote issuer/app-to-recipient-key attestation: **not implemented**.
- Cryptographic session-key binding: **not tested**.
- External GPU capture prevention: **not tested**.
- Owner-level GPU memory confidentiality: **unverified**.
- Production key release: **denied**.

This record preserves the user's reported result; it is not an independent hardware execution or attestation by the assistant.
