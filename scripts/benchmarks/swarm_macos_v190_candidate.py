#!/usr/bin/env python3
"""Apple Silicon v1.9.0. Test actual Rust client against a separate offline runtime.
Package via the existing Mac builder. Only --prerelease can publish, never update manifests.
"""
import argparse, base64, contextlib, fcntl, hashlib, http.client, http.server, json
import os, platform, re, shutil, statistics, subprocess as sp, sys, tarfile, tempfile, time, types
from pathlib import Path

REPO = "Jpru20/edgeswarm-unified-node"
REMOTE = "https://github.com/" + REPO + ".git"
BRANCH = "candidate/v190-macos-json-20261217"
PREVIOUS = "0483e7b2a39468e77ea81b8eb285f03066ebea91"
REV = "44d5ae0a0259b7e4f9aa5fda9ce2eb88e411b41b"
TAG = "v1.9.0-macos-rc1"
BASELINE = "c6ef7f92a6837f194aa68c49f01aa19d2593a8d1"
HARNESS = "0618185047b57259e6be93ef34c4bf4253f5c4d3ff48c92aca7f21ae427048ce"
LLAMA = "5b60f606c7dd72e9d1dcbc35a8871268ac507fc5f59d856609604ad080450942"
HOME = Path.home()
TEST = "core::production_inference::json_object_tests::replay_local_customer_requests"
OBJECTS = ("support","feedback","sales","meeting")
HOST = "127.0.0.1"
class Stop(Exception): pass
def check(ok, err):
    if not ok: raise Stop(err)
def say(*args):
    print(*args, flush=True)
def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1048576), b""): h.update(chunk)
    return h.hexdigest()
def get(*args, cwd=None):
    return sp.check_output(args, cwd=cwd, stdin=sp.DEVNULL, stderr=sp.DEVNULL, timeout=180).decode().strip()
def run(root, name, args, cwd=None, env=None, timeout=2700):
    say("START="+name)
    path=root/(name+".log")
    with path.open("wb") as fd:
        proc=sp.run(args, cwd=cwd or root, env=env, stdin=sp.DEVNULL, stdout=fd, stderr=sp.STDOUT, timeout=timeout)
    if proc.returncode:
        say("LOCAL_LOG="+str(path))
        if name=="SIGNED_BUILD":
            for mark in re.findall(r"^ERROR=([A-Za-z0-9_]+)",path.read_text(errors="replace"),re.M):
                say("BUILD_ERROR="+mark)
        if name in ("RUST","FRONTEND","CLONE"):
            for line in path.read_text(errors="replace").splitlines()[-12:]: say(line[:200])
        raise Stop(name+"_EXIT_"+str(proc.returncode))
    say(name+"=PASS")
    return path

def harness(repo):
    raw=sp.check_output(["git","show",BASELINE+":scripts/benchmarks/swarm_mac_gizinfer_qwen35_9b.py"],cwd=repo)
    check(hashlib.sha256(raw).hexdigest()==HARNESS,"BENCHMARK_HASH")
    b=types.ModuleType("swarm_bench")
    exec(compile(raw,"verified_mac_benchmark.py","exec"),b.__dict__)
    return b

@contextlib.contextmanager
def isolated_server(b, work, model):
    # Mac Gemma switches from llama_process.rs plus the lab slot, context and log level.
    port=b.free_port()
    cmd=[b.LLAMA_PATH,"-m",model,"--alias","local-model","--host",HOST,"--port",str(port),
         "--ctx-size","8192","--threads","8","--n-gpu-layers","999","--parallel","1",
         "--jinja","--reasoning","on","--reasoning-budget","-1","--reasoning-format","deepseek",
         "--cache-ram","0","--no-cache-idle-slots","--no-cache-prompt","--slot-prompt-similarity","0",
         "--verbosity","4"]
    env=dict(b.BASE,HOME=str(work),TMPDIR=str(work/"tmp"),LLAMA_OFFLINE="1")
    b.pressure()
    say("PROVIDER="+b.idle(),"RUNTIME=Gemma4-E4B","PORT="+str(port),"CTX=8192 SLOTS=1")
    start=time.monotonic()
    with (work/"llama.log").open("wb") as log:
        proc=sp.Popen(cmd,cwd=work,env=env,stdin=sp.DEVNULL,stdout=log,stderr=sp.STDOUT,start_new_session=True)
        try:
            while time.monotonic()-start < 240:
                check(proc.poll() is None,"LLAMA_START_FAILED")
                b.vm_sample(proc.pid,"LOAD",start,work)
                try:
                    if b.listener(port,proc.pid) and any(x.get("id")=="local-model" for x in b.local_json(port,"/v1/models",2)["data"]): break
                except (OSError,ValueError,http.client.HTTPException): pass
                time.sleep(1)
            else: raise Stop("LLAMA_START_TIMEOUT")
            proof=b.gemma_ready(work,port)
            say("METAL=PASS","LAYERS="+str(proof["gpu_layers"]))
            warm=b.trial(port,"local-model",proc,start,work,0,task=dict(prompt=b.case(0)[0],gemma=True,warmup=True),
                         stream=False,trace=work/"warmup.json")
            check(warm["text"].strip()=="83" and warm["finish"]=="stop","WARMUP")
            say("WARMUP_83=PASS")
            yield port,proc,start
            b.gemma_ready(work,port)
            b.vm_sample(proc.pid,"END",start,work)
        finally:
            b.stop_group(proc)
            say("TEST_LLAMA_EXIT=PASS")

