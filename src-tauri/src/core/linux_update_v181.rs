//! Linux package updater handshake. No root operations or package installs here.
use crate::core::{
    auth_client::SupabaseAuthClient,
    production_heartbeat::ProductionHeartbeatV1,
    production_task_http::{api_base, bearer, refresh_auth, send_heartbeat, LocalAuth},
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{fs, io::Read, os::unix::fs::MetadataExt, path::Path,
    sync::atomic::{AtomicBool, Ordering}, thread, time::{Duration, SystemTime, UNIX_EPOCH}};

const DIR: &str = "/var/lib/edgeswarm-node-update";
const REQUEST: &str = "/var/lib/edgeswarm-node-update/request.json";
const ACTIVATION: &str = "/var/lib/edgeswarm-node-update/activation.json";

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }
fn valid_nonce(s: &str) -> bool { s.len()==32 && s.bytes().all(|b| b.is_ascii_hexdigit()) }
fn valid_sha(s: &str) -> bool { s.len()==64 && s.bytes().all(|b| b.is_ascii_hexdigit()) }
fn valid_version(s: &str) -> bool {
    let p: Vec<_> = s.split('.').collect();
    p.len()==3 && p.iter().all(|v| !v.is_empty() && v.len()<=4 && v.bytes().all(|b|b.is_ascii_digit()))
}
fn read_marker(path: &str) -> Result<Option<Value>,String> {
    let m=match fs::symlink_metadata(path) {
        Ok(m)=>m, Err(e) if e.kind()==std::io::ErrorKind::NotFound=>return Ok(None),
        Err(_)=>return Err("linux_update_marker_stat_failed".into()),
    };
    let d=fs::symlink_metadata(DIR).map_err(|_|"linux_update_directory_missing")?;
    if !d.is_dir() || d.uid()!=0 || d.mode() & 0o022 !=0 || !m.is_file() || m.uid()!=0 || m.mode() & 0o022 !=0 || m.len()>4096 {
        return Err("linux_update_marker_unsafe".into());
    }
    let mut raw=String::new();
    fs::File::open(Path::new(path)).map_err(|_|"linux_update_marker_open_failed")?.take(4097).read_to_string(&mut raw)
        .map_err(|_|"linux_update_marker_read_failed")?;
    if raw.len()>4096 { return Err("linux_update_marker_oversize".into()); }
    let v:Value=serde_json::from_str(&raw).map_err(|_|"linux_update_marker_invalid")?;
    if v["schemaVersion"].as_u64()!=Some(1) || !v["nonce"].as_str().map_or(false,valid_nonce) {
        return Err("linux_update_marker_identity_invalid".into());
    }
    Ok(Some(v))
}
pub(crate) fn ensure_start_allowed_v181(heartbeat_only: bool) -> Result<(),String> {
    if read_marker(REQUEST)?.is_some() || (heartbeat_only && read_marker(ACTIVATION)?.is_some()) {
        return Err("linux_update_start_fenced".into());
    }
    Ok(())
}
fn request_marker() -> Result<Option<Value>,String> {
    let Some(v)=read_marker(REQUEST)? else{return Ok(None);};
    let a=match std::env::consts::ARCH {"x86_64"=>"x64","aarch64"=>"arm64",_=>return Err("unsupported_linux_architecture".into())};
    if v["fromVersion"].as_str()!=Some(env!("CARGO_PKG_VERSION")) ||
        v["architecture"].as_str()!=Some(a) ||
        !matches!(v["packageType"].as_str(),Some("deb"|"rpm"|"tar.gz")) ||
        !v["targetRuntimeSha256"].as_str().map_or(false,valid_sha) ||
        !v["toVersion"].as_str().map_or(false,valid_version) ||
        v["deadlineUnix"].as_u64().unwrap_or(0)<=now() { return Ok(None); }
    Ok(Some(v))
}

// Called only after successful empty poll, no claimed queue or background training.
pub(crate) fn maybe_drain_v181(http:&Client,auth_client:&SupabaseAuthClient,auth:&mut LocalAuth,
    hardware:&str,worker:&str,heartbeat:&ProductionHeartbeatV1)->Result<Option<String>,String>{
    let Some(v)=request_marker()? else{return Ok(None);};
    send_heartbeat(http,auth_client,auth,heartbeat)?;
    let body=json!({"hardwareId":hardware,"worker":worker,"appVersion":env!("CARGO_PKG_VERSION"),
        "toVersion":v["toVersion"],"architecture":v["architecture"],"packageType":v["packageType"],
        "targetRuntimeSha256":v["targetRuntimeSha256"],"nonce":v["nonce"]});
    for i in 0..2 {
        let response=http.post(format!("{}/node/linux-update/begin",api_base()))
            .timeout(Duration::from_secs(8)).header(reqwest::header::AUTHORIZATION,bearer(&auth.access_token)?)
            .json(&body).send().map_err(|_|"linux_update_permit_request_failed")?;
        if response.status().as_u16()==401 && i==0 {
            let stale=auth.access_token.clone(); *auth=refresh_auth(auth_client,&stale)?; continue;
        }
        if !response.status().is_success(){return Err(format!("linux_update_permit_http_{}",response.status().as_u16()));}
        let out:Value=response.json().map_err(|_|"linux_update_permit_invalid")?;
        if out["ok"].as_bool()!=Some(true){return Ok(None);}
        if out["version"].as_str()!=Some("linux-application-update-v1") || out["hardwareId"].as_str()!=Some(hardware) ||
            out["nonce"]!=v["nonce"] || out["fromVersion"]!=v["fromVersion"] || out["toVersion"]!=v["toVersion"] ||
            out["assignmentWithdrawn"].as_bool()!=Some(true) {
            return Err("linux_update_permit_identity_mismatch".into());
        }
        if request_marker()?.as_ref()!=Some(&v){return Err("linux_update_request_expired_or_changed".into());}
        return Ok(v["nonce"].as_str().map(str::to_string));
    }
    Err("linux_update_auth_failed".into())
}

// Startup reaches this boundary only after local model/runtime readiness.
// A replacement must remain nonassignable until the root installer commits.
pub(crate) fn wait_for_activation_v181(http:&Client,auth_client:&SupabaseAuthClient,auth:&mut LocalAuth,
    heartbeat:&ProductionHeartbeatV1,stop:&AtomicBool)->Result<(),String>{
    ensure_start_allowed_v181(false)?;
    let Some(marker)=read_marker(ACTIVATION)? else{return Ok(());};
    if marker["toVersion"].as_str()!=Some(env!("CARGO_PKG_VERSION")) {
        return Err("linux_update_activation_version_mismatch".into());
    }
    let mut offline=heartbeat.clone();
    offline.status="offline".into();
    offline.current_task_ids.clear();
    let status=send_heartbeat(http,auth_client,auth,&offline)?;
    if status!=200 { return Err(format!("linux_update_validation_heartbeat_http_{status}")); }
    println!("LINUX_UPDATE_HEALTHY={}",marker["nonce"].as_str().unwrap_or(""));
    loop {
        if stop.load(Ordering::Acquire){return Err("linux_update_validation_stopped".into());}
        match read_marker(ACTIVATION)? {
            None=>return Ok(()),
            Some(v) if v==marker=>{},
            Some(_)=>return Err("linux_update_activation_changed".into()),
        }
        thread::sleep(Duration::from_millis(500));
    }
}
