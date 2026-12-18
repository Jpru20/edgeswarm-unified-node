//! Exact native worker lifecycle. Source-locked until integrated release gates pass.
//! The existing inference and result-signing authority is supplied by node_service.
//! Never send a controlled job through a legacy progress, stream or result route.
use super::{controlled_attempt_transport_v1::{AttemptTransport,BoundAssignment,EventPayload,PreparedEvent,EventReply},
    production_task_http::LocalAuth,task_client::TaskEnvelope};
use serde_json::{json,Value};
use std::{fs::{self,OpenOptions,File},io::Write,path::Path,sync::{atomic::{AtomicBool,AtomicU64,Ordering},mpsc},thread,time::{Duration,Instant}};

// Only the provider holding the instance lock enters this scope. Windows
// persists the signed control snapshot before any worker can be admitted.
#[cfg(windows)]
static WINDOWS_CONTROL:AtomicBool=AtomicBool::new(false);
#[cfg(windows)]
pub(crate) struct WindowsControlScope(());
#[cfg(windows)]
impl WindowsControlScope {
    pub(crate) fn enter()->Result<Self,String>{
        WINDOWS_CONTROL.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire)
            .map_err(|_|"windows_control_already_owned")?;
        Ok(Self(()))
    }
}
#[cfg(windows)]
impl Drop for WindowsControlScope {
    fn drop(&mut self){WINDOWS_CONTROL.store(false,Ordering::Release);}
}

// Local operator opt-in selects the protocol; backend authorization remains mandatory.
pub fn enabled()->bool {
    #[cfg(all(target_os="linux",target_arch="x86_64"))]
    {
        use std::os::unix::fs::MetadataExt;
        static ENABLED:std::sync::OnceLock<bool>=std::sync::OnceLock::new();
        *ENABLED.get_or_init(||{
            let path=Path::new("/etc/edgeswarm-node-controlled-v1");
            let Ok(m)=fs::symlink_metadata(path) else{return false;};
            m.is_file() && m.uid()==0 && m.mode()&0o022==0
                && m.len()==8 && fs::read(path).is_ok_and(|b|b.as_slice()==b"enabled\\n")
        })
    }
    #[cfg(windows)]
    {WINDOWS_CONTROL.load(Ordering::Acquire)}
    #[cfg(not(any(windows,all(target_os="linux",target_arch="x86_64"))))]
    {false}
}
// Independent control trust anchor is a release input, not the model
// registry key, an environment override or a task-provided value.
pub(crate) fn approved_control_signer()->Option<&'static str>{Some("0x8ad4c25d7c102f34da5002f404eb1059d909d486")}

fn controlled_retrieval_profile_v190(a:&BoundAssignment)->bool{
    let t=a.task();
    let Some(c)=t.tool_contract.as_ref() else{return true;};
    let Some(p)=c.node_owned_retrieval_v1.as_ref() else{return false;};
    !cfg!(windows) && a.binding().model_id=="gizinfer:qwen4-35b-a3b-nv4"
        &&c.version.as_deref()==Some("node-tool-policy-v1")&&c.stage.as_deref()==Some("required")
        &&c.initial_search.is_none()&&c.initial_query.is_none()
        &&p.version=="node-owned-retrieval-v1"&&p.attempt_version==Some(a.binding().attempt_version)
        &&p.information_requirements.len()==1&&!p.information_requirements[0].trim().is_empty()
        &&c.required_capabilities.len()==2&&c.required_capabilities.iter().any(|x|x=="Web-Retrieval-Node-Owned-V1")
        &&c.required_capabilities.iter().any(|x|x=="Web-Retrieval-Tool-V1")
        &&c.allowed_tools.len()==2&&c.allowed_tools.iter().any(|x|x=="web.search")&&c.allowed_tools.iter().any(|x|x=="web.fetch")
        &&c.web_search.as_ref().and_then(|x|x.broker_path.as_deref())==Some("/swarm/search")
}

fn profile(a:&BoundAssignment)->Result<(),String>{
    let t=a.task();
    let c=t.execution_contract.as_ref().ok_or("controlled_execution_contract_missing")?;
    if t.attempt_id.is_some()||t.company_model.is_some()||t.vision_input.is_some()
        ||t.selected_context_v1.is_some()||!controlled_retrieval_profile_v190(a)||t.dynamic_funding_v176.is_some()
        ||a.binding().model_id=="lfm3:1.7b"
        ||!t.required_model.as_deref().is_some_and(|s|s.starts_with("Neural-Inference-"))
        ||!t.max_output_tokens.is_some_and(|n|n>0)
        ||c.version.as_deref()!=Some("adaptive-execution-v1")
        ||c.output_token_budget!=t.max_output_tokens||c.progress_reporting!=Some(true)
        ||(c.context_derived_output_v190==Some(true)&&(a.binding().model_id!="gizinfer:qwen4-35b-a3b-nv4"||t.max_output_tokens!=Some(32767)))
        ||!c.absolute_ceiling_ms.is_some_and(|n|n>0)
        ||t.prompt.trim().is_empty(){
        return Err("controlled_native_profile_not_certified".into());
    }
    Ok(())
}

