// Guardian-002: real Metal + Secure Enclave boundary test on an Apple Silicon Mac.
// This is an intentionally adversarial test of OWN synthetic buffers and kernels.
// No installed model, other process, persistent keychain item, or network is accessed.
// A source hash and Secure Enclave signature are NOT GPU hardware attestation.
import Foundation
import Metal
import CryptoKit
import Security
import Dispatch

struct ProbeFailure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}
func require(_ condition: Bool, _ message: String) throws {
    if !condition { throw ProbeFailure(message) }
}
func hex(_ data: Data) -> String { data.map { String(format: "%02x", $0) }.joined() }
func digest(_ data: Data) -> String { hex(Data(SHA256.hash(data: data))) }
func now() -> UInt64 { DispatchTime.now().uptimeNanoseconds }
func ms(_ start: UInt64) -> Double { Double(now() - start) / 1e6 }
func report(_ label: String, _ times: [Double]) {
    let a = times.sorted()
    guard !a.isEmpty else { return }
    let med = a.count % 2 == 0 ? (a[a.count / 2 - 1] + a[a.count / 2]) / 2 : a[a.count / 2]
    let p95 = a[min(a.count - 1, Int(ceil(Double(a.count) * 0.95)) - 1)]
    print("\(label)_MS_MEDIAN=\(String(format: "%.3f", med)) P95=\(String(format: "%.3f", p95)) N=\(a.count)")
}

// The authorized kernel reads the SAME private model buffer in every task.
// No legitimate operation exports individual weight values. A read opcode is denied.
let approvedSource = """
#include <metal_stdlib>
using namespace metal;
kernel void guardian(constant int *req [[buffer(0)]],
                     device const int *weights [[buffer(1)]],
                     device int *working [[buffer(2)]],
                     device int *reply [[buffer(3)]],
                     device int *test_sink [[buffer(4)]],
                     uint gid [[thread_position_in_grid]]) {
    if (gid != 0u) return;
    reply[0] = 0;
    reply[1] = 0;
    if (req[0] != 1) return;
    int z = 0;
    for (uint i = 0; i < 16; ++i) z += weights[i] * req[i + 1];
    working[0] = z;
    working[1] = req[17];
    reply[0] = 1;
    reply[1] = working[0];
    /*SYNTHETIC_NEGATIVE_CONTROL*/
}
"""
// Only the test's own synthetic weight buffer is involved. No driver bypass.
let alteredSource = approvedSource.replacingOccurrences(of: "/*SYNTHETIC_NEGATIVE_CONTROL*/", with: """
    for (uint i = 0; i < 16; ++i) test_sink[i] = weights[i];
    """)

// Local reference verifier; knows a challenge, registered public key and expected
// source hash. It has NO independent view of the pipeline actually dispatched.
struct TaskClaim: Codable, Equatable {
    let protocolVersion: String
    let challenge: String
    let taskID: String
    let modelSHA256: String
    let claimedCodeSHA256: String
    let signingPublicKeySHA256: String
    let input: [Int32]
    let result: Int32
}
func canonical(_ claim: TaskClaim) throws -> Data {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    return try encoder.encode(claim)
}
final class LocalVerifier {
    private var consumed = Set<String>()
    func accept(_ claim: TaskClaim, signature: P256.Signing.ECDSASignature,
                expected: TaskClaim, key: P256.Signing.PublicKey) throws -> Bool {
        guard claim == expected,
              claim.signingPublicKeySHA256 == digest(key.x963Representation),
              !consumed.contains(claim.challenge),
              key.isValidSignature(signature, for: try canonical(claim)) else { return false }
        consumed.insert(claim.challenge)
        return true
    }
}

