#!/usr/bin/env python3
"""Swarm 1.9.0 local Apple Silicon comparison. Python 3.9+. No production writes.

Use as m1 on the M4 Mac mini. No sudo. The pinned Giz installer and its signed
dependencies go in a fresh private home. Only a local cloned GGUF is opened by
the servers. The bench uses synthetic data. Presence in a device list does not
prove GPU execution. This is a lab test and grants no routing eligibility.
"""
import contextlib, hashlib, http.client, json, os, platform, re, secrets, shutil
import signal, socket, statistics, subprocess as sp, sys, tempfile, time
from pathlib import Path

HOME = Path.home()
BUNDLE = HOME/'swarm-v190-macos.9YcZDwjE/build/release/bundle/macos/Swarm.app'
LLAMA = BUNDLE/'Contents/MacOS/runtime/current/llama-server'
LLAMA_SHA = '287bd205f656f67773127a5cd1e3aa934a9c8afee535a809af41558abff6ee64'
MODELS = HOME/'Library/Application Support/EdgeSwarm/models'
# https://gizstack.com/install, aarch64-apple-darwin, 0.3.15
VERSION = '0.3.15'
INSTALL_SHA = 'd7f961f20a13750fc14e1b171275591cd306c70270ad37c95b38f7472c545919'
HOST, GIB = '127.0.0.1', 1 << 30
CLOCK = time.monotonic
LABELS = 'April Brick Cedar Delta Echo Falcon Gold Harbor Indigo June Kiwi Lemon Maple North Orbit Pearl Rose Snow Tiger Violet'.split()
BASE = {'PATH':'/usr/bin:/bin:/usr/sbin:/sbin','LC_ALL':'C','GIZ_NO_UPDATE_CHECK':'1'}
class Stop(Exception): pass
def check(ok, reason):
    if not ok: raise Stop(reason)
def say(*args):
    print(*args, flush=True)
