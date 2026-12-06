#!/usr/bin/env python3
"""Synthetic column-packed TLWE projection with direct owner GPU decryption.

Fixed public activation range [-8,8]; fixed message modulus chosen for the
worst-case signed 256-term dot product. Model weights are encrypted once.
Each encrypted polynomial packs one entire column. Worker accepts only
ciphertexts and public vectors and returns four summed encrypted polynomials. Owner decrypts
and sums the four tile results locally. A distinct owner-only GPU context computes
polynomial phases, which are compared exactly with the existing LWE extraction
method. The worker interface never receives keys or decoded phases. This is a
local synthetic test, not remote authentication or physical host separation.
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import statistics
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
    "guardian_packed_tlwe_benchmark.py": "e58431a33cd1045ae59f0e073ac41be51892222d3e922916cf8907f65dd2ad28",
}
N, ROWS, COLS, WIDTH = 1024, 1024, 1024, 256
GROUPS = COLS//WIDTH
POLYS = WIDTH
RESPONSE_BYTES = GROUPS*2*N*4
MODULUS = 65536
LIMIT = 600
KERNEL = r"""
__kernel void cached_dot(__global const uint *ct,
                         __global const int *x,
                         __global uint *out) {
    size_t i = get_global_id(0);
    size_t g = i/2048u;
    size_t k = i%2048u;
    size_t base = g*256u*2048u+k;
    uint sum = 0u;
    for(uint j=0u;j<256u;++j) {
        sum += ct[base+(size_t)j*2048u]*((uint)x[g*256u+j]);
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
        p = KIT/name
        require(p.is_file() and not p.is_symlink() and
                hashlib.sha256(p.read_bytes()).hexdigest()==digest,
                "SOURCE_PIN_MISMATCH:"+name)
    sys.path.insert(0,str(KIT))


def emit(run,value):
    line = json.dumps(value,sort_keys=True,allow_nan=False)
    print(line,flush=True)
    with (run/"owner_gpu_decryption_receipt.jsonl").open("a",encoding="utf-8") as f:
        f.write(line+"\n")


class CachedWorker:
    def __init__(self,np,cl,device,ct):
        require(ct.shape==(GROUPS,POLYS,2,N) and ct.dtype==np.uint32
                and ct.flags.c_contiguous,"WORKER_CIPHERTEXT_SCHEMA")
        self.np,self.cl = np,cl
        self.shape = (GROUPS,2,N)
        self.size = GROUPS*2*N
        self.bytes = RESPONSE_BYTES
        self.buffers = []
        t = time.perf_counter()
        self.context = cl.Context(devices=[device])
        self.queue = cl.CommandQueue(
            self.context,properties=cl.command_queue_properties.PROFILING_ENABLE)
        self.program = cl.Program(self.context,KERNEL).build()
        self.kernel = cl.Kernel(self.program,"cached_dot")
        self.build_seconds = time.perf_counter()-t
        t = time.perf_counter()
        flags = cl.mem_flags
        try:
            self.buffers.append(cl.Buffer(self.context,flags.READ_ONLY |
                                          flags.COPY_HOST_PTR,hostbuf=ct))
            self.buffers.append(cl.Buffer(self.context,flags.READ_ONLY,COLS*4))
            self.buffers.append(cl.Buffer(self.context,flags.WRITE_ONLY,self.bytes))
            self.queue.finish()
        except BaseException:
            self.close()
            raise
        self.cache_upload_seconds = time.perf_counter()-t

    def evaluate(self,x):
        np,cl = self.np,self.cl
        require(x.shape==(COLS,) and x.dtype==np.int32 and
                (np.abs(x.astype(np.int64))<=8).all(),"WORKER_INPUT_RANGE")
        public_x = np.ascontiguousarray(x)
        out = np.empty(self.shape,dtype=np.uint32)
        t = time.perf_counter()
        cl.enqueue_copy(self.queue,self.buffers[1],public_x,is_blocking=True)
        input_s = time.perf_counter()-t
        ev = self.kernel(self.queue,(self.size,),None,*self.buffers)
        ev.wait()
        kernel_s = (ev.profile.end-ev.profile.start)*1e-9
        td = time.perf_counter()
        cl.enqueue_copy(self.queue,out,self.buffers[2],is_blocking=True)
        return out,{"worker_wall_seconds":time.perf_counter()-t,
                    "gpu_kernel_seconds":kernel_s,"public_input_upload_seconds":input_s,
                    "encrypted_output_download_seconds":time.perf_counter()-td,
                    "weight_reupload_bytes":0,"public_input_bytes":x.nbytes,
                    "encrypted_response_bytes":out.nbytes}

    def close(self):
        self.queue.finish()
        for b in self.buffers:
            b.release()
        self.buffers.clear()


OWNER_KERNEL = r"""
__kernel void owner_phase(__global const uint *ct,
                          __global const uint *secret,
                          __global uint *phase) {
    size_t i = get_global_id(0);
    uint k = (uint)(i%1024u);
    size_t g = i/1024u;
    size_t base = g*2048u;
    uint product = 0u;
    for(uint j=0u;j<1024u;++j) {
        uint term = ct[base+((k+1024u-j)%1024u)]*secret[j];
        if(j>k) product -= term;
        else product += term;
    }
    phase[i] = ct[base+1024u+k]-product;
}
"""


class OwnerDecoder:
    """Trusted owner context only. Never instantiated by the worker interface."""
    def __init__(self,np,cl,device,ring_key):
        self.np,self.cl = np,cl
        self.buffers = []
        t = time.perf_counter()
        self.context = cl.Context(devices=[device])
        self.queue = cl.CommandQueue(
            self.context,properties=cl.command_queue_properties.PROFILING_ENABLE)
        self.program = cl.Program(self.context,OWNER_KERNEL).build()
        self.kernel = cl.Kernel(self.program,"owner_phase")
        flags = cl.mem_flags
        host_secret = ring_key.key.coeffs.get()
        try:
            require(host_secret.shape==(1,N) and host_secret.dtype==np.int32
                    and host_secret.flags.c_contiguous
                    and np.all((host_secret==0)|(host_secret==1)),
                    "OWNER_RING_KEY_SCHEMA")
            self.buffers.append(cl.Buffer(self.context,flags.READ_ONLY |
                                           flags.COPY_HOST_PTR,hostbuf=host_secret))
            self.buffers.append(cl.Buffer(self.context,flags.READ_ONLY,RESPONSE_BYTES))
            self.buffers.append(cl.Buffer(self.context,flags.WRITE_ONLY,GROUPS*N*4))
            self.queue.finish()
        except BaseException:
            self.close()
            raise
        finally:
            host_secret.fill(0)
        self.setup_seconds = time.perf_counter()-t

    def decrypt_phases(self,ct):
        np,cl = self.np,self.cl
        require(ct.shape==(GROUPS,2,N) and ct.dtype==np.uint32
                and ct.flags.c_contiguous,"OWNER_RESPONSE_SCHEMA")
        phases = np.empty((GROUPS,N),dtype=np.uint32)
        t = time.perf_counter()
        cl.enqueue_copy(self.queue,self.buffers[1],ct,is_blocking=True)
        upload_s = time.perf_counter()-t
        event = self.kernel(self.queue,(GROUPS*N,),None,
                            self.buffers[1],self.buffers[0],self.buffers[2])
        event.wait()
        kernel_s = (event.profile.end-event.profile.start)*1e-9
        td = time.perf_counter()
        cl.enqueue_copy(self.queue,phases,self.buffers[2],is_blocking=True)
        return phases,{"owner_phase_wall_seconds":time.perf_counter()-t,
                       "owner_phase_kernel_seconds":kernel_s,
                       "owner_ciphertext_upload_seconds":upload_s,
                       "owner_phase_download_seconds":time.perf_counter()-td}

    def close(self):
        # Best-effort logical overwrite; not proof of physical zeroization.
        self.queue.finish()
        try:
            for i,size in ((0,N*4),(2,GROUPS*N*4)):
                if i<len(self.buffers):
                    self.cl.enqueue_fill_buffer(self.queue,self.buffers[i],
                                                self.np.uint32(0),0,size).wait()
        finally:
            self.queue.finish()
            for b in self.buffers:
                b.release()
            self.buffers.clear()


def child(run):
    verify_kit()
    import guardian_nufhe_backend as backend
    import guardian_windows_handoff as windows
    import guardian_direct_lwe_benchmark as codec
    import guardian_packed_tlwe_benchmark as packed

    windows.require_runtime()
    deps = backend._load_backend()
    np = deps["np"]
    packed.public_selftest(np)
    require(ROWS==N and GROUPS==4 and POLYS==256 and MODULUS//2>WIDTH*8*8,
            "FIXED_MODULUS_OR_LAYOUT_GATE")
    selector,record,_ = windows.select_gpu(backend,deps)
    device,_ = backend._select_device(deps,selector,worker=True)
    emit(run,{"stage":"PREFLIGHT","gpu":record["name"],
              "weights":ROWS*COLS,"tile_width":WIDTH,"tiles":GROUPS,
              "fixed_message_modulus":MODULUS,"public_input_bound":8,
              "packing":"COLUMNS_AS_POLYNOMIALS",
              "worker_cpu_fallback_allowed":False,"production_key_release":"DENIED"})
    fixture_rng = np.random.default_rng(20261206)
    fixture = fixture_rng.integers(-8,8,size=(ROWS,COLS),dtype=np.int32)
    fixture[0] = -8
    fixture[1] = 7
    fixture[2] = 0
    ct = np.empty((GROUPS,POLYS,2,N),dtype=np.uint32)
    worker = None
    owner = None
    results = []
    poly = np.zeros(ROWS,dtype=np.int64)
    pos = np.arange(ROWS,dtype=np.int64)
    try:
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
            key = deps["tlwe"].TLweKey.from_rng(ctx.thread,ring,rng)
            lwe_key = deps["lwe"].LweKey.from_tlwe_key(ring.extracted_lweparams,key)
            owner = OwnerDecoder(np,deps["cl"],device,key)
            emit(run,{"stage":"OWNER_GPU_DECODER_READY",
                      "owner_decoder_setup_seconds":owner.setup_seconds,
                      "owner_decoder_context_separate_from_worker":True,
                      "physical_host_separation":False,
                      "production_key_release":"DENIED"})
            noise = ring.min_noise
            noise_max = float(noise*8*np.sqrt(WIDTH))
            emit(run,{"stage":"NOISE_PROFILE","ring_noise_stdev":float(noise),
                      "estimated_worst_tile_noise_stdev":noise_max,
                      "decode_half_spacing":0.5/MODULUS,
                      "estimated_half_spacing_in_stdev":0.5/MODULUS/noise_max,
                      "security_parameters_independently_reviewed":False})
            t = time.perf_counter()
            for g in range(GROUPS):
                block = np.ascontiguousarray(fixture[:,g*WIDTH:(g+1)*WIDTH].T)
                message = codec.encode(np,block,MODULUS)
                try:
                    z = deps["tlwe"].TLweSampleArray.empty(ctx.thread,ring,(POLYS,))
                    deps["tlwe"].tlwe_encrypt_zero(ctx.thread,rng,z,noise,key,perf)
                    ctx.thread.synchronize()
                    ct[g] = z.a.coeffs.get().view(np.uint32)
                    ct[g,:,1,:] += message.view(np.uint32)
                    del z
                finally:
                    block.fill(0)
                    message.fill(0)
                print("TILE_ENCRYPTED="+str(g+1),flush=True)
            encrypt_s = time.perf_counter()-t
            digest = hashlib.sha256(ct.tobytes()).hexdigest()
            worker = CachedWorker(np,deps["cl"],device,ct)
            emit(run,{"stage":"CACHE_READY","encrypted_weights":ROWS*COLS,
                      "encrypted_weight_bytes":ct.nbytes,"bytes_per_weight":ct.nbytes/(ROWS*COLS),
                      "owner_encryption_seconds":encrypt_s,
                      "worker_program_build_seconds":worker.build_seconds,
                      "one_time_worker_cache_upload_seconds":worker.cache_upload_seconds,
                      "ciphertext_sha256":digest,"evaluation_key_bytes":0,
                      "worker_buffer_bytes":ct.nbytes+RESPONSE_BYTES+COLS*4})
            queries = [("ZERO",np.zeros(COLS,dtype=np.int32)),
                       ("ALL_POSITIVE_MAX",np.full(COLS,8,dtype=np.int32)),
                       ("ALL_NEGATIVE_MAX",np.full(COLS,-8,dtype=np.int32)),
                       ("ALTERNATING_MAX",np.resize(np.array([-8,8],dtype=np.int32),COLS))]
            queries += [("RANDOM_"+str(j+1),fixture_rng.integers(-8,9,size=COLS,dtype=np.int32))
                        for j in range(8)]
            for q,(label,x) in enumerate(queries):
                out,timing = worker.evaluate(x)
                sampled = 0
                arithmetic_errors = 0
                # Independently compare every returned ciphertext coefficient.
                require(out.shape==(GROUPS,2,N) and out.nbytes==RESPONSE_BYTES,
                        "RESPONSE_SIZE_OR_SHAPE_MISMATCH")
                for g in range(GROUPS):
                    public = x[g*WIDTH:(g+1)*WIDTH].astype(np.uint32)
                    ref = np.sum(ct[g]*public[:,None,None],axis=0,dtype=np.uint32)
                    arithmetic_errors += int(np.count_nonzero(ref!=out[g]))
                    sampled += ref.size
                require(arithmetic_errors==0,"GPU_CIPHERTEXT_ARITHMETIC_MISMATCH")
                # New direct polynomial phase path. Trusted owner only.
                t = time.perf_counter()
                phases,owner_timing = owner.decrypt_phases(out)
                decoded = codec.decode(np,phases.view(np.int32),MODULUS,True).T
                final = decoded.sum(axis=1)
                decrypt_s = time.perf_counter()-t
                # Independently compare every phase with the previously tested
                # LWE extraction path. Audit-only, excluded from new timing.
                t = time.perf_counter()
                legacy_decoded = np.empty((ROWS,GROUPS),dtype=np.int64)
                phase_mismatches = 0
                for g in range(GROUPS):
                    v = x[g*WIDTH:(g+1)*WIDTH]
                    sigma = float(noise*np.sqrt(np.sum(v.astype(np.float64)**2)))
                    phase = packed.decrypt_positions(deps,ctx,ring,lwe_key,out[g:g+1],poly,pos,sigma)
                    phase_mismatches += int(np.count_nonzero(phase.view(np.uint32)!=phases[g]))
                    legacy_decoded[:,g] = codec.decode(np,phase,MODULUS,True)
                    phase.fill(0)
                legacy_final = legacy_decoded.sum(axis=1)
                legacy_s = time.perf_counter()-t
                decode_mismatches = int(np.count_nonzero(legacy_decoded!=decoded))
                legacy_output_mismatches = int(np.count_nonzero(legacy_final!=final))
                phases.fill(0)
                legacy_decoded.fill(0)
                legacy_final.fill(0)
                require(phase_mismatches==0 and decode_mismatches==0
                        and legacy_output_mismatches==0,"OWNER_PHASE_PARITY_FAILED")
                expected = np.empty_like(decoded)
                # Reference calculation is verification only, outside measured owner time.
                for g in range(GROUPS):
                    v = x[g*WIDTH:(g+1)*WIDTH]
                    expected[:,g] = (fixture[:,g*WIDTH:(g+1)*WIDTH].astype(np.int64)*
                                     v[None,:]).sum(axis=1)
                partial_errors = int(np.count_nonzero(decoded!=expected))
                output_errors = int(np.count_nonzero(final!=expected.sum(axis=1)))
                row = {"stage":"QUERY","query":q+1,"profile":label,
                       "ciphertext_cache_sha256":digest,"owner_extraction_decryption_sum_seconds":decrypt_s,
                       "legacy_owner_audit_seconds":legacy_s,
                       "owner_phase_compared":GROUPS*N,"owner_phase_mismatches":phase_mismatches,
                       "owner_decode_parity_mismatches":decode_mismatches,
                       "owner_legacy_final_mismatches":legacy_output_mismatches,
                       "local_eval_plus_owner_seconds":timing["worker_wall_seconds"]+decrypt_s,
                       "compared_partial_outputs":ROWS*GROUPS,"compared_final_outputs":ROWS,
                       "partial_mismatches":partial_errors,"output_mismatches":output_errors,
                       "compared_gpu_coefficients":sampled,"gpu_coefficient_mismatches":arithmetic_errors,
                       "owner_sums_decrypted_tiles":True,"network_transfer_measured":False,
                       "exact_match":partial_errors==0 and output_errors==0,**timing,**owner_timing}
                emit(run,row)
                results.append(row)
                for arr in (decoded,expected,final):
                    arr.fill(0)
                del out
                require(row["exact_match"],"OWNER_GPU_DECRYPTION_RESULT_MISMATCH")
            require(hashlib.sha256(ct.tobytes()).hexdigest()==digest,"HOST_CIPHERTEXT_CACHE_CHANGED")
            del key,lwe_key
    finally:
        try:
            if owner is not None:
                owner.close()
        finally:
            if worker is not None:
                worker.close()
            fixture.fill(0)
    warm = results[1:]
    emit(run,{"stage":"FINAL","result":"PASS_DIRECT_OWNER_GPU_DECRYPTION",
              "matrix_shape":[ROWS,COLS],"encrypted_weights":ROWS*COLS,
              "encrypted_weight_bytes":ct.nbytes,"queries":len(results),
              "compared_final_outputs":sum(r["compared_final_outputs"] for r in results),
              "compared_partial_outputs":sum(r["compared_partial_outputs"] for r in results),
              "output_mismatches":0,"partial_mismatches":0,
              "compared_gpu_coefficients":sum(r["compared_gpu_coefficients"] for r in results),
              "gpu_coefficient_mismatches":0,
              "owner_phase_compared":sum(r["owner_phase_compared"] for r in results),
              "owner_phase_mismatches":0,"owner_decode_parity_mismatches":0,
              "warm_median_legacy_owner_seconds":statistics.median(
                  r["legacy_owner_audit_seconds"] for r in warm),
              "warm_median_owner_phase_kernel_seconds":statistics.median(
                  r["owner_phase_kernel_seconds"] for r in warm),
              "warm_median_owner_phase_wall_seconds":statistics.median(
                  r["owner_phase_wall_seconds"] for r in warm),
              "warm_median_worker_seconds":statistics.median(
                  r["worker_wall_seconds"] for r in warm),
              "warm_median_kernel_seconds":statistics.median(r["gpu_kernel_seconds"] for r in warm),
              "warm_median_owner_seconds":statistics.median(
                  r["owner_extraction_decryption_sum_seconds"] for r in warm),
              "warm_median_local_combined_seconds":statistics.median(
                  r["local_eval_plus_owner_seconds"] for r in warm),
              "weight_reupload_bytes_per_query":0,"encrypted_response_bytes_per_query":RESPONSE_BYTES,
              "response_reduction_vs_row_packed":ct.nbytes/RESPONSE_BYTES,
              "all_returned_coefficients_checked":True,
              "all_owner_phases_checked_against_lwe_extraction":True,
              "owner_phase_audit_excluded_from_combined_timing":True,
              "owner_key_sent_to_worker_interface":False,
              "owner_key_resides_on_same_physical_host_for_this_test":True,
              "evaluation_key_generated":False,"production_key_release":"DENIED",
              "full_model_inference_tested":False,"confidentiality_established":False,
              "cross_host_separation_tested":False,"gpu_execution_attested":False,
              "physical_zeroization_verified":False,"application_secret_key_file_written":False})
    return 0


def main():
    verify_kit()
    if len(sys.argv)==3 and sys.argv[1]=="--child":
        return child(Path(sys.argv[2]))
    require(len(sys.argv)==1,"UNEXPECTED_ARGUMENTS")
    base = Path.home()/"swarm-guardian-research"
    require(base.is_dir(),"EXISTING_RESEARCH_DIRECTORY_REQUIRED")
    run = Path(tempfile.mkdtemp(prefix="guardian_owner_gpu_decryption_",dir=str(base)))
    print("RUN_DIR="+str(run),flush=True)
    print("OWNER_GPU_DECRYPTION_TIME_LIMIT_SECONDS="+str(LIMIT),flush=True)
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
                print("OWNER_GPU_DECRYPTION_RUNNING_SECONDS="+str(round(time.monotonic()-start)),flush=True)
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
    print("OWNER_GPU_DECRYPTION_CHILD_EXIT="+str(p.returncode),flush=True)
    print("OWNER_GPU_DECRYPTION_STOP_REASON="+str(stop),flush=True)
    print("OWNER_GPU_DECRYPTION_RECEIPT="+str(run/"owner_gpu_decryption_receipt.jsonl"),flush=True)
    return 0 if stop is None and p.returncode==0 else 2


if __name__=="__main__":
    sys.exit(main())
