//! Development-only process-death probe using the actual controlled worker
//! and encrypted outbox. Synthetic identities and loopback HTTP only.
use super::{controlled_execution_v1,controlled_attempt_transport_v1::AttemptTransport,
    controlled_result_outbox_v1::{recover_one,Recovery},node_control_wire_v1::AttemptEvent,
    production_task_http::LocalAuth,task_client::{TaskEnvelope,build_submit_result}};
use base64::{Engine as _,engine::general_purpose::STANDARD};
use serde_json::{json,Value};
use std::{fs,io::{BufRead,BufReader,Read,Write},net::{TcpListener,TcpStream},
    path::{Path,PathBuf},process::{Child,Command},sync::atomic::AtomicBool,
    thread,time::{Duration,Instant}};
const KEY:&str="0000000000000000000000000000000000000000000000000000000000000001";
const WALLET:&str="0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
const EMAIL:&str="crash-fixture@example.invalid";
const LEASE:&str="01234567-89ab-4cde-8fab-0123456789ab";
const ANSWER:&str="SWARM_SYNTHETIC_CRASH_RESULT_51";
fn hw()->String{"a".repeat(64)}
fn auth()->LocalAuth{LocalAuth{provider_email:EMAIL.into(),access_token:"fixture".into()}}
fn task()->Result<TaskEnvelope,String>{
    serde_json::from_value(json!({"taskId":"101","prompt":"Return synthetic result 51.",
        "requiredModel":"Neural-Inference-3B","selectedModel":"qwen2.5:3b","maxOutputTokens":128,
        "executionContract":{"version":"adaptive-execution-v1","outputTokenBudget":128,"absoluteCeilingMs":5000,"progressReporting":true},
        "streamingContract":{"effectiveMode":"none"},
        "nodeControlV1":{"version":"node-control-attempt-v1","taskId":"101","hardwareId":hw(),"modelId":"qwen2.5:3b",
            "attemptVersion":1,"leaseEpoch":0,"leaseId":LEASE}})).map_err(|_|"crash_fixture_task_invalid".into())
}
fn check_root(root:&Path)->Result<(),String>{
    let base=fs::canonicalize(std::env::temp_dir()).map_err(|_|"crash_fixture_temp")?;
    let actual=fs::canonicalize(root).map_err(|_|"crash_fixture_root")?;
    let name=actual.file_name().and_then(|n|n.to_str()).unwrap_or("");
    if actual.parent()!=Some(base.as_path())||!name.starts_with("swarm-crash-fixture-")
        ||!fs::symlink_metadata(root).map_err(|_|"crash_fixture_root")?.file_type().is_dir()
        ||fs::read_to_string(actual.join("fixture")).ok().as_deref()!=Some("synthetic-only\n"){
        return Err("crash_fixture_root_rejected".into());
    }
    Ok(())
}
pub fn child(mode:&str,root:&Path,port:u16)->Result<(),String>{
    check_root(root)?;
    let transport=AttemptTransport::loopback_fixture(port)?;
    let stop=AtomicBool::new(false);
    match mode{
        "produce"=>{
            let t=task()?;
            controlled_execution_v1::run(t.clone(),&hw(),KEY,auth(),&transport,root,&stop,Duration::from_secs(5),
                |_|Err("fixture_unexpected_auth_refresh".into()),|_,_|{
                    let mut v=serde_json::to_value(build_submit_result(&t,&json!({"response":ANSWER}).to_string(),
                        EMAIL,WALLET,&hw(),KEY,10,"qwen2.5:3b","llama.cpp","cpu")?)
                        .map_err(|_|"crash_fixture_result")?;
                    v["payload"]["finish_reason"]=json!("stop");Ok(v)
                })?;
            Err("crash_fixture_child_should_have_been_killed".into())
        }
        "recover"=>{
            let mut cursor=String::new();
            if recover_one(root,&hw(),KEY,&auth(),&transport,&stop,&mut cursor)?!=Recovery::Admitted{
                return Err("crash_fixture_replay_not_admitted".into());
            }
            if recover_one(root,&hw(),KEY,&auth(),&transport,&stop,&mut cursor)?!=Recovery::Idle{
                return Err("crash_fixture_replay_not_cleaned".into());
            }
            let err=controlled_execution_v1::run(task()?,&hw(),KEY,auth(),&transport,root,&stop,Duration::from_secs(5),
                |_|Err("fixture_unexpected_refresh".into()),|_,_|Err("duplicate_lease_reached_generation".into()));
            if err.err().as_deref()!=Some("controlled_lease_already_started"){
                return Err("crash_fixture_duplicate_lease_not_fenced".into());
            }
            Ok(())
        }
        _=>Err("crash_fixture_mode_invalid".into())
    }
}
struct OwnedChild(Child);
impl Drop for OwnedChild{
    fn drop(&mut self){let _=self.0.kill();let _=self.0.wait();}
}
fn spawn(mode:&str,root:&Path,port:u16)->Result<OwnedChild,String>{
    let exe=std::env::current_exe().map_err(|_|"crash_fixture_exe")?;
    Command::new(exe).arg("--a5-crash-child").arg(mode).arg(root).arg(port.to_string())
        .spawn().map(OwnedChild).map_err(|_|"crash_fixture_spawn".into())
}
fn receive(listener:&TcpListener,child:&mut OwnedChild,deadline:Instant)->Result<TcpStream,String>{
    loop{
        if Instant::now()>=deadline{return Err("crash_fixture_accept_timeout".into());}
        if child.0.try_wait().map_err(|_|"crash_fixture_child_status")?.is_some(){
            return Err("crash_fixture_child_exited_early".into());
        }
        match listener.accept(){
            Ok((s,_))=>{
                s.set_nonblocking(false).map_err(|_|"crash_fixture_socket_mode")?;
                s.set_read_timeout(Some(Duration::from_secs(5))).map_err(|_|"crash_fixture_socket_timeout")?;
                s.set_write_timeout(Some(Duration::from_secs(5))).map_err(|_|"crash_fixture_socket_timeout")?;
                return Ok(s);
            }
            Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>thread::sleep(Duration::from_millis(10)),
            Err(_)=>return Err("crash_fixture_accept".into())
        }
    }
}
fn read_event(socket:&mut TcpStream)->Result<(String,Vec<u8>,AttemptEvent),String>{
    let mut r=BufReader::new(socket);let mut line=String::new();
    r.read_line(&mut line).map_err(|_|"crash_fixture_http_read")?;
    let path=line.split_whitespace().nth(1).ok_or("crash_fixture_http_path")?.to_owned();
    let mut length=None;let mut authorized=false;
    for _ in 0..64{
        line.clear();
        if r.read_line(&mut line).map_err(|_|"crash_fixture_http_read")?==0{return Err("crash_fixture_http_eof".into());}
        if line.trim().is_empty(){break;}
        if let Some((k,v))=line.split_once(':'){
            if k.eq_ignore_ascii_case("content-length"){length=v.trim().parse::<usize>().ok();}
            if k.eq_ignore_ascii_case("authorization"){authorized=v.trim()=="Bearer fixture";}
        }
    }
    let size=length.filter(|n|*n>0&&*n<=1024*1024).ok_or("crash_fixture_http_length")?;
    if !authorized{return Err("crash_fixture_http_auth".into());}
    let mut raw=vec![0;size];r.read_exact(&mut raw).map_err(|_|"crash_fixture_http_read")?;
    let wire:Value=serde_json::from_slice(&raw).map_err(|_|"crash_fixture_wire")?;
    let e:AttemptEvent=serde_json::from_value(wire["event"].clone()).map_err(|_|"crash_fixture_event")?;
    let payload=STANDARD.decode(wire["payloadBase64"].as_str().ok_or("crash_fixture_payload")?)
        .map_err(|_|"crash_fixture_payload")?;
    e.verify(&payload,wire["signature"].as_str().ok_or("crash_fixture_signature")?,WALLET)?;
    if e.binding!=task()?.node_control_v1.ok_or("crash_fixture_binding")?{
        return Err("crash_fixture_binding_mismatch".into());
    }
    if e.event=="result.submit"{
        let v:Value=serde_json::from_slice(&payload).map_err(|_|"crash_fixture_result")?;
        if path!="/v1/node/control/result"||v["payload"]["aiOutput"].as_str()!=Some(json!({"response":ANSWER}).to_string().as_str()){
            return Err("crash_fixture_result_mismatch".into());
        }
    }else if path!="/v1/node/control/attempt-event"||!matches!(e.event.as_str(),"generation.started"|"generation.progress"){
        return Err("crash_fixture_event_unexpected".into());
    }
    Ok((path,raw,e))
}
fn reply(socket:&mut TcpStream,e:&AttemptEvent,duplicate:bool)->Result<(),String>{
    let mut v=json!({"ok":true,"duplicate":duplicate,"nodeControlV1":e.binding,
        "event":e.event,"executionId":e.execution_id,"sequence":e.sequence,"requestPayloadSha256":e.payload_sha256});
    if e.event=="result.submit"{v["status"]=json!("received_for_verification");v["answerReady"]=json!(false);}
    let raw=serde_json::to_vec(&v).map_err(|_|"crash_fixture_reply")?;
    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",raw.len())
        .and_then(|_|socket.write_all(&raw)).map_err(|_|"crash_fixture_reply".into())
}
fn pending(root:&Path)->Result<PathBuf,String>{
    let dirs=fs::read_dir(root).map_err(|_|"crash_fixture_list")?;
    for d in dirs{
        let d=d.map_err(|_|"crash_fixture_list")?;
        if d.file_name().to_string_lossy().starts_with("outbox-")&&d.file_type().map_err(|_|"crash_fixture_list")?.is_dir(){
            let p=d.path().join(format!("{LEASE}.result"));
            if p.is_file(){return Ok(p);}
        }
    }
    Err("crash_fixture_pending_missing".into())
}
fn case(root:&Path,already_received:bool)->Result<(),String>{
    let listener=TcpListener::bind("127.0.0.1:0").map_err(|_|"crash_fixture_bind")?;
    listener.set_nonblocking(true).map_err(|_|"crash_fixture_listener_mode")?;
    let port=listener.local_addr().map_err(|_|"crash_fixture_address")?.port();
    if port==18081{return Err("crash_fixture_port_forbidden".into());}
    let mut producer=spawn("produce",root,port)?;
    let deadline=Instant::now()+Duration::from_secs(30);
    let mut started=false;
    let (socket,original,identity)=loop{
        let mut socket=receive(&listener,&mut producer,deadline)?;
        let (_,raw,e)=read_event(&mut socket)?;
        if e.event=="result.submit"{
            if !started{return Err("crash_fixture_start_missing".into());}
            break (socket,raw,e);
        }
        if e.event=="generation.started"{started=true;}
        reply(&mut socket,&e,false)?;
    };
    let ciphertext=pending(root)?;
    let bytes=fs::read(&ciphertext).map_err(|_|"crash_fixture_cipher_read")?;
    if !bytes.starts_with(b"SWROUT01")||bytes.windows(ANSWER.len()).any(|x|x==ANSWER.as_bytes()){
        return Err("crash_fixture_ciphertext_invalid".into());
    }
    // The request is deliberately left without an HTTP response. Kill
    // ONLY the child we spawned, then wait for actual process termination.
    producer.0.kill().map_err(|_|"crash_fixture_kill")?;
    if producer.0.wait().map_err(|_|"crash_fixture_wait")?.success(){
        return Err("crash_fixture_process_not_killed".into());
    }
    drop(socket);
    if !ciphertext.is_file(){return Err("crash_fixture_ciphertext_lost".into());}
    let mut recovered=spawn("recover",root,port)?;
    let mut s=receive(&listener,&mut recovered,Instant::now()+Duration::from_secs(30))?;
    let (_,replay,event)=read_event(&mut s)?;
    if replay!=original||event!=identity{return Err("crash_fixture_replay_changed".into());}
    reply(&mut s,&event,already_received)?;drop(s);
    let deadline=Instant::now()+Duration::from_secs(15);
    loop{
        if let Some(status)=recovered.0.try_wait().map_err(|_|"crash_fixture_status")?{
            if !status.success(){return Err("crash_fixture_recovery_exit".into());}break;
        }
        if Instant::now()>=deadline{return Err("crash_fixture_recovery_timeout".into());}
        thread::sleep(Duration::from_millis(20));
    }
    if ciphertext.exists()||!root.join(format!("{LEASE}.start")).is_file(){
        return Err("crash_fixture_cleanup_or_marker_invalid".into());
    }
    println!("ACTUAL_CHILD_KILL_EXACT_REPLAY=PASS duplicate_receipt={already_received}");
    Ok(())
}
pub fn selftest()->Result<(),String>{
    for admitted in [false,true]{
        let root=std::env::temp_dir().join(format!("swarm-crash-fixture-{}",uuid::Uuid::new_v4()));
        let mut b=fs::DirBuilder::new();
        #[cfg(unix)] {use std::os::unix::fs::DirBuilderExt;b.mode(0o700);}
        b.create(&root).map_err(|_|"crash_fixture_create")?;
        fs::write(root.join("fixture"),"synthetic-only\n").map_err(|_|"crash_fixture_create")?;
        let result=case(&root,admitted);
        // Only this randomly created synthetic fixture directory is removed.
        fs::remove_dir_all(&root).map_err(|_|"crash_fixture_cleanup")?;
        result?;
    }
    println!("A5_PROCESS_CRASH_RECOVERY=PASS");
    Ok(())
}