def raw_reply(raw,stream):
    if not stream:
        r=json.loads(raw)
        check(len(r["choices"])==1,"CHOICE_COUNT")
        c=r["choices"][0]
        msg=c["message"]
        answer=msg.get("content") or ""
        thinking=bool(msg.get("reasoning") or msg.get("reasoning_content"))
        return answer,c.get("finish_reason"),thinking or "<think>" in answer
    content=[]
    thinking=done=False
    finish=None
    for line in raw.decode().splitlines():
        if not line.startswith("data:"): continue
        data=line[5:].strip()
        check(not done,"AFTER_DONE")
        if data=="[DONE]":
            done=True
            continue
        frame=json.loads(data)
        check("error" not in frame and len(frame["choices"])<=1,"SSE_ERROR")
        for c in frame["choices"]:
            delta=c.get("delta") or {}
            content.append(delta.get("content") or "")
            thinking |= bool(delta.get("reasoning") or delta.get("reasoning_content"))
            finish=c.get("finish_reason") or finish
    answer="".join(content)
    check(done,"SSE_INCOMPLETE")
    return answer,finish,thinking or "<think>" in answer

def saved_diagnostics(b,work):
    # Reconstruct the verified synthetic order without calling the model.
    # Never print the text of the request, reply or hidden reasoning.
    import random
    jobs=[]
    for repeat in (1,2):
        group=b.business_cases()
        random.Random(1900+repeat).shuffle(group)
        jobs.extend(group)
    def read(name,limit=4194304):
        path=work/name
        check(not path.is_symlink() and path.is_file() and path.stat().st_size<=limit,"INVALID_TRACE_"+name)
        return path.read_bytes()
    check(json.loads(read("requests.json"))["prompts"]==[j["prompt"] for j in jobs],"PRIOR_PROMPTS")
    log=read("node.log").decode(errors="replace")
    matches=re.findall(r'Err.*?value:\s*"(production_[a-z0-9_]{1,80})"',log)
    reason=matches[-1] if matches else "UNCONFIRMED"
    results=[json.loads(line) for line in read("node-replies.jsonl").splitlines()]
    saved=[]
    for i,job in enumerate(jobs):
        name=("%02d-"%(i+1))+job["id"]
        stream=i>=30
        source=name+(".sse" if stream else ".json")
        if not (work/source).is_file(): break
        req=json.loads(read(name+".request.json"))
        check(req["messages"]==[dict(role="user",content=job["prompt"])] and req["stream"] is stream,"TRACE_ORDER")
        raw=read(source)
        answer,finish,thinking=raw_reply(raw,stream)
        row=dict(text=answer,finish=finish,reasoning=thinking)
        grade=b.score_job(job,row)
        recorded=i<len(results)
        if recorded:
            expected=json.loads(answer) if job["lane"] in OBJECTS else {"response":answer.strip()}
            check(results[i]["answer"]==expected and results[i]["finish"]==finish
                  and results[i]["stream"] is stream,"SAVED_NODE_OUTPUT_"+str(i+1))
        saved.append((job["lane"],grade,thinking))
        if not recorded:
            usage={} if stream else json.loads(raw).get("usage") or {}
            limit=req.get("max_tokens")
            tokens=usage.get("completion_tokens")
            template=req.get("chat_template_kwargs") or {}
            say("REQUEST="+str(i+1),"CASE="+job["id"],"STREAM="+str(stream),
                "SCHEMA="+str("json_schema" in req),"THINKING_SETTING="+str(template.get("enable_thinking","default")))
            say("FINISH="+str(finish),"MAX_TOKENS="+str(limit),"COMPLETION_TOKENS="+str(tokens),
                "HAS_REASONING="+str(thinking),"ANSWER_CHARS="+str(len(answer.strip())))
            if reason=="production_reasoning_budget_exhausted" and not stream:
                msg=json.loads(raw)["choices"][0]["message"]
                check(finish=="length" and msg.get("reasoning_content") and not answer.strip()
                      and isinstance(limit,int) and tokens==limit>0,"BUDGET_EVIDENCE_MISMATCH")
                say("REASONING_BUDGET_EXHAUSTED=CONFIRMED")
    say("RAW_RESPONSES="+str(len(saved)),"RUST_REPLIES="+str(len(results)),"RUST_ERROR="+reason)
    for lane in OBJECTS+("dispatch","rewrite"):
        group=[(g,t) for l,g,t in saved[:len(results)] if l==lane]
        if not group: continue
        key="screen_ok" if lane=="rewrite" else "ok"
        say("COMPLETED_"+lane.upper()+"=%d/%d"%(sum(g[key] for g,t in group),len(group)),
            "THINKING="+str(sum(t for g,t in group)),
            "FORMAT_ERRORS="+str(sum("format" in g["issues"] for g,t in group)))
    if len(saved)==len(results)<60:
        say("NEXT_REQUEST="+str(len(saved)+1),"NEXT_CASE="+jobs[len(saved)]["id"])
    return reason

def forward(port,method,path,raw):
    con=http.client.HTTPConnection(HOST,port,timeout=215)
    try:
        con.request(method,path,raw,{"Content-Type":"application/json"})
        reply=con.getresponse()
        data=reply.read(4*1024*1024+1)
        check(len(data)<=4*1024*1024 and reply.status==200,"LLAMA_HTTP_"+str(reply.status))
        return data
    finally:
        con.close()

