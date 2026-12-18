//! Explicit development tool. It never authenticates to Swarm or polls jobs.
use edgeswarm_unified_node_lib::runtime::{
    managed_runtime_v1::{ManagedCandidate,StreamOutcome},
    multi_runtime_v1::{CandidateModel,LaunchInputs},
};
use serde_json::{json,Value};
use std::{
    env,io::{BufRead,BufReader,Read,Write},net::{TcpListener,TcpStream},
    path::PathBuf,time::Duration,
};

fn free_port()->Result<u16,String>{
    let l=TcpListener::bind(("127.0.0.1",0)).map_err(|e|e.to_string())?;
    l.local_addr().map(|a|a.port()).map_err(|e|e.to_string())
}
fn expect_answer(c:&edgeswarm_unified_node_lib::runtime::managed_runtime_v1::Completion)->Result<(),String>{
    if c.text.trim()=="51" && c.finish_reason=="stop" { Ok(()) }
    else { Err("synthetic_answer_or_finish_failed".into()) }
}
fn mock_request(mut stream:TcpStream,wrong:bool)->Result<(),String>{
    stream.set_read_timeout(Some(Duration::from_secs(3))).map_err(|e|e.to_string())?;
    let mut reader=BufReader::new(&mut stream);
    let mut line=String::new();
    reader.read_line(&mut line).map_err(|e|e.to_string())?;
    let method=line.clone();
    let mut length=0usize;
    loop{
        line.clear();
        if reader.read_line(&mut line).map_err(|e|e.to_string())?==0 {return Err("mock_eof".into());}
        if line.trim().is_empty(){break;}
        if let Some((key,value))=line.split_once(':'){
            if key.eq_ignore_ascii_case("content-length"){length=value.trim().parse().map_err(|_|"mock_length")?;}
        }
        if length>64*1024{return Err("mock_body_limit".into());}
    }
    let mut body=vec![0;length];
    reader.read_exact(&mut body).map_err(|e|e.to_string())?;
    drop(reader);
    let (mime,answer)=if method.starts_with("GET /health "){
        ("application/json",json!({"status":"ok"}).to_string())
    }else if method.starts_with("GET /props "){
        ("application/json",json!({}).to_string())
    }else if method.starts_with("GET /v1/models "){
        ("application/json",json!({"data":[{"id":if wrong{"wrong-model"}else{"giztest"}}]}).to_string())
    }else if method.starts_with("POST /v1/chat/completions "){
        let v:Value=serde_json::from_slice(&body).map_err(|e|e.to_string())?;
        if v["model"]!="giztest" || v["max_tokens"]!=512 {return Err("mock_request_contract".into());}
        if v["stream"]==true{
            ("text/event-stream",concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"5\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"1\"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"completion_tokens\":2}}\n\n",
                "data: [DONE]\n\n").into())
        }else{
            ("application/json",json!({"choices":[{"message":{"content":"51"},"finish_reason":"stop"}],
                "usage":{"completion_tokens":2}}).to_string())
        }
    }else{return Err("mock_path".into());};
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",answer.len())
        .map_err(|e|e.to_string())
}
fn mock(port:u16,wrong:bool)->Result<(),String>{
    if port==0 || port==18081{return Err("mock_port_forbidden".into());}
    let l=TcpListener::bind(("127.0.0.1",port)).map_err(|e|e.to_string())?;
    for s in l.incoming(){if let Ok(s)=s{let _=mock_request(s,wrong);}}
    Ok(())
}
fn selftest()->Result<(),String>{
    let exe=env::current_exe().map_err(|e|e.to_string())?;
    let occupied=TcpListener::bind(("127.0.0.1",0)).map_err(|e|e.to_string())?;
    let port=occupied.local_addr().map_err(|e|e.to_string())?.port();
    if ManagedCandidate::start_mock(exe.clone(),port,false,Duration::from_secs(2)).is_ok(){
        return Err("occupied_port_accepted".into());
    }
    drop(occupied);
    let port=free_port()?;
    if ManagedCandidate::start_mock(exe.clone(),port,true,Duration::from_millis(600)).is_ok(){
        return Err("wrong_model_accepted".into());
    }
    let port=free_port()?;
    let mut m=ManagedCandidate::start_mock(exe.clone(),port,false,Duration::from_secs(5))?;
    expect_answer(&m.complete_smoke()?)?;
    let (out,c)=m.stream_smoke(|_|true)?;
    if out!=StreamOutcome::Complete{return Err("stream_incomplete".into());}
    expect_answer(&c)?;
    let (out,_)=m.stream_smoke(|_|false)?;
    if out!=StreamOutcome::Cancelled{return Err("cancel_not_observed".into());}
    m.stop()?;
    // The same port must be reusable after cancellation/stop.
    let mut restarted=ManagedCandidate::start_mock(exe.clone(),port,false,Duration::from_secs(5))?;
    expect_answer(&restarted.complete_smoke()?)?;
    restarted.stop()?;
    println!("MANAGED_MOCK_RUNTIME=PASS");
    production_owner_selftest(exe.clone())?;
    signed_control_selftest(exe)?;
    Ok(())
}

