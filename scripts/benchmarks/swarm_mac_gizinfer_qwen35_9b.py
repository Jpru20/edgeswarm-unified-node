#!/usr/bin/env python3
"""Isolated text-only Qwen3.5 9B Q4 trial on an M4 Mac mini using a v1 lab.

Usage: python3 -I swarm_mac_gizinfer_qwen35_9b.py [--extended] ~/swarm-gizbench-v1.XXXX
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-kv PATH_TO_EXTENDED_RUN
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-stream PATH_TO_KV_RUN
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-top-k PATH_TO_STREAM_RUN
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --workloads ~/swarm-gizbench-v1.XXXX
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-rules ~/swarm-gizbench-v1.XXXX
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-gemma PATH_TO_QWEN_WORKLOAD_RUN
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-gemma-json PATH_TO_GEMMA_RUN
The default 2K smoke test can fetch pinned text assets. The optional 8K run
and the diagnostic replay use only verified local assets. All inputs are synthetic.
"""
import argparse, fcntl, queue, random, threading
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
        if (path.name.startswith('model.safetensors') or path.suffix=='.gguf') and hasattr(fcntl,'F_NOCACHE'):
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
LONG_CONTEXT, SUSTAIN_SECONDS = 8192, 120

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

def server_log(work):
    data=(work/'giz.log').read_text(errors='replace')
    return re.sub(r'\x1b\[[0-9;?]*[a-zA-Z]','',data)

def metal_status(work,alias,port):
    data=server_log(work)
    if re.search(r'fall(?:ing)? back to cpu|cpu[- ]only (mode|inference)|using cpu backend|'
                 r'no (?:compatible |available )?(?:metal |apple )?gpu|metal (?:is )?(?:unavailable|disabled|not supported)|'
                 r'(?:device|backend)\s*[:=]\s*cpu\b|\[cpu\]:\s*ready\b',data,re.I):
        return 'CPU_FALLBACK'
    # 0.3.15 prints "done" for kernel tuning on a separate line. Match the
    # serving backend of this exact model and listener, not device discovery.
    ready=re.findall(r'(?im)^[ \t]*(\S+)[ \t]+\[([^\]\n]+)\]:[ \t]*ready at '
                     r'http://127\.0\.0\.1:(\d+)/v1(?=\s|$)',data)
    if ready:
        if all(a==alias and dev.lower()=='metal' and p==str(port) for a,dev,p in ready):
            return 'METAL_READY'
        return 'BACKEND_MISMATCH'
    if re.search(r'\[[^\]\n]+\]:\s*ready\b',data,re.I):
        return 'UNCONFIRMED'
    if re.search(r'reading the weights into Apple M4 \(metal[^)]*\)[^\r\n]*done',data,re.I):
        return 'WEIGHTS_LOADED'
    if re.search(r'(?:(?:weights|model) loaded (?:on|into)|running (?:on|with)|using|backend\s*[:=]|device\s*[:=])'
                 r'\s*(?:Apple M4\s*\(?|the )?metal\b',data,re.I):
        return 'METAL_SERVER_LOG'
    if re.search('Apple M4.*metal',data,re.I): return 'DETECTED_ONLY'
    return 'UNCONFIRMED'

def ready_line(work,alias,port):
    prefix=re.escape('%s [metal]: ready at http://%s:%d/v1'%(alias,HOST,port))
    line=re.search(r'(?im)^[ \t]*'+prefix+r'(?=\s|$)[^\n]*',server_log(work))
    check(line,'METAL_READY_LINE_MISSING')
    return line[0]

def check_context(work,alias,port,context):
    # Confirm the limit actually allocated to this chat instead of assuming
    # that the server honored the requested command-line setting.
    sizes=re.findall(r'([\d,]+) positions\b',ready_line(work,alias,port),re.I)
    check(sizes,'SERVER_CONTEXT_UNKNOWN')
    actual=min(int(x.replace(',','')) for x in sizes)
    say('SERVER_CONTEXT='+str(actual))
    check(actual>=context,'SERVER_CONTEXT_REDUCED')
    return actual