def replay(b,work,exe,session,jobs,mac=True,comparison=None):
    upstream,proc,start=session
    rows=[]
    errors=[]
    class CheckWire(http.server.BaseHTTPRequestHandler):
        def log_message(self,*args): pass
        def reply(self,data,kind="application/json"):
            self.send_response(200)
            self.send_header("Content-Type",kind)
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        def do_GET(self):
            if self.path!="/props": return self.send_error(404)
            self.reply(forward(upstream,"GET","/props",None))
        def do_POST(self):
            try:
                i=len(rows)
                check(self.path=="/v1/chat/completions" and i<60,"UNEXPECTED_POST")
                n=int(self.headers["Content-Length"])
                check(0<n<=1048576,"REQUEST_SIZE")
                wire=self.rfile.read(n)
                req=json.loads(wire)
                job=jobs[i]
                obj=job["lane"] in OBJECTS
                stream=i>=30
                check(req["model"]=="local-model" and req["messages"]==[dict(role="user",content=job["prompt"])],"PROMPT_OR_ORDER")
                check(req["stream"] is stream and req["max_tokens"]==512,"TRANSPORT_OR_BUDGET")
                array=mac and job["lane"]=="dispatch"
                check("response_format" not in req and ("json_schema" in req)==(obj or array),"SCHEMA_SCOPE")
                if obj or array:
                    check(req["json_schema"]=={"type":"array" if array else "object"},"BAD_SCHEMA")
                if mac:
                    check(req.get("cache_prompt") is False,"CACHE_POLICY")
                    check(req.get("chat_template_kwargs",{}).get("enable_thinking") is False,
                          "DIRECT_ANSWER_NOT_REQUESTED_"+job["id"])
                name=("%02d-"%(i+1))+job["id"]
                if comparison is not None:
                    prior=comparison/(name+".request.json")
                    check(prior.is_file() and not prior.is_symlink() and prior.stat().st_size<=1048576,
                          "COMPARISON_REQUEST_MISSING_"+name)
                    old=json.loads(prior.read_bytes())
                    if array:
                        check("json_schema" not in old,"COMPARISON_ALREADY_CONSTRAINED")
                        old["json_schema"]={"type":"array"}
                    check(old==req,"RETRY_REQUEST_DRIFT_"+name)
                check(proc.poll() is None and b.listener(upstream,proc.pid),"LOST_SERVER")
                b.pressure()
                b.idle()
                before=time.monotonic()
                raw=forward(upstream,"POST",self.path,wire)
                elapsed=round((time.monotonic()-before)*1000,1)
                (work/(name+".request.json")).write_bytes(wire)
                (work/(name+(".sse" if stream else ".json"))).write_bytes(raw)
                answer,finish,thinking=raw_reply(raw,stream)
                row=dict(id=job["id"],lane=job["lane"],text=answer,finish=finish,reasoning=thinking,
                         stream=stream,object_schema=obj,array_schema=array,total_ms=elapsed)
                row["grade"]=b.score_job(job,row)
                rows.append(row)
                self.reply(raw,"text/event-stream" if stream else "application/json")
                if job["lane"]=="dispatch":
                    say("REQUEST="+str(i+1),"CASE="+job["id"],"STREAM="+str(stream),
                        "FINISH="+str(finish),"THINKING="+str(thinking),
                        "ANSWER_CHARS="+str(len(answer.strip())),"EXACT="+str(row["grade"]["ok"]))
                if (i+1)%5==0: say("NODE_REQUESTS=%d/60"%(i+1))
            except Exception as e:
                errors.append(str(e) if isinstance(e,Stop) else type(e).__name__)
                self.send_error(502)
    with http.server.HTTPServer((HOST,0),CheckWire) as server:
        server.timeout=0.5
        port=server.server_port
        check(port>=20000,"OBSERVER_PORT")
        (work/"requests.json").write_text(json.dumps(dict(port=port,prompts=[job["prompt"] for job in jobs])))
        env=dict(b.BASE,HOME=str(work),SWARM_JSON_REPLAY_DIR=str(work),TMPDIR=str(work/"tmp"))
        with (work/"node.log").open("wb") as log:
            node=sp.Popen([exe,"--ignored","--exact",TEST,"--nocapture"],cwd=work,env=env,
                          stdin=sp.DEVNULL,stdout=log,stderr=sp.STDOUT,start_new_session=True)
            try:
                while node.poll() is None:
                    check(time.monotonic()-start<1800,"REPLAY_TIMEOUT")
                    b.vm_sample(proc.pid,"NODE",start,work)
                    server.handle_request()
                    if errors: raise Stop(errors[0])
                if node.returncode!=0 or len(rows)!=60:
                    say("NODE_EXIT="+str(node.returncode),"SAVED_REPLAY="+str(work))
                    try: saved_diagnostics(b,work)
                    except Exception as e: say("SUMMARY_UNAVAILABLE="+type(e).__name__)
                    raise Stop("RUST_REPLAY_INCOMPLETE_"+str(len(rows)))
            finally:
                if node.poll() is None: b.stop_group(node)
    parsed=(work/"node-replies.jsonl").read_text().splitlines()
    check(len(parsed)==len(rows),"MISSING_NODE_OUTPUT")
    for row,line in zip(rows,parsed):
        out=json.loads(line)
        check(out["stream"]==row["stream"] and out["finish"]==row["finish"],"NODE_FINISH")
        if row["stream"]: check(out["chunks"]==row["text"],"DELTA_MISMATCH")
        text=row["text"].strip()
        expected=json.loads(text) if row["object_schema"] else {"response":text}
        check(out["answer"]==expected,"NODE_OUTPUT_MISMATCH")
    return rows

def report(b,work,rows):
    summary=b.business_summary(b.business_cases(),rows)
    objects=[r for r in rows if r["object_schema"]]
    check(len(rows)==60 and len(objects)==40,"SCOPE")
    for use_stream in (False,True):
        group=[r for r in objects if r["stream"] is use_stream]
        check(len(group)==20,"TRANSPORT_SCOPE")
        say("SSE" if use_stream else "JSON_HTTP","OBJECTS=%d/20"%sum(r["grade"]["ok"] for r in group),
            "MEDIAN_MS=%.1f"%statistics.median(r["total_ms"] for r in group))
    correct=sum(r["grade"]["ok"] for r in objects)
    fmt=sum("format" in r["grade"]["issues"] for r in objects)
    arrays=[r for r in rows if r["lane"]=="dispatch"]
    array_fmt=sum("format" in r["grade"]["issues"] for r in arrays)
    say("WIRE_OBJECT_SCHEMA=40/40","WIRE_ARRAY_SCHEMA=%d/10"%sum(r["array_schema"] for r in arrays),
        "REWRITE_UNCONSTRAINED=10/10","RETURN_PATH=60/60",
        "OBJECTS=%d/40"%correct,"FORMAT_ERRORS="+str(fmt))
    say("DISPATCH_FORMAT_ERRORS="+str(array_fmt))
    # Compare against the actual Gemma native-JSON run. Do not repair replies.
    previous={"support":10,"feedback":10,"sales":10,"meeting":8,"dispatch":2,"rewrite":10}
    regressions=[k for k,v in previous.items() if summary[k].get("correct",summary[k].get("screen_ok"))<v]
    ok=not regressions and not fmt and not array_fmt
    (work/"metrics.json").write_text(json.dumps(dict(commit=REV,results=rows,summary=summary,
        raw_object_correct=correct,quality_met=ok,regressions=regressions),indent=2))
    say("BASELINE_REGRESSIONS="+(",".join(regressions) or "NONE"))
    return ok

