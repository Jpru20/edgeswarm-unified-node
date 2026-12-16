#!/usr/bin/env python3
"""Isolated text-only Qwen3.5 9B Q4 trial on an M4 Mac mini using a v1 lab.

Usage: python3 -I swarm_mac_gizinfer_qwen35_9b.py ~/swarm-gizbench-v1.XXXX
Use the lab printed by the earlier comparison. Only the pinned model assets are
downloaded. Inference is local and synthetic. No changes to the node or routing.
"""
import fcntl, queue, threading
import contextlib, hashlib, http.client, json, os, platform, re, secrets, shutil
import signal, socket, statistics, subprocess as sp, sys, tempfile, time
from pathlib import Path

HOME = Path.home()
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
        if path.name.startswith('model.safetensors') and hasattr(fcntl,'F_NOCACHE'):
            try: fcntl.fcntl(f,fcntl.F_NOCACHE,1)
            except OSError: pass
        for b in iter(lambda: f.read(2**20), b''): h.update(b)
    return h.hexdigest()
def command(*args, timeout=15):
    return sp.check_output(args, timeout=timeout, stderr=sp.DEVNULL, env=BASE).decode(errors='replace').strip()

MODEL = 'gizai/Qwen3.5-9B-Gizlang-Q4'
REVISION = '991e0778e557fd4b49666c63821fcaf641423fdb'
# Pinned to the publisher's SHA256SUMS.txt. Vision assets are unnecessary for text.
FILES = {
    'LICENSE':'bbedc3fda3305820b977265f01b8619d87570a6739de3a5582c3464840f1e57a',
    'config.json':'5caffc0371046039e029abc383b760c49181de227b3d07a9345ed31f0e9c82ac',
    'chat_template.jinja':'a4aee8afcf2e0711942cf848899be66016f8d14a889ff9ede07bca099c28f715',
    'tokenizer.json':'a39e639080cad52c3a424d5b11c751838cdc2e301573c4114cf2576a1f2b8d9e',
    'tokenizer_config.json':'3af399b937ed7ad407d80a3751b91f760a2e43ea892b1d93358d07350421c1e4',
    'model.safetensors':'c75b6f7a8d0f4206049e76ac545c409e9d525fefd9dae4be338893107d1d9fca',
}
WEIGHT_BYTES = 6510158272
ROWS, KV = 128, 4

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
    avail = page*sum(counts.get(k,0) for k in ('Pages free','File-backed pages'))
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
    ps = command('/bin/ps','-axo','pgid=,rss=') if pid>0 else ''
    rss = sum(int(t[1]) for t in map(str.split,ps.splitlines())
              if len(t)==2 and t[0]==str(pid) and t[1].isdigit())
    swap = command('/usr/sbin/sysctl','-n','vm.swapusage')
    used = re.search(r'used\s*=\s*([0-9.]+[KMGT]?)',swap)
    record = dict(sec=round(CLOCK()-start,2),phase=phase,pressure=level,
        group_rss_mib=round(rss/1024),free_mib=mib('Pages free'),
        filebacked_mib=mib('File-backed pages'),wired_mib=mib('Pages wired down'),
        compressor_mib=mib('Pages occupied by compressor'),swap_used=used[1] if used else '?')
    with (work/'memory.jsonl').open('a') as f: f.write(json.dumps(record)+'\n')
    if phase in ('BASE','END') or level!='1':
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
    if re.search(r'(?:(?:weights|model) loaded (?:on|into)|running (?:on|with)|using|backend\s*[:=]|device\s*[:=])'
                 r'\s*(?:Apple M4\s*\(?|the )?metal\b',data,re.I):
        return 'METAL_SERVER_LOG'
    if re.search('Apple M4.*metal',data,re.I): return 'DETECTED_ONLY'
    return 'UNCONFIRMED'

