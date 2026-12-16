#!/usr/bin/env python3
"""Resume only the M4 GizInfer trial in a v1 lab. No installation or release changes.
Pass the original v1 lab as the only argument. Keep the saved llama.cpp result
intact. Record memory samples in a new directory and use a private GGUF clone.
"""
import fcntl, queue, threading
import contextlib, hashlib, http.client, json, os, platform, re, secrets, shutil
import signal, socket, statistics, subprocess as sp, sys, tempfile, time
from pathlib import Path

HOME = Path.home()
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
        # Keep the one preflight hash pass from warming a second copy in the file cache.
        if path.suffix=='.gguf' and hasattr(fcntl,'F_NOCACHE'):
            try: fcntl.fcntl(f,fcntl.F_NOCACHE,1)
            except OSError: pass
        for b in iter(lambda: f.read(2**20), b''): h.update(b)
    return h.hexdigest()
def command(*args, timeout=15):
    return sp.check_output(args, timeout=timeout, stderr=sp.DEVNULL, env=BASE).decode(errors='replace').strip()

MODEL = 'Qwen2.5-7B-Instruct-Q4_K_M.gguf'
GGUF_SHA = '65b8fcd92af6b4fefa935c625d1ac27ea29dcb6ee14589c55a8f115ceaaa1423'
ROWS = 128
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

def vm_sample(pid, phase, start, work):
    level = command('/usr/sbin/sysctl','-n','kern.memorystatus_vm_pressure_level')
    s = command('/usr/bin/vm_stat')
    page = int(re.search(r'page size of (\d+) bytes',s)[1])
    counts = dict((k,int(v)) for k,v in re.findall(r'^([^:\n]+):\s+(\d+)',s,re.M))
    def mib(k): return round(counts.get(k,0)*page/1048576)
    ps = command('/bin/ps','-axo','pgid=,rss=')
    rss = sum(int(t[1]) for t in map(str.split,ps.splitlines())
              if len(t)==2 and t[0]==str(pid) and t[1].isdigit())
    swap = command('/usr/sbin/sysctl','-n','vm.swapusage')
    used = re.search(r'used\s*=\s*([0-9.]+[KMGT]?)',swap)
    record = dict(sec=round(CLOCK()-start,2),phase=phase,pressure=level,
        group_rss_mib=round(rss/1024),free_mib=mib('Pages free'),
        filebacked_mib=mib('File-backed pages'),wired_mib=mib('Pages wired down'),
        compressor_mib=mib('Pages occupied by compressor'),swap_used=used[1] if used else '?')
    with (work/'memory.jsonl').open('a') as f: f.write(json.dumps(record)+'\n')
    if phase!='LOAD' or level!='1' or CLOCK()-start<15:
        say('MEM',phase,'S='+str(record['sec']),'PRESSURE='+level,
            'GROUP_RSS_MIB='+str(record['group_rss_mib']),'FREE_MIB='+str(record['free_mib']),
            'COMPRESSED_MIB='+str(record['compressor_mib']),'SWAP='+record['swap_used'])
    check(level=='1','MEMORY_PRESSURE_'+level)
    idle()

def metal_status(work):
    data=(work/'giz.log').read_text(errors='replace')
    data=re.sub(r'\x1b\[[0-9;]*m','',data)
    if re.search(r'fall(?:ing)? back to cpu|cpu[- ]only (mode|inference)|using cpu backend|'
                 r'no (?:compatible |available )?(?:metal |apple )?gpu|metal (?:is )?(?:unavailable|disabled|not supported)|'
                 r'(?:device|backend)\s*[:=]\s*cpu\b',data,re.I):
        return 'CPU_FALLBACK'
    if re.search(r'reading the weights into Apple M4 \(metal[^)]*\)[^\r\n]*done',data,re.I):
        return 'WEIGHTS_LOADED'
    if re.search('Apple M4.*metal',data,re.I): return 'DETECTED_ONLY'
    return 'UNCONFIRMED'