def rust_tests(root,repo):
    # Cargo's executable location differs between versions. Use its build events.
    cmd=["cargo","test","--locked","--manifest-path","src-tauri/Cargo.toml",
         "--no-default-features","--lib","--message-format=json"]
    # The built-in ranking tests intentionally exercise the offline registry.
    # The real app may already have a different, valid signed ranking cached.
    # Scope the app-data override to this Cargo process and its test children.
    session=Path(tempfile.mkdtemp(dir=root,prefix="rust-suite."))
    data=session/"node-data"
    data.mkdir(mode=0o700)
    env=dict(os.environ,CARGO_TARGET_DIR=str(root/"build"),CARGO_PROFILE_TEST_DEBUG="0",
             EDGESWARM_DATA_DIR=str(data))
    say("RUST_DATA=ISOLATED","SUITE="+str(session))
    log=run(session,"RUST",cmd,cwd=repo,env=env)
    exes=[]
    for line in log.read_text(errors="replace").splitlines():
        if line.startswith("test result:"): say(line)
        if not line.startswith("{"): continue
        try: d=json.loads(line)
        except ValueError: continue
        if d.get("reason")=="compiler-artifact" and d.get("executable") and d.get("profile",{}).get("test") and d["target"]["name"]=="edgeswarm_unified_node_lib":
            exes.append(Path(d["executable"]))
    check(len(exes)==1 and exes[0].is_file(),"NODE_TEST_BINARY")
    check("test core::execution_model::tests::tier_auto_3b_prefers_lfm3_v171 ... ok"
          in log.read_text(errors="replace"),"BUILTIN_3B_TEST_UNCONFIRMED")
    say("BUILTIN_3B_PRIORITY=PASS")
    check(TEST+": test" in get(exes[0],"--list","--ignored"),"NO_REPLAY_TEST")
    return exes[0]

def benchmark(b,root,exe,original,comparison=None):
    if comparison is not None:
        comparison=comparison.expanduser().absolute()
        check(comparison.parent.parent==HOME and comparison.parent.name.startswith("swarm-v190-macos-json.")
              and comparison.name.startswith("replay-retry.") and comparison.resolve()==comparison,
              "INVALID_COMPARISON_PATH")
        previous=comparison/"metrics.json"
        check(previous.is_file() and not previous.is_symlink() and previous.stat().st_size<8388608,
              "COMPARISON_METRICS_MISSING")
        meta=json.loads(previous.read_bytes())
        check(meta["commit"]==PREVIOUS and len(meta["results"])==60,"COMPARISON_SOURCE")
        say("COMPARE_PREVIOUS="+str(comparison))
    lab=original.parent
    check(lab.parent==HOME and lab.name.startswith("swarm-gizbench-v1.") and not lab.is_symlink()
          and lab.stat().st_uid==os.geteuid() and not lab.stat().st_mode & 0o022,"LAB_LOCATION")
    with (lab/".qwen35-9b.lock").open("a") as lock:
        fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        old=b.read_saved_workloads(original,True)
        check(digest(b.LLAMA_PATH)==LLAMA==old["binary_sha256"],"RUNTIME_SHA")
        model=b.gemma_model()
        cases={j["id"]:j for j in b.business_cases()}
        jobs=[cases[x["id"]] for x in old["results"]]
        b.headroom(model.stat().st_size)
        work=root/"replay"
        if work.exists():
            work=Path(tempfile.mkdtemp(dir=root,prefix="replay-retry."))
        else: work.mkdir()
        (work/"tmp").mkdir()
        say("REPLAY="+str(work))
        with isolated_server(b,work,model) as session:
            rows=replay(b,work,exe,session,jobs,comparison=comparison)
        if comparison is not None:
            say("UNCHANGED_REQUESTS=50/50 ARRAY_SCHEMA_ONLY=10/10")
        check(digest(b.LLAMA_PATH)==LLAMA and digest(original/"metrics.json")==old["metrics_sha256"],"INPUT_CHANGED")
        return report(b,work,rows)

VERIFY_RS = """
use minisign_verify::{PublicKey, Signature};
fn main() {
    let a: Vec<_> = std::env::args_os().collect();
    let key=PublicKey::decode(&std::fs::read_to_string(&a[1]).unwrap()).unwrap();
    let signature=Signature::decode(&std::fs::read_to_string(&a[2]).unwrap()).unwrap();
    key.verify(&std::fs::read(&a[3]).unwrap(), &signature, false).unwrap();
}
"""