@contextlib.contextmanager
def server(work,env,giz,model):
    port = free_port()
    alias = 'bench'+secrets.token_hex(5)
    args = [giz,'serve',alias+'='+str(model),'--context','2048','--slots','1',
            '--drafts','0','--kv',str(KV),'--no-vision','--prefix','off','--rows',str(ROWS),
            '--host',HOST,'--port',str(port)]
    pressure(); idle()
    say('START=giz','PORT='+str(port))
    start = CLOCK()
    vm_sample(-1,'BASE',start,work)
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
                reasoning_effort='off',chat_template_kwargs={'enable_thinking':False},
                max_tokens=128,stream=True,stream_options={'include_usage':True})
    req = json.dumps(body)
    conn = http.client.HTTPConnection(HOST,port,timeout=120)
    reasoning = False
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
                if delta.get('reasoning') or delta.get('reasoning_content'): reasoning=True
                content = delta.get('content') or ''
                if content:
                    first = first or now
                    last = now
                    parts.append(content)
        elapsed = CLOCK()-start
    finally: conn.close()
    check(done and first is not None, 'INCOMPLETE_STREAM')
    answer = ''.join(parts).strip()
    words = answer.split()
    check(not reasoning and '<think>' not in answer, 'UNEXPECTED_REASONING')
    n = usage.get('completion_tokens')
    count = n if type(n) is int and 0<n<=128 else None
    speed = (count-1)/(last-first) if count and count>1 and last>first else None
    return dict(case=idx, correct=words==expected and finish=='stop',
                exact_lines=answer.splitlines()==expected and finish=='stop', ttft_ms=round((first-start)*1000,1),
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
            vm_sample(p.pid,phase,start,work)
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
            say('GIZ_CASE='+str(i),'VALID='+str(row['correct']),'LINES='+str(row['exact_lines']),'FIRST_MS='+str(row['ttft_ms']),
                'TOTAL_MS='+str(row['total_ms']),'TOKENS='+str(row['output_tokens']),
                'DECODE_TPS_EST='+str(row['decode_tps']))
            if not row['correct']:
                say('WORDS='+str(row['words']),'FIRST_DIFFERENCE='+str(row['first_difference']),'END='+row['end'])
            (work/'metrics.json').write_text(json.dumps(dict(model=MODEL,revision=REVISION,sha256=FILES['model.safetensors'],
                version=VERSION,context=2048,slots=1,kv=KV,prefill_rows=ROWS,cases=rows),indent=2)+'\n')
        vm_sample(p.pid,'END',start,work)
    valid = sum(r['correct'] for r in rows)
    say('GIZ_VALID='+str(valid)+'/3')
    for key in ('ttft_ms','total_ms','decode_tps'):
        values=[r[key] for r in rows]
        med=statistics.median(values) if all(v is not None for v in values) else 'NA'
        say('GIZ_MEDIAN_'+key.upper()+('_EST' if key=='decode_tps' else '')+'='+str(med))
    check(metal_status(work) in ('WEIGHTS_LOADED','METAL_SERVER_LOG'),'METAL_EXECUTION_UNCONFIRMED')
    check(valid==3,'GIZ_OUTPUT_MISMATCH')
    check(all(r['exact_lines'] for r in rows),'GIZ_LINE_FORMAT_MISMATCH')

def failure_hint(work):
    # Report only fixed diagnostic codes. Do not copy prompts or credentials.
    patterns = [('UNKNOWN_OPTION', r'(unknown|unexpected|invalid|unrecognized) (option|flag|argument)'),
                ('LIBRARY_LOAD',r'dyld:|library not loaded|symbol not found'),
                ('MODEL_FORMAT',r'unsupported (gguf|model|arch|quant)|gguf.*not supported'),
                ('MEMORY_ALLOCATION',r'out of memory|failed to allocate|allocation failed'),
                ('METAL_KERNEL',r'(metal|shader).*compil.*(fail|error)'),
                ('COMPONENT_MISSING',r'component.*(missing|not installed)|offline mode'),
                ('DOWNLOAD',r'(could not resolve|certificate problem|failed to connect|HTTP [45]\d\d)')]
    for name in ('giz','devices','fetch','version'):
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

def assets(lab,work):
    model=lab/('qwen35-9b-text-'+REVISION[:10])
    model.mkdir(mode=0o700,exist_ok=True)
    check(model.resolve()==model and model.stat().st_uid==os.geteuid()
          and not model.stat().st_mode & 0o022,'CHECK_CACHE_DIRECTORY')
    for name,expected in FILES.items():
        dest=model/name
        partial=model/(name+'.part')
        for path in (dest,partial):
            check(not path.is_symlink() and (not path.exists() or
                  (path.is_file() and path.stat().st_nlink==1 and path.stat().st_uid==os.geteuid())),
                  'CHECK_CACHE_FILE')
        if dest.exists():
            check(digest(dest)==expected,'CACHED_SHA_MISMATCH_'+name)
            continue
        pressure(); idle()
        big=name=='model.safetensors'
        limit=WEIGHT_BYTES if big else 16*1024**2
        if not big and partial.exists(): partial.unlink()
        count=partial.stat().st_size if partial.exists() else 0
        check(count<=limit,'PARTIAL_TOO_LARGE')
        check(shutil.disk_usage(lab).free > limit-count+2*GIB,'LOW_DISK_SPACE')
        if count<limit:
            if big: say('FETCH='+MODEL,'TEXT_ONLY_GB=6.52','RESUME_BYTES='+str(count))
            url='https://huggingface.co/'+MODEL+'/resolve/'+REVISION+'/'+name
            args=['/usr/bin/curl','-q','-fsSL','--proto','=https','--proto-redir','=https',
                  '--connect-timeout','20','--max-time','3600','--speed-time','90',
                  '--speed-limit','1024','--max-filesize',str(limit)]
            if count: args+=['-C','-']
            args+=['-o',partial,url]
            with (work/'fetch.log').open('ab') as log:
                p=sp.Popen(args,cwd=work,env=BASE,stdin=sp.DEVNULL,stdout=log,
                           stderr=sp.STDOUT,start_new_session=True)
                try:
                    last=CLOCK()
                    while p.poll() is None:
                        try: p.wait(timeout=2)
                        except sp.TimeoutExpired:
                            pressure(); idle()
                            if big and CLOCK()-last>=15:
                                done=partial.stat().st_size if partial.exists() else 0
                                say('FETCH_PCT=%.1f'%(100*done/limit))
                                last=CLOCK()
                except BaseException:
                    stop_group(p)
                    raise
            check(p.returncode==0,'DOWNLOAD_'+name+'_CURL_'+str(p.returncode))
        if digest(partial)!=expected:
            partial.unlink()
            raise Stop('SHA_MISMATCH_'+name)
        partial.replace(dest)
    say('TEXT_ASSETS_SHA256=PASS')
    return model

def bench(lab):
    root=lab/'.giz'
    giz=root/'bin/giz'
    check(giz.is_file() and os.access(giz,os.X_OK) and root.resolve() in giz.resolve().parents
          and root.resolve()==root,'CHECK_GIZ_INSTALL')
    check((lab/'giz-installer').is_file() and digest(lab/'giz-installer')==INSTALL_SHA,'INSTALLER_CHANGED')
    say('PROVIDER='+idle())
    check(shutil.disk_usage(lab).free > 2*GIB,'LOW_DISK_SPACE')
    headroom(WEIGHT_BYTES)
    work=Path(tempfile.mkdtemp(dir=lab,prefix='qwen35-9b-run.'))
    say('RUN='+str(work))
    (work/'tmp').mkdir()
    env=dict(BASE,HOME=str(lab),TMPDIR=str(work/'tmp'),GIZ_INSTALL=str(root),GIZ_VERSION=VERSION,
             GIZ_OFFLINE='1',GIZLANG_DEVICE='metal',PATH=str(root/'bin')+':'+BASE['PATH'])
    try:
        version=tool(work,env,'version',[giz,'--version'],20)
        check(re.search(r'(?<!\d)0\.3\.15(?![.\d])',version),'GIZ_VERSION_MISMATCH')
        devices=tool(work,env,'devices',[giz,'llm','devices'],60)
        check(re.search(r'Apple\s+M4|\bmetal\b',devices,re.I) and not re.search(
            r'no (?:compatible |available )?(?:metal )?(?:gpu|devices)|metal (?:is )?(?:unavailable|disabled)',
            devices,re.I),'METAL_UNAVAILABLE')
        say('GIZ_VERSION='+VERSION,'CTX=2048 SLOTS=1 DRAFTS=0 KV='+str(KV),'ROWS='+str(ROWS))
        model=assets(lab,work)
        headroom(WEIGHT_BYTES)
        run(work,env,giz,model)
        say('QWEN35_9B_TEXT_SMOKE=PASS')
    except Exception:
        failure_hint(work)
        raise

def main():
    say('=== SWARM MAC GIZINFER QWEN3.5 9B ===')
    check(platform.system()=='Darwin' and platform.machine()=='arm64'
          and os.geteuid()!=0,'USE_APPLE_SILICON_MAC')
    check(command('/usr/sbin/sysctl','-n','machdep.cpu.brand_string')=='Apple M4' and
          int(command('/usr/sbin/sysctl','-n','hw.memsize'))>=16*GIB,'CHECK_HARDWARE')
    os.umask(0o077)
    if len(sys.argv)==1:
        labs=[d for d in HOME.glob('swarm-gizbench-v1.*') if (d/'.giz/bin/giz').is_file()]
        check(len(labs)==1,'SPECIFY_V1_LAB')
        lab=labs[0]
    else:
        check(len(sys.argv)==2,'SUPPLY_ONE_V1_LAB')
        lab=Path(sys.argv[1]).expanduser().absolute()
    check(lab.parent==HOME and lab.name.startswith('swarm-gizbench-v1.') and not lab.is_symlink()
          and lab.is_dir() and lab.stat().st_uid==os.geteuid() and not lab.stat().st_mode & 0o022,
          'CHECK_V1_LAB')
    with (lab/'.qwen35-9b.lock').open('a') as lock:
        try: fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError: raise Stop('BENCH_ALREADY_RUNNING')
        bench(lab)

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
