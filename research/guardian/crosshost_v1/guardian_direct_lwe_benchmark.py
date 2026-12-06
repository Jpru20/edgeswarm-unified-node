#!/usr/bin/env python3
"""Synthetic local LWE linear arithmetic experiment; no production keys.

Uses existing pinned NuFHE low-level key/encrypt/decrypt functions with the
original LWE noise, but multi-bit torus messages instead of Boolean encoding.
A separate OpenCL context computes only ciphertext/public integer products.
Signed wide rows test noise limits and owner-side summation of chunked results.
This is not a full FHE replacement, security audit, or remote attestation.
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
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
LIMIT = 600
KERNEL = r"""
__kernel void linear(__global const uint *ct, __global const int *x,
                     __global uint *out, const uint lanes,
                     const uint groups, const uint cols) {
    size_t i = get_global_id(0);
    if (i >= ((size_t)lanes)*501u) return;
    size_t lane = i/501u;
    size_t k = i%501u;
    size_t g = lane%groups;
    size_t base = lane*cols*501u+k;
    uint sum = 0u;
    for (uint j=0u; j<cols; ++j) {
        sum += ct[base + ((size_t)j)*501u] * ((uint)x[g*cols+j]);
    }
    out[i] = sum;
}
"""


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


def emit(run, value):
    line = json.dumps(value, sort_keys=True, allow_nan=False)
    print(line, flush=True)
    with (run / "direct_lwe_receipt.jsonl").open("a", encoding="utf-8") as f:
        f.write(line + "\n")


def modulus_for(np, x, signed):
    require(x.dtype == np.int32 and x.ndim == 2, "PUBLIC_VECTOR_SCHEMA")
    require((np.abs(x.astype(np.int64)) <= 8).all(), "PUBLIC_VECTOR_RANGE")
    if not signed:
        require((x >= 0).all(), "UNSIGNED_PUBLIC_VECTOR_REQUIRED")
    bound = int(np.abs(x.astype(np.int64)).sum(axis=1).max()) * (8 if signed else 15)
    modulus = 1 << max(1, (2*bound if signed else bound).bit_length())
    require(modulus <= 32768 and (2**32) % modulus == 0, "MESSAGE_MODULUS_RANGE")
    return modulus, bound


def encode(np, values, modulus):
    step = (2**32)//modulus
    return ((values.astype(np.int64) % modulus)*step).astype(np.uint32).view(np.int32)


def decode(np, phases, modulus, signed):
    require(phases.dtype == np.int32, "TORUS_PHASE_DTYPE")
    step = (2**32)//modulus
    result = (((phases.view(np.uint32).astype(np.uint64)+step//2)//step)
              % modulus).astype(np.int64)
    if signed:
        result = np.where(result >= modulus//2, result-modulus, result)
    return result


class LinearWorker:
    """Worker context has no key or plaintext argument. Local process only."""

    def __init__(self, np, cl, device):
        self.np, self.cl = np, cl
        started = time.perf_counter()
        self.context = cl.Context(devices=[device])
        self.queue = cl.CommandQueue(
            self.context, properties=cl.command_queue_properties.PROFILING_ENABLE)
        self.program = cl.Program(self.context, KERNEL).build()
        self.kernel = cl.Kernel(self.program, "linear")
        self.setup_seconds = time.perf_counter()-started

    def evaluate(self, ct, x):
        np, cl = self.np, self.cl
        require(ct.ndim == 4 and ct.dtype == np.uint32 and ct.flags.c_contiguous
                and ct.shape[-1] == 501, "CIPHERTEXT_SCHEMA")
        rows, groups, cols, _ = ct.shape
        require(1 <= rows <= 256 and 1 <= groups <= 16 and 1 <= cols <= 32
                and rows*groups*cols <= 4096, "BOUNDED_WORKLOAD")
        require(x.shape == (groups, cols) and x.dtype == np.int32
                and x.flags.c_contiguous, "PUBLIC_VECTOR_SCHEMA")
        result = np.empty((rows, groups, 501), dtype=np.uint32)
        t = time.perf_counter()
        flags = cl.mem_flags
        cbuf = xbuf = obuf = None
        try:
            cbuf = cl.Buffer(self.context, flags.READ_ONLY | flags.COPY_HOST_PTR, hostbuf=ct)
            xbuf = cl.Buffer(self.context, flags.READ_ONLY | flags.COPY_HOST_PTR, hostbuf=x)
            obuf = cl.Buffer(self.context, flags.WRITE_ONLY, result.nbytes)
            self.queue.finish()
            upload = time.perf_counter()-t
            lanes = rows*groups
            event = self.kernel(self.queue, (lanes*501,), None, cbuf, xbuf, obuf,
                                np.uint32(lanes), np.uint32(groups), np.uint32(cols))
            event.wait()
            kernel_seconds = (event.profile.end-event.profile.start)*1e-9
            td = time.perf_counter()
            cl.enqueue_copy(self.queue, result, obuf, is_blocking=True)
            return result, {"worker_wall_seconds": time.perf_counter()-t,
                            "gpu_kernel_seconds": kernel_seconds,
                            "worker_upload_and_allocate_seconds": upload,
                            "worker_download_seconds": time.perf_counter()-td,
                            "ciphertext_input_bytes": ct.nbytes,
                            "ciphertext_output_bytes": result.nbytes,
                            "public_input_bytes": x.nbytes}
        finally:
            self.queue.finish()
            for buf in (cbuf, xbuf, obuf):
                if buf is not None:
                    buf.release()


def check_ciphertext_arithmetic(np, worker, ct, x, observed):
    # Reference only, owner-side, outside worker timing. No plaintext/key used.
    reference = np.sum(ct*x.astype(np.uint32)[None,:,:,None],
                       axis=2, dtype=np.uint32)
    return int(np.count_nonzero(reference != observed))


def run_case(run, name, deps, ctx, params, key, rng, worker, fixture, x, signed, repeat):
    np, lwe = deps["np"], deps["lwe"]
    rows, cols = fixture.shape
    groups, width = x.shape
    require(cols == groups*width and fixture.dtype == np.int32, "FIXTURE_SCHEMA")
    require(((fixture >= (-8 if signed else 0)) &
             (fixture <= (7 if signed else 15))).all(), "FIXTURE_RANGE")
    modulus, bound = modulus_for(np, x, signed)
    grouped = fixture.reshape(rows, groups, width)
    expected_parts = np.sum(grouped.astype(np.int64)*x[None,:,:], axis=2)
    message = encode(np, grouped, modulus)
    thr = ctx.thread
    noise = params.in_out_params.min_noise
    t = time.perf_counter()
    ct = lwe.LweSampleArray.empty(thr, params.in_out_params, message.shape)
    lwe.lwe_encrypt(thr, rng, ct, thr.to_device(message), noise, key)
    thr.synchronize()
    packed = np.empty((rows, groups, width, 501), dtype=np.uint32)
    packed[..., :500] = ct.a.get().view(np.uint32)
    packed[..., 500] = ct.b.get().view(np.uint32)
    encryption_s = time.perf_counter()-t
    result, timing = worker.evaluate(packed, x)
    arithmetic_mismatches = check_ciphertext_arithmetic(np, worker, packed, x, result)
    require(arithmetic_mismatches == 0, "GPU_CIPHERTEXT_ARITHMETIC_MISMATCH")
    t = time.perf_counter()
    variance = (noise**2*np.sum(x.astype(np.float64)**2, axis=1))
    v = np.ascontiguousarray(np.broadcast_to(variance, (rows,groups)), dtype=np.float32)
    result_sample = lwe.LweSampleArray(
        params.in_out_params,
        thr.to_device(np.ascontiguousarray(result[..., :500]).view(np.int32)),
        thr.to_device(np.ascontiguousarray(result[..., 500]).view(np.int32)),
        thr.to_device(v))
    phase = lwe.lwe_decrypt(thr, result_sample, key)
    decoded = decode(np, phase, modulus, signed)
    require(decoded.shape == expected_parts.shape, "DECODED_SHAPE_MISMATCH")
    decryption_s = time.perf_counter()-t
    part_errors = int(np.count_nonzero(decoded != expected_parts))
    output_errors = int(np.count_nonzero(decoded.sum(axis=1) != expected_parts.sum(axis=1)))
    row = {"stage": "CASE", "case": name, "repeat": repeat, "rows": rows,
           "columns": cols, "chunk_width": width, "chunks_per_row": groups,
           "message_modulus": modulus, "public_bound_per_chunk": bound,
           "original_lwe_noise_stdev": float(noise),
           "estimated_max_chunk_noise_stdev": float(np.sqrt(variance.max())),
           "decode_half_spacing": 0.5/modulus,
           "compared_partial_outputs": rows*groups, "compared_final_outputs": rows,
           "partial_mismatches": part_errors, "output_mismatches": output_errors,
           "gpu_ciphertext_coefficient_mismatches": arithmetic_mismatches,
           "exact_match": part_errors == 0 and output_errors == 0,
           "owner_encryption_and_download_seconds": encryption_s,
           "owner_decryption_seconds": decryption_s,
           "owner_sums_decrypted_chunks": groups > 1,
           "evaluation_key_bytes": 0, "bootstrap_calls": 0,
           "worker_secret_key_argument": False, **timing}
    if name == "BASELINE_256x2":
        row["reference_boolean_warm_seconds"] = 37.4661974000046
        row["ratio_boolean_circuit_to_direct_worker_wall"] = (
            row["reference_boolean_warm_seconds"]/timing["worker_wall_seconds"])
    emit(run, row)
    message.fill(0)
    expected_parts.fill(0)
    phase.fill(0)
    decoded.fill(0)
    return row


def child(run):
    verify_kit()
    import guardian_nufhe_backend as backend
    import guardian_windows_handoff as windows
    windows.require_runtime()
    deps = backend._load_backend()
    np = deps["np"]
    selector, record, _ = windows.select_gpu(backend, deps)
    device, _ = backend._select_device(deps, selector, worker=True)
    worker = LinearWorker(np, deps["cl"], device)
    emit(run, {"stage": "GPU_PREFLIGHT", "gpu": record["name"],
               "gpu_program_build_seconds": worker.setup_seconds,
               "worker_cpu_fallback_allowed": False,
               "scope": "LOCAL_SYNTHETIC_LWE_LINEAR_ONLY",
               "production_key_release": "DENIED"})
    # Exhaustively check wrap and signed encoding, not crypto.
    for modulus in (128, 256, 1024, 4096):
        vals = np.arange(-modulus//2, modulus//2, dtype=np.int32)
        require(np.array_equal(decode(np, encode(np, vals, modulus), modulus, True), vals),
                "ENCODING_SELFTEST_FAILED")
    emit(run, {"stage": "ENCODING_SELFTEST", "result": "PASS"})
    all_rows = []
    with backend._context(selector, worker=False) as (deps, ctx, params, _):
        rng = deps["nufhe"].SecureRNG()
        key = deps["lwe"].LweKey.from_rng(ctx.thread, params.in_out_params, rng)
        ctx.thread.synchronize()
        fixture_rng = np.random.default_rng(20261206)
        for rep in range(1,4):
            fixture = fixture_rng.integers(0,16,size=(256,2),dtype=np.int32)
            fixture[:2] = ((0,0),(15,15))
            try:
                row = run_case(run, "BASELINE_256x2", deps, ctx, params, key, rng,
                               worker, fixture, np.array([[3,5]], dtype=np.int32), False, rep)
                all_rows.append(row)
                require(row["exact_match"], "BASELINE_ENCRYPTED_RESULT_MISMATCH")
            finally:
                fixture.fill(0)
        for columns in (8,32):
            public = np.resize(np.array([-8,7,-6,5,-4,3,-2,1],dtype=np.int32),columns)
            for rep in (1,2):
                fixture = fixture_rng.integers(-8,8,size=(128,columns),dtype=np.int32)
                fixture[0] = -8
                fixture[1] = 7
                try:
                    for width in (columns,2):
                        label = f"SIGNED_128x{columns}_CHUNK{width}"
                        row = run_case(run, label, deps, ctx, params, key, rng, worker,
                                       fixture, np.ascontiguousarray(public.reshape(-1,width)),
                                       True, rep)
                        all_rows.append(row)
                finally:
                    fixture.fill(0)
        del key
    baseline = [r for r in all_rows if r["case"] == "BASELINE_256x2"]
    chunks = [r for r in all_rows if r["owner_sums_decrypted_chunks"]]
    direct_wide = [r for r in all_rows if r["columns"] > 2 and
                   not r["owner_sums_decrypted_chunks"]]
    chunk_ok = all(r["exact_match"] for r in chunks)
    emit(run, {"stage": "FINAL",
               "result": "PASS_DIRECT_LWE_AND_CHUNKED_SYNTHETIC" if chunk_ok
                         else "PASS_BASELINE_CHUNKED_NOISE_LIMIT_OBSERVED",
               "baseline_exact": all(r["exact_match"] for r in baseline),
               "chunked_exact": chunk_ok,
               "wide_direct_exact": all(r["exact_match"] for r in direct_wide),
               "wide_direct_output_mismatches": sum(r["output_mismatches"] for r in direct_wide),
               "chunked_output_mismatches": sum(r["output_mismatches"] for r in chunks),
               "chunked_partial_mismatches": sum(r["partial_mismatches"] for r in chunks),
               "baseline_worker_wall_seconds": [r["worker_wall_seconds"] for r in baseline],
               "gpu_ciphertext_arithmetic_mismatches": 0,
               "production_key_release": "DENIED", "evaluation_key_generated": False,
               "full_model_inference_tested": False, "confidentiality_established": False,
               "cross_host_separation_tested": False, "gpu_execution_attested": False,
               "physical_zeroization_verified": False, "application_secret_key_file_written": False})
    return 0


def main():
    verify_kit()
    if len(sys.argv) == 3 and sys.argv[1] == "--child":
        return child(Path(sys.argv[2]))
    require(len(sys.argv) == 1, "UNEXPECTED_ARGUMENTS")
    base = Path.home() / "swarm-guardian-research"
    require(base.is_dir(), "EXISTING_RESEARCH_DIRECTORY_REQUIRED")
    run = Path(tempfile.mkdtemp(prefix="guardian_direct_lwe_", dir=str(base)))
    print("RUN_DIR=" + str(run), flush=True)
    print("DIRECT_LWE_TIME_LIMIT_SECONDS=" + str(LIMIT), flush=True)
    p = subprocess.Popen([sys.executable, "-B", "-I", str(Path(__file__).resolve()),
                          "--child", str(run)])
    start = time.monotonic()
    stop = None
    try:
        while p.poll() is None:
            remaining = LIMIT-(time.monotonic()-start)
            if remaining <= 0:
                stop = "TIME_LIMIT_REACHED"
                break
            try:
                p.wait(timeout=min(15, remaining))
            except subprocess.TimeoutExpired:
                print("DIRECT_LWE_RUNNING_SECONDS=" + str(round(time.monotonic()-start)), flush=True)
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
    print("DIRECT_LWE_CHILD_EXIT=" + str(p.returncode), flush=True)
    print("DIRECT_LWE_STOP_REASON=" + str(stop), flush=True)
    print("DIRECT_LWE_RECEIPT=" + str(run / "direct_lwe_receipt.jsonl"), flush=True)
    return 0 if stop is None and p.returncode == 0 else 2


if __name__ == "__main__":
    sys.exit(main())