@contextlib.contextmanager
def server(work,env,giz,model):
    port = free_port()
    alias = 'bench'+secrets.token_hex(5)
    args = [giz,'serve',alias+'='+str(model),'--context','2048','--slots','1',
            '--drafts','0','--kv','16','--prefix','off','--rows',str(ROWS),
            '--host',HOST,'--port',str(port)]
    pressure(); idle()
    say('START=giz','PORT='+str(port))
    start = CLOCK()
    with (work/'giz.log').open('wb') as log:
        p = sp.Popen(args,cwd=work,env=env,stdin=sp.DEVNULL,stdout=log,
                     stderr=sp.STDOUT,start_new_session=True)
        try:
            while CLOCK()-start<300:
                check(p.poll() is None,'GIZ_STARTUP_RC_'+str(p.returncode))
                vm_sample(p.pid,'LOAD',start,work)
                try:
                    if listener(port,p.pid):
                        data = local_json(port,'/v1/models',1)
                        if any(row.get('id')==alias for row in data.get('data',[])): break
                except (OSError,ValueError,http.client.HTTPException): pass
                time.sleep(1)
            else: raise Stop('GIZ_MODEL_LOAD_TIMEOUT')
            say('MODELS_READY_S=%.2f'%(CLOCK()-start))
            check(metal_status(work)!='CPU_FALLBACK','CPU_FALLBACK')
            yield port,alias,p,start
        finally:
            stop_group(p)
            say('GIZ_TEST_PROCESS_GROUP_EXIT=PASS','METAL='+metal_status(work))
            samples = work/'memory.jsonl'
            if samples.is_file():
                records = [json.loads(line) for line in samples.read_text().splitlines() if line]
                if records:
                    say('SAMPLED_MAX_GROUP_RSS_MIB='+str(max(r['group_rss_mib'] for r in records)),
                        'SAMPLED_MIN_FREE_MIB='+str(min(r['free_mib'] for r in records)))

def case(idx):
    if idx==0: return 'Reply with just the integer answer to 47 + 36.', ['83']
    labels = LABELS[idx*4:]+LABELS[:idx*4]
    lines = ['%03d | %s | %d'%(i+100*idx,v,300+i*7) for i,v in enumerate(labels)]
    return ('Table %d. Extract the middle column of every row in the original order. '
            'Output the 20 names only, one per line. No numbering or commentary.\n'%idx+
            '\n'.join(lines)),labels

def measure(port,alias,idx):
    prompt,expected = case(idx)
    body = dict(model=alias,messages=[{'role':'user','content':prompt}],temperature=0,
                max_tokens=128,stream=True,stream_options={'include_usage':True})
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
                end='stop' if finish=='stop' else 'other',words=len(words),
                first_difference=next((k+1 for k in range(max(len(words),len(expected)))
                    if words[k:k+1]!=expected[k:k+1]),None))


def trial(port,alias,p,start,work,idx):
    # The main thread retains process ownership and checks the provider during a stream.
    phase='WARMUP' if idx==0 else 'CASE'+str(idx)
    vm_sample(p.pid,phase,start,work)
    check(p.poll() is None and listener(port,p.pid),'LOST_TEST_SERVER')
    answers=queue.Queue()
    def worker():
        try: answers.put(measure(port,alias,idx))
        except Exception as e: answers.put(e)
    t=threading.Thread(target=worker,daemon=True)
    t.start()
    deadline=CLOCK()+155
    while True:
        try:
            row=answers.get(timeout=1)
            break
        except queue.Empty:
            check(CLOCK()<deadline,'CHAT_TIMEOUT')
            check(p.poll() is None,'GIZ_EXIT_DURING_CHAT')
            pressure(); idle()
    if isinstance(row,Exception): raise row
    pressure(); idle()
    return row

def run(work,env,giz,model):
    rows=[]
    with server(work,env,giz,model) as (port,alias,p,start):
        for i in range(4):
            row=trial(port,alias,p,start,work,i)
            if i==0:
                check(row['correct'],'GIZ_WARMUP_ANSWER')
                say('GIZ_WARMUP_83=PASS')
                continue
            rows.append(row)
            say('GIZ_CASE='+str(i),'VALID='+str(row['correct']),'FIRST_MS='+str(row['ttft_ms']),
                'TOTAL_MS='+str(row['total_ms']),'TOKENS='+str(row['output_tokens']),
                'DECODE_TPS_EST='+str(row['decode_tps']))
            if not row['correct']:
                say('WORDS='+str(row['words']),'FIRST_DIFFERENCE='+str(row['first_difference']),'END='+row['end'])
            (work/'metrics.json').write_text(json.dumps(dict(gguf=MODEL,sha256=GGUF_SHA,
                version=VERSION,context=2048,slots=1,kv=16,prefill_rows=ROWS,cases=rows),indent=2)+'\n')
        vm_sample(p.pid,'END',start,work)
    valid = sum(r['correct'] for r in rows)
    say('GIZ_VALID='+str(valid)+'/3')
    for key in ('ttft_ms','total_ms','decode_tps'):
        values=[r[key] for r in rows]
        med=statistics.median(values) if all(v is not None for v in values) else 'NA'
        say('GIZ_MEDIAN_'+key.upper()+('_EST' if key=='decode_tps' else '')+'='+str(med))
    check(metal_status(work)=='WEIGHTS_LOADED','METAL_EXECUTION_UNCONFIRMED')
    check(valid==3,'GIZ_OUTPUT_MISMATCH')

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