def verify_signature(root,repo,archive,sig,build):
    check(digest(repo/"src-tauri/tauri.conf.json")=="87921cc2002d204d5bd9252e9844a75231d1af8fe614fdc16f0dada522ecbcee","UPDATER_CONFIG_CHANGED")
    conf=json.loads((repo/"src-tauri/tauri.conf.json").read_text())
    pub=root/"public-key.txt"
    pub.write_bytes(base64.b64decode(conf["plugins"]["updater"]["pubkey"].strip(),validate=True))
    signed=root/"signature.txt"
    signed.write_bytes(base64.b64decode(sig.read_bytes().strip(),validate=True))
    deps=build/"release"
    libs=list(deps.rglob("libminisign_verify-*.rlib"))
    check(len(libs)==1,"MINISIGN_VERIFY_DEPENDENCY")
    src=root/"verify.rs"
    src.write_text(VERIFY_RS)
    exe=root/"verify-signature"
    run(root,"VERIFIER",["rustc","--edition=2021","-C","panic=abort",src,"--extern","minisign_verify="+str(libs[0]),
                         "-L","dependency="+str(libs[0].parent),"-o",exe])
    run(root,"UPDATE_SIGNATURE",[exe,pub,signed,archive])

def runtime_manifest(folder):
    return {f.name:digest(f) for f in folder.iterdir()
            if f.is_file() and (f.name=="llama-server" or f.name.endswith(".dylib"))}

def verify_runtime(proof,b,packed):
    # The source hash is the pin used by the Metal replay and the packager.
    # The latter ad-hoc signs each Mach-O after copying it into Swarm.app.
    # Replay that exact operation on disposable copies only. Never accept a
    # new runtime solely on the strength of the hash printed in the build log.
    tested=b.LLAMA_PATH.parent
    check(digest(tested/"llama-server")==LLAMA,"RUNTIME_INPUT_CHANGED")
    before=runtime_manifest(tested)
    after=runtime_manifest(packed)
    check(set(before)==set(after),"RUNTIME_FILE_SET_CHANGED")
    original=hashlib.sha256(json.dumps(before,sort_keys=True,separators=(",",":")).encode()).hexdigest()
    say("SOURCE_RUNTIME_SHA256="+before["llama-server"],
        "MATCHES_V180_FILES="+str(original=="9cd4e5bbf3205a6da0e9b35742fb076c13aaf9b580bd35602ce7b9f78bdb94ce"))
    changed=0
    with tempfile.TemporaryDirectory(dir=proof,prefix="sign-check.") as folder:
        for name in sorted(before,key=lambda n:n!="llama-server"):
            signed=packed/name
            check(signed.is_file() and not signed.is_symlink(),"INVALID_RUNTIME_FILE_"+name)
            if before[name]!=after[name]:
                tmp=Path(folder)/name
                shutil.copyfile(tested/name,tmp)
                check(digest(tmp)==before[name],"SOURCE_CHANGED_"+name)
                run(proof,"ADHOC_COPY_"+name,["/usr/bin/codesign","--force","--sign","-","--timestamp=none",tmp])
                check(digest(tmp)==after[name],"SIGNED_BYTES_MISMATCH_"+name)
                changed+=1
            get("/usr/bin/codesign","--verify","--strict",signed)
    check(runtime_manifest(packed)==after,"BUNDLED_RUNTIME_CHANGED_DURING_CHECK")
    say("SIGNED_RUNTIME_REPRODUCED=PASS","FILES="+str(len(after)),"RE_SIGNED="+str(changed),
        "PACKAGED_SHA256="+after["llama-server"])

def app_manifest(app):
    check(app.is_dir() and not app.is_symlink(),"MISSING_APP")
    files={}
    for path in app.rglob("*"):
        check(not path.is_symlink(),"UNEXPECTED_APP_SYMLINK")
        if path.is_dir(): continue
        check(path.is_file(),"UNEXPECTED_APP_ENTRY")
        files[str(path.relative_to(app))]=(path.stat().st_size,digest(path),bool(path.stat().st_mode & 0o111))
    check("Contents/MacOS/runtime/current/llama-server" in files,"APP_RUNTIME_MISSING")
    return files

def verify_archive(archive,expected):
    # Compare every file without extracting the archive or executing any payload.
    seen=set()
    with tarfile.open(archive,mode="r:gz") as tf:
        for entry in tf:
            parts=entry.name.split("/")
            check(parts[0]=="Swarm.app" and not set(parts).intersection({"..",".",""}),"ARCHIVE_PATH")
            if entry.isdir(): continue
            name="/".join(parts[1:])
            check(entry.isfile() and name in expected and name not in seen,"ARCHIVE_ENTRY")
            size,sha,executable=expected[name]
            check(entry.size==size and bool(entry.mode & 0o111)==executable,"ARCHIVE_MODE_OR_SIZE_"+name)
            h=hashlib.sha256()
            with tf.extractfile(entry) as src:
                for chunk in iter(lambda:src.read(1048576),b""): h.update(chunk)
            check(h.hexdigest()==sha,"ARCHIVE_HASH_"+name)
            seen.add(name)
    check(seen==set(expected),"ARCHIVE_INCOMPLETE")
    say("UPDATER_MATCHES_APP=PASS","FILES="+str(len(seen)))

def verify_dmg(proof,dmg,expected):
    mount=Path(tempfile.mkdtemp(prefix="swarm-dmg-check.",dir=proof))
    run(proof,"DMG_MOUNT",["/usr/bin/hdiutil","attach","-readonly","-nobrowse","-mountpoint",mount,dmg])
    try:
        app=mount/"Swarm.app"
        check(app_manifest(app)==expected,"DMG_APP_MISMATCH")
        run(proof,"DMG_APP_SIGNATURE",["/usr/bin/codesign","--verify","--deep","--strict",app])
    finally:
        run(proof,"DMG_DETACH",["/usr/bin/hdiutil","detach",mount])
        if mount.exists(): mount.rmdir()
    say("DMG_MATCHES_APP=PASS")