def digest(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for b in iter(lambda: f.read(2**20), b''): h.update(b)
    return h.hexdigest()
def command(*args, timeout=15):
    return sp.check_output(args, timeout=timeout, stderr=sp.DEVNULL, env=BASE).decode(errors='replace').strip()
def select_model():
    files = [p for p in MODELS.glob('*.gguf') if p.is_file() and not p.is_symlink()]
    candidates = []
    for p in files:
        m = re.fullmatch(r'Qwen2[.]5[-_](7|3|1[.]5)B[-_]Instruct[-_]Q4_K_M[.]gguf',p.name,re.I)
        if m and 0 < p.stat().st_size <= 5*GIB:
            with p.open('rb') as f: header = f.read(1024*1024)
            if header.startswith(b'GGUF') and b'qwen2' in header:
                candidates.append((float(m[1]),p))
    if not candidates:
        for p in files[:12]:
            if re.fullmatch(r'[A-Za-z0-9._+-]{1,120}', p.name): say('LOCAL_GGUF='+p.name)
        raise Stop('NO_MATCHING_LOCAL_QWEN25_INSTRUCT_Q4_K_M')
    return max(candidates)[1]

def local_json(port, path, timeout=2):
    conn = http.client.HTTPConnection(HOST,port,timeout=timeout)
    try:
        conn.request('GET',path)
        resp = conn.getresponse()
        if resp.status != 200: raise OSError('HTTP')
        return json.loads(resp.read(2097152))
    finally: conn.close()

def idle():
    # Keep only busy flags. No inference, completion or task request on the provider port.
    try: slots = local_json(18081,'/slots')
    except ConnectionRefusedError: return 'NO_LISTENER'
    except (OSError,ValueError,http.client.HTTPException): raise Stop('PROVIDER_STATE_UNKNOWN')
    check(isinstance(slots,list) and slots and all(isinstance(s,dict) and
          s.get('is_processing') is False for s in slots),'PROVIDER_BUSY_OR_UNKNOWN')
    return 'IDLE'
def pressure():
    level = command('/usr/sbin/sysctl','-n','kern.memorystatus_vm_pressure_level')
    check(level=='1', 'MEMORY_PRESSURE_'+level)
def headroom(size):
    pressure()
    s = command('/usr/bin/vm_stat')
    page = int(re.search(r'page size of (\d+) bytes',s)[1])
    counts = dict((k,int(v)) for k,v in re.findall(r'^([^:\n]+):\s+(\d+)',s,re.M))
    avail = page*sum(counts.get(k,0) for k in ('Pages free','Pages speculative','File-backed pages'))
    say('FREE_PLUS_RECLAIMABLE_EST_GIB=%.2f'% (avail/GIB))
    check(avail >= size+2*GIB, 'LOW_HEADROOM_FOR_SECONDARY_RUNTIME')
def stop_group(p):
    # The child starts in its own session. Never signal a port owner or a provider PID.
    for sig,wait in ((signal.SIGTERM,5),(signal.SIGKILL,2)):
        try: os.killpg(p.pid,sig)
        except ProcessLookupError: break
        end = CLOCK()+wait
        while CLOCK()<end:
            p.poll()
            try: os.killpg(p.pid,0)
            except ProcessLookupError: break
            time.sleep(.1)
        else: continue
        break
    p.wait(timeout=3)
    try: os.killpg(p.pid,0)
    except ProcessLookupError: return
    raise Stop('TEST_GROUP_STILL_PRESENT')

def tool(work, env, name, args, seconds=240):
    path = work/(name+'.log')
    with path.open('wb') as log:
        p = sp.Popen(args,cwd=work,env=env,stdin=sp.DEVNULL,stdout=log,
                     stderr=sp.STDOUT,start_new_session=True)
        try: rc = p.wait(timeout=seconds)
        except BaseException:
            stop_group(p)
            raise
    check(rc==0, name.upper()+'_RC_'+str(rc))
    return path.read_text(errors='replace') if name in ('devices','version') else ''

def prepare(work,env):
    root, installer = work/'.giz',work/'giz-installer'
    giz = root/'bin/giz'
    say('GIZ_INSTALLER=ARM64',VERSION)
    tool(work,env,'fetch',['/usr/bin/curl','-q','-fsSL','--proto','=https','--proto-redir','=https',
         '--max-time','120','--retry','2','-o',installer,'https://gizstack.com/objects/sha256/'+INSTALL_SHA],400)
    check(digest(installer)==INSTALL_SHA,'GIZ_INSTALLER_HASH_MISMATCH')
    installer.chmod(0o700)
    tool(work,env,'installer',[installer,'--root',root])
    version = tool(work,env,'version',[giz,'--version'])
    check(re.search(r'(?<!\d)0\.3\.15(?![.\d])',version),'GIZ_VERSION_MISMATCH')
    tool(work,env,'components',[giz,'component','add','--profile','ai','--yes'],600)
    env.update(GIZ_OFFLINE='1',GIZLANG_DEVICE='metal')
    devices = tool(work,env,'devices',[giz,'llm','devices'],60)
    say('GIZ_VERSION='+VERSION,'GIZ_INSTALLER_SHA256=PASS')
    found = re.search(r'Apple\s+M4|\bmetal\b',devices,re.I)
    say('GIZ_METAL_DISCOVERY='+('DETECTED' if found else 'UNKNOWN'))
    check(found and not re.search(r'no (?:compatible |available )?(?:metal )?(?:gpu|devices)|metal (?:is )?(?:unavailable|disabled)',devices,re.I),'NO_APPLE_METAL_IN_DEVICE_LIST')
    return giz

def free_port():
    for _ in range(10):
        with socket.socket() as sock:
            sock.bind((HOST,0))
            port = sock.getsockname()[1]
            if port not in (18081,18082,18083,18084): return port
    raise Stop('NO_FREE_TEST_PORT')
def listener(port, pid):
    try:
        out = command('/usr/sbin/lsof','-nP','-a','-iTCP:'+str(port),'-sTCP:LISTEN','-Fpn')
    except sp.CalledProcessError: return False
    pids = [int(x[1:]) for x in out.splitlines() if x.startswith('p')]
    addrs = [x[1:] for x in out.splitlines() if x.startswith('n')]
    check(pids and addrs and all(os.getpgid(x)==pid for x in pids)
          and all(x==HOST+':'+str(port) for x in addrs),'UNEXPECTED_LISTENER')
    return True

@contextlib.contextmanager
def server(name,work,env,giz,model):
    port = free_port()
    alias = 'bench'+secrets.token_hex(5)
    common = ['--host',HOST,'--port',str(port)]
    if name=='llama':
        args = [LLAMA,'--model',model,'--alias',alias,'--ctx-size','2048','--parallel','1',
                '--threads','8','--n-gpu-layers','999','--cache-type-k','f16','--cache-type-v','f16']
    else:
        args = [giz,'serve',alias+'='+str(model),'--context','2048','--slots','1',
                '--drafts','0','--kv','16','--prefix','off']
    out = work/(name+'.log')
    say('START='+name,'PORT='+str(port))
    start = CLOCK()
    with out.open('wb') as log:
        p = sp.Popen(args+common,cwd=work,env=env,stdin=sp.DEVNULL,stdout=log,
                     stderr=sp.STDOUT,start_new_session=True)
        try:
            last = 0
            while CLOCK()-start<300:
                check(p.poll() is None,name+'_STARTUP_RC_'+str(p.returncode))
                if CLOCK()-last>4:
                    pressure(); idle(); last=CLOCK()
                try:
                    if listener(port,p.pid):
                        data = local_json(port,'/v1/models',1)
                        if any(row.get('id')==alias for row in data.get('data',[])): break
                except (OSError,ValueError,http.client.HTTPException): pass
                time.sleep(.65)
            else: raise Stop(name+'_MODEL_LOAD_TIMEOUT')
            say(name,'MODELS_READY_S=%.2f'%(CLOCK()-start))
            yield port,alias,p
        finally:
            stop_group(p)
            say(name,'TEST_PROCESS_GROUP_EXIT=PASS')

def case(idx):
    if idx==0: return 'Reply with just the integer answer to 47 + 36.', ['83']
    labels = LABELS[idx*4:]+LABELS[:idx*4]
    lines = ['%03d | %s | %d'%(i+100*idx,v,300+i*7) for i,v in enumerate(labels)]
    return ('Table %d. Extract the middle column of every row in the original order. '
            'Output the 20 names only, one per line. No numbering or commentary.\n'%idx+
            '\n'.join(lines)),labels

def measure(port,alias,idx,engine):
    prompt,expected = case(idx)
    body = dict(model=alias,messages=[{'role':'user','content':prompt}],temperature=0,
                max_tokens=128,stream=True,stream_options={'include_usage':True})
    if engine=='llama': body['cache_prompt']=False
    req = json.dumps(body)
    conn = http.client.HTTPConnection(HOST,port,timeout=120)
    parts, usage, finish, first, last, done = [],{},None,None,None,False
    try:
        start = CLOCK()
        conn.request('POST','/v1/chat/completions',req,{'Content-Type':'application/json'})
        r = conn.getresponse()
        check(r.status==200,'CHAT_HTTP_'+str(r.status))
        for _ in range(1024):
            line = r.readline(65537)
            now = CLOCK()
            check(now-start<150, 'CHAT_TIMEOUT')
            if not line: break
            if not line.startswith(b'data:'): continue
            data = line[5:].strip()
            if data==b'[DONE]':
                done=True
                break
            chunk = json.loads(data)
            if chunk.get('usage'): usage = chunk['usage']
            for row in chunk.get('choices') or []:
                finish = row.get('finish_reason') or finish
                delta = row.get('delta') or {}
                content = delta.get('content') or ''
                if content:
                    first = first or now
                    last = now
                    parts.append(content)
        elapsed = CLOCK()-start
    finally: conn.close()
    check(done and first is not None, 'INCOMPLETE_STREAM')
    words = ''.join(parts).strip().split()
    n = usage.get('completion_tokens')
    count = n if type(n) is int and 0<n<=128 else None
    speed = (count-1)/(last-first) if count and count>1 and last>first else None
    return dict(case=idx, correct=words==expected and finish=='stop', ttft_ms=round((first-start)*1000,1),
                total_ms=round(elapsed*1000,1), prompt_tokens=usage.get('prompt_tokens'),
                output_tokens=count, decode_tps=round(speed,2) if speed else None,
                end='stop' if finish=='stop' else 'other')

def metal_evidence(name,log):
    # A CLI device listing alone must never pass the execution check.
    if re.search(r'(?:fall(?:ing)? back to cpu|cpu[- ]only (mode|inference)|using cpu backend|'
                 r'no (?:compatible |available )?(?:metal |apple )?gpu|metal (?:is )?(?:unavailable|disabled|not supported)|'
                 r'(?:device|backend)\s*[:=]\s*cpu\b)',log,re.I):
        return 'CPU_FALLBACK'
    if name=='llama':
        ok = re.search(r'offloaded [1-9]\d*/\d+ layers to GPU|Metal\S*\s+model buffer size\s*=\s*[1-9]',log,re.I)
        return 'OFFLOAD_LOG' if ok and 'metal' in log.lower() else 'UNCONFIRMED'
    ok = re.search(r'(?im)^(?=.*(?:\bmetal\b|apple m4))(?=.*(?:load|backend|device|gpu|running|using|memory|\b[GM]i?B\b)).*$',log)
    return 'SERVER_DEVICE_LOG' if ok else 'UNCONFIRMED'

def run_one(name,work,env,giz,model):
    rows = []
    headroom(model.stat().st_size)
    with server(name,work,env,giz,model) as (port,alias,p):
        for i in range(4):
            idle(); pressure()
            check(p.poll() is None and listener(port,p.pid),'LOST_TEST_SERVER')
            row = measure(port,alias,i,name)
            idle(); pressure()
            if i==0:
                say(name,'WARMUP_83='+('PASS' if row['correct'] else 'FAIL'))
                check(row['correct'],name+'_WARMUP_ANSWER')
            else:
                rows.append(row)
                say(name,'CASE='+str(i),'VALID='+str(row['correct']),'FIRST_MS='+str(row['ttft_ms']),
                    'TOTAL_MS='+str(row['total_ms']),'TOKENS='+str(row['output_tokens']),
                    'DECODE_TPS_EST='+str(row['decode_tps']))
    evidence = metal_evidence(name,(work/(name+'.log')).read_text(errors='replace'))
    say(name,'METAL_EVIDENCE='+evidence)
    stats = {'rows':rows,'metal':evidence}
    for key in ('ttft_ms','total_ms','decode_tps'):
        values = [r[key] for r in rows]
        stats[key] = statistics.median(values) if all(v is not None for v in values) else None
    say(name,'MEDIAN_FIRST_MS='+str(stats['ttft_ms']),'MEDIAN_TOTAL_MS='+str(stats['total_ms']),
        'MEDIAN_DECODE_TPS_EST='+str(stats['decode_tps']))
    return stats

def compare(a,b):
    check(all(r['correct'] for r in a['rows']+b['rows']),'OUTPUT_MISMATCH')
    check(a['metal']=='OFFLOAD_LOG' and b['metal']=='SERVER_DEVICE_LOG','METAL_EXECUTION_UNCONFIRMED')
    comparable = all(x['output_tokens']==y['output_tokens'] and x['prompt_tokens']==y['prompt_tokens']
                     and x['prompt_tokens'] and x['output_tokens'] for x,y in zip(a['rows'],b['rows']))
    if comparable and a['decode_tps'] and b['decode_tps']:
        say('GIZ_VS_LLAMA_DECODE_RATIO_EST=%.3fx'%(b['decode_tps']/a['decode_tps']))
    else: say('DECODE_RATIO=SKIPPED_USAGE_MISSING_OR_DIFFERENT')
    if a['total_ms']>0: say('GIZ_TOTAL_LATENCY_CHANGE_PCT=%+.1f'%((b['total_ms']/a['total_ms']-1)*100))
    say('MAC_SAME_GGUF_STREAM_TEST=PASS')

def failure_hint(work):
    # Report only fixed diagnostic codes. Do not copy prompts or credentials.
    patterns = [('UNKNOWN_OPTION', r'(unknown|unexpected|invalid|unrecognized) (option|flag|argument)'),
                ('LIBRARY_LOAD',r'dyld:|library not loaded|symbol not found'),
                ('MODEL_FORMAT',r'unsupported (gguf|model|arch|quant)|gguf.*not supported'),
                ('MEMORY_ALLOCATION',r'out of memory|failed to allocate|allocation failed'),
                ('METAL_KERNEL',r'(metal|shader).*compil.*(fail|error)'),
                ('COMPONENT_MISSING',r'component.*(missing|not installed)|offline mode'),
                ('DOWNLOAD',r'(could not resolve|certificate problem|failed to connect|HTTP [45]\d\d)')]
    for name in ('giz','llama','devices','components','version','installer','fetch'):
        path = work/(name+'.log')
        if not path.is_file(): continue
        with path.open('rb') as f:
            f.seek(max(0,path.stat().st_size-65536))
            log = f.read().decode(errors='replace')
        for label,pat in patterns:
            if re.search(pat,log,re.I):
                say('DIAGNOSTIC='+name+'/'+label)
                return
        return

def main():
    say('=== SWARM MAC GIZINFER BENCH v1 ===')
    check(platform.system()=='Darwin' and platform.machine()=='arm64'
          and HOME==Path('/Users/m1') and os.geteuid()!=0,'USE_M1_ON_MAC_ARM64')
    chip = command('/usr/sbin/sysctl','-n','machdep.cpu.brand_string')
    mem = int(command('/usr/sbin/sysctl','-n','hw.memsize'))
    say('CHIP='+chip,'UNIFIED_GIB='+str(mem//GIB))
    check(chip=='Apple M4' and mem>=16*GIB,'CHECK_HARDWARE')
    check(LLAMA.is_file() and digest(LLAMA)==LLAMA_SHA,'V190_LLAMA_MISMATCH')
    model = select_model()
    say('V190_LLAMA=OK','LOCAL_MODEL='+model.name,'PROVIDER='+idle())
    check(shutil.disk_usage(HOME).free > model.stat().st_size+3*GIB,'LOW_DISK_SPACE')
    headroom(model.stat().st_size)
    os.umask(0o077)
    work = Path(tempfile.mkdtemp(dir=HOME,prefix='swarm-gizbench-v1.'))
    say('LAB='+str(work))
    (work/'tmp').mkdir()
    env = dict(BASE,HOME=str(work),TMPDIR=str(work/'tmp'),GIZ_INSTALL=str(work/'.giz'),
               GIZ_VERSION=VERSION, GIZ_YES='1',PATH=str(work/'.giz/bin')+':'+BASE['PATH'])
    target = work/'model.gguf'
    try:
        giz = prepare(work,env)
        idle(); pressure()
        # APFS copy-on-write. Giz sidecars and tuning stay inside the private lab.
        command('/bin/cp','-c',str(model),str(target),timeout=120)
        check(not target.samefile(model),'MODEL_NOT_PRIVATE')
        target.chmod(0o400)
        sha = digest(target)
        check(sha==digest(model),'CLONE_CHECKSUM')
        say('MODEL_SHA256='+sha,'CTX=2048 SLOTS=1 DRAFTS=0 KV=16')
        result = dict(gguf=model.name,sha256=sha,giz_version=VERSION,llama_sha256=LLAMA_SHA)
        for name in ('llama','giz'):
            result[name] = run_one(name,work,env,giz,target)
            (work/'metrics.json').write_text(json.dumps(result,indent=2)+'\n')
        check(sha==digest(target),'MODEL_CHANGED')
        compare(result['llama'],result['giz'])
    except Exception:
        failure_hint(work)
        raise
    finally:
        if target.is_file() and not target.is_symlink(): target.unlink()

if __name__=='__main__':
    def interrupted(*args): raise KeyboardInterrupt
    signal.signal(signal.SIGTERM,interrupted)
    signal.signal(signal.SIGHUP,interrupted)
    try: main()
    except (Exception,KeyboardInterrupt) as e:
        reason = str(e) if isinstance(e,Stop) else type(e).__name__
        if isinstance(e,OSError) and e.errno: reason += '_'+str(e.errno)
        say('MAC_BENCH_STOP='+reason)
        sys.exit(1)
