#!/usr/bin/env python3
"""Synthetic packed TLWE cross-host experiment: Mac owner, Windows worker.

Fixed-size numeric wire format; no pickle, executable data, cloud key, secret
key, plaintext fixture or decrypted result in either wire message. A fresh
owner key remains in the Mac process/GPU, and the worker only uses public
vectors and encrypted columns. Owner independently validates every returned
ciphertext coefficient BEFORE any response decryption. This is a correctness
audit, not a practical malicious-worker verification protocol or security
certification. No production service, model, credentials or node changes.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import select
import statistics
import subprocess
import sys
import tempfile
import time
import uuid

KIT = Path(__file__).resolve().parent
PINS = {
    "guardian_fhe_circuit.py": "10a00c9c32a2d3a9b09339b09933d33ecf0826381593fc6b2da3a9d542a79f5e",
    "guardian_nufhe_backend.py": "f8c7d2010b54db0a10beaace7680bc3bf72d421c0728297d823d96d147fe52ce",
    "guardian_opencl_codegen.py": "a85b43822b10d3168d8330eaf42bcce703ca3240eaad59489f26a7145deecf16",
    "guardian_windows_handoff.py": "8c0004eec33bd1fa7f6ace1e6ae83f3d8b9a82d39a3684220c629423512c448b",
    "guardian_macos_handoff.py": "1bd4ec0cb2b0eb2eacc02d3b68b70e51a256effe0d36341161153180e7728b28",
    "guardian_direct_lwe_benchmark.py": "766327fbdd5c1fe9d3c506c59d18a2c5e2fc333429550c2702022969f4180e55",
    "guardian_packed_tlwe_benchmark.py": "e58431a33cd1045ae59f0e073ac41be51892222d3e922916cf8907f65dd2ad28",
    "guardian_owner_gpu_decryption_benchmark.py": "c9cb16782bfaa4dbd2a681722371585f8f3c541870de85488fff4c803830789c",
}
N = ROWS = COLS = 1024
WIDTH, GROUPS, Q, MODULUS = 256, 4, 12, 65536
WEIGHT_SHAPE = (GROUPS, WIDTH, 2, N)
RESULT_SHAPE = (Q, GROUPS, 2, N)
WEIGHT_BYTES = ROWS*COLS*8
QUERY_BYTES = Q*COLS*4
RESULT_BYTES = Q*GROUPS*2*N*4
REQUEST_BYTES = 24+WEIGHT_BYTES+QUERY_BYTES
RESPONSE_BYTES = 56+RESULT_BYTES
REQ_MAGIC, RES_MAGIC = b"SGPKREQ1", b"SGPKRES1"
WAIT = 7200
OWNER_LIMIT, WORKER_LIMIT = WAIT+1800, 600


def require(ok, msg):
    if not ok:
        raise RuntimeError(msg)


def verify_kit():
    require(sys.flags.isolated and sys.flags.dont_write_bytecode,
            "RUN_WITH_PYTHON_MINUS_B_MINUS_I")
    require(sys.byteorder=="little","LITTLE_ENDIAN_HOST_REQUIRED")
    for name,digest in PINS.items():
        p = KIT/name
        require(p.is_file() and not p.is_symlink() and
                hashlib.sha256(p.read_bytes()).hexdigest()==digest,
                "SOURCE_PIN_MISMATCH:"+name)
    sys.path.insert(0,str(KIT))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read_fixed(path, size):
    path = Path(path)
    require(path.is_file() and not path.is_symlink() and path.stat().st_size==size,
            "WIRE_FILE_SIZE_OR_TYPE_MISMATCH")
    with path.open("rb") as f:
        data = f.read(size+1)
    require(len(data)==size,"WIRE_LENGTH_MISMATCH")
    return data


def write_fixed(path, data, size):
    require(len(data)==size,"OUTGOING_WIRE_LENGTH_MISMATCH")
    with Path(path).open("xb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    return sha(data)


def record(run, name, obj):
    with (run/name).open("x", encoding="utf-8") as f:
        json.dump(obj,f,sort_keys=True,indent=2,allow_nan=False)
        f.write("\n")
    print(json.dumps(obj,sort_keys=True,allow_nan=False),flush=True)


def public_queries(np):
    rng = np.random.default_rng(20261206)
    q = np.stack([np.zeros(COLS,dtype=np.int32),
                  np.full(COLS,8,dtype=np.int32),
                  np.full(COLS,-8,dtype=np.int32),
                  np.resize(np.array([-8,8],dtype=np.int32),COLS)]
                 + [rng.integers(-8,9,size=COLS,dtype=np.int32) for _ in range(8)])
    require(q.shape==(Q,COLS) and q.dtype==np.int32,"QUERY_PROFILE_MISMATCH")
    return q


def request_wire(np, run_id, ct, queries):
    require(ct.shape==WEIGHT_SHAPE and ct.dtype==np.uint32
            and queries.shape==(Q,COLS) and queries.dtype==np.int32,
            "REQUEST_ARRAY_SCHEMA")
    return REQ_MAGIC+run_id.bytes+ct.tobytes(order="C")+queries.tobytes(order="C")


def parse_request(np, data, expected_sha):
    require(len(data)==REQUEST_BYTES and data[:8]==REQ_MAGIC
            and sha(data)==expected_sha,"REQUEST_BINDING_MISMATCH")
    rid = uuid.UUID(bytes=data[8:24])
    require(rid.version==4,"REQUEST_UUID_PROFILE_MISMATCH")
    ct = np.frombuffer(data,dtype="<u4",count=WEIGHT_BYTES//4,offset=24).reshape(WEIGHT_SHAPE)
    queries = np.frombuffer(data,dtype="<i4",count=Q*COLS,
                            offset=24+WEIGHT_BYTES).reshape(Q,COLS)
    require(np.array_equal(queries,public_queries(np)),"PUBLIC_QUERY_PROFILE_MISMATCH")
    return rid,ct,queries


def response_wire(np, rid, request_sha, outputs):
    require(outputs.shape==RESULT_SHAPE and outputs.dtype==np.uint32,
            "RESPONSE_ARRAY_SCHEMA")
    return RES_MAGIC+rid.bytes+bytes.fromhex(request_sha)+outputs.tobytes(order="C")


def parse_response(np, data, rid, request_sha):
    require(len(data)==RESPONSE_BYTES and data[:8]==RES_MAGIC
            and data[8:24]==rid.bytes and data[24:56]==bytes.fromhex(request_sha),
            "RESPONSE_BINDING_MISMATCH")
    return np.frombuffer(data,dtype="<u4",offset=56).reshape(RESULT_SHAPE)


def wire_selftest(np):
    rid = uuid.uuid4()
    ct = np.arange(WEIGHT_BYTES//4,dtype=np.uint32).reshape(WEIGHT_SHAPE)
    queries = public_queries(np)
    req = request_wire(np,rid,ct,queries)
    digest = sha(req)
    rr,rc,rq = parse_request(np,req,digest)
    require(rr==rid and np.array_equal(rc,ct) and np.array_equal(rq,queries),
            "REQUEST_SELFTEST_FAILED")
    out = np.arange(RESULT_BYTES//4,dtype=np.uint32).reshape(RESULT_SHAPE)
    res = response_wire(np,rid,digest,out)
    require(np.array_equal(parse_response(np,res,rid,digest),out),
            "RESPONSE_SELFTEST_FAILED")
    for bad in (res[:-1],b"BADMAGIC"+res[8:],
                res[:8]+uuid.uuid4().bytes+res[24:],
                res[:24]+bytes(32)+res[56:]):
        try:
            parse_response(np,bad,rid,digest)
        except RuntimeError:
            continue
        raise RuntimeError("INVALID_RESPONSE_ACCEPTED")
    try:
        parse_request(np,req,"0"*64)
    except RuntimeError:
        pass
    else:
        raise RuntimeError("INVALID_REQUEST_HASH_ACCEPTED")
    print("FIXED_WIRE_SELFTEST=PASS",flush=True)


def owner_wait():
    require(sys.stdin.isatty(),"INTERACTIVE_MAC_TERMINAL_REQUIRED")
    print("Keep this Mac terminal open. Transfer only the request file to Windows.",flush=True)
    print("Return the matching response file to this Mac folder. Then press Enter once.",flush=True)
    print("Type cancel and press Enter to cancel this disposable session.",flush=True)
    deadline=time.monotonic()+WAIT
    while True:
        remain=deadline-time.monotonic()
        require(remain>0,"OWNER_RESPONSE_WAIT_EXPIRED")
        ready,_,_=select.select([sys.stdin],[],[],min(remain,20))
        if ready:
            line=sys.stdin.readline()
            require(line!="" and not line.strip(),"OWNER_SESSION_CANCELLED")
            return


def owner(run):
    verify_kit()
    import guardian_macos_handoff as mac
    import guardian_nufhe_backend as backend
    import guardian_direct_lwe_benchmark as codec
    import guardian_packed_tlwe_benchmark as packed
    import guardian_owner_gpu_decryption_benchmark as optimized
    mac.check_host()
    deps=backend._load_backend()
    np=deps["np"]
    wire_selftest(np)
    packed.public_selftest(np)
    selector=mac.exact_owner_selector(backend)
    device,dev=backend._select_device(deps,selector,worker=False)
    require(dev["is_gpu"] and not dev["is_cpu"],"MAC_OWNER_GPU_REQUIRED")
    require((optimized.N,optimized.ROWS,optimized.COLS,optimized.WIDTH,
             optimized.GROUPS,optimized.MODULUS)==(N,ROWS,COLS,WIDTH,GROUPS,MODULUS),
            "OPTIMIZED_LAYOUT_PIN_MISMATCH")
    require(MODULUS//2>WIDTH*8*8,"FIXED_MODULUS_RANGE")
    rid=uuid.uuid4()
    request=run/("packed_request_"+str(rid)+".guardian")
    response=run/("packed_response_"+str(rid)+".guardian")
    # Random private synthetic fixture, independent of fixed public query seed.
    raw=np.frombuffer(os.urandom(ROWS*COLS),dtype=np.uint8)
    fixture=((raw & 15).astype(np.int32)-8).reshape(ROWS,COLS)
    del raw
    queries=public_queries(np)
    ct=np.empty(WEIGHT_SHAPE,dtype=np.uint32)
    decoder=None
    started=time.perf_counter()
    timing=[]
    try:
        with backend._context(selector,worker=False) as (deps,ctx,params,_):
            ring=params.tgsw_params.tlwe_params
            require(ring.polynomial_degree==N and ring.mask_size==1
                    and ring.transform_type=="NTT","RING_PROFILE_MISMATCH")
            perf=deps["nufhe"].PerformanceParameters(
                params,ntt_base_method="c",ntt_mul_method="c",ntt_lsh_method="c",
                use_constant_memory_multi_iter=False,use_constant_memory_single_iter=False,
                transforms_per_block=1,single_kernel_bootstrap=False,low_end_device=True
            ).for_device(ctx.thread.device_params)
            rng=deps["nufhe"].SecureRNG()
            key=deps["tlwe"].TLweKey.from_rng(ctx.thread,ring,rng)
            lwe_key=deps["lwe"].LweKey.from_tlwe_key(ring.extracted_lweparams,key)
            decoder=optimized.OwnerDecoder(np,deps["cl"],device,key)
            noise=ring.min_noise
            t=time.perf_counter()
            for g in range(GROUPS):
                block=np.ascontiguousarray(fixture[:,g*WIDTH:(g+1)*WIDTH].T)
                msg=codec.encode(np,block,MODULUS)
                try:
                    z=deps["tlwe"].TLweSampleArray.empty(ctx.thread,ring,(WIDTH,))
                    deps["tlwe"].tlwe_encrypt_zero(ctx.thread,rng,z,noise,key,perf)
                    ctx.thread.synchronize()
                    ct[g]=z.a.coeffs.get().view(np.uint32)
                    ct[g,:,1,:]+=msg.view(np.uint32)
                    del z
                finally:
                    block.fill(0)
                    msg.fill(0)
                print("OWNER_TILE_ENCRYPTED="+str(g+1),flush=True)
            encrypt_s=time.perf_counter()-t
            request_sha=write_fixed(request,request_wire(np,rid,ct,queries),REQUEST_BYTES)
            record(run,"owner_ready.json",{
                "stage":"OWNER_READY_FOR_TRANSFER","run_id":str(rid),
                "request_file":str(request),"request_sha256":request_sha,
                "request_bytes":REQUEST_BYTES,"response_destination":str(response),
                "response_bytes_expected":RESPONSE_BYTES,"owner_gpu":dev["name"],
                "owner_encryption_seconds":encrypt_s,"owner_wait_seconds":WAIT,
                "secret_key_in_request":False,"plaintext_fixture_in_request":False,
                "evaluation_key_bytes":0,"production_key_release":"DENIED"})
            for k,v in (("RUN_ID",str(rid)),("REQUEST_FILE",str(request)),
                        ("REQUEST_SHA256",request_sha),("REQUEST_BYTES",REQUEST_BYTES),
                        ("RESPONSE_DESTINATION",str(response))):
                print(k+"="+str(v),flush=True)
            print("OWNER_READY_FOR_TRANSFER=true",flush=True)
            owner_wait()
            print("OWNER_STAGE=VALIDATE_ALL_RESPONSES_BEFORE_DECRYPTION",flush=True)
            data=read_fixed(response,RESPONSE_BYTES)
            response_sha=sha(data)
            outputs=parse_response(np,data,rid,request_sha)
            t=time.perf_counter()
            coefficients=0
            # Recompute every public ciphertext dot product before accepting ANY
            # ciphertext for decryption. This expensive local audit is not offloaded.
            for j in range(Q):
                for g in range(GROUPS):
                    v=queries[j,g*WIDTH:(g+1)*WIDTH].astype(np.uint32)
                    ref=np.sum(ct[g]*v[:,None,None],axis=0,dtype=np.uint32)
                    require(np.array_equal(ref,outputs[j,g]),"RESPONSE_COEFFICIENT_MISMATCH")
                    coefficients+=ref.size
            coefficient_audit_s=time.perf_counter()-t
            require(coefficients==Q*GROUPS*2*N,"RESPONSE_COEFFICIENT_COUNT_MISMATCH")
            print("OWNER_ALL_CIPHERTEXT_COEFFICIENTS=PASS",flush=True)
            print("OWNER_STAGE=DECRYPT_AND_COMPARE",flush=True)
            poly=np.zeros(ROWS,dtype=np.int64)
            pos=np.arange(ROWS,dtype=np.int64)
            for j in range(Q):
                t=time.perf_counter()
                phases,dt=decoder.decrypt_phases(outputs[j])
                decoded=codec.decode(np,phases.view(np.int32),MODULUS,True).T
                final=decoded.sum(axis=1)
                owner_s=time.perf_counter()-t
                t=time.perf_counter()
                legacy=np.empty_like(decoded)
                expected=np.empty_like(decoded)
                try:
                    for g in range(GROUPS):
                        v=queries[j,g*WIDTH:(g+1)*WIDTH]
                        sigma=float(noise*np.sqrt(np.sum(v.astype(np.float64)**2)))
                        phase=packed.decrypt_positions(deps,ctx,ring,lwe_key,
                                                       outputs[j,g:g+1],poly,pos,sigma)
                        try:
                            require(np.array_equal(phase.view(np.uint32),phases[g]),
                                    "OWNER_PHASE_PARITY_FAILED")
                            legacy[:,g]=codec.decode(np,phase,MODULUS,True)
                            expected[:,g]=(fixture[:,g*WIDTH:(g+1)*WIDTH].astype(np.int64)
                                           *v[None,:]).sum(axis=1)
                        finally:
                            phase.fill(0)
                    require(np.array_equal(legacy,decoded),"OWNER_DECODE_PARITY_FAILED")
                    require(np.array_equal(decoded,expected)
                            and np.array_equal(final,expected.sum(axis=1)),
                            "OWNER_SYNTHETIC_PROJECTION_MISMATCH")
                    timing.append(owner_s)
                    print(json.dumps({"stage":"OWNER_QUERY_VERIFIED","query":j+1,
                                      "exact_match":True,"owner_seconds":owner_s,
                                      "owner_phase_kernel_seconds":dt["owner_phase_kernel_seconds"],
                                      "legacy_and_reference_audit_seconds":time.perf_counter()-t},
                                     sort_keys=True),flush=True)
                finally:
                    for a in (phases,decoded,final,legacy,expected):
                        a.fill(0)
            del key,lwe_key
        record(run,"owner_receipt.json",{
            "result":"PASS_MAC_OWNER_WINDOWS_PACKED_PROJECTION","run_id":str(rid),
            "owner_gpu":dev["name"],"request_sha256":request_sha,
            "response_sha256":response_sha,"queries":Q,"encrypted_weights":ROWS*COLS,
            "encrypted_weight_bytes":WEIGHT_BYTES,"request_bytes":REQUEST_BYTES,
            "response_bytes":RESPONSE_BYTES,"response_ciphertext_bytes_per_query":GROUPS*2*N*4,
            "compared_ciphertext_coefficients":coefficients,"compared_owner_phases":Q*GROUPS*N,
            "compared_final_outputs":Q*ROWS,"compared_partial_outputs":Q*GROUPS*ROWS,
            "mismatches":0,"exact_match":True,"owner_encryption_seconds":encrypt_s,
            "owner_warm_median_seconds":statistics.median(timing[1:]),
            "owner_full_coefficient_audit_seconds":coefficient_audit_s,
            "total_seconds_including_manual_transfer":time.perf_counter()-started,
            "decryption_only_after_full_coefficient_audit":True,
            "owner_outputs_returned_to_worker":False,"key_in_request":False,
            "application_secret_key_file_written":False,
            "host_separation_scope":"PROCEDURAL_TWO_COMPUTER_WORKFLOW_NOT_ATTESTED",
            "network_transfer_latency_measured":False,"remote_identity_attested":False,
            "remote_gpu_execution_attested":False,"cryptographic_security_reviewed":False,
            "confidentiality_established":False,"full_model_inference_tested":False,
            "physical_zeroization_verified":False,"production_key_release":"DENIED"})
        return 0
    finally:
        try:
            if decoder is not None:
                decoder.close()
        finally:
            fixture.fill(0)


def worker(run, request, request_sha):
    verify_kit()
    import guardian_nufhe_backend as backend
    import guardian_windows_handoff as windows
    import guardian_owner_gpu_decryption_benchmark as optimized
    windows.require_runtime()
    deps=backend._load_backend()
    np=deps["np"]
    wire_selftest(np)
    require(re.fullmatch(r"[a-f0-9]{64}",request_sha) is not None,"REQUEST_HASH_SCHEMA")
    rid,ct,queries=parse_request(np,read_fixed(request,REQUEST_BYTES),request_sha)
    selector,dev,_=windows.select_gpu(backend,deps)
    device,_=backend._select_device(deps,selector,worker=True)
    require((optimized.N,optimized.ROWS,optimized.COLS,optimized.WIDTH,
             optimized.GROUPS,optimized.MODULUS)==(N,ROWS,COLS,WIDTH,GROUPS,MODULUS),
            "OPTIMIZED_LAYOUT_PIN_MISMATCH")
    cached=optimized.CachedWorker(np,deps["cl"],device,ct)
    outputs=np.empty(RESULT_SHAPE,dtype=np.uint32)
    timings=[]
    try:
        print("WORKER_GPU="+dev["name"],flush=True)
        for j in range(Q):
            result,t=cached.evaluate(queries[j])
            require(result.shape==RESULT_SHAPE[1:] and result.dtype==np.uint32
                    and t["weight_reupload_bytes"]==0,"WORKER_RESULT_SCHEMA")
            outputs[j]=result
            timings.append(t["worker_wall_seconds"])
            print(json.dumps({"stage":"WORKER_QUERY","query":j+1,**t},sort_keys=True),
                  flush=True)
        path=run/("packed_response_"+str(rid)+".guardian")
        digest=write_fixed(path,response_wire(np,rid,request_sha,outputs),RESPONSE_BYTES)
        record(run,"worker_receipt.json",{
            "result":"PASS_PACKED_WINDOWS_RESPONSE_PREPARED","run_id":str(rid),
            "request_sha256":request_sha,"response_sha256":digest,"response_file":str(path),
            "response_bytes":RESPONSE_BYTES,"queries":Q,"gpu":dev["name"],
            "worker_program_build_seconds":cached.build_seconds,
            "cache_upload_seconds":cached.cache_upload_seconds,"encrypted_weight_bytes":WEIGHT_BYTES,
            "weight_reupload_bytes_per_query":0,"evaluation_key_bytes":0,
            "warm_median_worker_seconds":statistics.median(timings[1:]),
            "worker_key_generation_called":False,"worker_decryption_called":False,
            "worker_secret_key_argument_accepted":False,"worker_cpu_fallback_allowed":False,
            "result_correctness_verified":False,"gpu_execution_attested":False,
            "confidentiality_established":False,"full_model_inference_tested":False,
            "production_key_release":"DENIED"})
        print("RESPONSE_FILE="+str(path),flush=True)
        print("RESPONSE_SHA256="+digest,flush=True)
        return 0
    finally:
        cached.close()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    roles=parser.add_mutually_exclusive_group(required=True)
    roles.add_argument("--owner",action="store_true")
    roles.add_argument("--worker",action="store_true")
    parser.add_argument("--request",type=Path)
    parser.add_argument("--sha256")
    parser.add_argument("--child-dir",type=Path,help=argparse.SUPPRESS)
    args=parser.parse_args()
    verify_kit()
    require((args.owner and args.request is None and args.sha256 is None) or
            (args.worker and args.request is not None and args.sha256 is not None),
            "ROLE_ARGUMENTS_MISMATCH")
    if args.child_dir is not None:
        return owner(args.child_dir) if args.owner else worker(
            args.child_dir,args.request,args.sha256.lower())
    if args.owner:
        require(sys.platform=="darwin" and sys.stdin.isatty(),"INTERACTIVE_MAC_OWNER_REQUIRED")
        os.umask(0o077)
    else:
        require(sys.platform=="win32","WINDOWS_WORKER_REQUIRED")
    base=Path.home()/"swarm-guardian-research"
    require(base.is_dir(),"EXISTING_RESEARCH_DIRECTORY_REQUIRED")
    run=Path(tempfile.mkdtemp(prefix="packed_owner_" if args.owner else "packed_worker_",
                              dir=str(base)))
    print("RUN_DIR="+str(run),flush=True)
    cmd=[sys.executable,"-B","-I",str(Path(__file__).resolve()),
         "--owner" if args.owner else "--worker","--child-dir",str(run)]
    if args.worker:
        cmd+=["--request",str(args.request.resolve()),"--sha256",args.sha256]
    p=subprocess.Popen(cmd)
    stop=None
    try:
        p.wait(timeout=OWNER_LIMIT if args.owner else WORKER_LIMIT)
    except subprocess.TimeoutExpired:
        stop="TIME_LIMIT_REACHED"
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
    print("CROSSHOST_CHILD_EXIT="+str(p.returncode),flush=True)
    print("CROSSHOST_STOP_REASON="+str(stop),flush=True)
    return 0 if stop is None and p.returncode==0 else 2


if __name__=="__main__":
    sys.exit(main())
