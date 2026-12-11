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
    let (mime,answer)=if method.starts_with("GET /v1/models "){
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
    let mut restarted=ManagedCandidate::start_mock(exe,port,false,Duration::from_secs(5))?;
    expect_answer(&restarted.complete_smoke()?)?;
    restarted.stop()?;
    println!("MANAGED_MOCK_RUNTIME=PASS");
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
        _=>return Err("unknown_lab_engine".into()),
    };
    let mut m=ManagedCandidate::start_verified_lab(inputs,sha)?;
    let c=m.complete_smoke()?;
    expect_answer(&c)?;
    println!("LAB_NONSTREAM=PASS tokens={:?}",c.completion_tokens);
    let (out,c)=m.stream_smoke(|_|true)?;
    if out!=StreamOutcome::Complete{return Err("lab_stream_incomplete".into());}
    expect_answer(&c)?;
    println!("LAB_STREAM=PASS tokens={:?}",c.completion_tokens);
    let (out,_)=m.stream_smoke(|_|false)?;
    if out!=StreamOutcome::Cancelled{return Err("lab_cancel_not_observed".into());}
    m.stop()?;
    println!("LAB_OWNED_WORKER_STOP=PASS");
    Ok(())
}
fn run()->Result<(),String>{
    let a:Vec<String>=env::args().skip(1).collect();
    match a.as_slice(){
        [s] if s=="--selftest"=>selftest(),
        [s,p] if s=="--mock-child"=>mock(p.parse().map_err(|_|"invalid_mock_port")?,false),
        [s,p,w] if s=="--mock-child"&&w=="--wrong-alias"=>mock(p.parse().map_err(|_|"invalid_mock_port")?,true),
        [s,engine,sha] if s=="--lab"=>real(engine,sha),
        _=>Err("usage: swarm-runtime-probe --selftest | --lab zinc|giz expected_binary_sha256".into()),
    }
}
fn main(){
    if let Err(e)=run(){eprintln!("RUNTIME_PROBE=FAIL {e}");std::process::exit(1);}
}
