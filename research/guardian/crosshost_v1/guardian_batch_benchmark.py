#!/usr/bin/env python3
"""Synthetic local GPU batch benchmark. Not a cross-host security experiment.

Reuses the pinned v1 Boolean function (3*a + 5*b), NTT parameters, and GPU
backend. Only independent synthetic four-bit weights and a disposable local
test key are used. No network, production material, or secret-key file.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import time

KIT = Path(__file__).resolve().parent
PINS = {
    "guardian_fhe_circuit.py": "10a00c9c32a2d3a9b09339b09933d33ecf0826381593fc6b2da3a9d542a79f5e",
    "guardian_nufhe_backend.py": "f8c7d2010b54db0a10beaace7680bc3bf72d421c0728297d823d96d147fe52ce",
    "guardian_opencl_codegen.py": "a85b43822b10d3168d8330eaf42bcce703ca3240eaad59489f26a7145deecf16",
    "guardian_windows_handoff.py": "8c0004eec33bd1fa7f6ace1e6ae83f3d8b9a82d39a3684220c629423512c448b",
}
LANES = (2, 8, 32, 64)
REPEATS = 2
LIMIT_SECONDS = 1200
CIRCUIT_SHA256 = "30411e1b3de74070e302ad2fae243fc893d8d2b30be027b1ae7aff9c5eac2bbb"


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def verify_kit():
    require(sys.flags.isolated and sys.flags.dont_write_bytecode,
            "RUN_WITH_PYTHON_MINUS_B_MINUS_I")
    for name, digest in PINS.items():
        p = KIT / name
        require(p.is_file() and not p.is_symlink() and
                hashlib.sha256(p.read_bytes()).hexdigest() == digest,
                "SOURCE_PIN_MISMATCH:" + name)
    sys.path.insert(0, str(KIT))


def self_test(circuit_module):
    circuit = circuit_module.build_circuit()
    manifest = circuit.manifest()
    require(manifest["circuit_sha256"] == CIRCUIT_SHA256, "CIRCUIT_PIN_MISMATCH")
    require(manifest["gate_calls_for_both_rows_with_two_lane_backend"] == 53,
            "GATE_COUNT_MISMATCH")
    cases = [(a, b) for a in range(16) for b in range(16)]
    total = 0
    for n in LANES:
        for i in range(0, len(cases), n):
            batch = cases[i:i+n]
            inputs = {
                f"{letter}{bit}": tuple(bool((row[col] >> bit) & 1) for row in batch)
                for col, letter in enumerate(("a", "b")) for bit in range(4)
            }

            def gate(op, *args):
                if op == "XOR":
                    return tuple(a != b for a, b in zip(*args))
                if op == "AND":
                    return tuple(a and b for a, b in zip(*args))
                if op == "NOT":
                    return tuple(not a for a in args[0])
                raise RuntimeError("UNEXPECTED_GATE")

            outputs = circuit_module.evaluate(
                circuit, inputs, constant=lambda b: (b,) * n, gate=gate)
            observed = [sum(int(outputs[k][j]) << k for k in range(7)) for j in range(n)]
            require(observed == [3*a + 5*b for a, b in batch],
                    "BATCH_REFERENCE_MISMATCH")
            total += n
    print("BATCH_PLAINTEXT_SELFTEST=PASS CASES=" + str(total), flush=True)
    return circuit


def emit(value, run):
    line = json.dumps(value, sort_keys=True, allow_nan=False)
    print(line, flush=True)
    with (run / "benchmark_progress.jsonl").open("a", encoding="utf-8") as handle:
        handle.write(line + "\n")


def child(run):
    verify_kit()
    import guardian_fhe_circuit as circuit_module
    import guardian_nufhe_backend as backend
    import guardian_windows_handoff as windows

    circuit = self_test(circuit_module)
    windows.require_runtime()
    deps = backend._load_backend()
    selector, record, _ = windows.select_gpu(backend, deps)
    emit({"stage": "GPU_PREFLIGHT", "gpu": record["name"],
          "fp64_preflight": "PASS", "worker_cpu_fallback_allowed": False,
          "scope": "LOCAL_SYNTHETIC_ONLY", "production_key_release": "DENIED"}, run)

    with backend._context(selector, worker=True) as (deps, ctx, params, public):
        np = deps["np"]
        t = time.perf_counter()
        secret, cloud = ctx.make_key_pair(transform_type="NTT", tlwe_mask_size=1)
        ctx.thread.synchronize()
        emit({"stage": "LOCAL_DISPOSABLE_KEY_READY",
              "context_seconds": public["context_creation_seconds"],
              "key_generation_seconds": time.perf_counter() - t,
              "production_material_used": False}, run)
        perf = deps["nufhe"].PerformanceParameters(
            params, ntt_base_method="c", ntt_mul_method="c", ntt_lsh_method="c",
            use_constant_memory_multi_iter=False, use_constant_memory_single_iter=False,
            transforms_per_block=1, single_kernel_bootstrap=False, low_end_device=True)
        vm = ctx.make_virtual_machine(cloud, perf_params=perf)
        operations = {"XOR": vm.gate_xor, "AND": vm.gate_and, "NOT": vm.gate_not}
        summary = []
        baseline_rate = None
        for n in LANES:
            print("BATCH_START=" + str(n), flush=True)
            fixture = np.array([secrets.randbelow(16) for _ in range(n*2)],
                               dtype=np.uint8).reshape(n, 2)
            fixture[0] = (0, 0)
            fixture[-1] = (15, 15)
            bits = ((fixture[..., None] >> np.arange(4, dtype=np.uint8)) & 1).astype(bool)
            expected = 3*fixture[:, 0].astype(np.uint16) + 5*fixture[:, 1].astype(np.uint16)
            expected_bits = ((expected[:, None] >> np.arange(7, dtype=np.uint16)) & 1).astype(bool)
            try:
                for repeat in range(REPEATS):
                    t = time.perf_counter()
                    encrypted = ctx.encrypt(secret, bits)
                    ctx.thread.synchronize()
                    encryption_s = time.perf_counter() - t
                    a, b = encrypted.a.get(), encrypted.b.get()
                    backend._array(np, "a", a, "int32", (n, 2, 4, 500))
                    backend._array(np, "b", b, "int32", (n, 2, 4))
                    t = time.perf_counter()
                    inputs = {}
                    for col, letter in enumerate(("a", "b")):
                        for bit in range(4):
                            arrays = {"a": np.ascontiguousarray(a[:, col, bit, :]),
                                      "b": np.ascontiguousarray(b[:, col, bit])}
                            inputs[f"{letter}{bit}"] = backend._lwe(
                                deps, ctx, params, arrays, (n,))
                    ctx.thread.synchronize()
                    upload_s = time.perf_counter() - t
                    t = time.perf_counter()
                    outputs = circuit_module.evaluate(
                        circuit, inputs,
                        constant=lambda val: vm.gate_constant(np.full((n,), val, dtype=bool)),
                        gate=lambda op, *args: operations[op](*args))
                    ctx.thread.synchronize()
                    circuit_s = time.perf_counter() - t
                    t = time.perf_counter()
                    result = {"a": np.ascontiguousarray(np.stack(
                                  [sample.a.get() for sample in outputs], axis=1)),
                              "b": np.ascontiguousarray(np.stack(
                                  [sample.b.get() for sample in outputs], axis=1))}
                    backend._array(np, "result.a", result["a"], "int32", (n, 7, 500))
                    backend._array(np, "result.b", result["b"], "int32", (n, 7))
                    result_transfer_s = time.perf_counter() - t
                    t = time.perf_counter()
                    samples = backend._lwe(deps, ctx, params, result, (n, 7))
                    decoded = np.asarray(ctx.decrypt(secret, samples), dtype=bool)
                    ctx.thread.synchronize()
                    decrypt_s = time.perf_counter() - t
                    require(decoded.shape == expected_bits.shape, "DECRYPTED_SHAPE_MISMATCH")
                    mismatch_bits = int(np.count_nonzero(decoded != expected_bits))
                    mismatch_outputs = int(np.count_nonzero(np.any(decoded != expected_bits, axis=1)))
                    decoded.fill(False)
                    rate = n / circuit_s
                    row = {"stage": "BATCH_RESULT", "rows": n, "weights": 2*n,
                           "repeat": repeat + 1,
                           "timing": "FIRST_USE_OF_SHAPE" if repeat == 0 else "WARM_SAME_SHAPE",
                           "gate_calls": 53, "logical_gate_evaluations": 53*n,
                           "circuit_seconds": circuit_s, "rows_per_second": rate,
                           "encryption_seconds": encryption_s,
                           "ciphertext_upload_seconds": upload_s,
                           "ciphertext_download_seconds": result_transfer_s,
                           "decryption_seconds": decrypt_s,
                           "compared_bits": 7*n, "compared_outputs": n,
                           "mismatch_bits": mismatch_bits, "mismatch_outputs": mismatch_outputs,
                           "exact_match": mismatch_bits == 0 and mismatch_outputs == 0}
                    if repeat == 1:
                        if n == 2:
                            baseline_rate = rate
                        row["warm_throughput_vs_two_rows"] = rate / baseline_rate
                        summary.append(row)
                    emit(row, run)
                    require(row["exact_match"], "ENCRYPTED_BATCH_CORRECTNESS_FAILED")
                    del encrypted, a, b, inputs, outputs, result, samples, decoded, arrays
            finally:
                fixture.fill(0)
                bits.fill(False)
                expected.fill(0)
                expected_bits.fill(False)
        del vm, operations, cloud, secret
    emit({"stage": "FINAL", "result": "PASS_LOCAL_SYNTHETIC_GPU_BATCH_BENCHMARK",
          "batches": list(LANES), "repeats_per_batch": REPEATS,
          "compared_outputs": sum(LANES)*REPEATS,
          "compared_bits": sum(LANES)*REPEATS*7,
          "mismatch_bits": 0, "warm_results": summary,
          "full_model_inference_tested": False, "confidentiality_established": False,
          "cross_host_separation_tested": False, "gpu_execution_attested": False,
          "physical_zeroization_verified": False, "production_key_release": "DENIED"}, run)
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--child", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    verify_kit()
    if args.self_test:
        import guardian_fhe_circuit as circuit_module
        self_test(circuit_module)
        return 0
    if args.child:
        return child(args.child)
    base = Path.home() / "swarm-guardian-research"
    require(base.is_dir(), "EXISTING_RESEARCH_DIRECTORY_REQUIRED")
    run = Path(tempfile.mkdtemp(prefix="guardian_batch_", dir=str(base)))
    print("RUN_DIR=" + str(run), flush=True)
    print("BENCHMARK_TIME_LIMIT_SECONDS=" + str(LIMIT_SECONDS), flush=True)
    p = subprocess.Popen([sys.executable, "-B", "-I", str(Path(__file__).resolve()),
                          "--child", str(run)])
    start = time.monotonic()
    stop = None
    try:
        while p.poll() is None:
            remaining = LIMIT_SECONDS - (time.monotonic() - start)
            if remaining <= 0:
                stop = "TIME_LIMIT_REACHED"
                break
            try:
                p.wait(timeout=min(20, remaining))
            except subprocess.TimeoutExpired:
                print("BENCHMARK_RUNNING_SECONDS=" + str(round(time.monotonic()-start)), flush=True)
    except KeyboardInterrupt:
        stop = "USER_INTERRUPTED"
    finally:
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait(timeout=10)
    print("BENCHMARK_CHILD_EXIT=" + str(p.returncode), flush=True)
    print("BENCHMARK_STOP_REASON=" + str(stop), flush=True)
    print("BENCHMARK_RECEIPT=" + str(run / "benchmark_progress.jsonl"), flush=True)
    return 0 if stop is None and p.returncode == 0 else 2


if __name__ == "__main__":
    sys.exit(main())
