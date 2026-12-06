#!/usr/bin/env python3
"""Local synthetic packed TLWE linear-layer experiment, not production crypto.

Encrypt independent synthetic signed 4-bit weights as coefficient-packed
torus polynomials, using the existing pinned NuFHE TLWE encrypt-zero routine.
A separate OpenCL context multiplies only ciphertexts by a public reversed
input polynomial in Z/(2^32)[X]/(X^1024+1). The owner extracts row-end LWE
samples and decrypts only those samples using the existing LWE decrypt routine.
No bootstrapping, cloud key, secret-key file or remote network service.
The ring parameters are inherited research parameters, not a security claim.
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
    "guardian_direct_lwe_benchmark.py": "766327fbdd5c1fe9d3c506c59d18a2c5e2fc333429550c2702022969f4180e55",
}
N = 1024
LIMIT = 600
KERNEL = r"""
__kernel void packed_dot(__global const uint *ct,
                         __global const int *rev_x,
                         __global uint *out, const uint width) {
    size_t i = get_global_id(0);
    uint k = (uint)(i % 1024u);
    size_t base = i-k;
    uint sum = 0u;
    for (uint j=0u; j<width; ++j) {
        uint term = ct[base + ((k+1024u-j)%1024u)] * ((uint)rev_x[j]);
        if (j>k) sum -= term;
        else sum += term;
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
    with (run / "packed_tlwe_receipt.jsonl").open("a", encoding="utf-8") as f:
        f.write(line + "\n")


def reference_mul(np, ct, public_reversed):
    """Public ciphertext arithmetic reference only; outside worker timing."""
    out = np.zeros_like(ct)
    for j, value in enumerate(public_reversed):
        shifted = np.roll(ct, j, axis=-1)
        if j:
            shifted[..., :j] = -shifted[..., :j]
        out += shifted * np.uint32(int(value) & 0xffffffff)
    return out


def extract(np, ct, polynomials, positions):
    """Coefficient t extraction: b[t], a[t-j] or -a[t-j+N]."""
    degree = ct.shape[-1]
    require(ct.dtype == np.uint32 and ct.ndim == 3 and ct.shape[1] == 2,
            "POLYNOMIAL_SCHEMA")
    require(polynomials.shape == positions.shape and positions.ndim == 1
            and (positions >= 0).all() and (positions < degree).all()
            and (polynomials >= 0).all() and (polynomials < len(ct)).all(),
            "EXTRACTION_INDEX_SCHEMA")
    idx = positions[:, None] - np.arange(degree, dtype=np.int64)[None, :]
    vals = ct[polynomials[:, None], 0, idx % degree]
    a = np.ascontiguousarray(np.where(idx >= 0, vals, -vals), dtype=np.uint32)
    b = np.ascontiguousarray(ct[polynomials, 1, positions])
    return a, b


def public_selftest(np):
    # Small noiseless algebra test with public toy numbers, not encryption.
    a = np.array([3,5,7,11,13,17,19,23], dtype=np.uint32)
    s = np.array([1,0,1,1,0,0,1,0], dtype=np.int32)
    message = np.array([2,4,6,8,1,3,5,7], dtype=np.uint32)
    b = reference_mul(np, a, s) + message
    ct = np.stack((a,b))[None,:,:]
    x = np.array([-3,5], dtype=np.int32)
    out = reference_mul(np, ct, x[::-1])
    positions = np.arange(1,8,2,dtype=np.int64)
    ae, be = extract(np, out, np.zeros(4,dtype=np.int64), positions)
    phase = be - np.sum(ae*s.astype(np.uint32)[None,:],axis=1,dtype=np.uint32)
    expected = (message.reshape(4,2).astype(np.int64)*x[None,:]).sum(axis=1)
    require(np.array_equal(phase, expected.astype(np.uint32)),
            "PUBLIC_PACKING_EXTRACTION_SELFTEST_FAILED")


class Worker:
    """Ciphertext-only GPU API in a distinct context, same local process."""

    def __init__(self, np, cl, device):
        self.np, self.cl = np, cl
        started = time.perf_counter()
        self.context = cl.Context(devices=[device])
        self.queue = cl.CommandQueue(
            self.context, properties=cl.command_queue_properties.PROFILING_ENABLE)
        self.program = cl.Program(self.context, KERNEL).build()
        self.kernel = cl.Kernel(self.program, "packed_dot")
        self.setup = time.perf_counter()-started

    def evaluate(self, ct, x):
        np, cl = self.np, self.cl
        require(ct.dtype == np.uint32 and ct.flags.c_contiguous
                and ct.ndim == 3 and ct.shape[1:] == (2,N)
                and 1 <= ct.shape[0] <= 128, "WORKER_CIPHERTEXT_SCHEMA")
        require(x.dtype == np.int32 and x.ndim == 1 and x.flags.c_contiguous
                and 1 <= len(x) <= N and (np.abs(x.astype(np.int64)) <= 8).all(),
                "WORKER_PUBLIC_INPUT_SCHEMA")
        rev = np.ascontiguousarray(x[::-1])
        out = np.empty_like(ct)
        started = time.perf_counter()
        buffers = []
        try:
            flags = cl.mem_flags
            buffers.append(cl.Buffer(self.context, flags.READ_ONLY | flags.COPY_HOST_PTR,
                                     hostbuf=ct))
            buffers.append(cl.Buffer(self.context, flags.READ_ONLY | flags.COPY_HOST_PTR,
                                     hostbuf=rev))
            buffers.append(cl.Buffer(self.context, flags.WRITE_ONLY, out.nbytes))
            self.queue.finish()
            upload = time.perf_counter()-started
            event = self.kernel(self.queue, (ct.size,), None, *buffers, np.uint32(len(x)))
            event.wait()
            kernel = (event.profile.end-event.profile.start)*1e-9
            t = time.perf_counter()
            cl.enqueue_copy(self.queue, out, buffers[2], is_blocking=True)
            return out, {"worker_wall_seconds": time.perf_counter()-started,
                         "gpu_kernel_seconds": kernel,
                         "upload_and_allocate_seconds": upload,
                         "worker_download_seconds": time.perf_counter()-t}
        finally:
            self.queue.finish()
            for b in buffers:
                b.release()


def decrypt_positions(deps, ctx, ring, lwe_key, ct, poly, pos, noise):
    np, lwe = deps["np"], deps["lwe"]
    a, b = extract(np, ct, poly, pos)
    sample = lwe.LweSampleArray(
        ring.extracted_lweparams, ctx.thread.to_device(a.view(np.int32)),
        ctx.thread.to_device(b.view(np.int32)),
        ctx.thread.to_device(np.full(pos.shape, noise**2, dtype=np.float32)))
    return lwe.lwe_decrypt(ctx.thread, sample, lwe_key)


def run_case(run, deps, ctx, ring, ring_key, lwe_key, rng, perf, worker,
             fixture, x, signed, repeat, required, codec):
    np, tlwe = deps["np"], deps["tlwe"]
    rows, cols = fixture.shape
    require(cols == len(x) and N%cols == 0 and fixture.dtype == np.int32,
            "MATRIX_LAYOUT_SCHEMA")
    require(((fixture >= (-8 if signed else 0)) &
             (fixture <= (7 if signed else 15))).all(), "WEIGHT_RANGE")
    per_poly = N//cols
    count = (rows+per_poly-1)//per_poly
    require(count <= 128, "PACKED_BATCH_LIMIT")
    bound = int(np.abs(x.astype(np.int64)).sum()) * (8 if signed else 15)
    modulus = 1 << max(1,(2*bound if signed else bound).bit_length())
    require(modulus <= 2**20, "MODULUS_BOUND")
    expected = (fixture.astype(np.int64)*x[None,:]).sum(axis=1)
    packed = np.zeros((count,N),dtype=np.int32)
    packed.reshape(-1)[:rows*cols] = fixture.reshape(-1)
    message = codec.encode(np, packed, modulus)
    noise = ring.min_noise
    t = time.perf_counter()
    ct_zero = tlwe.TLweSampleArray.empty(ctx.thread, ring, (count,))
    tlwe.tlwe_encrypt_zero(ctx.thread, rng, ct_zero, noise, ring_key, perf)
    ctx.thread.synchronize()
    ct = np.ascontiguousarray(ct_zero.a.coeffs.get().view(np.uint32))
    require(ct.shape == (count,2,N), "ENCRYPTED_RING_SHAPE")
    ct[:,1,:] += message.view(np.uint32)
    owner_enc = time.perf_counter()-t
    poly = np.arange(rows,dtype=np.int64)//per_poly
    pos = (np.arange(rows,dtype=np.int64)%per_poly)*cols + cols-1
    # Owner checks first and last encrypted weight of each row before evaluation.
    pcheck = np.concatenate((poly,poly))
    ccheck = np.concatenate((pos-cols+1,pos))
    orig_phase = decrypt_positions(deps,ctx,ring,lwe_key,ct,pcheck,ccheck,noise)
    orig = codec.decode(np,orig_phase,modulus,signed)
    roundtrip_errors = int(np.count_nonzero(orig !=
                                           np.concatenate((fixture[:,0],fixture[:,-1]))))
    require(roundtrip_errors == 0, "OWNER_INPUT_ROUNDTRIP_FAILED")
    orig_phase.fill(0)
    orig.fill(0)
    out, timing = worker.evaluate(ct,x)
    ref = reference_mul(np,ct,x[::-1])
    arithmetic_errors = int(np.count_nonzero(ref!=out))
    require(arithmetic_errors == 0,"GPU_CIPHERTEXT_COEFFICIENT_MISMATCH")
    t = time.perf_counter()
    out_noise = float(noise*np.sqrt(np.sum(x.astype(np.float64)**2)))
    phase = decrypt_positions(deps,ctx,ring,lwe_key,out,poly,pos,out_noise)
    decoded = codec.decode(np,phase,modulus,signed)
    owner_dec = time.perf_counter()-t
    mismatch = int(np.count_nonzero(decoded != expected))
    row = {"stage":"CASE","rows":rows,"columns":cols,"repeat":repeat,
           "signed":signed,"required_exact":required,"message_modulus":modulus,
           "ring_degree":N,"ring_mask_polynomials":1,"packed_ciphertexts":count,
           "rows_per_full_polynomial":per_poly,"plaintext_weight_count":rows*cols,
           "packed_input_bytes":ct.nbytes,"packed_response_bytes":out.nbytes,
           "bytes_per_weight":ct.nbytes/(rows*cols),
           "unpacked_lwe_input_bytes":rows*cols*2004,
           "compression_vs_unpacked_lwe":rows*cols*2004/ct.nbytes,
           "evaluation_key_bytes":0,"bootstrap_calls":0,"owner_chunk_summation":False,
           "ring_noise_stdev":float(noise),"estimated_output_noise_stdev":out_noise,
           "decode_half_spacing":0.5/modulus,
           "owner_input_roundtrip_checks":2*rows,"owner_input_mismatches":roundtrip_errors,
           "gpu_ciphertext_coefficient_mismatches":arithmetic_errors,
           "compared_outputs":rows,"output_mismatches":mismatch,
           "exact_match":mismatch==0,"owner_encryption_and_download_seconds":owner_enc,
           "owner_extraction_and_decryption_seconds":owner_dec,
           "worker_secret_key_argument":False,**timing}
    emit(run,row)
    for arr in (packed,message,expected,phase,decoded):
        arr.fill(0)
    require(not required or mismatch==0,"REQUIRED_PACKED_OUTPUT_MISMATCH")
    return row


def child(run):
    verify_kit()
    import guardian_nufhe_backend as backend
    import guardian_windows_handoff as windows
    import guardian_direct_lwe_benchmark as codec

    windows.require_runtime()
    deps = backend._load_backend()
    np = deps["np"]
    public_selftest(np)
    emit(run,{"stage":"PACKING_EXTRACTION_SELFTEST","result":"PASS"})
    selector, record, _ = windows.select_gpu(backend,deps)
    device,_ = backend._select_device(deps,selector,worker=True)
    worker = Worker(np,deps["cl"],device)
    emit(run,{"stage":"GPU_PREFLIGHT","gpu":record["name"],
              "program_build_seconds":worker.setup,"worker_cpu_fallback_allowed":False,
              "scope":"LOCAL_SYNTHETIC_TLWE_LINEAR_ONLY","production_key_release":"DENIED"})
    results = []
    with backend._context(selector,worker=False) as (deps,ctx,params,_):
        ring = params.tgsw_params.tlwe_params
        require(ring.polynomial_degree==N and ring.mask_size==1
                and ring.transform_type=="NTT","RING_PROFILE_MISMATCH")
        perf = deps["nufhe"].PerformanceParameters(
            params,ntt_base_method="c",ntt_mul_method="c",ntt_lsh_method="c",
            use_constant_memory_multi_iter=False,use_constant_memory_single_iter=False,
            transforms_per_block=1,single_kernel_bootstrap=False,low_end_device=True
        ).for_device(ctx.thread.device_params)
        rng = deps["nufhe"].SecureRNG()
        t = time.perf_counter()
        key = deps["tlwe"].TLweKey.from_rng(ctx.thread,ring,rng)
        lwe_key = deps["lwe"].LweKey.from_tlwe_key(ring.extracted_lweparams,key)
        ctx.thread.synchronize()
        emit(run,{"stage":"LOCAL_DISPOSABLE_RING_KEY_READY",
                  "key_generation_seconds":time.perf_counter()-t,
                  "noise_stdev":float(ring.min_noise)})
        fixture_rng = np.random.default_rng(20261206)
        for rows,cols,signed,required in (
                (256,2,False,True),(128,8,True,True),(128,32,True,True),
                (128,128,True,True),(128,256,True,True),(64,1024,True,False)):
            x = (np.resize(np.array([-8,7,-6,5,-4,3,-2,1],dtype=np.int32),cols)
                 if signed else np.array([3,5],dtype=np.int32))
            for rep in (1,2,3):
                fixture = fixture_rng.integers(-8 if signed else 0,8 if signed else 16,
                                               size=(rows,cols),dtype=np.int32)
                if signed:
                    fixture[0] = np.where(x>=0,7,-8)
                    fixture[1] = np.where(x>=0,-8,7)
                else:
                    fixture[:2] = ((0,0),(15,15))
                try:
                    results.append(run_case(run,deps,ctx,ring,key,lwe_key,rng,perf,
                                            worker,fixture,x,signed,rep,required,codec))
                finally:
                    fixture.fill(0)
        del key,lwe_key
    stress = [r for r in results if not r["required_exact"]]
    standard = [r for r in results if r["required_exact"]]
    emit(run,{"stage":"FINAL","result":"PASS_PACKED_TLWE_REQUIRED_CASES",
              "required_cases_exact":all(r["exact_match"] for r in standard),
              "required_compared_outputs":sum(r["compared_outputs"] for r in standard),
              "stress_cases_exact":all(r["exact_match"] for r in stress),
              "stress_compared_outputs":sum(r["compared_outputs"] for r in stress),
              "stress_output_mismatches":sum(r["output_mismatches"] for r in stress),
              "gpu_ciphertext_coefficient_mismatches":0,
              "evaluation_key_generated":False,"full_model_inference_tested":False,
              "cross_host_separation_tested":False,"confidentiality_established":False,
              "physical_zeroization_verified":False,"gpu_execution_attested":False,
              "application_secret_key_file_written":False,"production_key_release":"DENIED"})
    return 0


def main():
    verify_kit()
    if len(sys.argv)==3 and sys.argv[1]=="--child":
        return child(Path(sys.argv[2]))
    require(len(sys.argv)==1,"UNEXPECTED_ARGUMENTS")
    base = Path.home()/"swarm-guardian-research"
    require(base.is_dir(),"EXISTING_RESEARCH_DIRECTORY_REQUIRED")
    run = Path(tempfile.mkdtemp(prefix="guardian_packed_tlwe_",dir=str(base)))
    print("RUN_DIR="+str(run),flush=True)
    print("PACKED_TLWE_TIME_LIMIT_SECONDS="+str(LIMIT),flush=True)
    p = subprocess.Popen([sys.executable,"-B","-I",str(Path(__file__).resolve()),
                          "--child",str(run)])
    start = time.monotonic()
    stop = None
    try:
        while p.poll() is None:
            remaining = LIMIT-(time.monotonic()-start)
            if remaining<=0:
                stop="TIME_LIMIT_REACHED"
                break
            try:
                p.wait(timeout=min(15,remaining))
            except subprocess.TimeoutExpired:
                print("PACKED_TLWE_RUNNING_SECONDS="+str(round(time.monotonic()-start)),flush=True)
    except KeyboardInterrupt:
        stop="USER_INTERRUPTED"
    finally:
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait(timeout=10)
    print("PACKED_TLWE_CHILD_EXIT="+str(p.returncode),flush=True)
    print("PACKED_TLWE_STOP_REASON="+str(stop),flush=True)
    print("PACKED_TLWE_RECEIPT="+str(run/"packed_tlwe_receipt.jsonl"),flush=True)
    return 0 if stop is None and p.returncode==0 else 2


if __name__=="__main__":
    sys.exit(main())