// The marker contains no prompt, output, bearer or key. Its presence,
// even if an interrupted write is incomplete, permanently denies rerun of
// the same lease. Existing global node-instance ownership remains in force.
// The server owns superseding attempts; never delete markers to force a retry.
pub(crate) fn validate_dispatch_batch_v1(
    tasks:&[TaskEnvelope],hardware:&str,
    model:Option<&str>,capability:Option<&str>,
    snapshot:&super::node_control_v1::Snapshot,limit:u16,
)->Result<(),String>{
    use super::node_control_v1::{self,Mode};
    node_control_v1::validate_verified_snapshot(
        hardware,None,snapshot).map_err(str::to_string)?;
    if snapshot.mode!=Mode::Active{
        return Err("controlled_batch_not_active".into());
    }
    if tasks.is_empty()||tasks.len()>usize::from(limit){
        return Err("controlled_batch_capacity_invalid".into());
    }
    let mut ids=std::collections::HashSet::new();
    let mut leases=std::collections::HashSet::new();
    for task in tasks{
        let a=BoundAssignment::from_task(task.clone(),hardware)?;
        profile(&a)?;
        let b=a.binding();
        if Some(b.model_id.as_str())!=model
            ||task.required_model.as_deref()!=capability
            ||b.lease_epoch!=snapshot.lease_epoch{
            return Err("controlled_batch_identity_mismatch".into());
        }
        if !ids.insert(b.task_id.clone())||!leases.insert(b.lease_id.clone()){
            return Err("controlled_batch_duplicate_assignment".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_refill_batch_v1(
    tasks:&[TaskEnvelope],hardware:&str,
    model:Option<&str>,capability:Option<&str>,
    before:&super::node_control_v1::Snapshot,
    after:&super::node_control_v1::Snapshot,
    active_ids:&[String],free_slots:u16,
)->Result<(),String>{
    if before!=after{
        return Err("controlled_refill_authorization_changed".into());
    }
    validate_dispatch_batch_v1(
        tasks,hardware,model,capability,after,free_slots)?;
    if tasks.iter().any(|t|active_ids.contains(&t.task_id_text())){
        return Err("controlled_refill_duplicate_active_task".into());
    }
    Ok(())
}

fn reserve_execution(root:&Path,a:&BoundAssignment)->Result<String,String>{
    if !root.is_absolute(){return Err("controlled_journal_path_invalid".into());}
    let mut builder=fs::DirBuilder::new();builder.recursive(true);
    #[cfg(unix)] {use std::os::unix::fs::DirBuilderExt;builder.mode(0o700);}
    builder.create(root).map_err(|_|"controlled_journal_directory_failed")?;
    if !fs::symlink_metadata(root).map_err(|_|"controlled_journal_directory_failed")?.file_type().is_dir(){
        return Err("controlled_journal_not_directory".into());
    }
    let id=format!("ctl-{}",uuid::Uuid::new_v4().simple());
    let path=root.join(format!("{}.start",a.binding().lease_id));
    let mut options=OpenOptions::new();options.write(true).create_new(true);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
    let mut file=options.open(path).map_err(|e|if e.kind()==std::io::ErrorKind::AlreadyExists{
        "controlled_lease_already_started"
    }else{"controlled_journal_open_failed"})?;
    let record=serde_json::to_vec(&json!({"binding":a.binding(),"executionId":id}))
        .map_err(|_|"controlled_journal_encode_failed")?;
    file.write_all(&record).and_then(|_|file.sync_all()).map_err(|_|"controlled_journal_write_failed")?;
    #[cfg(unix)] File::open(root).and_then(|f|f.sync_all()).map_err(|_|"controlled_journal_sync_failed")?;
    Ok(id)
}

// Retry the original signed bytes only. Authentication may be refreshed
// once without changing the provider identity. A policy denial or mismatched
// acknowledgement is never converted to success or a legacy submission.
fn send_exact(transport:&AttemptTransport,event:&PreparedEvent,auth:&mut LocalAuth,
    refresh:&dyn Fn(&LocalAuth)->Result<LocalAuth,String>,stop:&AtomicBool,fence:&AtomicBool)
    ->Result<EventReply,String>{
    let mut refreshed=false;
    for _ in 0..3{
        if stop.load(Ordering::Acquire)||fence.load(Ordering::Acquire){
            return Err("controlled_execution_fenced".into());
        }
        match transport.send(event,&auth.access_token){
            Ok(reply) if reply.status==200=>return Ok(reply),
            Ok(reply) if reply.status==401&&!refreshed=>{
                let next=refresh(auth)?;
                if next.provider_email!=auth.provider_email||next.access_token.is_empty(){
                    return Err("controlled_auth_identity_changed".into());
                }
                *auth=next;refreshed=true;
            }
            Ok(reply) if matches!(reply.status,429|502|503|504)=>{},
            Ok(_)=>return Err("controlled_event_denied".into()),
            Err(_)=>{},
        }
    }
    Err("controlled_event_outcome_unknown".into())
}
enum Frame{Chunk(String),Finish(bool)}
fn elapsed(started:Instant)->u64{started.elapsed().as_millis().min(9_007_199_254_740_991) as u64}
fn stream(a:&BoundAssignment,transport:&AttemptTransport,auth:&mut LocalAuth,
    refresh:&dyn Fn(&LocalAuth)->Result<LocalAuth,String>,key:&str,id:&str,seq:u64,event:&str,payload:Value,
    stop:&AtomicBool,fence:&AtomicBool)->Result<(),String>{
    let p=a.prepare(id,seq,EventPayload::StreamFrame{event:event.into(),payload},key)?;
    p.admitted_stream_delivery(&send_exact(transport,&p,auth,refresh,stop,fence)?)
}
fn progress(a:&BoundAssignment,transport:&AttemptTransport,auth:&mut LocalAuth,
    refresh:&dyn Fn(&LocalAuth)->Result<LocalAuth,String>,key:&str,id:&str,seq:u64,chars:u64,started:Instant,
    stop:&AtomicBool,fence:&AtomicBool)->Result<(),String>{
    let p=a.prepare(id,seq,if seq==1{EventPayload::Started{elapsed_ms:elapsed(started)}}
        else{EventPayload::Progress{output_chars:chars,elapsed_ms:elapsed(started)}},key)?;
    p.admitted_progress(&send_exact(transport,&p,auth,refresh,stop,fence)?)
}

// A bounded streaming queue keeps backend/network latency off the runtime
// callback. Overload or an unconfirmed event fences the attempt instead of
// silently discarding an event and pretending it was admitted.
fn enqueue_chunks(tx:&mpsc::SyncSender<Frame>,text:&str,fence:&AtomicBool){
    let mut chunk=String::new();
    for c in text.chars(){
        if chunk.len()+c.len_utf8()>2048{
            if tx.try_send(Frame::Chunk(std::mem::take(&mut chunk))).is_err(){
                fence.store(true,Ordering::Release);return;
            }
        }
        chunk.push(c);
    }
    if !chunk.is_empty()&&tx.try_send(Frame::Chunk(chunk)).is_err(){
        fence.store(true,Ordering::Release);
    }
}

fn observe_cancel(a:&BoundAssignment,transport:&AttemptTransport,auth:&LocalAuth,key:&str,id:&str,
    fence:&AtomicBool,cancel:&std::sync::Mutex<Option<String>>)->Result<(),String>{
    use super::cancel_directive_v1::Action;
    match transport.poll_cancel(a.binding(),id,key,&auth.access_token)?{
        None|Some(Action::Continue)=>Ok(()),
        Some(Action::Cancel(request_id))=>{
            *cancel.lock().map_err(|_|"controlled_cancel_state_poisoned")?=Some(request_id);
            fence.store(true,Ordering::Release);
            Err("controlled_cancel_requested".into())
        }
        Some(Action::Fenced)=>{
            fence.store(true,Ordering::Release);Err("controlled_execution_fenced".into())
        }
    }
}
fn acknowledge_cancel(a:&BoundAssignment,transport:&AttemptTransport,auth:&mut LocalAuth,key:&str,id:&str,
    request_id:String,refresh:&dyn Fn(&LocalAuth)->Result<LocalAuth,String>)->Result<(),String>{
    // Exact lease/request acknowledgement is allowed after the local
    // request has been closed. It explicitly reports unsupported physical
    // abort, not GPU quiescence. It cannot authorize money movement.
    let p=a.prepare(id,1,EventPayload::CancelDirectiveAck{request_id},key)?;
    let allowed=AtomicBool::new(false);
    p.admitted_cancel_directive_ack(&send_exact(transport,&p,auth,refresh,&allowed,&allowed)?)
}
pub(crate) fn run<F,R>(task:TaskEnvelope,hardware:&str,key:&str,auth:LocalAuth,
    transport:&AttemptTransport,root:&Path,stop:&AtomicBool,interval:Duration,refresh:R,execute:F)->Result<(),String>
where F:FnOnce(&mut dyn FnMut(&str),&AtomicBool)->Result<Value,String>,
      R:Fn(&LocalAuth)->Result<LocalAuth,String>+Sync {

    run_with_context_v190(task,hardware,key,auth,transport,root,stop,
        interval,refresh,|_,_,_,callback,fence|execute(callback,fence))
}

pub(crate) fn run_with_context_v190<F,R>(task:TaskEnvelope,hardware:&str,key:&str,mut auth:LocalAuth,
    transport:&AttemptTransport,root:&Path,stop:&AtomicBool,interval:Duration,refresh:R,execute:F)->Result<(),String>
where F:FnOnce(&BoundAssignment,&str,&LocalAuth,&mut dyn FnMut(&str),&AtomicBool)->Result<Value,String>,
      R:Fn(&LocalAuth)->Result<LocalAuth,String>+Sync {
    let a=BoundAssignment::from_task(task,hardware)?;
    profile(&a)?;
    if stop.load(Ordering::Acquire)||auth.access_token.is_empty()||interval.is_zero(){
        return Err("controlled_execution_not_ready".into());
    }
    let id=reserve_execution(root,&a)?;
    let fence=AtomicBool::new(false);
    let cancel=std::sync::Mutex::new(None::<String>);
    let chars=AtomicU64::new(0);
    let started=Instant::now();
    // Inference MUST NOT begin until exact start is confirmed.
    progress(&a,transport,&mut auth,&refresh,key,&id,1,0,started,stop,&fence)?;
    if let Err(e)=observe_cancel(&a,transport,&auth,key,&id,&fence,&cancel){
        if let Some(request)=cancel.lock().map_err(|_|"controlled_cancel_state_poisoned")?.take(){
            acknowledge_cancel(&a,transport,&mut auth,key,&id,request,&refresh)?;
        }
        return Err(e);
    }
    let realtime=a.task().streaming_contract.as_ref().and_then(|c|c.effective_mode.as_deref())==Some("realtime");
    if realtime{
        stream(&a,transport,&mut auth,&refresh,key,&id,1,"generation.started",
            json!({"modelIdUsed":a.binding().model_id,"requiredModel":a.task().required_model}),stop,&fence)?;
    }
    let (tx,rx)=mpsc::sync_channel::<Frame>(32);
    let output=thread::scope(|scope|{
        // Local STOP must fence the runtime even when the event sender is
        // blocked in network I/O and no output is yet readable.
        let (watch_done,watch_wait)=mpsc::channel::<()>();
        let stop_fence=&fence;
        scope.spawn(move||loop{
            if stop.load(Ordering::Acquire){
                stop_fence.store(true,Ordering::Release);return;
            }
            match watch_wait.recv_timeout(Duration::from_millis(25)){
                Ok(())|Err(mpsc::RecvTimeoutError::Disconnected)=>return,
                Err(mpsc::RecvTimeoutError::Timeout)=>{}
            }
        });
        let mut event_auth=auth.clone();
        let event_fence=&fence;let event_chars=&chars;let a_ref=&a;let id_ref=&id;let refresh_ref=&refresh;let cancel_ref=&cancel;
        let worker=scope.spawn(move||->Result<(),String>{
            let mut progress_seq=1u64;let mut stream_seq=1u64;let mut last=Instant::now();
            let event_result=(||{
                loop{
                    if stop.load(Ordering::Acquire)||event_fence.load(Ordering::Acquire){
                        return Err("controlled_execution_fenced".into());
                    }
                    if last.elapsed()>=interval{
                        observe_cancel(a_ref,transport,&event_auth,key,id_ref,event_fence,cancel_ref)?;
                        progress_seq+=1;
                        progress(a_ref,transport,&mut event_auth,refresh_ref,key,id_ref,progress_seq,
                            event_chars.load(Ordering::Acquire),started,stop,event_fence)?;
                        last=Instant::now();
                    }
                    let wait=interval.saturating_sub(last.elapsed()).min(Duration::from_millis(100));
                    match rx.recv_timeout(wait){
                        Ok(Frame::Chunk(text))=>{
                            if realtime{
                                stream_seq+=1;
                                stream(a_ref,transport,&mut event_auth,refresh_ref,key,id_ref,stream_seq,
                                    "chunk",json!({"text":text}),stop,event_fence)?;
                            }
                        }
                        Ok(Frame::Finish(success))=>{
                            observe_cancel(a_ref,transport,&event_auth,key,id_ref,event_fence,cancel_ref)?;
                            progress_seq+=1;
                            progress(a_ref,transport,&mut event_auth,refresh_ref,key,id_ref,progress_seq,
                                event_chars.load(Ordering::Acquire),started,stop,event_fence)?;
                            if realtime{
                                stream_seq+=1;
                                let (event,payload)=if success{("generation.completed",json!({"outputComplete":true}))}
                                    else{("generation.error",json!({"code":"controlled_generation_failed"}))};
                                stream(a_ref,transport,&mut event_auth,refresh_ref,key,id_ref,stream_seq,event,payload,stop,event_fence)?;
                            }
                            return Ok(());
                        }
                        Err(mpsc::RecvTimeoutError::Timeout)=>{},
                        Err(mpsc::RecvTimeoutError::Disconnected)=>return Err("controlled_worker_abandoned".into())
                    }
                }
            })();
            if event_result.is_err(){event_fence.store(true,Ordering::Release);}
            event_result
        });
        let mut pending=String::new();let mut flushed=Instant::now();
        let result=if stop.load(Ordering::Acquire)||fence.load(Ordering::Acquire){Err("controlled_execution_fenced".into())}
        else{
            execute(&a,&id,&auth,&mut |delta:&str|{
                if stop.load(Ordering::Acquire){fence.store(true,Ordering::Release);}
                if fence.load(Ordering::Acquire){return;}
                let count=delta.chars().count() as u64;
                let old=chars.fetch_add(count,Ordering::AcqRel);
                if old.saturating_add(count)>10_000_000{fence.store(true,Ordering::Release);return;}
                if realtime{
                    pending.push_str(delta);
                    if pending.len()>=384||flushed.elapsed()>=Duration::from_millis(250){
                        enqueue_chunks(&tx,&pending,&fence);pending.clear();flushed=Instant::now();
                    }
                }
            },&fence)
        };
        if !pending.is_empty()&&!fence.load(Ordering::Acquire){enqueue_chunks(&tx,&pending,&fence);}
        let success=result.as_ref().is_ok_and(|v|v.pointer("/payload/status").and_then(Value::as_str)==Some("success")
            &&v.pointer("/payload/finish_reason").and_then(Value::as_str)==Some("stop"));
        if !fence.load(Ordering::Acquire){let _=tx.send(Frame::Finish(success));}
        drop(tx);
        let event_result=worker.join().map_err(|_|"controlled_event_worker_panicked")?;
        let _=watch_done.send(());
        event_result?;
        if fence.load(Ordering::Acquire)||stop.load(Ordering::Acquire){return Err("controlled_execution_fenced".into());}
        result
    });
    if let Some(request)=cancel.lock().map_err(|_|"controlled_cancel_state_poisoned")?.take(){
        // The request and event worker have returned; this still does not
        // certify GPU physical stop. No result or encrypted outbox is made.
        acknowledge_cancel(&a,transport,&mut auth,key,&id,request,&refresh)?;
        return Err("controlled_cancel_requested".into());
    }
    let output=output?;
    if output.pointer("/payload/status").and_then(Value::as_str)!=Some("success"){
        return Err("controlled_runtime_failure_requires_recovery".into());
    }
    // Preserve all existing signature and telemetry fields. No second
    // inference, no transformed payload on retry, no completion assertion.
    let original=zeroize::Zeroizing::new(serde_json::to_vec(&output).map_err(|_|"controlled_result_encode_failed")?);
    let prepared=a.prepare_result(&id,1,&original,key)?;
    if stop.load(Ordering::Acquire)||fence.load(Ordering::Acquire){return Err("controlled_execution_fenced".into());}
    // Fsync authenticated ciphertext before attempting the first send. A
    // lost result response or process restart replays only these same bytes.
    let pending=super::controlled_result_outbox_v1::stage(root,hardware,key,&auth,&prepared)?;
    prepared.received_for_verification(&send_exact(transport,&prepared,&mut auth,&refresh,stop,&fence)?)?;
    super::controlled_result_outbox_v1::acknowledged(&pending)?;
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    use super::super::{node_control_wire_v1::AttemptEvent,production_inference::ProductionLlamaClient,
        task_client::build_submit_result};
    use base64::{Engine as _,engine::general_purpose::STANDARD};
    use std::{io::{BufRead,BufReader,Read,Write},net::{TcpListener,TcpStream},
        path::PathBuf,sync::{Arc,Mutex},thread::JoinHandle};
    const KEY:&str="0000000000000000000000000000000000000000000000000000000000000001";
    const WALLET:&str="0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    const SERVER_KEY:&str="0000000000000000000000000000000000000000000000000000000000000002";
    const SERVER_WALLET:&str="0x2b5ad5c4795c026514f8317c7a215e218dccd6cf";
    const EMAIL:&str="fixture@example.invalid";
    const LEASE:&str="01234567-89ab-4cde-8fab-0123456789ab";
    fn hw()->String{"a".repeat(64)}
    fn task(realtime:bool,lease:&str)->TaskEnvelope{
        serde_json::from_value(json!({"taskId":"101","prompt":"Explain why backups preserve recoverability.",
            "requiredModel":"Neural-Inference-3B","selectedModel":"qwen2.5:3b","maxOutputTokens":128,
            "executionContract":{"version":"adaptive-execution-v1","outputTokenBudget":128,"absoluteCeilingMs":5000,"progressReporting":true},
            "streamingContract":{"effectiveMode":if realtime{"realtime"}else{"none"}},
            "nodeControlV1":{"version":"node-control-attempt-v1","taskId":"101","hardwareId":hw(),"modelId":"qwen2.5:3b",
                "attemptVersion":1,"leaseEpoch":0,"leaseId":lease}})).unwrap()
    }
    fn auth()->LocalAuth{LocalAuth{provider_email:EMAIL.into(),access_token:"fixture".into()}}
    fn root()->PathBuf{std::env::temp_dir().join(format!("swarm-bound-worker-{}",uuid::Uuid::new_v4()))}
    fn read_http(socket:&mut TcpStream)->(String,Vec<u8>){
        // Windows accepted sockets may inherit the listener's nonblocking
        // mode. The fixture uses blocking BufRead with an explicit timeout.
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut r=BufReader::new(socket);let mut line=String::new();r.read_line(&mut line).unwrap();
        let path=line.split_whitespace().nth(1).unwrap().to_string();let mut size=0usize;
        loop{line.clear();assert_ne!(r.read_line(&mut line).unwrap(),0);
            if line.trim().is_empty(){break;}
            if let Some((k,v))=line.split_once(':'){if k.eq_ignore_ascii_case("content-length"){size=v.trim().parse().unwrap();}}
        }
        let mut body=vec![0;size];r.read_exact(&mut body).unwrap();(path,body)
    }
    fn reply(socket:&mut TcpStream,status:u16,media:&str,body:&[u8]){
        write!(socket,"HTTP/1.1 {status} Fixture\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).unwrap();
        socket.write_all(body).unwrap();
    }
    struct Server{port:u16,done:Arc<AtomicBool>,join:JoinHandle<()>,seen:Arc<Mutex<Vec<(String,Vec<u8>)>>>}
    impl Server{
        fn finish(self)->Vec<(String,Vec<u8>)>{self.done.store(true,Ordering::Release);self.join.join().unwrap();self.seen.lock().unwrap().clone()}
    }
    fn backend(mode:&'static str)->Server{backend_with_ready(mode,None)}
    fn backend_with_ready(mode:&'static str,runtime_ready:Option<Arc<AtomicBool>>)->Server{
        let l=TcpListener::bind(("127.0.0.1",0)).unwrap();l.set_nonblocking(true).unwrap();let port=l.local_addr().unwrap().port();
        let done=Arc::new(AtomicBool::new(false));let done2=done.clone();
        let seen=Arc::new(Mutex::new(Vec::new()));let seen2=seen.clone();
        let join=thread::spawn(move||{
            let deadline=Instant::now()+Duration::from_secs(20);let mut lost_start=None::<Vec<u8>>;let mut lost_result=None::<Vec<u8>>;
            let mut polls=0u32;
            while !done2.load(Ordering::Acquire)&&Instant::now()<deadline{
                let (mut socket,_)=match l.accept(){Ok(x)=>x,Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(2));continue;},Err(e)=>panic!("{e}")};
                let (path,raw)=read_http(&mut socket);
                let wire:Value=serde_json::from_slice(&raw).unwrap();
                if path=="/v1/node/control/cancel-poll"{
                    use super::super::cancel_directive_v1::{CancelPoll,CancelDirective,SignedCancelDirective,now_ms};
                    use super::super::result_signing::{recover_eip191_signer_v1,sign_eip191_message_v1};
                    let p:CancelPoll=serde_json::from_value(wire["poll"].clone()).unwrap();
                    assert_eq!(recover_eip191_signer_v1(&p.message().unwrap(),wire["signature"].as_str().unwrap()).unwrap(),WALLET);
                    polls+=1;
                    let now=now_ms().unwrap();
                    let cancel=mode=="signed-cancel"&&polls>=2&&runtime_ready.as_ref().is_some_and(|r|r.load(Ordering::Acquire));
                    let d=CancelDirective{version:"node-control-cancel-directive-v1".into(),binding:p.binding,
                        execution_id:p.execution_id,request_nonce:p.nonce,issued_at_ms:now,expires_at_ms:now+10_000,
                        action:if cancel{"cancel"}else{"continue"}.into(),request_id:if cancel{Some("c".repeat(32))}else{None}};
                    let sig=sign_eip191_message_v1(&d.message().unwrap(),SERVER_KEY).unwrap();
                    reply(&mut socket,200,"application/json",&serde_json::to_vec(&SignedCancelDirective{directive:d,signature:sig}).unwrap());
                    continue;
                }
                let event:AttemptEvent=serde_json::from_value(wire["event"].clone()).unwrap();
                let payload=STANDARD.decode(wire["payloadBase64"].as_str().unwrap()).unwrap();
                event.verify(&payload,wire["signature"].as_str().unwrap(),WALLET).unwrap();
                seen2.lock().unwrap().push((event.event.clone(),raw.clone()));
                let mut response=json!({"ok":true,"duplicate":false,"nodeControlV1":event.binding,
                    "event":event.event,"executionId":event.execution_id,"sequence":event.sequence,"requestPayloadSha256":event.payload_sha256});
                if event.event=="generation.started"{
                    if mode=="bad-start"{response["executionId"]=json!("wrong");}
                    if mode=="lost"{
                        if let Some(prior)=&lost_start{assert_eq!(prior,&raw);response["duplicate"]=json!(true);}
                        else{lost_start=Some(raw);continue;}
                    }
                }
                if event.event=="generation.progress"&&mode=="deny-progress"{
                    reply(&mut socket,409,"application/json",br#"{"ok":false,"reason":"node_control_attempt_fenced"}"#);continue;
                }
                if event.event=="stream.frame"{
                    assert_eq!(path,"/v1/node/control/stream-frame");
                    let frame:Value=serde_json::from_slice(&payload).unwrap();
                    let published=matches!(frame["event"].as_str(),Some("generation.started"|"chunk"));
                    response["status"]=json!("frame_admitted_for_delivery");
                    response["published"]=json!(published);
                    response["publicationEligible"]=json!(published);
                }
                if event.event=="result.submit"{
                    assert_eq!(path,"/v1/node/control/result");
                    let p:Value=serde_json::from_slice(&payload).unwrap();
                    assert_eq!(p["payload"]["status"],"success");assert_eq!(p["payload"]["requiredModel"],"Neural-Inference-3B");
                    assert_eq!(p["payload"]["finish_reason"],"stop");
                    if mode=="drop-results"{continue;}
                    if mode=="deny-result"{
                        reply(&mut socket,409,"application/json",br#"{"ok":false,"reason":"node_control_attempt_fenced"}"#);continue;
                    }
                    if mode=="lost"{
                        if let Some(prior)=&lost_result{assert_eq!(prior,&raw);response["duplicate"]=json!(true);}
                        else{lost_result=Some(raw);continue;}
                    }
                    response["status"]=json!("received_for_verification");response["answerReady"]=json!(false);
                }
                reply(&mut socket,200,"application/json",&serde_json::to_vec(&response).unwrap());
            }
        });
        Server{port,done,join,seen}
    }
    fn context_fixture(socket:&mut TcpStream,path:&str,raw:&[u8],
        capacity:u32,counted:&mut Option<Value>)->bool{
        let value=match path{
            "/v1/chat/completions/input_tokens"=>{
                let body:Value=serde_json::from_slice(raw).unwrap();
                assert_eq!(body["max_tokens"],128);
                *counted=Some(body);
                json!({"object":"response.input_tokens","input_tokens":12})
            }
            "/props"=>json!({"total_slots":2}),
            "/slots"=>json!([
                {"id":0,"n_ctx":2048},
                {"id":1,"n_ctx":capacity}
            ]),
            _=>return false,
        };
        reply(socket,200,"application/json",&serde_json::to_vec(&value).unwrap());
        true
    }

    fn runtime()->(u16,JoinHandle<()>){runtime_with_context(2048)}

    fn runtime_with_context(capacity:u32)->(u16,JoinHandle<()>){
        let l=TcpListener::bind(("127.0.0.1",0)).unwrap();let port=l.local_addr().unwrap().port();
        let mut counted=None;
        let t=thread::spawn(move||loop{
            let (mut socket,_)=l.accept().unwrap();let (path,raw)=read_http(&mut socket);
            if context_fixture(&mut socket,&path,&raw,capacity,&mut counted){
                if path=="/slots"&&capacity<140{break;}
                continue;
            }
            assert_eq!(path,"/v1/chat/completions");let v:Value=serde_json::from_slice(&raw).unwrap();
            assert_eq!(counted.as_ref(),Some(&v));
            assert_eq!(v["max_tokens"],128);assert_eq!(v["stream"],true);
            assert_eq!(v["messages"][0]["content"],"Explain why backups preserve recoverability.");
            let data=concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Backups preserve a known-good copy.\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":9}}\n\n",
                "data: [DONE]\n\n");
            reply(&mut socket,200,"text/event-stream",data.as_bytes());break;
        });
        (port,t)
    }
    fn signed(t:&TaskEnvelope,output:&str)->Value{
        let mut v=serde_json::to_value(build_submit_result(t,output,EMAIL,WALLET,&hw(),KEY,10,"qwen2.5:3b","llama.cpp","cpu").unwrap()).unwrap();
        v["payload"]["finish_reason"]=json!("stop");v
    }
    #[test]fn continuous_refill_requires_unchanged_active_control(){
        use crate::core::node_control_v1::{Snapshot,Mode,Operation};
        let active=Snapshot{
            hardware_id:hw(),revision:1,lease_epoch:0,
            mode:Mode::Active,operation:Operation::None,
            command_id:Some("c".repeat(32)),
        };
        let t=task(false,LEASE);
        let check=|after:&Snapshot,ids:&[String],slots:u16|
            validate_refill_batch_v1(&[t.clone()],&hw(),
                Some("qwen2.5:3b"),Some("Neural-Inference-3B"),
                &active,after,ids,slots);

        assert!(check(&active,&["102".into()],1).is_ok());
        assert!(check(&active,&["101".into()],1).is_err());
        assert!(check(&active,&[],0).is_err());

        let mut drain=active.clone();
        drain.mode=Mode::Draining;
        drain.revision=2;
        drain.command_id=Some("d".repeat(32));
        assert!(check(&drain,&[],1).is_err());
    }

    #[test]fn exclusive_dispatch_rejects_legacy_stale_and_duplicate_work(){
        use crate::core::node_control_v1::{Snapshot,Mode,Operation};
        let snapshot=Snapshot{
            hardware_id:hw(),revision:1,lease_epoch:0,
            mode:Mode::Active,operation:Operation::None,
            command_id:Some("c".repeat(32)),
        };
        let t=task(false,LEASE);
        let check=|tasks:&[TaskEnvelope],control:&Snapshot|
            validate_dispatch_batch_v1(tasks,&hw(),Some("qwen2.5:3b"),
                Some("Neural-Inference-3B"),control,2);
        assert!(check(&[t.clone()],&snapshot).is_ok());
        assert!(check(&[t.clone(),t.clone()],&snapshot).is_err());
        let mut legacy=t.clone();
        legacy.node_control_v1=None;
        assert!(check(&[legacy],&snapshot).is_err());
        let mut stale=snapshot.clone();
        stale.lease_epoch=1;
        assert!(check(&[t.clone()],&stale).is_err());
        let mut drained=snapshot.clone();
        drained.mode=Mode::Draining;
        assert!(check(&[t],&drained).is_err());
    }

    #[test]fn insufficient_slot_context_prevents_generation(){
        let (port,rt)=runtime_with_context(139);
        let llama=ProductionLlamaClient::new(format!("http://127.0.0.1:{port}")).unwrap();
        let fence=AtomicBool::new(false);
        let t=task(false,LEASE);
        let mut callback=|_:&str|panic!("oversized request generated output");
        let err=llama.execute_customer_controlled_v1(
            &t.prompt,&t.prompt,Some(128),Some(5000),&mut callback,&fence)
            .err().expect("oversized request must be rejected");
        rt.join().unwrap();
        assert_eq!(err,"controlled_context_request_does_not_fit");
    }

    #[test]fn actual_runtime_exact_start_stream_and_result_retry(){
        let dir=root();let t=task(true,LEASE);let server=backend("lost");
        let transport=AttemptTransport::loopback_fixture(server.port).unwrap();
        let (port,rt)=runtime();let llama=ProductionLlamaClient::new(format!("http://127.0.0.1:{port}")).unwrap();
        let stop=AtomicBool::new(false);let seen=server.seen.clone();
        run(t.clone(),&hw(),KEY,auth(),&transport,&dir,&stop,Duration::from_millis(20),
            |_|Err("unexpected_refresh".into()),|callback,fence|{
                assert_eq!(seen.lock().unwrap().iter().filter(|(k,_)|k=="generation.started").count(),2);
                let r=llama.execute_customer_controlled_v1(&t.prompt,&t.prompt,Some(128),Some(5000),callback,fence)?;
                assert_eq!(r.finish_reason.as_deref(),Some("stop"));assert_eq!(r.output_tokens,9);
                Ok(signed(&t,&r.ai_output))
            }).unwrap();
        rt.join().unwrap();
        // New invocation, same directory and lease cannot run again.
        let again=run(t,&hw(),KEY,auth(),&transport,&dir,&stop,Duration::from_millis(20),|_|Err("refresh".into()),
            |_,_|panic!("duplicate lease reached runtime"));
        assert_eq!(again.unwrap_err(),"controlled_lease_already_started");
        let requests=server.finish();
        assert_eq!(requests.iter().filter(|(k,_)|k=="result.submit").count(),2);
        assert!(requests.iter().any(|(k,_)|k=="generation.progress"));
        assert_eq!(requests.iter().filter(|(k,_)|k=="stream.frame").count(),3);
        let marker=fs::read_to_string(dir.join(format!("{LEASE}.start"))).unwrap();
        assert!(!marker.contains("Backups")&&!marker.contains("fixture@example")&&!marker.contains(KEY));
        fs::remove_dir_all(dir).unwrap();
        println!("NATIVE_ACTUAL_RUNTIME_EXACT_START_RESULT_RETRY_AND_LEASE_RESTART_FENCE=PASS");
    }
    fn pending_result(root:&Path)->PathBuf{
        let dir=fs::read_dir(root).unwrap().filter_map(Result::ok)
            .find(|e|e.file_name().to_string_lossy().starts_with("outbox-")).unwrap().path();
        fs::read_dir(dir).unwrap().filter_map(Result::ok)
            .find(|e|e.path().extension().and_then(|x|x.to_str())==Some("result")).unwrap().path()
    }
    fn create_pending(root:&Path,lease:&str)->Vec<u8>{
        let t=task(false,lease);let server=backend("drop-results");
        let transport=AttemptTransport::loopback_fixture(server.port).unwrap();
        let stop=AtomicBool::new(false);
        let err=run(t.clone(),&hw(),KEY,auth(),&transport,root,&stop,Duration::from_secs(5),
            |_|Err("unexpected_refresh".into()),|_,_|Ok(signed(&t,"SYNTHETIC_ANSWER_NOT_PLAINTEXT_ON_DISK")))
            .unwrap_err();
        assert_eq!(err,"controlled_event_outcome_unknown");
        let seen=server.finish();
        let requests:Vec<_>=seen.iter().filter(|(k,_)|k=="result.submit").map(|(_,b)|b).collect();
        assert_eq!(requests.len(),3);
        assert!(requests.iter().all(|b|*b==requests[0]));
        requests[0].to_vec()
    }
    #[test]fn encrypted_result_recovery_reuses_original_bytes_without_inference(){
        use super::super::controlled_result_outbox_v1::{recover_one,Recovery};
        let root=root();
        let raw=create_pending(&root,LEASE);
        let pending=pending_result(&root);
        let disk=fs::read(&pending).unwrap();
        assert!(disk.starts_with(b"SWROUT01"));
        assert!(!disk.windows(b"SYNTHETIC_ANSWER_NOT_PLAINTEXT_ON_DISK".len()).any(|x|x==b"SYNTHETIC_ANSWER_NOT_PLAINTEXT_ON_DISK"));
        assert!(!disk.windows(raw.len()).any(|x|x==raw.as_slice()));
        #[cfg(unix)]{
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&pending).unwrap().permissions().mode()&0o777,0o600);
        }
        let server=backend("plain");
        let transport=AttemptTransport::loopback_fixture(server.port).unwrap();
        let stop=AtomicBool::new(false);let mut cursor=String::new();
        let mut other=auth();other.provider_email="other@example.invalid".into();
        assert_eq!(recover_one(&root,&hw(),KEY,&other,&transport,&stop,&mut cursor).unwrap(),Recovery::Idle);
        assert_eq!(recover_one(&root,&hw(),KEY,&auth(),&transport,&stop,&mut cursor).unwrap(),Recovery::Admitted);
        assert!(!pending.exists());
        assert_eq!(recover_one(&root,&hw(),KEY,&auth(),&transport,&stop,&mut cursor).unwrap(),Recovery::Idle);
        assert!(root.join(format!("{LEASE}.start")).is_file());
        let again=run(task(false,LEASE),&hw(),KEY,auth(),&transport,&root,&stop,Duration::from_secs(5),
            |_|Err("refresh".into()),|_,_|panic!("recovered lease reran inference"));
        assert_eq!(again.unwrap_err(),"controlled_lease_already_started");
        let got=server.finish();assert_eq!(got.len(),1);assert_eq!(got[0],("result.submit".into(),raw));
        fs::remove_dir_all(root).unwrap();
        println!("NATIVE_ENCRYPTED_EXACT_RESULT_RESTART_REPLAY=PASS");
    }
    #[test]fn corrupted_or_denied_result_is_held_without_legacy_retry(){
        use super::super::controlled_result_outbox_v1::{recover_one,Recovery};
        for corrupt in [true,false]{
            let root=root();create_pending(&root,LEASE);
            let pending=pending_result(&root);
            if corrupt{let mut b=fs::read(&pending).unwrap();*b.last_mut().unwrap()^=1;fs::write(&pending,b).unwrap();}
            let server=backend("deny-result");
            let transport=AttemptTransport::loopback_fixture(server.port).unwrap();
            let stop=AtomicBool::new(false);let mut cursor=String::new();
            assert_eq!(recover_one(&root,&hw(),KEY,&auth(),&transport,&stop,&mut cursor).unwrap(),Recovery::Held);
            assert!(pending.is_file());assert!(pending.with_extension("hold").is_file());
            assert_eq!(recover_one(&root,&hw(),KEY,&auth(),&transport,&stop,&mut cursor).unwrap(),Recovery::Idle);
            assert_eq!(server.finish().len(),if corrupt{0}else{1});
            fs::remove_dir_all(root).unwrap();
        }
        println!("NATIVE_TAMPER_AND_TERMINAL_DENIAL_OUTBOX_HOLD=PASS");
    }
    #[test]fn signed_cancel_closes_exact_stalled_runtime_and_acks_without_physical_claim(){
        let dir=root();let t=task(false,LEASE);let ready=Arc::new(AtomicBool::new(false));
        let server=backend_with_ready("signed-cancel",Some(ready.clone()));
        let transport=AttemptTransport::loopback_fixture(server.port).unwrap().with_cancel_signer(SERVER_WALLET).unwrap();
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let base=format!("http://{}",listener.local_addr().unwrap());
        let mut counted=None;
        let rt=thread::spawn(move||loop{
            let (mut socket,_)=listener.accept().unwrap();
            let (path,raw)=read_http(&mut socket);
            if context_fixture(&mut socket,&path,&raw,2048,&mut counted){continue;}
            assert_eq!(path,"/v1/chat/completions");
            let body:Value=serde_json::from_slice(&raw).unwrap();
            assert_eq!(counted.as_ref(),Some(&body));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n").unwrap();
            ready.store(true,Ordering::Release);
            let mut b=[0;1];
            match socket.read(&mut b){
                Ok(0)=>{},
                Err(e) if matches!(e.kind(),std::io::ErrorKind::ConnectionReset|std::io::ErrorKind::ConnectionAborted|std::io::ErrorKind::BrokenPipe)=>{},
                x=>panic!("exact runtime connection remained open: {x:?}")
            }
            break;
        });
        let llama=ProductionLlamaClient::new(base).unwrap();
        let stop=AtomicBool::new(false);
        let err=run(t.clone(),&hw(),KEY,auth(),&transport,&dir,&stop,Duration::from_millis(300),
            |_|Err("unexpected_refresh".into()),|callback,fence|{
                let r=llama.execute_customer_controlled_v1(&t.prompt,&t.prompt,Some(128),Some(5000),callback,fence)?;
                Ok(signed(&t,&r.ai_output))
            }).unwrap_err();
        assert_eq!(err,"controlled_cancel_requested");
        rt.join().unwrap();
        let seen=server.finish();
        assert!(!seen.iter().any(|(k,_)|k=="result.submit"));
        let acks:Vec<_>=seen.iter().filter(|(k,_)|k=="cancel.ack").collect();
        assert_eq!(acks.len(),1);
        let raw:Value=serde_json::from_slice(&acks[0].1).unwrap();
        let p:Value=serde_json::from_slice(&STANDARD.decode(raw["payloadBase64"].as_str().unwrap()).unwrap()).unwrap();
        assert_eq!(p,json!({"outcome":"unsupported","requestId":"c".repeat(32)}));
        assert!(fs::read_dir(&dir).unwrap().all(|e|!e.unwrap().file_name().to_string_lossy().starts_with("outbox-")));
        fs::remove_dir_all(dir).unwrap();
        println!("NATIVE_SIGNED_CANCEL_INTERRUPT_NO_FALSE_PHYSICAL_ACK=PASS");
    }
    #[test]fn bad_ack_and_local_stop_never_execute_or_submit(){
        let dir=root();let stop=AtomicBool::new(false);let server=backend("bad-start");let transport=AttemptTransport::loopback_fixture(server.port).unwrap();
        let err=run(task(false,LEASE),&hw(),KEY,auth(),&transport,&dir,&stop,Duration::from_millis(20),|_|Err("refresh".into()),
            |_,_|panic!("bad ack admitted runtime")).unwrap_err();
        assert_eq!(err,"controlled_output_ack_identity_mismatch");
        stop.store(true,Ordering::Release);
        let err=run(task(false,"01234567-89ab-4cde-8fab-0123456789ac"),&hw(),KEY,auth(),&transport,&dir,&stop,Duration::from_millis(20),
            |_|Err("refresh".into()),|_,_|panic!("STOP admitted runtime")).unwrap_err();
        assert_eq!(err,"controlled_execution_not_ready");
        assert_eq!(server.finish().len(),1);fs::remove_dir_all(dir).unwrap();
        println!("NATIVE_BAD_START_ACK_AND_LOCAL_STOP_FENCE=PASS");
    }
    #[test]fn denied_progress_fences_output_without_shared_runtime_kill(){
        let dir=root();let stop=AtomicBool::new(false);let server=backend("deny-progress");
        let transport=AttemptTransport::loopback_fixture(server.port).unwrap();let t=task(false,LEASE);
        let err=run(t.clone(),&hw(),KEY,auth(),&transport,&dir,&stop,Duration::from_millis(20),|_|Err("refresh".into()),|callback,fence|{
            callback("synthetic partial");
            let deadline=Instant::now()+Duration::from_secs(3);
            while !fence.load(Ordering::Acquire)&&Instant::now()<deadline{thread::sleep(Duration::from_millis(5));}
            assert!(fence.load(Ordering::Acquire));
            // Even a runtime that drains and returns success cannot publish.
            Ok(signed(&t,"synthetic result"))
        }).unwrap_err();
        assert_eq!(err,"controlled_event_denied");
        assert!(!server.finish().iter().any(|(k,_)|k=="result.submit"));
        fs::remove_dir_all(dir).unwrap();
        println!("NATIVE_PROGRESS_DENIAL_FENCES_LATE_OUTPUT=PASS");
    }
}