@contextlib.contextmanager
def server(work,env,giz,model,context=2048,kv=KV):
    port = free_port()
    alias = 'bench'+secrets.token_hex(5)
    args = [giz,'serve',alias+'='+str(model),'--context',str(context),'--slots','1',
            '--drafts','0','--kv',str(kv),'--no-vision','--prefix','off','--rows',str(ROWS),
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
            backend=metal_status(work,alias,port)
            check(backend not in ('CPU_FALLBACK','BACKEND_MISMATCH'),backend)
            yield port,alias,p,start
        finally:
            stop_group(p)
            say('GIZ_TEST_PROCESS_GROUP_EXIT=PASS','METAL='+metal_status(work,alias,port))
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

def measure(port,alias,idx,task=None,capture=False,stream=True,trace=None,top_one=False):
    prompt,expected = task if task else case(idx)
    body = dict(model=alias,messages=[{'role':'user','content':prompt}],temperature=0,
                reasoning_effort='off',chat_template_kwargs={'enable_thinking':False},
                max_tokens=128,stream=stream)
    if stream:
        body['stream_options']={'include_usage':True}
    if top_one:
        body['top_k']=1
    req = json.dumps(body)
    conn = http.client.HTTPConnection(HOST,port,timeout=240 if task else 120)
    reasoning = False
    raw=bytearray()
    parts, usage, finish, first, last, done = [],{},None,None,None,False
    try:
        start = CLOCK()
        conn.request('POST','/v1/chat/completions',req,{'Content-Type':'application/json'})
        r = conn.getresponse()
        check(r.status==200,('TOP_K_HTTP_' if top_one else 'CHAT_HTTP_')+str(r.status))
        for _ in range(1024 if stream else 1):
            line = r.readline(65537) if stream else r.read(1048577)
            now = CLOCK()
            if trace:
                check(len(raw)+len(line)<=1048576,'CHAT_RESPONSE_TOO_LARGE')
                raw.extend(line)
            check(now-start<(270 if task else 150), 'CHAT_TIMEOUT')
            if not line: break
            if stream:
                if not line.startswith(b'data:'): continue
                data = line[5:].strip()
                if data==b'[DONE]':
                    done=True
                    break
                chunk = json.loads(data)
            else:
                check(line.lstrip().startswith(b'{'),'EXPECTED_NONSTREAM_JSON')
                chunk=json.loads(line)
                done=True
            if chunk.get('usage'): usage = chunk['usage']
            for row in chunk.get('choices') or []:
                finish = row.get('finish_reason') or finish
                delta = row.get('delta' if stream else 'message') or {}
                if delta.get('reasoning') or delta.get('reasoning_content'): reasoning=True
                content = delta.get('content') or ''
                if content:
                    first = first or now
                    last = now
                    parts.append(content)
        elapsed = CLOCK()-start
        if trace and stream and done:
            # Keep the event delimiter and any unexpected bytes after [DONE].
            # They are diagnostic evidence only and never repair an answer.
            raw.extend(r.read(1048577-len(raw)))
            check(len(raw)<=1048576,'CHAT_RESPONSE_TOO_LARGE')
    finally:
        conn.close()
        if trace:
            trace.write_bytes(raw)
    check(done and first is not None, 'INCOMPLETE_STREAM' if stream else 'INCOMPLETE_JSON')
    answer = ''.join(parts).strip()
    words = answer.split()
    check(not reasoning and '<think>' not in answer, 'UNEXPECTED_REASONING')
    n = usage.get('completion_tokens')
    count = n if type(n) is int and 0<n<=128 else None
    speed = (count-1)/(last-first) if stream and count and count>1 and last>first else None
    result=dict(case=idx, correct=words==expected and finish=='stop',
                exact_lines=answer.splitlines()==expected and finish=='stop',
                ttft_ms=round((first-start)*1000,1) if stream else None,
                total_ms=round(elapsed*1000,1), prompt_tokens=usage.get('prompt_tokens'),
                output_tokens=count, decode_tps=round(speed,2) if speed else None,
                end='stop' if finish=='stop' else 'other',words=len(words),
                first_difference=next((k+1 for k in range(max(len(words),len(expected)))
                    if words[k:k+1]!=expected[k:k+1]),None))
    if capture:
        # Preserve the unmodified synthetic response, including line endings.
        result.update(content_chunks=parts,finish_reason=finish,expected=expected,
                      prompt_sha256=hashlib.sha256(prompt.encode()).hexdigest(),
                      missing_last=words==expected[:-1],stream_done=done if stream else None,
                      stream=stream)
        if trace:
            result.update(response_file=trace.name,response_sha256=hashlib.sha256(raw).hexdigest())
            request_options={k:v for k,v in body.items() if k not in ('model','messages')}
            result['request_options']=request_options
            if stream:
                marker=re.search(br'(?m)^data:[ \t]*\[DONE\][ \t]*\r?$',raw)
                result['bytes_after_done']=len(raw[marker.end():].strip()) if marker else None
    return result


def trial(port,alias,p,start,work,idx,task=None,capture=False,stream=True,trace=None,top_one=False):
    # The main thread retains process ownership and checks the provider during a stream.
    phase='WARMUP' if idx==0 else 'CASE'+str(idx)
    vm_sample(p.pid,phase,start,work)
    check(p.poll() is None and listener(port,p.pid),'LOST_TEST_SERVER')
    answers=queue.Queue()
    def worker():
        try:
            if isinstance(task,dict): answers.put(business_request(port,alias,task,trace))
            else: answers.put(measure(port,alias,idx,task,capture,stream,trace,top_one))
        except Exception as e: answers.put(e)
    t=threading.Thread(target=worker,daemon=True)
    t.start()
    deadline=CLOCK()+(275 if task else 155)
    while True:
        try:
            row=answers.get(timeout=1)
            break
        except queue.Empty:
            check(CLOCK()<deadline,'CHAT_TIMEOUT')
            check(p.poll() is None,'LLAMA_EXIT_DURING_CHAT' if isinstance(task,dict) and task.get('gemma')
                  else 'GIZ_EXIT_DURING_CHAT')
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
    check(metal_status(work,alias,port) in ('METAL_READY','WEIGHTS_LOADED','METAL_SERVER_LOG'),
          'METAL_EXECUTION_UNCONFIRMED')
    check(valid==3,'GIZ_OUTPUT_MISMATCH')
    check(all(r['exact_lines'] for r in rows),'GIZ_LINE_FORMAT_MISMATCH')

def shipment_case(n):
    """Look up three nonconsecutive orders in an unsorted manifest."""
    rng=random.Random(437+n)
    ids=rng.sample(range(1000,10000),n)
    places='Boston London Denver Lisbon Paris Berlin Madrid Dublin Rome Oslo'.split()
    targets=[n//12,n//2,n-1-n//12]
    routes=[rng.choice(places) for _ in ids]
    for i,city in zip(targets,rng.sample(places,3)):
        routes[i]=city
    records=['Order %d shipped %d crates to %s by rail.'%(k,rng.randrange(100,999),c)
             for k,c in zip(ids,routes)]
    question=('List the destination cities for orders %d, %d and %d in that order. '
              'Return only three city names, one per line. No numbering or commentary.'
              %tuple(ids[i] for i in targets))
    return 'Shipping manifest:\n'+'\n'.join(records)+'\n\n'+question,[routes[i] for i in targets]

def paired_trials(args,work,ref,report,save,comparison):
    """Alternate the order within each pair. The sole slot handles one request at a time."""
    traces=work/'responses'
    traces.mkdir()
    pairs=report['pairs']=[]
    misses=0
    sampling=comparison=='top_k'
    labels=('baseline','top1') if sampling else ('sse','json')
    report['comparison']=comparison
    say(comparison.upper()+'_PAIRS='+str(len(ref['sustained'])))
    if sampling:
        say('JSON_ONLY TEMPERATURE=0 BASELINE=top_k_omitted TOP1=top_k_1')
    for i,base in enumerate(ref['sustained'],1):
        pair={}
        for label in (labels if i%2 else labels[::-1]):
            trace=traces/('%03d.%s'%(i,label)+('.json' if sampling else ''))
            row=trial(*args,base['case'],capture=True,stream=label=='sse',trace=trace,
                      top_one=label=='top1')
            pair[label]=row
            check(row['prompt_sha256']==base['prompt_sha256'],'PAIRED_PROMPT_CHANGED')
            if row['prompt_tokens'] is not None:
                check(row['prompt_tokens']==base['prompt_tokens'],'PAIRED_INPUT_COUNT_CHANGED')
            if not row['exact_lines']:
                misses+=1
                if misses<=10:
                    say('PAIR='+str(i),label,'CASE='+str(row['case']),'WORDS='+str(row['words']),
                        'TOKENS='+str(row['output_tokens']),'END='+row['end'],
                        'LAST_OMITTED='+(row['expected'][-1] if row['missing_last'] else 'unconfirmed'),
                        'AFTER_DONE_BYTES='+str(row.get('bytes_after_done','n/a')))
        if sampling:
            check(pair['top1']['request_options']==dict(pair['baseline']['request_options'],top_k=1),
                  'SAMPLING_REQUEST_MISMATCH')
        pairs.append(pair)
        save()
        if i%5==0:
            say('PAIRS_DONE='+str(i),'MISSES='+str(misses))
    vm_sample(args[2].pid,'END',args[3],work)
    report['backend']=metal_status(work,args[1],args[0])
    save()
    check(report['backend']=='METAL_READY','METAL_EXECUTION_UNCONFIRMED')
    say('MATCHING_PROMPTS=YES','LONG_EXACT=%d/3'%sum(r['exact_lines'] for r in report['prompts']))
    for label in labels:
        rows=[pair[label] for pair in pairs]
        variants=[len({''.join(r['content_chunks']).strip() for r in rows if r['case']==c})
                  for c in (1,2,3)]
        say(label.upper(),'EXACT=%d/%d'%(sum(r['exact_lines'] for r in rows),len(rows)),
            'LAST_OMITTED='+str(sum(r['missing_last'] and r['end']=='stop' for r in rows)),
            'DISTINCT_OUTPUTS_PER_CASE='+str(variants),
            'USAGE_MISSING='+str(sum(r['prompt_tokens'] is None for r in rows)),
            'MEDIAN_TOTAL_MS='+str(statistics.median(r['total_ms'] for r in rows)),
            'MISS_PAIRS='+str([i for i,r in enumerate(rows,1) if not r['exact_lines']][:16]))
    say('BOTH_MISSED='+str(sum(all(not r['exact_lines'] for r in pair.values())
                               for pair in pairs)),comparison.upper()+'_COMPARISON_COMPLETE=YES')
    if sampling:
        say('TOP1_ONLY_CORRECT='+str(sum(p['top1']['exact_lines'] and not p['baseline']['exact_lines']
                                         for p in pairs)),
            'BASELINE_ONLY_CORRECT='+str(sum(p['baseline']['exact_lines'] and not p['top1']['exact_lines']
                                             for p in pairs)))
    check(all(r['exact_lines'] for r in report['prompts']),'MANIFEST_OUTPUT_MISMATCH')
    check(misses==0,'PAIRED_OUTPUT_MISMATCH')
    report['passed']=True
    save()

def extended_run(work,env,giz,model,kv=KV,replay=None,paired=False):
    report=dict(model=MODEL,revision=REVISION,sha256=FILES['model.safetensors'],
                version=VERSION,context=LONG_CONTEXT,slots=1,kv=kv,prefill_rows=ROWS,
                prompts=[],sustained=[],passed=False,diagnostic=replay is not None)
    def save():
        (work/'metrics.json').write_text(json.dumps(report,indent=2)+'\n')
    with server(work,env,giz,model,LONG_CONTEXT,kv) as (port,alias,p,start):
        args=(port,alias,p,start,work)
        warm=trial(*args,0,capture=replay is not None)
        report['warmup']=warm
        check(warm['correct'],'GIZ_WARMUP_ANSWER')
        check(metal_status(work,alias,port)=='METAL_READY','METAL_EXECUTION_UNCONFIRMED')
        report['reported_capacity']=check_context(work,alias,port,LONG_CONTEXT)
        if replay is not None:
            mode=re.search(r'\bkv\s*=\s*([^\s,;]+)',ready_line(work,alias,port),re.I)
            reported=mode[1].lower().rstrip('.') if mode else 'unknown'
            say('REQUESTED_KV='+str(kv),'REPORTED_KV='+reported)
            report['reported_kv']=reported
            save()
            check(reported in (('16','f16','fp16') if kv==16 else ('4','q4')),
                  'SERVER_KV_UNCONFIRMED')
            check(report['reported_capacity']==replay['reported_capacity'],'REPLAY_CONTEXT_CHANGED')
        say('GIZ_WARMUP_83=PASS METAL=METAL_READY')
        # Estimate the tokenizer's actual cost per row, then validate each
        # prompt against the usage that came back from the running engine.
        n,tokens=64,0
        for i,(target,minimum) in enumerate(((0,1),(3500,3072),(7100,6400)),1):
            if replay is not None:
                n=replay['prompts'][i-1]['orders']
            elif target:
                n=round((target-70)*n/max(1,tokens-70))
                check(65<=n<=1000,'PROMPT_CALIBRATION_FAILED')
            say('START_MANIFEST='+str(i),'ORDERS='+str(n))
            row=trial(*args,i,shipment_case(n),capture=replay is not None)
            tokens=row['prompt_tokens']
            row.update(orders=n,minimum_input=minimum)
            report['prompts'].append(row)
            save()
            say('ORDERS='+str(n),'PROMPT_TOKENS='+str(tokens),'EXACT='+str(row['exact_lines']),
                'FIRST_MS='+str(row['ttft_ms']),'TOTAL_MS='+str(row['total_ms']))
            check(type(tokens) is int and minimum<=tokens<=LONG_CONTEXT-128,'PROMPT_SIZE_UNVERIFIED')
            if replay is not None:
                check(tokens==replay['prompts'][i-1]['prompt_tokens'],'REPLAY_MANIFEST_TOKENS_CHANGED')
        if paired:
            paired_trials(args,work,replay,report,save,paired)
            return
        rows=report['sustained']
        count=len(replay['sustained']) if replay is not None else None
        say('REPLAY_REQUESTS='+str(count) if count else 'CONTINUOUS_TEST_SECONDS='+str(SUSTAIN_SECONDS))
        begin=CLOCK()
        next_update=30
        while (len(rows)<count if count else CLOCK()-begin<SUSTAIN_SECONDS):
            i=replay['sustained'][len(rows)]['case'] if count else len(rows)%3+1
            row=trial(*args,i,capture=replay is not None)
            rows.append(row)
            elapsed=CLOCK()-begin
            report['elapsed_s']=round(elapsed,2)
            save()
            if count:
                ref=replay['sustained'][len(rows)-1]
                check(row['prompt_tokens']==ref['prompt_tokens'],'REPLAY_PROMPT_TOKENS_CHANGED')
                if not row['exact_lines'] and sum(not x['exact_lines'] for x in rows)<=4:
                    say('MISS='+str(len(rows)),'CASE='+str(i),'WORDS='+str(row['words']),
                        'FIRST_DIFF='+str(row['first_difference']),'END='+row['end'],
                        'MISSING_LAST='+(row['expected'][-1] if row['missing_last'] else 'unconfirmed'))
            if elapsed>=next_update:
                say('ELAPSED_S='+str(round(elapsed)),'REQUESTS='+str(len(rows)),
                    'EXACT='+str(sum(r['exact_lines'] for r in rows)))
                next_update+=30
        vm_sample(p.pid,'END',start,work)
    report['backend']=metal_status(work,alias,port)
    save()
    valid=sum(r['exact_lines'] for r in rows)
    say('MANIFESTS_EXACT=%d/3'%sum(r['exact_lines'] for r in report['prompts']),
        'SUSTAINED_EXACT=%d/%d'%(valid,len(rows)),'DURATION_S='+str(report['elapsed_s']))
    for key in ('ttft_ms','total_ms','decode_tps'):
        values=[r[key] for r in rows]
        if any(v is None for v in values):
            say(key.upper()+'=UNAVAILABLE')
            continue
        say(key.upper()+('_EST' if key=='decode_tps' else ''),
            'MEDIAN='+str(statistics.median(values)),
            'FIRST3='+str(statistics.median(values[:3])),
            'LAST3='+str(statistics.median(values[-3:])))
    check(report['backend']=='METAL_READY','METAL_EXECUTION_UNCONFIRMED')
    if replay is not None:
        # A failed answer remains a failure. Finish both runs so their errors
        # can be compared. Hardware and transport errors always abort.
        report['passed']=valid==count and all(r['exact_lines'] for r in report['prompts'])
        save()
        return report
    check(all(r['exact_lines'] for r in report['prompts']),'MANIFEST_OUTPUT_MISMATCH')
    check(len(rows)>=6,'INSUFFICIENT_SUSTAINED_CASES')
    check(valid==len(rows),'SUSTAINED_OUTPUT_MISMATCH')
    report['passed']=True
    save()

def load_replay(prior,stage=None,from_pairs=False):
    check(prior.name.startswith('qwen35-9b-run.') and prior.is_dir() and not prior.is_symlink(),
          'CHECK_PREVIOUS_RUN')
    if stage is not None:
        check(stage in (4,16),'INVALID_KV_STAGE')
        prior=prior/('kv'+str(stage))
    path=prior/'metrics.json'
    check(prior.is_dir() and not prior.is_symlink()
          and path.is_file() and not path.is_symlink() and path.stat().st_size<2**20,
          'CHECK_PREVIOUS_RUN')
    ref=json.loads(path.read_text())
    settings=dict(model=MODEL,revision=REVISION,sha256=FILES['model.safetensors'],
                  version=VERSION,context=LONG_CONTEXT,slots=1,kv=stage or KV,prefill_rows=ROWS,
                  backend='METAL_READY',reported_capacity=LONG_CONTEXT)
    check(all(ref.get(k)==v for k,v in settings.items()),'PREVIOUS_RUN_SETTINGS_MISMATCH')
    if from_pairs:
        pairs=ref.get('pairs',[])
        check(6<=len(pairs)<=128 and all(set(p)=={'sse','json'} for p in pairs),
              'EXPECTED_STREAM_PAIR_RUN')
        ref['sustained']=[p['json'] for p in pairs]
    prompts,rows=ref['prompts'],ref['sustained']
    check(len(prompts)==3 and all(type(r['orders']) is int and 3<=r['orders']<=1000 for r in prompts)
          and 6<=len(rows)<=128 and all(type(r['case']) is int and r['case']==i%3+1
          for i,r in enumerate(rows)),'INVALID_REPLAY_SEQUENCE')
    check(all(type(r['prompt_tokens']) is int and 0<r['prompt_tokens']<=LONG_CONTEXT-128
              for r in prompts+rows),'PREVIOUS_USAGE_MISSING')
    return ref

def audit_responses(prior):
    """Reconstruct the synthetic answers from saved HTTP bodies before any inference."""
    ref=load_replay(prior,from_pairs=True)
    folder=prior/'responses'
    check(folder.is_dir() and not folder.is_symlink(),'CHECK_RESPONSE_DIRECTORY')
    for label in ('sse','json'):
        omissions=exact=0
        for i,pair in enumerate(ref['pairs'],1):
            row=pair[label]
            where='_%s_%d'%(label.upper(),i)
            path=folder/('%03d.%s'%(i,label))
            check(not path.is_symlink() and path.is_file() and path.stat().st_size<=1048576,
                  'MISSING_RESPONSE'+where)
            raw=path.read_bytes()
            check(hashlib.sha256(raw).hexdigest()==row['response_sha256'],'TRACE_DIGEST'+where)
            if label=='json':
                choice=json.loads(raw)['choices'][0]
                text=choice['message']['content']
                finish=choice['finish_reason']
            else:
                # Parse the full recording independently of the live line reader.
                data=[line[5:].strip() for line in raw.splitlines() if line.startswith(b'data:')]
                check(data and data[-1]==b'[DONE]' and raw.rstrip().endswith(b'[DONE]')
                      and data.count(b'[DONE]')==1,'STREAM_BOUNDARY'+where)
                choices=[c for item in data[:-1] for c in (json.loads(item).get('choices') or [])]
                text=''.join((c.get('delta') or {}).get('content') or '' for c in choices)
                finish=next((c['finish_reason'] for c in reversed(choices) if c.get('finish_reason')),None)
            prompt,expected=case((i-1)%3+1)
            check(row['expected']==expected and row['prompt_sha256']==hashlib.sha256(prompt.encode()).hexdigest(),
                  'REFERENCE_PROMPT_CHANGED'+where)
            ok=text.strip().splitlines()==expected and finish=='stop'
            check(text==''.join(row['content_chunks']) and finish==row['finish_reason']
                  and ok==row['exact_lines'],'CAPTURE_DISAGREES'+where)
            exact+=ok
            omissions+=text.split()==expected[:-1] and finish=='stop'
        say('RAW_'+label.upper()+'_VERIFIED='+str(len(ref['pairs'])),
            'EXACT='+str(exact),'LAST_OMITTED='+str(omissions))
    return ref

def audit_kv(prior):
    """Report server counts only when the full request sequence lines up."""
    refs=[]
    for kv in (4,16):
        ref=load_replay(prior,kv)
        refs.append(ref)
        stage=prior/('kv'+str(kv))
        rows=ref['sustained']
        log=stage/'giz.log'
        events=[]
        if log.is_file() and not log.is_symlink() and log.stat().st_size<16*2**20:
            events=re.findall(r'(?im)^[ \t]*request (\d+): prompt (\d+) tokens[^\n]*?, '
                              r'(\d+) tokens, (\w+),',server_log(stage))
        all_rows=[ref['warmup']]+ref['prompts']+rows
        aligned=len(events)==len(all_rows) and all(int(e[0])==n and int(e[1])==r['prompt_tokens']
                 for n,(e,r) in enumerate(zip(events,all_rows),1))
        say('SAVED_KV='+str(kv),'LOG_ALIGNED='+str(aligned))
        for i,r in enumerate(rows,1):
            prompt,expected=case(r['case'])
            check(r['prompt_sha256']==hashlib.sha256(prompt.encode()).hexdigest()
                  and r['expected']==expected,'REFERENCE_PROMPT_CHANGED')
            text=''.join(r['content_chunks']).strip()
            check((text.splitlines()==expected and r['finish_reason']=='stop')==r['exact_lines'],
                  'SAVED_SCORING_INCONSISTENT')
            if r['exact_lines']: continue
            good=[x['output_tokens'] for x in rows if x['prompt_sha256']==r['prompt_sha256']
                  and x['exact_lines'] and x['output_tokens'] is not None]
            e=events[i+3] if aligned else None
            say('MISS='+str(i),'LAST_OMITTED='+str(text.split()==expected[:-1]),
                'DONE='+str(r['stream_done']),'USAGE='+str(r['output_tokens']),
                'SERVER='+('/'.join(e[2:]) if e else 'unknown'),
                'EXACT_TOKENS='+str(sorted(set(good))))
    def hashes(ref):
        return [r['prompt_sha256'] for r in [ref['warmup']]+ref['prompts']+ref['sustained']]
    check(hashes(refs[0])==hashes(refs[1]),'PREVIOUS_RUN_PROMPTS_DIFFER')
    return refs[0]

def compare_kv(work,env,giz,model,ref):
    reports=[]
    for kv in (4,16):
        stage=work/('kv'+str(kv))
        stage.mkdir()
        say('REPLAY_KV='+str(kv),'CTX='+str(LONG_CONTEXT))
        idle()
        headroom(WEIGHT_BYTES)
        try:
            reports.append(extended_run(stage,env,giz,model,kv,ref))
        except Exception:
            failure_hint(stage)
            raise
    def fingerprints(report):
        return [r['prompt_sha256'] for r in [report['warmup']]+report['prompts']+report['sustained']]
    check(fingerprints(reports[0])==fingerprints(reports[1]),'REPLAY_INPUTS_CHANGED')
    say('SAME_PROMPTS_AND_ORDER=PASS')
    def exact(items):
        return '%d/%d'%(sum(x['exact_lines'] for x in items),len(items))
    for label,report in zip(('ORIGINAL','KV4','KV16'),[ref]+reports):
        rows=report['sustained']
        per_case=[exact([x for x in rows if x['case']==i]) for i in (1,2,3)]
        say(label,'LONG='+exact(report['prompts']),'ALL='+exact(rows),
            'CASES_1_2_3='+','.join(per_case),
            'MISSES='+str([i for i,x in enumerate(rows,1) if not x['exact_lines']][:12]))
    say('KV_REPLAY_COMPLETE=YES')
    check(all(r['passed'] for r in reports),'REPLAY_OUTPUT_MISMATCH')

def failure_hint(work):
    # Report only fixed diagnostic codes. Do not copy prompts or credentials.
    patterns = [('UNKNOWN_OPTION', r'(unknown|unexpected|invalid|unrecognized) (option|flag|argument)'),
                ('LIBRARY_LOAD',r'dyld:|library not loaded|symbol not found'),
                ('MODEL_FORMAT',r'unsupported (gguf|model|arch|quant)|gguf.*not supported'),
                ('MEMORY_ALLOCATION',r'out of memory|failed to allocate|allocation failed'),
                ('METAL_KERNEL',r'(metal|shader).*compil.*(fail|error)'),
                ('COMPONENT_MISSING',r'component.*(missing|not installed)|offline mode'),
                ('DOWNLOAD',r'(could not resolve|certificate problem|failed to connect|HTTP [45]\d\d)')]
    for name in ('llama','giz','devices','fetch','version'):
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

def assets(lab,work,cached_only=False):
    model=lab/('qwen35-9b-text-'+REVISION[:10])
    check(not cached_only or model.is_dir(),'CACHED_MODEL_MISSING')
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
        check(not cached_only,'CACHED_FILE_MISSING_'+name)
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

# Local workload evaluation. No provider task submission, routing or external inputs.
def business_cases():
    jobs=[]
    def add(lane,prompt,want):
        i=1+sum(j['lane']==lane for j in jobs)
        jobs.append(dict(id=lane+str(i),lane=lane,prompt=prompt,want=want))

    for text,queue_name,priority in [
        ("My card statement has two settled charges for the same monthly subscription. I can still work. Can you look into it?",'billing','normal'),
        ("We're live at a conference. Every checkout on our site is failing with 503. All locations are affected.",'technical','urgent'),
        ("Signing in works, but the left hinge on a desk we received is cracked. Please send a replacement.",'delivery','normal'),
        ("We changed our email domain. Nobody on our team can sign in to the dashboard. Our customers can still check out.",'access','urgent'),
        ("The outage last Monday was resolved. Can we get a corrected tax receipt for that week?",'billing','normal')]:
        add('support','Route this ticket. Choose queue billing (payments or invoices), technical (service errors), '
            'access (login or permissions), or delivery (physical orders). Use priority urgent only for a current '
            'team-wide lockout or a current checkout outage. Otherwise use normal. '
            'Return only a JSON object with string fields queue and priority.\n'+text,
            dict(queue=queue_name,priority=priority))

    for text,overall,renew in [
        ("The new dashboard is fast and I love the filters. Count us in for another year.",'positive',True),
        ("Your staff were kind, but the weekly outages cost us a client. We will not renew.",'mixed',False),
        ("My account has a renewal date of June 8. Where can I see the number of seats?",'neutral',None),
        ("I can't stand the new editor. Getting a report out takes twice as long now.",'negative',None),
        ("The product is excellent. We won't renew because our division is closing.",'positive',False)]:
        add('feedback','Classify the customer’s evaluation of the product and service, ignoring external business events. '
            'Use positive, negative, neutral (no evaluation), or mixed (both praise and criticism). '
            'Separately record whether they explicitly intend to renew as true, false or null if unstated. '
            'Return JSON only with fields sentiment (string) and renew (boolean or null).\n'+text,
            dict(sentiment=overall,renew=renew))

    for text,action,seats in [
        ("I have budget approval for 40 seats. Could we book a demo next Tuesday?",'sales',40),
        ("Big plans this year! Exploring for 300 users. Finance has not approved any spend yet.",'nurture',300),
        ("Please stop all marketing emails. Last year we asked about 500 seats and got budget approval.",'suppress',None),
        ("Our department has the funding. The initial order is for 39 seats, with an option to add 25 later.",'nurture',39),
        ("The CFO approved the budget. Can we set up a trial for the design team? I'll get back to you on headcount.",'nurture',None)]:
        add('sales','Update a CRM record from this message. Only count seats in the current request, excluding historical '
            'and optional seats. Use null if no current count. Set action to suppress for any opt-out, otherwise sales '
            'for at least 40 seats with approved funding, otherwise nurture. Return just a JSON object '
            'with action (string) and seats (integer or null).\n'+text,dict(action=action,seats=seats))

    for notes,want in [
        ("R12: Zoe will send the draft by 2026-03-10. R13: Jo already shipped the samples. "
         "Zoe: My draft deadline moved to 2026-03-12.",{'R12':['Zoe','2026-03-12']}),
        ("A7 needs the final price list. Theo volunteered. No date yet. A8 procurement check is due 2026-05-01. "
         "Sara took it, then handed it to Bo. A9 was cancelled.",{'A7':['Theo',None],'A8':['Bo','2026-05-01']}),
        ("P4 website launch is done. P6 follow-up was proposed but never approved. P7 DNS change was cancelled.",{}),
        ("K2: upload the labels by 2026-11-02. Still unassigned. K3: Lia will audit access by 2026-11-03. "
         "K4: Ian is waiting for samples, no deadline, still open.",{'K2':[None,'2026-11-02'],'K3':['Lia','2026-11-03'],'K4':['Ian',None]}),
        ("H1: Omar to deliver by 2026-08-26. H2: Ana to send the deck by 2026-08-21. "
         "Update: H1 delivered and closed. H2 remains with Ana but the deadline was removed.",{'H2':['Ana',None]})]:
        add('meeting','Turn the meeting notes into a register of committed actions that are still open. '
            'Apply later corrections. Exclude completed, cancelled and merely proposed work. '
            'Return only one JSON object. Each key is the exact action ID, each value is a two-element array '
            '[owner name, due date in YYYY-MM-DD]. Use JSON null for each missing value. Use {} if none.\n'+notes,want)

    for index,n in enumerate((16,28,44,80,150)):
        rng=random.Random(9207+index)
        ids=rng.sample(range(1000,9999),n)
        rows=[]
        due=[]
        for i,k in enumerate(ids):
            day=rng.randrange(9,18)
            payment=rng.choice(['paid','unpaid'])
            state=rng.choice(['ready','sent','held'])
            if index==1 and payment=='paid' and day<=12: state='held'
            if index!=1 and i in (0,n//2,n-1): day,payment,state=12,'paid','ready'
            key='D'+str(k)
            rows.append('%s | 2026-06-%02d | %s | %s'%(key,day,payment,state))
            if day<=12 and payment=='paid' and state=='ready': due.append(key)
        add('dispatch','Prepare the dispatch queue at close of business on 2026-06-12. Include only paid orders '
            'that are ready and due on or before that date. Exclude held, unpaid and already sent orders. '
            'Return just a JSON array of order ID strings, each once, in any order. Return [] if none.\n'
            'Order ID | Due | Payment | Status\n'+'\n'.join(rows),due)

    for note,keep in [
        ("Sam, the parcel for order XR-82 was delayed. Carrier now estimates 14 May. Do not promise delivery that day.",
         ['XR-82','14 May']),
        ("Nora, your refund request for $83.20 is under review. Approval has not been granted. We will update you on Friday.",
         ['$83.20','Friday']),
        ("Please tell Eli the meeting has moved from 09:00 to 11:30 CET on 22 April. Ask if the replacement time works.",
         ['09:00','11:30 CET','22 April']),
        ("Tell Ana that the pilot covers 18 seats. No annual contract has been signed. Ask whether to schedule onboarding.",
         ['18 seats']),
        ("Kai, we restored online checkout. Some receipts are still delayed. Our next update will be at 17:00 UTC.",
         ['17:00 UTC'])]:
        add('rewrite','Write a warm, professional customer email from these notes, in at most 60 words. '
            'Give the email body only. Preserve all facts and qualifications. Do not invent commitments. '
            'Keep these strings exactly as written: '+', '.join(keep)+'.\n'+note,keep)
    return jobs

def business_request(port,alias,job,trace):
    # Same non-streaming baseline as the Mac replay, with room for a real list or email.
    body=dict(model=alias,messages=[
        dict(role='system',content='Answer the user directly and follow their requested format and length.'),
        dict(role='user',content=job['prompt'])],temperature=0,max_tokens=512,stream=False,
        reasoning_effort='off',chat_template_kwargs={'enable_thinking':False})
    if job.get('gemma'):
        # llama.cpp uses the template flag and --reasoning off where available.
        body.pop('reasoning_effort')
        body['cache_prompt']=False
        if job.get('json_object'):
            body['response_format']={'type':'json_object'}
        if job.get('warmup'):
            body['messages']=body['messages'][1:]
            body['max_tokens']=128
    conn=http.client.HTTPConnection(HOST,port,timeout=210)
    start=CLOCK()
    try:
        conn.request('POST','/v1/chat/completions',json.dumps(body),{'Content-Type':'application/json'})
        r=conn.getresponse()
        raw=r.read(1048577)
        elapsed=round((CLOCK()-start)*1000,1)
        check(len(raw)<=1048576,'WORKLOAD_RESPONSE_TOO_LARGE')
        trace.write_bytes(raw)
        check(r.status==200,('GEMMA_JSON_HTTP_' if job.get('json_object') else 'WORKLOAD_HTTP_')+str(r.status))
    finally: conn.close()
    try:
        obj=json.loads(raw)
        choice=obj['choices'][0]
        msg=choice['message']
        text=msg.get('content') or ''
        check(isinstance(text,str) and len(obj['choices'])==1,'WORKLOAD_API_CONTRACT')
        usage=obj.get('usage') or {}
        return dict(text=text,finish=choice.get('finish_reason'),total_ms=elapsed,
                    reasoning=bool(msg.get('reasoning') or msg.get('reasoning_content') or '<think>' in text),
                    output_tokens=usage.get('completion_tokens'),prompt_tokens=usage.get('prompt_tokens'),
                    response_sha256=hashlib.sha256(raw).hexdigest())
    except (ValueError,TypeError,AttributeError,KeyError,IndexError):
        raise Stop('WORKLOAD_API_CONTRACT') from None

def score_job(job,row):
    lane,want=job['lane'],job['want']
    text=row['text'].strip()
    out=dict(issues=[],missing=[],extra=[],wrong=[],duplicates=[],value=None)
    issues=out['issues']
    if row['finish']!='stop': issues.append('finish')
    if row['reasoning']: issues.append('thinking')
    if lane=='rewrite':
        out['missing']=[k for k in want if k not in text]
        if out['missing']: issues.append('missing_text')
        if not 0<len(text.split())<=60: issues.append('length')
        numbers=lambda s:set(re.findall(r'\d+(?:[.:]\d+)*',s))
        if numbers(text)-numbers(job['prompt'].splitlines()[-1]): issues.append('new_numbers')
        out.update(needs_review=True,screen_ok=not issues)
        return out

    def unique(pairs):
        if len(dict(pairs))!=len(pairs): raise ValueError('duplicate key')
        return dict(pairs)
    def reject(s): raise ValueError(s)
    try:
        value=json.loads(text,object_pairs_hook=unique,parse_constant=reject)
        if type(value)!=type(want): raise ValueError('shape')
        if lane=='dispatch':
            if not all(isinstance(x,str) for x in value): raise ValueError('order type')
            out['duplicates']=sorted({k for k in value if value.count(k)>1})
            value=sorted(value)
        elif lane=='meeting':
            for pair in value.values():
                if not isinstance(pair,list) or len(pair)!=2 or not all(
                        x is None or isinstance(x,str) for x in pair): raise ValueError('action type')
        else:
            for k,v in value.items():
                if k=='renew': ok=v is None or type(v) is bool
                elif k=='seats': ok=v is None or type(v) is int
                else: ok=isinstance(v,str)
                if not ok: raise ValueError('field type')
    except (ValueError,TypeError,RecursionError):
        issues.append('format')
        out.update(ok=False,readable=False)
        return out
    out['missing']=sorted(set(want)-set(value))
    out['extra']=sorted(set(value)-set(want))
    if isinstance(want,dict):
        out['wrong']=sorted(k for k in set(want)&set(value) if value[k]!=want[k])
    for key in ('missing','extra','wrong','duplicates'):
        if out[key]: issues.append(key)
    out.update(value=value,ok=not issues,readable=True)
    return out

def business_summary(jobs,rows):
    summary={}
    for lane in dict.fromkeys(j['lane'] for j in jobs):
        group=[r for r in rows if r['lane']==lane]
        grades=[r['grade'] for r in group]
        times=sorted(r['total_ms'] for r in group)
        stats=dict(requests=len(group),median_ms=statistics.median(times),p95_ms=times[(95*len(times)-1)//100])
        summary[lane]=stats
        label='MEDIAN_MS=%g P95_MS=%g'%(stats['median_ms'],stats['p95_ms'])
        if lane=='rewrite':
            stats['screen_ok']=sum(g['screen_ok'] for g in grades)
            say('REWRITE','BASIC_CHECKS=%d/%d'%(stats['screen_ok'],len(group)),
                'HUMAN_REVIEW_NEEDED='+str(len(group)),label)
            continue
        by_id={}
        for r in group: by_id.setdefault(r['id'],[]).append(r['grade'])
        stats.update(correct=sum(g['ok'] for g in grades),
                     both_correct=sum(all(g['ok'] for g in gs) for gs in by_id.values()),
                     changed=sum(all(g['readable'] for g in gs) and gs[0]['value']!=gs[1]['value']
                                 for gs in by_id.values()),
                     unreadable=sum(not g['readable'] for g in grades),
                     bad_finish=sum('finish' in g['issues'] or 'thinking' in g['issues'] for g in grades))
        for field in ('missing','extra','wrong','duplicates'):
            stats[field]=sum(len(g[field]) for g in grades)
        say(lane.upper(),'CORRECT=%d/%d'%(stats['correct'],len(grades)),
            'BOTH_RUNS_CORRECT=%d/%d'%(stats['both_correct'],len(by_id)),
            'CHANGED='+str(stats['changed']),'FORMAT_ERRORS='+str(stats['unreadable']),
            'STOP_OR_THINK_ERRORS='+str(stats['bad_finish']),'MISSING='+str(stats['missing']),
            'EXTRA='+str(stats['extra']),'WRONG='+str(stats['wrong']),'DUPLICATED='+str(stats['duplicates']),label)
        if lane in ('dispatch','meeting'):
            expected={j['id']:j['want'] for j in jobs if j['lane']==lane}
            total=sum(len(expected[r['id']]) for r in group)
            right=sum(len(expected[r['id']])-len(r['grade']['missing'])-len(r['grade']['wrong'])
                      for r in group if r['grade']['readable'])
            stats.update(correct_records=right,expected_records=total)
            say(lane.upper()+'_CORRECT_RECORDS=%d/%d'%(right,total))
    return summary

# New messages with independent reference facts and final answers. A matched
# pair sees the same policy and source text. Only the requested output differs.
def rule_cases():
    definitions={
        'support':(
            'Route a ticket to access for login or permissions, billing for charges or invoices, '
            'delivery for physical shipments or technical for service failures. Priority is urgent if '
            'the whole team is currently locked out OR checkout is currently down for everyone. '
            'Either condition alone is sufficient. All other tickets are normal.',
            'queue (string), priority (string)',
            'queue (string), team_locked (boolean), checkout_down (boolean). Both flags refer to '
            'current, group-wide incidents only. Use false if not reported',
            [
             ('All our warehouse staff have lost portal access. Buyers can still pay. Please help.',
              ['access',True,False],['access','urgent']),
             ('Only my profile gets a sign-in error. My colleagues are working normally.',
              ['access',False,False],['access','normal']),
             ('Every buyer sees an error at the payment step right now, including guest checkout.',
              ['technical',False,True],['technical','urgent']),
             ('The login outage was resolved yesterday. Why were we billed twice this morning?',
              ['billing',False,False],['billing','normal']),
             ('Checkout stopped for all shoppers five minutes ago. Staff can log in and view orders.',
              ['technical',False,True],['technical','urgent']),
             ('Our entire team has been waiting on a missing box of labels. Nobody has received it.',
              ['delivery',False,False],['delivery','normal']),
             ('One buyer cannot finish checkout. Other purchases are completing normally.',
              ['technical',False,False],['technical','normal']),
             ('I reset the passwords yet none of us can get into the admin console. Our shop is open.',
              ['access',True,False],['access','urgent'])]),
        'feedback':(
            'Consider product and service feedback together. Any explicit praise and any criticism '
            'together mean mixed, regardless of severity. Praise alone is positive, criticism alone '
            'negative and neither neutral. Exclude outside events from the evaluation. Renew is true '
            'or false only for an explicit renewal decision. Use null if undecided or unstated.',
            'sentiment (string), renew (boolean or null)',
            'praise (boolean), criticism (boolean), renew (boolean or null)',
            [
             ('Our onboarding coach was excellent. The sync failures are unacceptable. We will not renew.',
              [True,True,False],['mixed',False]),
             ('We will renew in June. Where can I find the purchase order number?',
              [False,False,True],['neutral',True]),
             ('The alerts are useless and noisy. We have yet to decide about next year.',
              [False,True,None],['negative',None]),
             ('Great interface. We will not renew as our office is closing.',
              [True,False,False],['positive',False]),
             ('The first setup was frustrating. Now your help desk is wonderful. We will renew.',
              [True,True,True],['mixed',True]),
             ('We have not discussed renewal. Who handles our contract?',
              [False,False,None],['neutral',None]),
             ('The export feature saves us hours. Thank you!',
              [True,False,None],['positive',None]),
             ('The upload tool is unreliable. We will let the subscription lapse rather than renew.',
              [False,True,False],['negative',False])]),
        'sales':(
            'Count one seat per user in the current inquiry, including exploratory estimates. '
            'Exclude past purchases, optional expansions and unrelated headcounts. Use null for an '
            'unknown count. Funding is approved only if explicitly confirmed. A request to stop '
            'marketing always means suppress. Otherwise choose sales only with approved funding AND '
            'a known current count of at least 40. Choose nurture in every other case.',
            'action (string), seats (integer or null)',
            'opt_out (boolean), funded (boolean), seats (integer or null)',
            [
             ('Our purchase is approved and funded for 39 seats. We might add 12 next year.',
              [False,True,39],['nurture',39]),
             ('Our budget is approved. Please quote the pilot. We have not picked a team size.',
              [False,True,None],['nurture',None]),
             ('Exploring for 240 users. Still waiting for finance to authorize the funds.',
              [False,False,240],['nurture',240]),
             ('We need exactly 40 licenses today. The budget has been approved.',
              [False,True,40],['sales',40]),
             ('Funding is approved for the current 70 seats. Please remove us from all marketing.',
              [True,True,70],['suppress',70]),
             ('Our last order was 15 seats. This quote is for 46 users and finance approved the full budget.',
              [False,True,46],['sales',46]),
             ('No more promotional emails. The plan we cancelled in March covered 90 people.',
              [True,False,None],['suppress',None]),
             ('We are considering a rollout for 125 staff. Our funding has been approved.',
              [False,True,125],['sales',125])]),
        'meeting':(
            'Read the original assignment and its update. Only a field explicitly changed by the update '
            'should change. Preserve all others. Names are first names. Dates use YYYY-MM-DD. '
            'An unassigned owner or an absent deadline is JSON null.',
            'owner (final name or null), due (final date or null)',
            'initial_owner (name or null), initial_due (date or null), owner_update, due_update. '
            'For each update use the new value, null for explicit removal, or the string "keep" for no change',
            [
             ('Ivy owns the readiness report, due 2026-03-19. Update: the deadline was withdrawn.',
              ['Ivy','2026-03-19','keep',None],['Ivy',None]),
             ('Max has the payroll checklist due 2026-04-03. Update: reassign it to Jin.',
              ['Max','2026-04-03','Jin','keep'],['Jin','2026-04-03']),
             ('No one owns the packing guide, due 2026-05-01. Update: Tess took it. Move it to 2026-05-09.',
              [None,'2026-05-01','Tess','2026-05-09'],['Tess','2026-05-09']),
             ('Uma will revise the brief, no date yet. Update: due 2026-08-03.',
              ['Uma',None,'keep','2026-08-03'],['Uma','2026-08-03']),
             ('Sol is updating maps by 2026-07-14. Update: Sol stepped down. No replacement assigned.',
              ['Sol','2026-07-14',None,'keep'],[None,'2026-07-14']),
             ('Mia has the inventory report, due 2026-09-10. Update: add a section on returns.',
              ['Mia','2026-09-10','keep','keep'],['Mia','2026-09-10']),
             ('Ari owns the manual due 2026-10-10. Update: Lou took over. There is no longer a deadline.',
              ['Ari','2026-10-10','Lou',None],['Lou',None]),
             ('Vic will book the room by 2026-11-24. Update: the deadline moves to 2026-12-01.',
              ['Vic','2026-11-24','keep','2026-12-01'],['Vic','2026-12-01'])])}
    jobs=[]
    for lane,(policy,direct,fields,fixtures) in definitions.items():
        for i,(source,facts,target) in enumerate(fixtures,1):
            want=dict(zip(RULE_KEYS[lane][0],target))
            raw=dict(zip(RULE_KEYS[lane][1],facts))
            check(apply_rules(lane,raw)==want,'INCONSISTENT_REFERENCE_'+lane)
            prompts={}
            for mode,spec in [('direct',direct),('extract',fields)]:
                prompts[mode]=(policy+'\nReturn only a JSON object with exactly these fields: '
                               +spec+'.\nMessage:\n'+source)
            jobs.append(dict(id=lane+str(i),lane=lane,prompts=prompts,want=want,facts=raw))
    return jobs

RULE_KEYS={
    'support':(('queue','priority'),('queue','team_locked','checkout_down')),
    'feedback':(('sentiment','renew'),('praise','criticism','renew')),
    'sales':(('action','seats'),('opt_out','funded','seats')),
    'meeting':(('owner','due'),('initial_owner','initial_due','owner_update','due_update'))}

def apply_rules(lane,x):
    if lane=='support':
        return dict(queue=x['queue'],priority='urgent' if x['team_locked'] or x['checkout_down'] else 'normal')
    if lane=='feedback':
        label={(True,True):'mixed',(True,False):'positive',(False,True):'negative',(False,False):'neutral'}
        return dict(sentiment=label[(x['praise'],x['criticism'])],renew=x['renew'])
    if lane=='sales':
        count=x['seats']
        action='suppress' if x['opt_out'] else (
            'sales' if x['funded'] and count is not None and count>=40 else 'nurture')
        return dict(action=action,seats=count)
    check(lane=='meeting','UNKNOWN_RULE_LANE')
    return {k:x['initial_'+k] if x[k+'_update']=='keep' else x[k+'_update'] for k in ('owner','due')}

def rule_grade(job,mode,row):
    lane=job['lane']
    def unique(pairs):
        if len(dict(pairs))!=len(pairs): raise ValueError()
        return dict(pairs)
    def valid(k,v):
        if k in ('team_locked','checkout_down','praise','criticism','opt_out','funded'): return type(v) is bool
        if k=='renew': return v is None or type(v) is bool
        if k=='seats': return v is None or (type(v) is int and v>=0)
        if k in ('queue','priority','sentiment','action'): return isinstance(v,str)
        if v is None: return True
        if not isinstance(v,str) or not v.strip(): return False
        if k.endswith('_update') and v=='keep': return True
        if 'due' in k: return bool(re.fullmatch(r'\d{4}-\d{2}-\d{2}',v))
        return v!='keep'
    try:
        if row['finish']!='stop' or row['reasoning']: raise ValueError()
        data=json.loads(row['text'],object_pairs_hook=unique)
        if not isinstance(data,dict) or set(data)!=set(RULE_KEYS[lane][mode=='extract']): raise ValueError()
        if not all(valid(k,v) for k,v in data.items()): raise ValueError()
    except (ValueError,TypeError,RecursionError):
        return dict(ok=False,value=None,invalid=True,wrong=['output'],facts_wrong=None)
    value=data if mode=='direct' else apply_rules(lane,data)
    wrong=[k for k in job['want'] if job['want'][k]!=value[k]]
    facts=[k for k in job['facts'] if job['facts'][k]!=data[k]] if mode=='extract' else None
    return dict(ok=not wrong,value=value,invalid=False,wrong=wrong,facts_wrong=facts)

def rule_trials(args,work,jobs,report,save):
    # Alternate which mode is served first, and reverse it on the next pass.
    rows=report['results']
    for repeat in (1,2):
        order=list(enumerate(jobs))
        random.Random(3500+repeat).shuffle(order)
        for i,(index,job) in enumerate(order,1):
            modes=('direct','extract')
            if (index+repeat)%2==0: modes=modes[::-1]
            for mode in modes:
                name='%s-%d-%s.json'%(job['id'],repeat,mode)
                row=trial(*args,i,task={'prompt':job['prompts'][mode]},stream=False,
                          trace=work/'responses'/name)
                grade=rule_grade(job,mode,row)
                row.update(id=job['id'],lane=job['lane'],mode=mode,repeat=repeat,response_file=name,grade=grade)
                rows.append(row)
                save()
            if i%4==0: say('PASS_NO='+str(repeat),'PAIRS_DONE=%d/%d'%(i,len(order)))

def rule_summary(jobs,rows):
    results={}
    for lane in RULE_KEYS:
        print_lane=lane.upper()
        ids=[j['id'] for j in jobs if j['lane']==lane]
        by={(r['id'],r['repeat'],r['mode']):r for r in rows if r['lane']==lane}
        keys=[(k,i) for k in ids for i in (1,2)]
        stats=results[lane]={}
        for mode in ('direct','extract'):
            rr=[by[k,i,mode] for k,i in keys]
            grades=[r['grade'] for r in rr]
            total=len(rr)
            s=stats[mode]=dict(right=sum(g['ok'] for g in grades),
                both=sum(all(by[k,i,mode]['grade']['ok'] for i in (1,2)) for k in ids),
                invalid=sum(g['invalid'] for g in grades),
                median_ms=statistics.median(r['total_ms'] for r in rr),
                field_correct={f:sum(not g['invalid'] and f not in g['wrong'] for g in grades)
                               for f in RULE_KEYS[lane][0]},
                failed=[k+'#'+str(i) for k,i in keys if not by[k,i,mode]['grade']['ok']])
            detail=''
            if mode=='extract':
                s['facts_exact']=sum(g['facts_wrong']==[] for g in grades)
                detail='FACTS_EXACT=%d/%d'%(s['facts_exact'],total)
            say(print_lane,mode.upper(),'CORRECT=%d/%d'%(s['right'],total),
                'BOTH_RUNS_CORRECT=%d/%d'%(s['both'],len(ids)),'INVALID='+str(s['invalid']),
                'FIELDS='+str(s['field_correct']),'MEDIAN_MS='+str(s['median_ms']),detail)
        pairs=[(by[k,i,'direct']['grade']['ok'],by[k,i,'extract']['grade']['ok']) for k,i in keys]
        stats['direct_only']=pairs.count((True,False))
        stats['rules_only']=pairs.count((False,True))
        stats['both_failed']=pairs.count((False,False))
        say(print_lane,'DIRECT_ONLY='+str(stats['direct_only']),'RULES_ONLY='+str(stats['rules_only']),
            'BOTH_FAILED='+str(stats['both_failed']))
    return results

def rule_review(work,report):
    jobs=report['cases']
    rows=report['results']
    check(len(rows)==len(jobs)*4,'INCOMPLETE_RULE_TEST')
    report['summary']=rule_summary(jobs,rows)
    notes=[]
    shown=0
    for j in jobs:
        failed=[r for r in rows if r['id']==j['id'] and
                (not r['grade']['ok'] or r['grade']['facts_wrong'])]
        if not failed: continue
        notes.extend([j['id'],j['prompts']['direct'].splitlines()[-1],'Expected '+json.dumps(j['want']),
                      'Reference facts '+json.dumps(j['facts'])])
        for r in failed:
            g=r['grade']
            notes.extend([r['mode']+' pass '+str(r['repeat']),r['text'],'Grade '+json.dumps(g),''])
        if shown<10:
            say('CHECK='+j['id'],','.join(r['mode']+str(r['repeat'])+'='+
                '+'.join(r['grade']['wrong'] or ['facts_only']) for r in failed))
            shown+=1
    (work/'review.txt').write_text('\n'.join(notes)+'\n')
    report['complete']=True

def business_run(work,env,giz,model,rules=False):
    jobs=rule_cases() if rules else business_cases()
    check(len(jobs)==len({j['id'] for j in jobs})==(32 if rules else 30),'WORKLOAD_FIXTURES')
    traces=work/'responses'
    traces.mkdir()
    report=dict(suite='swarm-local-rules-v1' if rules else 'swarm-local-workloads-v1',model=MODEL,revision=REVISION,version=VERSION,
                context=LONG_CONTEXT,kv=KV,slots=1,temperature=0,max_tokens=512,
                cases=jobs,results=[],complete=False,production_certified=False)
    def save():
        tmp=work/'metrics.tmp'
        tmp.write_text(json.dumps(report,indent=2,ensure_ascii=False)+'\n')
        tmp.replace(work/'metrics.json')
    save()
    if rules: say('RULES_TEST=YES WORKLOADS=4 DISTINCT_CASES=32 PASSES=2 REQUESTS=128 SYNTHETIC=YES')
    else: say('WORKLOADS=6 DISTINCT_CASES=30 PASSES=2 REQUESTS=60 SYNTHETIC=YES')
    with server(work,env,giz,model,LONG_CONTEXT,KV) as (port,alias,p,start):
        args=(port,alias,p,start,work)
        warm=trial(*args,0,stream=False)
        check(warm['correct'],'GIZ_WARMUP_ANSWER')
        check(metal_status(work,alias,port)=='METAL_READY','METAL_EXECUTION_UNCONFIRMED')
        check(check_context(work,alias,port,LONG_CONTEXT)==LONG_CONTEXT,'WORKLOAD_CONTEXT_CHANGED')
        check(re.search(r'\bkv\s*=\s*(4|q4)\b',ready_line(work,alias,port),re.I),'SERVER_KV_UNCONFIRMED')
        say('GIZ_WARMUP_83=PASS METAL=METAL_READY')
        if rules:
            rule_trials(args,work,jobs,report,save)
        else:
            for repeat in (1,2):
                order=list(jobs)
                random.Random(1900+repeat).shuffle(order)
                for i,job in enumerate(order,1):
                    name='%d-%s.json'%(repeat,job['id'])
                    row=trial(*args,i,task=job,stream=False,trace=traces/name)
                    row.update(id=job['id'],lane=job['lane'],repeat=repeat,response_file=name)
                    row['grade']=score_job(job,row)
                    report['results'].append(row)
                    save()
                    if row['grade']['issues']:
                        say('CHECK='+job['id'],'PASS_NO='+str(repeat),'ISSUES='+','.join(row['grade']['issues']))
                    if i%5==0: say('PASS_NO='+str(repeat),'DONE=%d/%d'%(i,len(order)))
        vm_sample(p.pid,'END',start,work)
        check(metal_status(work,alias,port)=='METAL_READY','METAL_EXECUTION_UNCONFIRMED')
    samples=[json.loads(line) for line in (work/'memory.jsonl').read_text().splitlines()]
    swap=list(dict.fromkeys(r['swap_used'] for r in samples))
    report['swap_readings']=swap
    if rules:
        rule_review(work,report)
        save()
        say('REVIEW='+str(work/'review.txt'))
        say('SWAP_READINGS='+','.join(swap[:8]),'RULES_COMPARISON_COMPLETE=YES PRODUCTION_CERTIFIED=NO')
        return
    rows=report['results']
    report['summary']=business_summary(jobs,rows)
    notes=['Swarm local workload review','',
           'For each draft check the facts, uncertainty, commitments, requested action and tone.',
           'A basic check cannot establish whether a draft is safe to send.','']
    for job in jobs:
        found=sorted((r for r in rows if r['id']==job['id']),key=lambda r:r['repeat'])
        if job['lane']!='rewrite' and all(r['grade']['ok'] for r in found): continue
        if job['id'] in ('rewrite2','rewrite5'):
            say('EXAMPLE='+job['id'],'NOTES='+json.dumps(job['prompt'].splitlines()[-1]))
            say('DRAFT='+json.dumps(found[0]['text'][:500]))
        notes.extend([job['id'],job['prompt']])
        if job['lane']!='rewrite': notes.append('Expected '+json.dumps(job['want']))
        for r in found:
            notes.extend(['Run %d, flags %s'%(r['repeat'],r['grade']['issues']),r['text'],''])
    (work/'review.txt').write_text('\n'.join(notes)+'\n')
    report['complete']=True
    save()
    say('REVIEW='+str(work/'review.txt'))
    say('SWAP_READINGS='+','.join(swap[:8]),'WORKLOAD_SUITE_COMPLETE=YES PRODUCTION_CERTIFIED=NO')

# Local replay of the completed Qwen workload suite on the Mac's installed Gemma stack.
GEMMA_FILE='gemma-4-E4B_q4_0-it.gguf'
GEMMA_SHA='676c35070db6dbe52f93e9c864ee0fba4eddea94b9c875d9cb10daff453fbaee'
LLAMA_PATH=Path('/Applications/Swarm.app/Contents/MacOS/runtime/current/llama-server')

def gemma_model():
    directories=[HOME/'Library/Application Support'/name/'models' for name in ('EdgeSwarm','Swarm')]
    directories.append(HOME/'swarm-model-benchmarks/gemma4-e4b')
    seen=set()
    for folder in directories:
        if not folder.is_dir(): continue
        for model in [folder/GEMMA_FILE]+list(folder.glob('*/'+GEMMA_FILE)):
            if not model.is_file() or model.resolve() in seen: continue
            seen.add(model.resolve())
            pressure(); idle()
            if digest(model)==GEMMA_SHA: return model
    raise Stop('GEMMA_LOCAL_SHA_MISMATCH' if seen else 'GEMMA_LOCAL_GGUF_MISSING')

def read_qwen_workloads(prior):
    return read_saved_workloads(prior,False)

def read_saved_workloads(prior,gemma):
    tag='GEMMA' if gemma else 'QWEN'
    prefix='gemma4-e4b-run.' if gemma else 'qwen35-9b-run.'
    check(prior.name.startswith(prefix) and prior.is_dir() and not prior.is_symlink()
          and prior.stat().st_uid==os.geteuid(),'CHECK_'+tag+'_WORKLOAD_RUN')
    path=prior/'metrics.json'
    check(path.is_file() and not path.is_symlink() and path.stat().st_size<8*2**20,tag+'_METRICS_MISSING')
    raw=path.read_bytes()
    ref=json.loads(raw)
    expected=dict(suite='swarm-local-workloads-v1',model=MODEL,revision=REVISION,version=VERSION,
                  context=LONG_CONTEXT,kv=KV,slots=1,temperature=0,max_tokens=512)
    jobs=business_cases()
    if gemma:
        expected=dict(suite='swarm-local-workloads-v1',model=GEMMA_FILE,model_sha256=GEMMA_SHA,
                      engine='llama.cpp',metal='offloaded',context=LONG_CONTEXT,kv='f16',slots=1,
                      temperature=0,max_tokens=512,cache_prompt=False)
        check(not ref.get('json_object_mode') and re.fullmatch(r'qwen35-9b-run[.][A-Za-z0-9_-]+',
              str(ref.get('reference',''))),'CHECK_GEMMA_BASELINE')
    check(ref.get('complete') is True and all(ref.get(k)==v for k,v in expected.items()),
          tag+'_WORKLOAD_SETTINGS_CHANGED')
    check(ref.get('cases')==jobs and len(ref.get('results',[]))==60,tag+'_CASES_OR_COUNT_CHANGED')
    folder=prior/'responses'
    check(folder.is_dir() and not folder.is_symlink(),'MISSING_'+tag+'_RESPONSES')
    for repeat in (1,2):
        order=list(jobs)
        random.Random(1900+repeat).shuffle(order)
        for i,job in enumerate(order):
            row=ref['results'][(repeat-1)*len(jobs)+i]
            name='%d-%s.json'%(repeat,job['id'])
            check((row['repeat'],row['id'],row['lane'],row['response_file'])==
                  (repeat,job['id'],job['lane'],name),tag+'_CASE_ORDER_CHANGED')
            path=folder/name
            check(path.is_file() and not path.is_symlink() and path.stat().st_size<=1048576,
                  'MISSING_'+tag+'_TRACE_'+name)
            data=path.read_bytes()
            check(hashlib.sha256(data).hexdigest()==row['response_sha256'],tag+'_TRACE_DIGEST_'+name)
            obj=json.loads(data)
            choice=obj['choices'][0]
            m=choice['message']
            text=m.get('content') or ''
            reasoning=bool(m.get('reasoning') or m.get('reasoning_content') or '<think>' in text)
            check(len(obj['choices'])==1 and text==row['text'] and choice.get('finish_reason')==row['finish']
                  and reasoning==row['reasoning'] and type(row['total_ms']) in (float,int)
                  and 0<row['total_ms']<float('inf') and score_job(job,row)==row['grade'],
                  tag+'_TRACE_OR_SCORE_CHANGED_'+name)
    ref['metrics_sha256']=hashlib.sha256(raw).hexdigest()
    say(tag+'_SAVED_RESPONSES_VERIFIED=60/60 PROMPTS_ORDER_AND_GRADES=PASS')
    return ref

def gemma_metal_evidence(data):
    # A model buffer on an Apple GPU or an actual GPU layer count with
    # a Metal device marker. Neither a device listing nor a flag is enough.
    if re.search(r'fall(?:ing)? back to cpu|cpu[- ]only (mode|inference)|'
                 r'metal (?:is )?(?:unavailable|disabled|not supported)',data,re.I):
        raise Stop('LLAMA_CPU_FALLBACK')
    counts=re.findall(r'\boffloaded\s+(\d+)\s*/\s*(\d+)\s+layers?\s+to\s+(?:the\s+)?GPU\b',data,re.I)
    if counts and int(counts[-1][0])==0: raise Stop('LLAMA_ZERO_GPU_LAYERS')
    active=bool(re.search(r'\b(?:MTL\d+|Metal)(?:\b|[_0-9])|ggml_metal',data,re.I))
    buffers=re.findall(r'\b((?:MTL\d+|Metal\d*)(?:_\w+)?)\s+model buffer size\s*=\s*'
                       r'(\d+(?:\.\d+)?)\s+([KMG]i?B)\b',data,re.I)
    positive=[(dev,n,unit) for dev,n,unit in buffers if float(n)>0]
    offload=bool(counts and active and 0<int(counts[-1][0])<=int(counts[-1][1]))
    if not (positive or offload):
        say('LLAMA_DEVICE_MARKER='+str(active),'GPU_LAYER_REPORT='+str(bool(counts)),
            'METAL_MODEL_BUFFER=False')
        raise Stop('LLAMA_METAL_OFFLOAD_UNCONFIRMED')
    return dict(gpu_layers='/'.join(counts[-1]) if offload else None,
                model_buffer=' '.join(positive[-1]) if positive else None)

def gemma_ready(work,port):
    data=(work/'llama.log').read_text(errors='replace')
    data=re.sub(r'\x1b\[[0-9;?]*[a-zA-Z]','',data)
    evidence=gemma_metal_evidence(data)
    sizes=[int(x) for x in re.findall(r'\bn_ctx_(?:slot|per_seq)\s*=\s*(\d+)',data)]
    try:
        slots=local_json(port,'/slots')
    except (OSError,ValueError,http.client.HTTPException):
        slots=None
    if isinstance(slots,list):
        check(len(slots)==1,'LLAMA_SLOT_MISMATCH')
        if type(slots[0].get('n_ctx')) is int: sizes.append(slots[0]['n_ctx'])
    check(sizes and all(n==LONG_CONTEXT for n in sizes),'LLAMA_CONTEXT_UNCONFIRMED')
    return evidence

@contextlib.contextmanager
def gemma_server(work,model):
    env=dict(BASE,HOME=str(work),TMPDIR=str(work/'tmp'),LLAMA_OFFLINE='1')
    tool(work,env,'options',[LLAMA_PATH,'--help'],30)
    help_text=(work/'options.log').read_text(errors='replace')
    # Query the installed binary's own flags. Retry startup only, never
    # a warmup or any scored request. The two processes never overlap.
    flags=set(re.findall(r'(?<![\w-])--?[\w-]+',help_text))
    level=next((x for x in ('--verbosity','--log-verbosity','-lv') if x in flags),None)
    verbose=next((x for x in ('--verbose','--log-verbose') if x in flags),None)
    choices=[[level,'4'],[level,'5']] if level else [[verbose] if verbose else []]
    for i,extra in enumerate(choices):
        say('LLAMA_LOGGING='+' '.join(extra or ['default']))
        with contextlib.ExitStack() as stack:
            try:
                session=stack.enter_context(gemma_process(work,model,env,help_text,extra))
            except Stop as e:
                if str(e)!='LLAMA_METAL_OFFLOAD_UNCONFIRMED' or i+1==len(choices):
                    raise
                (work/'llama.log').rename(work/'llama-first-start.log')
                say('RETRY_STARTUP=MORE_LOG_DETAIL SCORED_REQUESTS=0')
                continue
            yield session
            return

@contextlib.contextmanager
def gemma_process(work,model,env,help_text,extra):
    port=free_port()
    alias='bench'+secrets.token_hex(5)
    cmd=[LLAMA_PATH,'--model',model,'--alias',alias,'--host',HOST,'--port',str(port),
         '--ctx-size',str(LONG_CONTEXT),'--parallel','1','--threads','8','--n-gpu-layers','999',
         '--cache-type-k','f16','--cache-type-v','f16','--ubatch-size',str(ROWS),'--jinja']
    if re.search(r'--reasoning(?:[ ,=]|$)',help_text,re.M): cmd+=['--reasoning','off']
    if '--cache-ram' in help_text: cmd+=['--cache-ram','0']
    if '--no-cache-idle-slots' in help_text: cmd+=['--no-cache-idle-slots']
    if '--no-webui' in help_text: cmd+=['--no-webui']
    cmd+=extra
    pressure(); idle()
    say('START=llama.cpp','PORT='+str(port),'CTX=8192 SLOTS=1 KV=f16 CACHE_PROMPT=false')
    start=CLOCK()
    vm_sample(-1,'BASE',start,work)
    with (work/'llama.log').open('wb') as log:
        p=sp.Popen(cmd,cwd=work,env=env,stdin=sp.DEVNULL,stdout=log,
                   stderr=sp.STDOUT,start_new_session=True)
        try:
            while CLOCK()-start<300:
                check(p.poll() is None,'LLAMA_STARTUP_RC_'+str(p.returncode))
                vm_sample(p.pid,'LOAD',start,work)
                try:
                    if listener(port,p.pid):
                        data=local_json(port,'/v1/models',1)
                        if any(row.get('id')==alias for row in data.get('data',[])): break
                except (OSError,ValueError,http.client.HTTPException): pass
                time.sleep(1)
            else: raise Stop('LLAMA_MODEL_LOAD_TIMEOUT')
            say('MODELS_READY_S=%.2f'%(CLOCK()-start))
            proof=gemma_ready(work,port)
            proof['log_flags']=extra
            say('LLAMA_METAL=CONFIRMED','GPU_LAYERS='+str(proof['gpu_layers']),
                'MODEL_BUFFER='+str(proof['model_buffer']))
            yield port,alias,p,start,proof
        finally:
            stop_group(p)
            say('LLAMA_TEST_PROCESS_GROUP_EXIT=PASS')

def matched_results(work,ref,report):
    jobs=report['cases']
    qrows,grows=ref['results'],report['results']
    check(len(qrows)==len(grows)==60 and all(
        (a['id'],a['lane'],a['repeat'])==(b['id'],b['lane'],b['repeat'])
        for a,b in zip(qrows,grows)),'WORKLOAD_PAIR_MISMATCH')
    report['summary']=business_summary(jobs,grows)
    matched=report['comparison']={}
    def wins(rows): return sum(r['grade']['ok'] for r in rows)
    def med(rows): return round(statistics.median(r['total_ms'] for r in rows),2)
    for lane in list(dict.fromkeys(j['lane'] for j in jobs))+['structured']:
        if lane=='rewrite': continue
        def in_group(r): return r['lane']!='rewrite' if lane=='structured' else r['lane']==lane
        a,b=[list(filter(in_group,rows)) for rows in (qrows,grows)]
        pairs=[(x['grade']['ok'],y['grade']['ok']) for x,y in zip(a,b)]
        entry=matched[lane]=dict(requests=len(a),qwen=wins(a),gemma=wins(b),
            qwen_only=pairs.count((True,False)),gemma_only=pairs.count((False,True)),
            both_failed=pairs.count((False,False)),qwen_ms=med(a),gemma_ms=med(b))
        say('COMPARE='+lane.upper(),'QWEN=%d/%d'%(wins(a),len(a)),'GEMMA=%d/%d'%(wins(b),len(b)),
            'QWEN_ONLY='+str(entry['qwen_only']),'GEMMA_ONLY='+str(entry['gemma_only']),
            'BOTH_MISSED='+str(entry['both_failed']),
            'MEDIAN_MS_QWEN_GEMMA='+str((med(a),med(b))))
    for engine,rows in [('QWEN',qrows),('GEMMA',grows)]:
        drafts=[r for r in rows if r['lane']=='rewrite']
        dispatch=[r['grade'] for r in rows if r['lane']=='dispatch']
        say(engine,'ALL_60_WALL_S=%.2f'%(sum(r['total_ms'] for r in rows)/1000),
            'DISPATCH_MISSING='+str(sum(len(g['missing']) for g in dispatch)),
            'EXTRA='+str(sum(len(g['extra']) for g in dispatch)),
            'DUPLICATED='+str(sum(len(g['duplicates']) for g in dispatch)),
            'UNREADABLE='+str(sum(not g['readable'] for g in dispatch)))
        say(engine,'DRAFT_BASIC_CHECKS=%d/10'%sum(r['grade']['screen_ok'] for r in drafts),
            'DRAFT_MEDIAN_MS='+str(med(drafts)),'HUMAN_REVIEW_NEEDED=YES')
    by_id={j['id']:j for j in jobs}
    notes=['Paired local evaluation. Inspect drafts for facts, qualifications, tone and invented commitments.']
    for a,b in zip(qrows,grows):
        job=by_id[a['id']]
        if job['lane']=='rewrite':
            notes.extend(['',a['id']+' pass '+str(a['repeat']),job['prompt']])
            if a['repeat']==1 and a['id'] in ('rewrite2','rewrite5'):
                say('GEMMA_DRAFT='+a['id'],json.dumps(b['text'][:500]))
        elif a['grade']['ok'] and b['grade']['ok']: continue
        else:
            notes.extend(['',a['id']+' pass '+str(a['repeat']),job['prompt'],
                          'Expected '+json.dumps(job['want'])])
        for engine,row in [('Qwen',a),('Gemma',b)]:
            notes.extend([engine+' '+json.dumps(row['grade']['issues']),row['text']])
    (work/'review.txt').write_text('\n'.join(notes)+'\n')
    say('PAIRED_REVIEW='+str(work/'review.txt'))

OBJECT_JOBS=('support','feedback','sales','meeting')

def json_mode_summary(old,ref,report):
    # Compare raw model replies only. A matching value inside Markdown still fails.
    rows=report['results']
    original=old['results']
    check(sum(r['json_object_requested'] for r in rows)==40,'JSON_MODE_COUNT')
    out=report['json_comparison']={}
    for title,source in [('QWEN',ref['results']),('GEMMA_DEFAULT',original),('GEMMA_JSON',rows)]:
        obj=[r for r in source if r['lane'] in OBJECT_JOBS]
        check(len(obj)==40,'OBJECT_COUNT_CHANGED')
        entry=out[title]=dict(correct=sum(r['grade']['ok'] for r in obj),
            format_errors=sum('format' in r['grade']['issues'] for r in obj),
            structured=sum(r['grade']['ok'] for r in source if r['lane']!='rewrite'),
            median_ms=round(statistics.median(r['total_ms'] for r in obj),2))
        say(title,'RAW_OBJECTS_CORRECT=%d/40'%entry['correct'],
            'FORMAT_ERRORS='+str(entry['format_errors']),'ALL_STRUCTURED=%d/50'%entry['structured'],
            'OBJECT_MEDIAN_MS='+str(entry['median_ms']))
    pairs=[(a,b) for a,b in zip(original,rows) if a['lane'] in OBJECT_JOBS]
    failures=[b for a,b in pairs if 'format' in a['grade']['issues']]
    out['recovered']=sum(r['grade']['ok'] for r in failures)
    out['previously_correct_now_wrong']=sum(a['grade']['ok'] and not b['grade']['ok'] for a,b in pairs)
    say('PRIOR_FORMAT_ERRORS_NOW_CORRECT=%d/%d'%(out['recovered'],len(failures)),
        'PREVIOUSLY_CORRECT_NOW_WRONG='+str(out['previously_correct_now_wrong']))
    for lane in ('dispatch','rewrite'):
        same=sum(a['text']==b['text'] and a['finish']==b['finish']
                 for a,b in zip(original,rows) if a['lane']==lane)
        say('UNCHANGED_REQUESTS='+lane.upper(),'IDENTICAL_REPLIES=%d/10'%same)
    say('GEMMA_JSON_COMPARISON_COMPLETE=YES')

def compare_gemma(lab,prior,json_mode=False):
    if json_mode:
        baseline_path=prior
        old=read_saved_workloads(baseline_path,True)
        prior=lab/old['reference']
    ref=read_qwen_workloads(prior)
    if json_mode:
        check(ref['metrics_sha256']==old['reference_sha256'],'GEMMA_QWEN_REFERENCE_MISMATCH')
    check(LLAMA_PATH.is_file() and os.access(LLAMA_PATH,os.X_OK),'SWARM_LLAMA_NOT_FOUND')
    say('PROVIDER='+idle())
    check(shutil.disk_usage(lab).free>2*GIB,'LOW_DISK_SPACE')
    model=gemma_model()
    exe_sha=digest(LLAMA_PATH)
    if json_mode:
        check(exe_sha==old['binary_sha256'],'LLAMA_BINARY_CHANGED_SINCE_BASELINE')
        say('JSON_OBJECT_REQUESTS=40 CONTROL_REQUESTS=20 RAW_SCORING=YES')
    say('MODEL='+GEMMA_FILE,'MODEL_SHA256=PASS','LLAMA_BINARY_SHA256='+exe_sha)
    headroom(model.stat().st_size)
    work=Path(tempfile.mkdtemp(dir=lab,prefix='gemma4-e4b-json.' if json_mode else 'gemma4-e4b-run.'))
    say('RUN='+str(work))
    (work/'tmp').mkdir()
    traces=work/'responses'
    traces.mkdir()
    jobs=business_cases()
    lookup={j['id']:j for j in jobs}
    report=dict(suite='swarm-local-workloads-v1',model=GEMMA_FILE,model_sha256=GEMMA_SHA,
                engine='llama.cpp',binary_sha256=exe_sha,context=LONG_CONTEXT,kv='f16',slots=1,
                temperature=0,max_tokens=512,cache_prompt=False,reference=prior.name,
                reference_sha256=ref['metrics_sha256'],cases=jobs,results=[],
                complete=False,production_certified=False)
    if json_mode:
        report.update(json_object_mode=True,gemma_baseline=baseline_path.name,
                      gemma_baseline_sha256=old['metrics_sha256'])
    def save():
        tmp=work/'metrics.tmp'
        tmp.write_text(json.dumps(report,indent=2,ensure_ascii=False)+'\n')
        tmp.replace(work/'metrics.json')
    save()
    try:
        with gemma_server(work,model) as (port,alias,p,start,proof):
            report['metal_evidence']=proof
            args=port,alias,p,start,work
            warm=trial(*args,0,task=dict(prompt=case(0)[0],gemma=True,warmup=True),
                       stream=False,trace=work/'warmup.json')
            check(warm['text'].strip()=='83' and warm['finish']=='stop' and not warm['reasoning'],
                  'GEMMA_WARMUP_CHECK')
            say('GEMMA_WARMUP_83=PASS METAL=OFFLOAD_CONFIRMED SERVER_CONTEXT=8192')
            report['warmup']=warm
            for i,base in enumerate(ref['results'],1):
                job=lookup[base['id']]
                name=base['response_file']
                obj=json_mode and job['lane'] in OBJECT_JOBS
                task=dict(prompt=job['prompt'],gemma=True,json_object=obj)
                row=trial(*args,i,task=task,stream=False,trace=traces/name)
                if json_mode: row['json_object_requested']=obj
                row.update(id=job['id'],lane=job['lane'],repeat=base['repeat'],response_file=name)
                row['grade']=score_job(job,row)
                report['results'].append(row)
                save()
                if row['grade']['issues']:
                    say('CHECK='+job['id'],'PASS_NO='+str(base['repeat']),'ISSUES='+','.join(row['grade']['issues']))
                if i%5==0: say('GEMMA_REQUESTS=%d/60'%i)
            vm_sample(p.pid,'END',start,work)
            gemma_ready(work,port)
    except Exception:
        failure_hint(work)
        raise
    samples=[json.loads(line) for line in (work/'memory.jsonl').read_text().splitlines()]
    swap=list(dict.fromkeys(x['swap_used'] for x in samples))
    report.update(swap_readings=swap,metal='offloaded',max_group_rss_mib=max(x['group_rss_mib'] for x in samples))
    say('SAMPLED_MAX_GROUP_RSS_MIB='+str(report['max_group_rss_mib']),'SWAP_READINGS='+','.join(swap[:8]))
    check(digest(prior/'metrics.json')==ref['metrics_sha256'],'QWEN_METRICS_CHANGED_DURING_RUN')
    check(digest(LLAMA_PATH)==exe_sha,'LLAMA_BINARY_CHANGED_DURING_RUN')
    matched_results(work,ref,report)
    if json_mode:
        check(digest(baseline_path/'metrics.json')==old['metrics_sha256'],'GEMMA_BASELINE_CHANGED')
        json_mode_summary(old,ref,report)
    report['complete']=True
    save()
    say('SAME_PROMPTS_AND_ORDER=PASS GEMMA_COMPARISON_COMPLETE=YES PRODUCTION_CERTIFIED=NO')

def bench(lab,extended=False,replay=None,paired=False,workloads=False):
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
        long_run=extended or replay is not None or workloads
        say('GIZ_VERSION='+VERSION,'CTX='+str(LONG_CONTEXT if long_run else 2048),
            'SLOTS=1 DRAFTS=0 KV='+('4,16' if replay is not None and not paired else str(KV)),
            'ROWS='+str(ROWS))
        model=assets(lab,work,cached_only=long_run)
        if workloads:
            headroom(WEIGHT_BYTES)
            business_run(work,env,giz,model,rules=workloads=='rules')
            return
        if paired:
            headroom(WEIGHT_BYTES)
            extended_run(work,env,giz,model,KV,replay,paired=paired)
            return
        if replay is not None:
            compare_kv(work,env,giz,model,replay)
            return
        headroom(WEIGHT_BYTES)
        if extended:
            extended_run(work,env,giz,model)
            say('QWEN35_9B_EXTENDED_TEST=PASS')
        else:
            run(work,env,giz,model)
            say('QWEN35_9B_TEXT_SMOKE=PASS')
    except Exception:
        failure_hint(work)
        raise

def main():
    say('=== SWARM MAC GEMMA 4 E4B / QWEN3.5 9B ===' if any(x.startswith('--compare-gemma') for x in sys.argv)
        else '=== SWARM MAC GIZINFER QWEN3.5 9B ===')
    check(platform.system()=='Darwin' and platform.machine()=='arm64'
          and os.geteuid()!=0,'USE_APPLE_SILICON_MAC')
    check(command('/usr/sbin/sysctl','-n','machdep.cpu.brand_string')=='Apple M4' and
          int(command('/usr/sbin/sysctl','-n','hw.memsize'))>=16*GIB,'CHECK_HARDWARE')
    os.umask(0o077)
    parser=argparse.ArgumentParser(description=__doc__)
    modes=parser.add_mutually_exclusive_group()
    modes.add_argument('--compare-gemma-json',type=Path,metavar='GEMMA_RUN',
                       help='Compare native JSON object output with the saved Gemma and Qwen runs')
    modes.add_argument('--compare-gemma',type=Path,metavar='QWEN_WORKLOAD_RUN',
                       help='Replay the saved 60 business tasks locally with the installed Gemma 4 E4B and llama.cpp')
    modes.add_argument('--compare-rules',action='store_true',help='Compare direct decisions with fact extraction and local business rules')
    modes.add_argument('--workloads',action='store_true',help='Run 30 local business cases twice on the cached model')
    modes.add_argument('--extended',action='store_true',help='Use cached assets and run 8K tests')
    modes.add_argument('--compare-kv',type=Path,metavar='PREVIOUS_RUN',
                       help='Replay the saved order and prompt sizes at KV4 and KV16')
    modes.add_argument('--compare-stream',type=Path,metavar='KV_RUN',
                       help='Audit saved KV comparisons and compare streaming with JSON at KV4')
    modes.add_argument('--compare-top-k',type=Path,metavar='STREAM_RUN',
                       help='Audit response bodies and compare JSON at temperature zero with and without top_k=1')
    parser.add_argument('lab',nargs='?',type=Path)
    opts=parser.parse_args()
    source=opts.compare_kv or opts.compare_stream or opts.compare_top_k or opts.compare_gemma or opts.compare_gemma_json
    if source is not None:
        check(opts.lab is None,'SPECIFY_ONLY_PREVIOUS_RUN')
        prior=source.expanduser().absolute()
        lab=prior.parent
    elif opts.lab is None:
        labs=[d for d in HOME.glob('swarm-gizbench-v1.*') if (d/'.giz/bin/giz').is_file()]
        check(len(labs)==1,'SPECIFY_V1_LAB')
        lab=labs[0]
    else:
        lab=opts.lab.expanduser().absolute()
    check(lab.parent==HOME and lab.name.startswith('swarm-gizbench-v1.') and not lab.is_symlink()
          and lab.is_dir() and lab.stat().st_uid==os.geteuid() and not lab.stat().st_mode & 0o022,
          'CHECK_V1_LAB')
    with (lab/'.qwen35-9b.lock').open('a') as lock:
        try: fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        except BlockingIOError: raise Stop('BENCH_ALREADY_RUNNING')
        if opts.compare_gemma_json is not None:
            compare_gemma(lab,prior,json_mode=True)
        elif opts.compare_gemma is not None:
            compare_gemma(lab,prior)
        elif opts.compare_rules:
            bench(lab,workloads='rules')
        elif opts.workloads:
            bench(lab,workloads=True)
        elif opts.compare_top_k is not None:
            bench(lab,replay=audit_responses(prior),paired='top_k')
        elif opts.compare_stream is not None:
            bench(lab,replay=audit_kv(prior),paired='stream')
        else:
            bench(lab,opts.extended,load_replay(prior) if opts.compare_kv is not None else None)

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
