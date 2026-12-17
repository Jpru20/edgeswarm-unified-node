#!/usr/bin/env python3
"""Isolated text-only Qwen3.5 9B Q4 trial on an M4 Mac mini using a v1 lab.

Usage: python3 -I swarm_mac_gizinfer_qwen35_9b.py [--extended] ~/swarm-gizbench-v1.XXXX
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-kv PATH_TO_EXTENDED_RUN
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-stream PATH_TO_KV_RUN
       python3 -I swarm_mac_gizinfer_qwen35_9b.py --compare-top-k PATH_TO_STREAM_RUN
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
        try: answers.put(measure(port,alias,idx,task,capture,stream,trace,top_one))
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

def bench(lab,extended=False,replay=None,paired=False):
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
        long_run=extended or replay is not None
        say('GIZ_VERSION='+VERSION,'CTX='+str(LONG_CONTEXT if long_run else 2048),
            'SLOTS=1 DRAFTS=0 KV='+('4,16' if replay is not None and not paired else str(KV)),
            'ROWS='+str(ROWS))
        model=assets(lab,work,cached_only=long_run)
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
    say('=== SWARM MAC GIZINFER QWEN3.5 9B ===')
    check(platform.system()=='Darwin' and platform.machine()=='arm64'
          and os.geteuid()!=0,'USE_APPLE_SILICON_MAC')
    check(command('/usr/sbin/sysctl','-n','machdep.cpu.brand_string')=='Apple M4' and
          int(command('/usr/sbin/sysctl','-n','hw.memsize'))>=16*GIB,'CHECK_HARDWARE')
    os.umask(0o077)
    parser=argparse.ArgumentParser(description=__doc__)
    modes=parser.add_mutually_exclusive_group()
    modes.add_argument('--extended',action='store_true',help='Use cached assets and run 8K tests')
    modes.add_argument('--compare-kv',type=Path,metavar='PREVIOUS_RUN',
                       help='Replay the saved order and prompt sizes at KV4 and KV16')
    modes.add_argument('--compare-stream',type=Path,metavar='KV_RUN',
                       help='Audit saved KV comparisons and compare streaming with JSON at KV4')
    modes.add_argument('--compare-top-k',type=Path,metavar='STREAM_RUN',
                       help='Audit response bodies and compare JSON at temperature zero with and without top_k=1')
    parser.add_argument('lab',nargs='?',type=Path)
    opts=parser.parse_args()
    source=opts.compare_kv or opts.compare_stream or opts.compare_top_k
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
        if opts.compare_top_k is not None:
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