def resume(lab):
    check(lab.parent==HOME and lab.name.startswith('swarm-gizbench-v1.') and not lab.is_symlink()
          and lab.is_dir() and lab.stat().st_uid==os.geteuid() and not lab.stat().st_mode & 0o022,
          'CHECK_V1_LAB')
    saved=json.loads((lab/'metrics.json').read_text())
    check(saved['gguf']==MODEL and saved['sha256']==GGUF_SHA and
          saved['llama_sha256']==LLAMA_SHA and saved['giz_version']==VERSION,'V1_INPUT_MISMATCH')
    llama=saved['llama']
    check([r['case'] for r in llama['rows']]==[1,2,3],'V1_BASELINE_INCOMPLETE')
    say('SAVED_LLAMA_VALID='+str(sum(r['correct'] for r in llama['rows']))+'/3',
        'CASE3_END='+str(llama['rows'][2]['end']),'LLAMA_METAL='+str(llama['metal']))
    root=lab/'.giz'
    giz=root/'bin/giz'
    check(giz.is_file() and os.access(giz,os.X_OK) and root.resolve() in giz.resolve().parents
          and root.resolve().parent==lab,'CHECK_GIZ_INSTALL')
    check(digest(lab/'giz-installer')==INSTALL_SHA,'INSTALLER_CHANGED')
    model=MODELS/MODEL
    check(model.is_file() and not model.is_symlink() and 0<model.stat().st_size<=5*GIB,'CHECK_LOCAL_GGUF')
    say('PROVIDER='+idle())
    headroom(model.stat().st_size)
    check(shutil.disk_usage(lab).free>model.stat().st_size+GIB,'LOW_DISK_SPACE')
    work=Path(tempfile.mkdtemp(dir=lab,prefix='giz-only-v2.'))
    say('RUN='+str(work))
    (work/'tmp').mkdir()
    env=dict(BASE,HOME=str(lab),TMPDIR=str(work/'tmp'),GIZ_INSTALL=str(root),GIZ_VERSION=VERSION,
             GIZ_OFFLINE='1',GIZLANG_DEVICE='metal',PATH=str(root/'bin')+':'+BASE['PATH'])
    target=work/'model.gguf'
    try:
        version=tool(work,env,'version',[giz,'--version'],20)
        check(re.search(r'(?<!\d)0\.3\.15(?![.\d])',version),'GIZ_VERSION_MISMATCH')
        command('/bin/cp','-c',str(model),str(target),timeout=120)
        check(not target.samefile(model) and not target.is_symlink(),'MODEL_NOT_PRIVATE')
        target.chmod(0o400)
        check(digest(target)==GGUF_SHA,'MODEL_SHA_MISMATCH')
        say('GIZ_VERSION='+VERSION,'SAME_GGUF=PASS CTX=2048 SLOTS=1 DRAFTS=0 KV=16 ROWS='+str(ROWS))
        headroom(target.stat().st_size)
        run(work,env,giz,target)
        check(digest(target)==GGUF_SHA,'MODEL_CHANGED')
        say('GIZ_ONLY_STREAM_TEST=PASS')
    except Exception:
        failure_hint(work)
        raise
    finally:
        if target.is_file() and not target.is_symlink(): target.unlink()

def main():
    say('=== SWARM MAC GIZINFER RESUME v2 ===')
    check(platform.system()=='Darwin' and platform.machine()=='arm64'
          and HOME==Path('/Users/m1') and os.geteuid()!=0,'USE_M1_ON_MAC_ARM64')
    check(command('/usr/sbin/sysctl','-n','machdep.cpu.brand_string')=='Apple M4' and
          int(command('/usr/sbin/sysctl','-n','hw.memsize'))>=16*GIB,'CHECK_HARDWARE')
    check(len(sys.argv)==2,'SUPPLY_V1_LAB')
    os.umask(0o077)
    resume(Path(sys.argv[1]))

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