fn signed_control_selftest(exe:PathBuf)->Result<(),String>{
    use edgeswarm_unified_node_lib::core::{
        node_control_client_v1::{ControlClient,ControlStore,FreshControl},
        node_control_v1::{decide,Inputs,LocalIntent,Mode,Plan,Worker},
        node_control_wire_v1::{ControlPoll,ControlWire,SignedControl},
        result_signing::{recover_eip191_signer_v1,sign_eip191_message_v1},
    };
    use std::{fs,thread,time::{SystemTime,UNIX_EPOCH}};
    const DEVICE_KEY:&str="0000000000000000000000000000000000000000000000000000000000000001";
    const DEVICE:&str="0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    const SERVER_KEY:&str="0000000000000000000000000000000000000000000000000000000000000002";
    const SERVER:&str="0x2b5ad5c4795c026514f8317c7a215e218dccd6cf";
    fn poll(store:&ControlStore,mode:&'static str,revision:u64,epoch:u64,intent:LocalIntent)
        ->Result<FreshControl,String>{
        poll_operation(store,mode,revision,epoch,intent,"none",false)
    }

    fn poll_operation(store:&ControlStore,mode:&'static str,revision:u64,epoch:u64,
        intent:LocalIntent,operation:&'static str,grant:bool)
        ->Result<FreshControl,String>{
        let listener=TcpListener::bind(("127.0.0.1",0)).map_err(|e|e.to_string())?;
        let port=listener.local_addr().map_err(|e|e.to_string())?.port();
        let server=thread::spawn(move||->Result<(),String>{
            let (mut socket,_)=listener.accept().map_err(|e|e.to_string())?;
            socket.set_read_timeout(Some(Duration::from_secs(3))).map_err(|e|e.to_string())?;
            let mut reader=BufReader::new(&mut socket);
            let mut line=String::new();reader.read_line(&mut line).map_err(|e|e.to_string())?;
            if !line.starts_with("POST /v1/node/control/poll "){return Err("fixture_control_path".into());}
            let mut length=0usize;let mut auth=false;
            loop{
                line.clear();
                if reader.read_line(&mut line).map_err(|e|e.to_string())?==0{return Err("fixture_control_eof".into());}
                if line.trim().is_empty(){break;}
                if let Some((k,v))=line.split_once(':'){
                    if k.eq_ignore_ascii_case("content-length"){length=v.trim().parse().map_err(|_|"fixture_control_length")?;}
                    if k.eq_ignore_ascii_case("authorization"){auth=v.trim()=="Bearer fixture";}
                }
            }
            if !auth||length>65536{return Err("fixture_control_auth_or_size".into());}
            let mut bytes=vec![0;length];reader.read_exact(&mut bytes).map_err(|e|e.to_string())?;drop(reader);
            let body:Value=serde_json::from_slice(&bytes).map_err(|_|"fixture_control_json")?;
            let p:ControlPoll=serde_json::from_value(body["poll"].clone()).map_err(|_|"fixture_control_poll")?;
            if recover_eip191_signer_v1(&p.message()?,body["signature"].as_str().ok_or("fixture_control_signature")?)?!=DEVICE{
                return Err("fixture_control_wallet".into());
            }
            let now=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|"fixture_control_clock")?.as_millis() as u64;
            let w=ControlWire{version:"node-control-snapshot-v1".into(),hardware_id:p.hardware_id,
                revision,lease_epoch:epoch,mode:mode.into(),operation:operation.into(),
                command_id:Some(format!("{revision:032x}")),maintenance_granted:grant,request_nonce:p.nonce,
                issued_at_ms:now,expires_at_ms:now+30_000};
            let signature=sign_eip191_message_v1(&w.message()?,SERVER_KEY)?;
            let raw=serde_json::to_vec(&SignedControl{snapshot:w,signature}).map_err(|_|"fixture_control_json")?;
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",raw.len()).map_err(|e|e.to_string())?;
            socket.write_all(&raw).map_err(|e|e.to_string())
        });
        let result=ControlClient::new_loopback_fixture(port)?.poll(store,DEVICE,DEVICE_KEY,"fixture",intent);
        server.join().map_err(|_|"fixture_control_server_panicked")??;
        result
    }
    let dir=env::temp_dir().join(format!("swarm-control-probe-{}",uuid::Uuid::new_v4()));
    let hw="a".repeat(64);
    {
        let store=ControlStore::open(&dir,&hw,SERVER)?;
        let a=poll(&store,"active",1,0,LocalIntent::Running)?;
        if decide(Inputs{hardware_id:&hw,local_intent:LocalIntent::Running,verified_snapshot:Some(&a.snapshot),
            control_fresh:a.fresh(),maintenance_granted:a.maintenance_granted(),worker:Worker::Stopped,
            active_attempts:0,journal:None})!=Plan::StartApprovedWorker{return Err("control_probe_start_denied".into());}
        let mut m=ManagedCandidate::start_mock(exe.clone(),free_port()?,false,Duration::from_secs(5))?;
        expect_answer(&m.complete_smoke()?)?;
        let q=poll(&store,"quarantined",2,1,LocalIntent::Running)?;
        if decide(Inputs{hardware_id:&hw,local_intent:LocalIntent::Running,verified_snapshot:Some(&q.snapshot),
            control_fresh:q.fresh(),maintenance_granted:q.maintenance_granted(),worker:Worker::ApprovedReady,
            active_attempts:1,journal:None})!=Plan::QuarantineStop{return Err("control_probe_quarantine_plan".into());}
        m.stop()?;
        if m.complete_smoke().is_ok(){return Err("control_probe_worker_survived_stop".into());}
    }
    {
        let store=ControlStore::open(&dir,&hw,SERVER)?;
        let saved=store.saved()?.ok_or("control_probe_snapshot_missing")?;
        if saved.mode!=Mode::Quarantined{return Err("control_probe_quarantine_not_persisted".into());}
        let a=poll(&store,"active",3,1,LocalIntent::UserStopped)?;
        if decide(Inputs{hardware_id:&hw,local_intent:LocalIntent::UserStopped,verified_snapshot:Some(&a.snapshot),
            control_fresh:a.fresh(),maintenance_granted:a.maintenance_granted(),worker:Worker::Stopped,
            active_attempts:0,journal:None})!=Plan::KeepStopped{return Err("control_probe_local_stop_overridden".into());}
    }
    {
        use edgeswarm_unified_node_lib::runtime::{
            managed_runtime_v1::ManagedRuntimeV1,
            llama_process::LlamaProcessConfig,
            multi_runtime_v1::Engine,
        };
        use edgeswarm_unified_node_lib::core::node_control_v1::{Journal,Operation,Phase};
        use edgeswarm_unified_node_lib::core::production_inference::ProductionLlamaClient;

        let store=ControlStore::open(&dir.join("drain"),&hw,SERVER)?;
        let plan=|f:&FreshControl,w:Worker,n:u32,j:Option<&Journal>|decide(Inputs{
            hardware_id:&hw,local_intent:LocalIntent::Running,
            verified_snapshot:Some(&f.snapshot),control_fresh:f.fresh(),
            maintenance_granted:f.maintenance_granted(),worker:w,
            active_attempts:n,journal:j,
        });
        let active=poll(&store,"active",1,0,LocalIntent::Running)?;
        assert_eq!(plan(&active,Worker::Stopped,0,None),Plan::StartApprovedWorker);

        let config=LlamaProcessConfig{
            executable:exe.clone(),model_path:exe.clone(),
            lora_adapter_path:None,vision_projector_path:None,
            host:"127.0.0.1".into(),port:free_port()?,context_tokens:0,
            threads:1,gpu_layers:0,startup_timeout:Duration::from_secs(8),
        };
        let mut runtime=ManagedRuntimeV1::start(Engine::LlamaCpp,&config)?;

        let drain=poll(&store,"draining",2,0,LocalIntent::Running)?;
        assert_eq!(plan(&drain,Worker::ApprovedReady,2,None),Plan::DrainExisting);
        assert_eq!(plan(&drain,Worker::ApprovedReady,1,None),Plan::DrainExisting);
        assert!(runtime.observed_exit_v1()?.is_none());
        ProductionLlamaClient::new(runtime.base_url())?.health_check()?;

        assert_eq!(plan(&drain,Worker::ApprovedReady,0,None),Plan::StopOwnedWorker);
        runtime.stop_verified_v1()?;
        assert!(runtime.observed_exit_v1()?.is_some());
        drop(runtime);
        println!("GRACEFUL_DRAIN_OWNED_PROCESS_STOP=PASS");

        let restart=poll_operation(&store,"draining",3,0,
            LocalIntent::Running,"restart_worker",true)?;
        assert_eq!(plan(&restart,Worker::Stopped,0,None),
            Plan::BeginMaintenance(Operation::RestartWorker));

        let mut runtime=ManagedRuntimeV1::start(Engine::LlamaCpp,&config)?;
        ProductionLlamaClient::new(runtime.base_url())?.health_check()?;

        let journal=Journal{
            hardware_id:hw.clone(),revision:restart.snapshot.revision,
            command_id:restart.snapshot.command_id.clone().ok_or("command_missing")?,
            operation:Operation::RestartWorker,phase:Phase::Succeeded,
        };
        assert_eq!(plan(&restart,Worker::ApprovedReady,0,Some(&journal)),
            Plan::AwaitVerifiedResume);

        let resumed=poll(&store,"active",4,0,LocalIntent::Running)?;
        assert_eq!(plan(&resumed,Worker::ApprovedReady,0,Some(&journal)),
            Plan::ServeApprovedWork);

        runtime.stop_verified_v1()?;
        println!("SIGNED_RESTART_AND_RESUME=PASS");
    }
    fs::remove_dir_all(dir).map_err(|_|"control_probe_cleanup")?;
    println!("SIGNED_CONTROL_OWNED_WORKER_QUARANTINE=PASS");
    Ok(())
}

fn real(engine:&str,sha:&str)->Result<(),String>{
    let root=PathBuf::from("/mnt/swarm-inference-lab");
    let inputs=match engine{
        "zinc"=>{
            let home=root.join("home");
            LaunchInputs{executable:home.join("zinc/zig-out/bin/zn"),
                model:CandidateModel::Zinc{checkpoint:home.join(".zinc/models/raw"),experts:home.join(".zinc/models/experts.q4x")},home}
        },
        "giz"=>{
            let home=root.join("giz-home");
            LaunchInputs{executable:home.join(".giz/bin/giz"),
                model:CandidateModel::GizInfer{directory:home.join(".local/share/gizlang/models/gizai/Qwen4-35B-A3B-Gizlang-NV4")},home}
        },
        "giz-pack"=>{
            let home=root.join("giz-v190-pack-check/runtime");
            LaunchInputs{
                executable:home.join(".giz/bin/giz"),
                model:CandidateModel::GizInfer{
                    directory:home.join("model")
                },
                home
            }
        },
        _=>return Err("unknown_lab_engine".into()),
    };
    edgeswarm_unified_node_lib::runtime::managed_runtime_v1::
        ManagedRuntimeV1::qualify_verified_lab_v190(inputs,sha)
}
fn run()->Result<(),String>{
    let a:Vec<String>=env::args().skip(1).collect();
    match a.as_slice(){
        #[cfg(windows)]
        [s] if s=="--windows-eligibility"=>{
            let candidate=edgeswarm_unified_node_lib::runtime::windows_giz_candidate_v190();
            println!("WINDOWS_35B_CANDIDATE={}",candidate.unwrap_or(Value::Null));
            println!("HARDWARE_ONLY=YES");
            Ok(())
        },
        [s] if s=="--selftest"=>selftest(),
        args if args.first().map(String::as_str)==Some("--cache-ram")=>{
            let port=args.windows(2).find(|p|p[0]=="--port")
                .ok_or("mock_llama_port_missing")?[1].parse()
                .map_err(|_|"invalid_mock_llama_port")?;
            mock(port,false)
        },
        [s] if s=="--a5-crash-selftest"=>edgeswarm_unified_node_lib::core::controlled_crash_probe_v1::selftest(),
        [s,mode,root,port] if s=="--a5-crash-child"=>edgeswarm_unified_node_lib::core::controlled_crash_probe_v1::child(
            mode,std::path::Path::new(root),port.parse().map_err(|_|"invalid_fixture_port")?),
        [s,p] if s=="--mock-child"=>mock(p.parse().map_err(|_|"invalid_mock_port")?,false),
        [s,p,w] if s=="--mock-child"&&w=="--wrong-alias"=>mock(p.parse().map_err(|_|"invalid_mock_port")?,true),
        [s,engine,sha] if s=="--lab"=>real(engine,sha),
        _=>Err("usage: swarm-runtime-probe --selftest | --lab zinc|giz expected_binary_sha256".into()),
    }
}
fn main(){
    if let Err(e)=run(){eprintln!("RUNTIME_PROBE=FAIL {e}");std::process::exit(1);}
}

fn production_owner_selftest(exe:PathBuf)->Result<(),String>{
    use edgeswarm_unified_node_lib::runtime::{
        managed_runtime_v1::ManagedRuntimeV1,
        llama_process::LlamaProcessConfig, multi_runtime_v1::Engine,
    };
    use edgeswarm_unified_node_lib::core::production_inference::ProductionLlamaClient;
    let port=free_port()?;
    let config=LlamaProcessConfig{
        executable:exe.clone(), model_path:exe,
        lora_adapter_path:None, vision_projector_path:None,
        host:"127.0.0.1".into(),port,context_tokens:0,
        threads:1,gpu_layers:0,startup_timeout:Duration::from_secs(8),
    };
    for engine in [Engine::Zinc,Engine::GizInfer]{
        if ManagedRuntimeV1::start(engine,&config).err().as_deref()
            !=Some("production_runtime_not_certified"){
            return Err("uncertified_production_engine_gate_failed".into());
        }
    }
    for _ in 0..2 {
        let mut runtime=ManagedRuntimeV1::start(Engine::LlamaCpp,&config)?;
        ProductionLlamaClient::new(runtime.base_url().to_string())?.health_check()?;
        if runtime.observed_exit_v1()?.is_some() || runtime.acceleration()!="cpu"{
            return Err("production_runtime_identity_or_health_failed".into());
        }
        runtime.stop_verified_v1()?;
        if runtime.observed_exit_v1()?.is_none(){
            return Err("controlled_owned_runtime_still_running".into());
        }
        runtime.stop_verified_v1()?;
        drop(runtime);
    }
    println!("PRODUCTION_RUNTIME_VERIFIED_STOP=PASS");
    println!("PRODUCTION_RUNTIME_OWNER_RESTART=PASS");
    println!("UNCERTIFIED_ENGINE_ADMISSION=PASS");
    Ok(())
}