def package(root,repo,b):
    config=Path(os.environ.get("SWARM_MAC_RELEASE_ENV",HOME/"edgeswarm-unified-node/.env.release.local"))
    if not config.is_file():
        choices=[d/".env.release.local" for d in (HOME/"swarm-v180-macos-retrieval-dev", HOME/"swarm-v176-macos-dev",HOME/"swarm-v174-macos-release")]
        config=next((x for x in choices if x.is_file()),config)
    check(config.is_file() and config.stat().st_uid==os.geteuid(),"LOCAL_RELEASE_CONFIG_REQUIRED")
    key=HOME/".tauri/edgeswarm-updater-v2.key"
    check(key.is_file() and key.stat().st_size>0 and key.stat().st_uid==os.geteuid(),"LOCAL_UPDATER_KEY_REQUIRED")
    env=dict(os.environ,SWARM_MAC_INTERACTIVE_SIGNING="1")
    standard=HOME/"edgeswarm-runtime-build/release/macos-arm64/current"
    runtime=standard if (standard/"llama-server").is_file() and digest(standard/"llama-server")==LLAMA else b.LLAMA_PATH.parent
    env["EDGESWARM_MACOS_LLAMA_RUNTIME_DIR"]=str(runtime)
    b.idle()
    run(root,"FRONTEND",["npm","ci","--no-audit","--no-fund"],cwd=repo)
    check(get("git","rev-parse","HEAD",cwd=repo)==REV and not get("git","status","--porcelain","--untracked-files=no",cwd=repo),"SOURCE_CHANGED")
    say("SIGNING=TAURI_LOCAL_PASSWORD_PROMPT_AFTER_APP_SEAL")
    log=run(root,"SIGNED_BUILD",["bash","scripts/build-macos-release.sh",config,root/"build",REV],
            cwd=repo,env=env,timeout=5400)
    return verify_package(root,repo,b,Path(tempfile.mkdtemp(dir=root,prefix="release-check.")))

def verify_package(root,repo,b,proof):
    log=root/"SIGNED_BUILD.log"
    buildlog=log.read_text(errors="replace")
    marks=buildlog.splitlines()
    for mark in ("SOURCE_COMMIT="+REV,"RELEASE_CONFIG_VALID=PASS","APP_PAYLOAD_CONFIG_VERIFIED=PASS",
                 "MACOS_LLAMA_RUNTIME_SHA256="+LLAMA,"MACOS_BUNDLED_LLAMA_RUNTIME=PASS",
                 "MACOS_APP_BUNDLE_SIGNATURE=PASS","MACOS_FINAL_UPDATER_ARCHIVE=PASS",
                 "MACOS_RELEASE_BUILD_COMPLETE=PASS","DMG_PAYLOAD_RUNTIME_MATCH=PASS"):
        check(mark in marks,"MISSING_"+mark.split("=")[0])
    bundle=root/"build/release/bundle"
    app=bundle/"macos/Swarm.app"
    archive=bundle/"macos/Swarm.app.tar.gz"
    sig=bundle/"macos/Swarm.app.tar.gz.sig"
    dmg=bundle/"dmg/Swarm_1.9.0_arm64.dmg"
    files=[archive,sig,dmg]
    for f in files:
        check(f.is_file() and f.resolve()==f and f.stat().st_size>0,"MISSING_ARTIFACT")
    hashes={f.name:digest(f) for f in files}
    check("DMG_SHA256="+hashes[dmg.name] in marks,"DMG_CHANGED")
    check(get("/usr/libexec/PlistBuddy","-c","Print :CFBundleShortVersionString",app/"Contents/Info.plist")=="1.9.0","APP_VERSION")
    run(proof,"APP_SIGNATURE",["/usr/bin/codesign","--verify","--deep","--strict",app])
    binaries=app/"Contents/MacOS"
    for name in ("edgeswarm-unified-node","edgeswarm-node-headless","edgeswarm-node-supervisor-macos",
                 "edgeswarm-credential-broker-macos","runtime/current/llama-server"):
        path=binaries/name
        check(get("lipo","-archs",path)=="arm64","ARCH_"+path.name)
        say("BINARY="+path.name,"SHA256="+digest(path))
    node=digest(binaries/"edgeswarm-unified-node")
    packaged=digest(binaries/"runtime/current/llama-server")
    for key,value in (("CANONICAL_RUNTIME_SHA256",node),("DMG_PAYLOAD_SHA256",node),
                      ("MACOS_FINAL_APP_LLAMA_SHA256",packaged),("MACOS_FINAL_UPDATER_LLAMA_SHA256",packaged)):
        check(key+"="+value in marks,"BUILD_LOG_MISMATCH_"+key)
    verify_runtime(proof,b,binaries/"runtime/current")
    verify_signature(proof,repo,archive,sig,root/"build")
    expected=app_manifest(app)
    verify_archive(archive,expected)
    verify_dmg(proof,dmg,expected)
    for f in files:
        check(hashes[f.name]==digest(f),"ARTIFACT_CHANGED_"+f.name)
        say("FILE="+f.name,"SHA256="+hashes[f.name])
    return files,hashes