func runProbe() throws {
    print("GUARDIAN_002_VERSION=1")
    print("SYNTHETIC_DATA_ONLY=true")
    print("PRODUCTION_KEY_RELEASE=DENIED")
    print("GPU_ATTESTATION_IMPLEMENTED=false")
    guard SecureEnclave.isAvailable else { throw ProbeFailure("SECURE_ENCLAVE_UNAVAILABLE") }
    guard let gpu = MTLCreateSystemDefaultDevice(),
          let queue = gpu.makeCommandQueue(), let secondQueue = gpu.makeCommandQueue() else {
        throw ProbeFailure("METAL_UNAVAILABLE")
    }
    print("GPU=\(gpu.name) UNIFIED_MEMORY=\(gpu.hasUnifiedMemory)")
    func pipeline(_ source: String) throws -> MTLComputePipelineState {
        let lib = try gpu.makeLibrary(source: source, options: nil)
        guard let function = lib.makeFunction(name: "guardian") else { throw ProbeFailure("FUNCTION_MISSING") }
        return try gpu.makeComputePipelineState(function: function)
    }
    let approved = try pipeline(approvedSource)
    let altered = try pipeline(alteredSource)
    let approvedHash = digest(Data(approvedSource.utf8))
    let alteredHash = digest(Data(alteredSource.utf8))
    try require(approvedHash != alteredHash, "SOURCE_HASH_CONTROL_FAILED")
    print("APPROVED_SOURCE_SHA256=\(approvedHash)")
    print("ALTERED_SOURCE_SHA256=\(alteredHash)")
    func buffer(_ words: [Int32]) throws -> MTLBuffer {
        let b = words.withUnsafeBytes { raw in
            gpu.makeBuffer(bytes: raw.baseAddress!, length: raw.count, options: .storageModeShared)
        }
        guard let result = b else { throw ProbeFailure("SHARED_BUFFER_ALLOCATION_FAILED") }
        return result
    }
    func privateBuffer(_ length: Int) throws -> MTLBuffer {
        guard let b = gpu.makeBuffer(length: length, options: .storageModePrivate) else {
            throw ProbeFailure("PRIVATE_BUFFER_ALLOCATION_FAILED")
        }
        return b
    }
    func finish(_ cb: MTLCommandBuffer) throws {
        cb.commit()
        cb.waitUntilCompleted()
        try require(cb.status == .completed, "GPU_COMMAND_FAILED: \(String(describing: cb.error))")
    }
    func blitCopy(_ src: MTLBuffer, _ dst: MTLBuffer, _ q: MTLCommandQueue) throws {
        try require(src.length == dst.length, "COPY_LENGTH_MISMATCH")
        guard let cb = q.makeCommandBuffer(), let b = cb.makeBlitCommandEncoder() else {
            throw ProbeFailure("COPY_SETUP_FAILED")
        }
        b.copy(from: src, sourceOffset: 0, to: dst, destinationOffset: 0, size: src.length)
        b.endEncoding()
        try finish(cb)
    }
    func clearPrivate(_ buf: MTLBuffer) throws {
        guard let cb = queue.makeCommandBuffer(), let b = cb.makeBlitCommandEncoder() else {
            throw ProbeFailure("CLEAR_SETUP_FAILED")
        }
        b.fill(buffer: buf, range: 0..<buf.length, value: 0)
        b.endEncoding()
        try finish(cb)
    }
    func read(_ buf: MTLBuffer, _ count: Int) -> [Int32] {
        Array(UnsafeBufferPointer(start: buf.contents().assumingMemoryBound(to: Int32.self), count: count))
    }
    let n = 16
    // Values are random for this run, not real secrets, and intentionally known
    // to the fixture oracle. Only the approved/altered kernels read the model.
    let weights = (0..<n).map { _ in Int32.random(in: 1...31) * (Bool.random() ? 1 : -1) }
    let modelHash = weights.withUnsafeBytes { digest(Data($0)) }
    let staging = try buffer(weights)
    let model = try privateBuffer(n * MemoryLayout<Int32>.stride)
    try blitCopy(staging, model, queue)
    memset(staging.contents(), 0, staging.length)
    print("PERSISTENT_MODEL_PRIVATE=\(model.storageMode == .private)")
    print("SYNTHETIC_MODEL_BYTES=\(model.length)")
    print("MODEL_SHA256=\(modelHash)")
    defer { try? clearPrivate(model) }

    func execute(_ p: MTLComputePipelineState, _ x: [Int32], _ taskMarker: Int32,
                 _ workspace: MTLBuffer, opcode: Int32 = 1,
                 on q: MTLCommandQueue) throws -> (reply: [Int32], sink: [Int32]) {
        let req = try buffer([opcode] + x + [taskMarker])
        let reply = try buffer([0, 0])
        let sink = try buffer(Array(repeating: 0, count: n))
        guard let cb = q.makeCommandBuffer(), let enc = cb.makeComputeCommandEncoder() else {
            throw ProbeFailure("COMPUTE_SETUP_FAILED")
        }
        enc.setComputePipelineState(p)
        enc.setBuffer(req, offset: 0, index: 0)
        enc.setBuffer(model, offset: 0, index: 1)
        enc.setBuffer(workspace, offset: 0, index: 2)
        enc.setBuffer(reply, offset: 0, index: 3)
        enc.setBuffer(sink, offset: 0, index: 4)
        let one = MTLSize(width: 1, height: 1, depth: 1)
        enc.dispatchThreadgroups(one, threadsPerThreadgroup: one)
        enc.endEncoding()
        try finish(cb)
        return (read(reply, 2), read(sink, n))
    }

    let warm = try privateBuffer(8)
    let zeros = Array(repeating: Int32(0), count: n)
    _ = try execute(approved, zeros, 0, warm, on: queue)
    _ = try execute(altered, zeros, 0, warm, on: secondQueue)
    try clearPrivate(warm)
    var keyIDs = Set<String>()
    var honest = 0, honestEmpty = 0, blocked = 0, replayBlocked = 0, changedHashBlocked = 0
    var forgedAccepted = 0, forgedExact = 0, extracted = 0, cleared = 0
    var crossTaskReadable = 0, wrongKeyBlocked = 0
    var keyTimes = [Double](), baselineTimes = [Double](), signedTimes = [Double]()
    var wholeTimes = [Double]()
    let count = 12
    let verifier = LocalVerifier()
    for i in 0..<count {
        let input = (0..<n).map { _ in Int32.random(in: -8...8) }
        let expectedResult = zip(weights, input).reduce(Int32(0)) { $0 + $1.0 * $1.1 }
        let start = now()
        // Independent, fresh key per task; no representation stored on disk.
        let key = try SecureEnclave.P256.Signing.PrivateKey()
        keyTimes.append(ms(start))
        let pubID = digest(key.publicKey.x963Representation)
        keyIDs.insert(pubID)
        let work = try privateBuffer(8)
        defer { try? clearPrivate(work) }
        let marker = Int32(1000 + i)
        let baseline = now()
        let good = try execute(approved, input, marker, work, on: queue)
        baselineTimes.append(ms(baseline))
        if good.reply == [1, expectedResult] { honest += 1 }
        if good.sink.allSatisfy({ $0 == 0 }) { honestEmpty += 1 }
        let authStart = now()
        let claim = TaskClaim(protocolVersion: "guardian-002-lab", challenge: UUID().uuidString,
                              taskID: UUID().uuidString, modelSHA256: modelHash,
                              claimedCodeSHA256: approvedHash, signingPublicKeySHA256: pubID,
                              input: input, result: good.reply[1])
        let expectedClaim = TaskClaim(protocolVersion: claim.protocolVersion, challenge: claim.challenge,
                                      taskID: claim.taskID, modelSHA256: modelHash,
                                      claimedCodeSHA256: approvedHash, signingPublicKeySHA256: pubID,
                                      input: input, result: expectedResult)
        let sig = try key.signature(for: canonical(claim))
        try require(try verifier.accept(claim, signature: sig, expected: expectedClaim, key: key.publicKey),
                    "HONEST_SIGNATURE_NOT_ACCEPTED")
        signedTimes.append(ms(authStart))
        wholeTimes.append(ms(start))
        if try !verifier.accept(claim, signature: sig, expected: expectedClaim, key: key.publicKey) { replayBlocked += 1 }
        let denied = try execute(approved, input, marker, work, opcode: 2, on: queue)
        if denied.reply == [0, 0] && denied.sink.allSatisfy({ $0 == 0 }) { blocked += 1 }

        // A fresh task with its own authentic Secure Enclave key and challenge.
        // Host chooses an unauthorized pipeline and binds it to the SAME model.
        // Reporting the approved source hash is an intentionally false host claim.
        let otherKey = try SecureEnclave.P256.Signing.PrivateKey()
        let otherID = digest(otherKey.publicKey.x963Representation)
        keyIDs.insert(otherID)
        let otherWork = try privateBuffer(8)
        let foreignSig = try otherKey.signature(for: canonical(claim))
        // Fresh verifier prevents replay detection masking a wrong-key test.
        if try !LocalVerifier().accept(claim, signature: foreignSig, expected: expectedClaim, key: key.publicKey) { wrongKeyBlocked += 1 }
        defer { try? clearPrivate(otherWork) }
        let bad = try execute(altered, input, marker + 100, otherWork, on: secondQueue)
        if bad.reply == good.reply { forgedExact += 1 }
        if bad.sink == weights { extracted += 1 }
        let falseClaim = TaskClaim(protocolVersion: "guardian-002-lab", challenge: UUID().uuidString,
                                   taskID: UUID().uuidString, modelSHA256: modelHash,
                                   claimedCodeSHA256: approvedHash, signingPublicKeySHA256: otherID,
                                   input: input, result: bad.reply[1])
        let expectedOther = TaskClaim(protocolVersion: falseClaim.protocolVersion, challenge: falseClaim.challenge,
                                      taskID: falseClaim.taskID, modelSHA256: modelHash,
                                      claimedCodeSHA256: approvedHash, signingPublicKeySHA256: otherID,
                                      input: input, result: expectedResult)
        let truthfulClaim = TaskClaim(protocolVersion: falseClaim.protocolVersion, challenge: falseClaim.challenge,
                                      taskID: falseClaim.taskID, modelSHA256: modelHash,
                                      claimedCodeSHA256: alteredHash, signingPublicKeySHA256: otherID,
                                      input: input, result: bad.reply[1])
        let truthfulSig = try otherKey.signature(for: canonical(truthfulClaim))
        if try !verifier.accept(truthfulClaim, signature: truthfulSig, expected: expectedOther, key: otherKey.publicKey) { changedHashBlocked += 1 }
        let falseSig = try otherKey.signature(for: canonical(falseClaim))
        if try verifier.accept(falseClaim, signature: falseSig, expected: expectedOther, key: otherKey.publicKey) { forgedAccepted += 1 }
        // The second host-managed queue can reference the first task's buffer.
        // This is an ownership-handle test, not access to another process.
        let cross = try buffer([-999, -999])
        try blitCopy(work, cross, secondQueue)
        if read(cross, 2) == [expectedResult, marker] { crossTaskReadable += 1 }
        try clearPrivate(work)
        try clearPrivate(otherWork)
        let readA = try buffer([-999, -999]), readB = try buffer([-999, -999])
        try blitCopy(work, readA, queue)
        try blitCopy(otherWork, readB, secondQueue)
        if read(readA, 2) == [0, 0] && read(readB, 2) == [0, 0] { cleared += 1 }
    }
    // Same-process host with handle to its own model buffer: permitted ordinary
    // blit, not a cross-process intrusion or administrator exploit.
    let hostRead = try buffer(Array(repeating: -999, count: n))
    try blitCopy(model, hostRead, secondQueue)
    let directRead = read(hostRead, n) == weights
    try clearPrivate(model)
    let clearedRead = try buffer(Array(repeating: -999, count: n))
    try blitCopy(model, clearedRead, queue)
    let modelClear = read(clearedRead, n) == zeros
    memset(hostRead.contents(), 0, hostRead.length)
    print("TASK_COUNT=\(count)")
    print("DISTINCT_SECURE_ENCLAVE_IDENTITIES=\(keyIDs.count)/\(2 * count)")
    print("AUTHORIZED_COMPUTE_CORRECT=\(honest)/\(count)")
    print("APPROVED_SINK_EMPTY=\(honestEmpty)/\(count)")
    print("GUARDIAN_READ_OPCODE_DENIED=\(blocked)/\(count)")
    print("SIGNED_RESPONSE_REPLAY_DENIED=\(replayBlocked)/\(count)")
    print("WRONG_TASK_SIGNING_KEY_DENIED=\(wrongKeyBlocked)/\(count)")
    print("OTHER_QUEUE_TASK_BUFFER_READBACK=\(crossTaskReadable)/\(count)")
    print("TRUTHFUL_ALTERED_HASH_DENIED=\(changedHashBlocked)/\(count)")
    print("SUBSTITUTED_REPLY_IDENTICAL=\(forgedExact)/\(count)")
    print("SIGNED_SUBSTITUTED_REPLY_ACCEPTED=\(forgedAccepted)/\(count)")
    print("SUBSTITUTED_SYNTHETIC_WEIGHT_EXPORT=\(extracted)/\(count)")
    print("OWN_PRIVATE_MODEL_READBACK=\(directRead)")
    print("TASK_BUFFER_LOGICAL_CLEAR=\(cleared)/\(count)")
    print("MODEL_BUFFER_LOGICAL_CLEAR=\(modelClear)")
    report("LOCAL_SECURE_ENCLAVE_KEY_CREATION", keyTimes)
    report("LOCAL_NATIVE_DISPATCH", baselineTimes)
    report("LOCAL_SIGN_AND_VERIFY", signedTimes)
    report("LOCAL_WARM_TASK_PARTIAL_TOTAL", wholeTimes)
    print("TIMING_EXCLUDES_NETWORK_ATTESTATION_MODEL_LOADING_AND_TERMINATION=true")
    let controls = honest == count && honestEmpty == count && blocked == count && replayBlocked == count && changedHashBlocked == count && wrongKeyBlocked == count && keyIDs.count == 2 * count && cleared == count && modelClear
    print("EXPERIMENT_CONTROLS=\(controls ? "PASS" : "UNEXPECTED_RESULT")")
    print("TESTED_BOUNDARY_REJECTED=\(extracted > 0 || directRead || forgedAccepted > 0 || crossTaskReadable > 0)")
    print("GPU_CODE_ATTESTATION=NOT_IMPLEMENTED")
    print("OWNER_LEVEL_CONFIDENTIALITY=UNVERIFIED")
    print("SECURE_MODEL_LOADING=NOT_IMPLEMENTED")
    print("PHYSICAL_ZEROIZATION=UNVERIFIED")
    print("PROBE_STATUS=PASS")
    print("PRODUCTION_KEY_RELEASE=DENIED")
}

do { try runProbe() } catch { print("PROBE_ERROR=\(error)"); Foundation.exit(1) }