def publish(root,files,checksums):
    # Only the three beta artifacts. No latest flag, signing keys, updates or API switches.
    check(shutil.which("gh"),"GH_REQUIRED_TO_PUBLISH")
    check(checksums=={f.name:digest(f) for f in files},"VERIFIED_ARTIFACT_CHANGED")
    try: get("gh","auth","status","--hostname","github.com")
    except sp.CalledProcessError: raise Stop("GH_AUTH_REQUIRED") from None
    check(not get("git","ls-remote","--tags",REMOTE,"refs/tags/"+TAG),"EXISTING_TAG")
    check(get("git","ls-remote",REMOTE,"refs/heads/"+BRANCH).split()[0]==REV,"CANDIDATE_MOVED")
    gh=["gh","release"]
    scope=["--repo",REPO]
    note=("Swarm 1.9.0 for Apple Silicon. Improves JSON objects and short JSON array replies for "
          "streaming and non-streaming requests. Review generated lists before acting on them. "
          "Includes the existing Metal runtime. Beta build with ad hoc app signing "
          "and a signed updater archive. Apple notarization is pending.")
    say("BETA_RELEASE="+TAG,"LATEST=false","UPDATER_PROMOTION=false")
    run(root,"DRAFT",gh+["create",TAG,*scope,"--target",REV,"--draft","--prerelease","--latest=false",
                           "--title","Swarm 1.9.0 for macOS ARM64 RC1","--notes",note,*files])
    def verify(draft):
        meta=json.loads(get(*gh,"view",TAG,*scope,"--json","isDraft,isPrerelease,tagName,targetCommitish,assets,url"))
        check(meta["isDraft"] is draft and meta["isPrerelease"] and meta["tagName"]==TAG
              and meta["targetCommitish"]==REV,"RELEASE_METADATA")
        check(sorted(x["name"] for x in meta["assets"])==sorted(f.name for f in files),"ASSET_NAMES")
        where=root/("draft-verify" if draft else "published-verify")
        where.mkdir()
        run(root,("DRAFT" if draft else "PUBLIC")+"_DOWNLOAD",gh+["download",TAG,*scope,"-D",where])
        check(all(checksums[f.name]==digest(where/f.name) for f in files),"DOWNLOAD_DIGEST")
        return meta["url"]
    verify(True)
    run(root,"GITHUB_PRERELEASE",gh+["edit",TAG,*scope,"--draft=false","--prerelease","--latest=false"])
    url=verify(False)
    check(get("git","ls-remote","--tags",REMOTE,"refs/tags/"+TAG).split()[0]==REV,"PUBLISHED_TAG")
    say("VERIFIED_MAC_PRERELEASE="+url)

def checkout(resume):
    if resume is None:
        root=Path(tempfile.mkdtemp(dir=HOME,prefix="swarm-v190-macos-json."))
    else:
        root=resume.expanduser().absolute()
        check(root.parent==HOME and root.name.startswith("swarm-v190-macos-json.")
              and root.is_dir() and not root.is_symlink() and root.stat().st_uid==os.geteuid()
              and not root.stat().st_mode & 0o022,"UNSAFE_RESUME_DIRECTORY")
        for path in (root/"source",root/"build"):
            check(path.is_dir() and not path.is_symlink() and path.stat().st_uid==os.geteuid()
                  and not path.stat().st_mode & 0o022,"RESUME_TREE_INVALID")
        check(not (root/"build/release/bundle/macos/Swarm.app").exists(),"PACKAGE_ALREADY_BUILT")
    repo=root/"source"
    say("WORK="+str(root),"REV="+REV)
    if resume is None:
        run(root,"CLONE",["git","clone","--quiet","--depth=1","--single-branch","-b",BRANCH,REMOTE,repo])
        run(root,"BENCH_FETCH",["git","fetch","--quiet","--no-tags","--depth=1","origin",BASELINE],cwd=repo)
    elif get("git","rev-parse","HEAD",cwd=repo)==PREVIOUS:
        check(not get("git","status","--porcelain","--untracked-files=all",cwd=repo),"SOURCE_CHANGED")
        check(get("git","remote","get-url","origin",cwd=repo)==REMOTE,"SOURCE_REMOTE")
        check(get("git","branch","--show-current",cwd=repo)==BRANCH,"SOURCE_BRANCH")
        # Pin the exact child of the previously verified candidate. The existing
        # build directory, signed registry and saved replay are never reset.
        run(root,"CANDIDATE_FETCH",["git","fetch","--quiet","--no-tags","--depth=2","origin",REV],cwd=repo)
        check(get("git","rev-parse","FETCH_HEAD",cwd=repo)==REV and
              get("git","rev-parse",REV+"^",cwd=repo)==PREVIOUS,"CANDIDATE_PARENT")
        run(root,"CANDIDATE_ADVANCE",["git","merge","--ff-only",REV],cwd=repo)
    check(get("git","rev-parse","HEAD",cwd=repo)==REV,"SOURCE_PIN")
    check(not get("git","status","--porcelain","--untracked-files=all",cwd=repo),"SOURCE_CHANGED")
    b=harness(repo)
    prior=root/"replay"
    if prior.is_dir() and not prior.is_symlink() and (prior/"node.log").is_file():
        say("PREVIOUS_REPLAY="+str(prior))
        saved_diagnostics(b,prior)
    if resume is not None: say("RESUME=VERIFIED_SOURCE_AND_BUILD_DIRECTORY")
    say("BENCH_SHA256=PASS")
    return root,repo,b

def verify_saved_quality(b,work,proof):
    import random
    meta=json.loads((work/"metrics.json").read_bytes())
    check(meta.get("commit")==REV and meta.get("quality_met") is True and meta.get("regressions")==[],
          "UNQUALIFIED_REPLAY")
    rows=meta["results"]
    replies=(work/"node-replies.jsonl").read_text().splitlines()
    check(len(rows)==len(replies)==60,"INCOMPLETE_REPLAY")
    jobs=[]
    for seed in (1901,1902):
        order=b.business_cases()
        random.Random(seed).shuffle(order)
        jobs.extend(order)
    for i,(job,row,line) in enumerate(zip(jobs,rows,replies),1):
        stream=i>30
        obj=job["lane"] in OBJECTS
        array=job["lane"]=="dispatch"
        name="%02d-%s"%(i,job["id"])
        req=json.loads((work/(name+".request.json")).read_bytes())
        schema={"type":"object"} if obj else {"type":"array"} if array else None
        check(req["model"]=="local-model" and req["messages"]==[dict(role="user",content=job["prompt"])]
              and req["stream"] is stream and req["max_tokens"]==512 and req.get("json_schema")==schema
              and "response_format" not in req and req.get("cache_prompt") is False
              and req["chat_template_kwargs"]["enable_thinking"] is False,"SAVED_REQUEST_"+name)
        text,finish,thinking=raw_reply((work/(name+(".sse" if stream else ".json"))).read_bytes(),stream)
        check((row["id"],row["lane"],row["stream"],row["object_schema"],row["array_schema"],
               row["text"],row["finish"],row["reasoning"])==
              (job["id"],job["lane"],stream,obj,array,text,finish,thinking),"SAVED_REPLY_"+name)
        out=json.loads(line)
        check(out["answer"]==(json.loads(text) if obj else {"response":text.strip()})
              and out["stream"] is stream and out["finish"]==finish
              and (not stream or out["chunks"]==text),"SAVED_NODE_"+name)
        row["grade"]=b.score_job(job,row)
    check(report(b,proof,rows),"REPLAY_REGRESSION")
    check(json.loads((proof/"metrics.json").read_bytes())==meta,"SAVED_GRADE_CHANGED")
    say("SAVED_WIRE_AND_GRADES=60/60")

def existing_build(path):
    if re.fullmatch(r"[a-f0-9]{64}",str(path)):
        matches=[]
        for folder in HOME.glob("swarm-v190-macos-json.*"):
            node=folder/"build/release/bundle/macos/Swarm.app/Contents/MacOS/edgeswarm-unified-node"
            if (node.is_file() and node.resolve()==node and digest(node)==str(path)
                    and (folder/"SIGNED_BUILD.log").is_file() and (folder/"replay/metrics.json").is_file()):
                matches.append(folder)
        check(len(matches)==1,"EXACT_BUILD_MATCHES_"+str(len(matches)))
        path=matches[0]
    root=path.expanduser().absolute()
    check(root.parent==HOME and root.name.startswith("swarm-v190-macos-json."),"INVALID_BUILD_LOCATION")
    for d in (root,root/"source",root/"build",root/"replay"):
        check(d.is_dir() and d.resolve()==d and d.stat().st_uid==os.geteuid()
              and not d.stat().st_mode & 0o022,"INVALID_BUILD_DIRECTORY")
    repo=root/"source"
    check(get("git","rev-parse","HEAD",cwd=repo)==REV and get("git","remote","get-url","origin",cwd=repo)==REMOTE,
          "SOURCE_PIN")
    # Tauri generates native icons after the source gate.
    modified=get("git","diff","--name-only",REV,"--",cwd=repo).splitlines()
    check(all(f.startswith("src-tauri/icons/") for f in modified),"BUILD_SOURCE_CHANGED")
    check((root/"SIGNED_BUILD.log").is_file() and (root/"build/release/bundle/macos/Swarm.app").is_dir(),
          "NO_SIGNED_BUILD")
    b=harness(repo)
    proof=Path(tempfile.mkdtemp(dir=root,prefix="release-check."))
    say("VERIFY_EXISTING_BUILD="+str(root),"REV="+REV)
    say("PROOF="+str(proof))
    verify_saved_quality(b,root/"replay",proof)
    files,hashes=verify_package(root,repo,b,proof)
    return proof,files,hashes

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--prerelease",action="store_true")
    parser.add_argument("--verify-built",type=Path,help="Verify by build directory or app executable SHA256 without rebuilding or rerunning inference")
    parser.add_argument("--resume",type=Path,help="Reuse a clean checkout and Cargo build after a test stop")
    parser.add_argument("--compare-replay",type=Path,help="Compare all wire requests with the previous complete replay")
    parser.add_argument("--diagnose",type=Path,help="Inspect a saved replay without inference or writes")
    parser.add_argument("baseline",type=Path,nargs="?")
    opt=parser.parse_args()
    check(platform.system()=="Darwin" and platform.machine()=="arm64","APPLE_SILICON_REQUIRED")
    if opt.diagnose is not None:
        check(not opt.prerelease and not opt.resume and not opt.baseline and not opt.compare_replay and not opt.verify_built,"DIAGNOSE_ONLY")
        work=opt.diagnose.expanduser().absolute()
        check(work.parent.parent==HOME and work.parent.name.startswith("swarm-v190-macos-json.")
              and work.name.startswith("replay") and work.resolve()==work,"REPLAY_LOCATION")
        saved_diagnostics(harness(work.parent/"source"),work)
        return
    for var in ("TAURI_SIGNING_PRIVATE_KEY","TAURI_SIGNING_PRIVATE_KEY_PATH","TAURI_SIGNING_PRIVATE_KEY_PASSWORD"):
        os.environ.pop(var,None)
    os.umask(0o022)  # Build distributable modes inside a private mkdtemp directory.
    for var in ("GIT_DIR","GIT_WORK_TREE","GIT_INDEX_FILE","CARGO_BUILD_TARGET"):
        check(not os.environ.get(var),"UNSET_"+var)
    if opt.verify_built:
        check(not opt.resume and not opt.baseline and not opt.compare_replay,"EXISTING_BUILD_ONLY")
        root,files,hashes=existing_build(opt.verify_built)
    else:
        check(opt.baseline is not None,"BASELINE_REQUIRED")
        check(sys.stdin.isatty(),"LOCAL_TERMINAL_REQUIRED_FOR_TAURI")
        root,repo,b=checkout(opt.resume)
        try:
            exe=rust_tests(root,repo)
            ok=benchmark(b,root,exe,opt.baseline.expanduser().absolute(),opt.compare_replay)
            check(ok,"REGRESSION_REVIEW_BEFORE_BUILD")
            files,hashes=package(root,repo,b)
        except b.Stop as e: raise Stop(str(e)) from None
    say("SIGNED_ARTIFACTS=READY")
    if opt.prerelease:
        publish(root,files,hashes)
    say("BACKEND_UNCHANGED=YES LIVE_UPDATER_UNCHANGED=YES INSTALLED_APP_UNCHANGED=YES")
if __name__=="__main__":
    try: main()
    except Exception as e:
        print("MAC_RC_STOP="+(str(e) if isinstance(e,Stop) else type(e).__name__),flush=True)
        sys.exit(1)
