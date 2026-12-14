//! Executable authenticated control polling and durable signed snapshot store.
//! Development only. Callers must supply an approved origin/signer and existing
//! node identity; no automatic registration or production scheduling.
#![allow(dead_code)]
use super::node_control_v1::{self,LocalIntent,Snapshot};
use super::node_control_wire_v1::{ControlPoll,ControlReport,SignedControl};
use fs2::FileExt;
use reqwest::{blocking::Client,redirect::Policy,Url};
use serde_json::json;
use std::{fs::{self,File,OpenOptions},io::{Read,Write},path::{Path,PathBuf},
    time::{Duration,Instant,SystemTime,UNIX_EPOCH}};
const MAX_BODY:usize=64*1024;
fn now_ms()->Result<u64,String>{
    let n=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|"control_clock_invalid")?.as_millis();
    u64::try_from(n).map_err(|_|"control_clock_invalid".into())
}
fn hex(s:&str,n:usize)->bool{s.len()==n&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))}

pub struct ControlStore{
    root:PathBuf,_lock:File,hardware_id:String,signer:String,
}
impl ControlStore{
    pub fn open(root:&Path,hardware_id:&str,approved_signer:&str)->Result<Self,String>{
        if !root.is_absolute()||!hex(hardware_id,64)||!approved_signer.strip_prefix("0x").is_some_and(|s|hex(s,40)){
            return Err("control_store_identity_invalid".into());
        }
        fs::create_dir_all(root).map_err(|_|"control_store_directory_failed")?;
        if fs::symlink_metadata(root).map_err(|_|"control_store_directory_failed")?.file_type().is_symlink(){
            return Err("control_store_symlink".into());
        }
        let p=root.join("control.lock");
        if fs::symlink_metadata(&p).is_ok_and(|m|m.file_type().is_symlink()){
            return Err("control_store_symlink".into());
        }
        let lock=OpenOptions::new().read(true).write(true).create(true).truncate(false).open(p)
            .map_err(|_|"control_store_lock_failed")?;
        FileExt::try_lock_exclusive(&lock).map_err(|_|"control_store_already_owned")?;
        Ok(Self{root:root.into(),_lock:lock,hardware_id:hardware_id.into(),signer:approved_signer.into()})
    }
    fn name(rev:u64)->String{format!("control-{rev:016}.json")}
    pub fn saved(&self)->Result<Option<Snapshot>,String>{
        let mut latest:Option<(u64,PathBuf)>=None;
        for e in fs::read_dir(&self.root).map_err(|_|"control_store_read_failed")?{
            let e=e.map_err(|_|"control_store_read_failed")?;
            let n=e.file_name().into_string().map_err(|_|"control_store_filename_invalid")?;
            if !n.ends_with(".json"){continue;}
            let rev=n.strip_prefix("control-").and_then(|s|s.strip_suffix(".json"))
                .and_then(|s|s.parse::<u64>().ok()).ok_or("control_store_filename_invalid")?;
            if n!=Self::name(rev)||!e.file_type().map_err(|_|"control_store_read_failed")?.is_file(){
                return Err("control_store_filename_invalid".into());
            }
            if latest.as_ref().map_or(true,|(r,_)|rev>*r){latest=Some((rev,e.path()));}
        }
        if let Some((rev,p))=latest{
            let mut data=Vec::new();
            File::open(p).map_err(|_|"control_store_read_failed")?.take((MAX_BODY+1) as u64)
                .read_to_end(&mut data).map_err(|_|"control_store_read_failed")?;
            if data.len()>MAX_BODY{return Err("control_store_record_too_large".into());}
            let signed:SignedControl=serde_json::from_slice(&data).map_err(|_|"control_store_record_invalid")?;
            let s=signed.verify_saved(&self.hardware_id,&self.signer)?;
            if s.revision!=rev{return Err("control_store_revision_mismatch".into());}
            Ok(Some(s))
        }else{Ok(None)}
    }
    fn persist(&self,signed:&SignedControl)->Result<(),String>{
        let next=signed.verify_saved(&self.hardware_id,&self.signer)?;
        let old=self.saved()?;
        node_control_v1::validate_verified_snapshot(&self.hardware_id,old.as_ref(),&next).map_err(str::to_string)?;
        if old.as_ref()==Some(&next){return Ok(());}
        let dst=self.root.join(Self::name(next.revision));
        if dst.exists(){return Err("control_store_target_exists".into());}
        let bytes=serde_json::to_vec(signed).map_err(|_|"control_store_encode")?;
        let tmp=self.root.join(format!(".{}.tmp",uuid::Uuid::new_v4()));
        let mut f=OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|_|"control_store_temp_open")?;
        f.write_all(&bytes).and_then(|_|f.sync_all()).map_err(|_|"control_store_write")?;
        drop(f);
        fs::rename(&tmp,&dst).map_err(|_|"control_store_commit")?;
        #[cfg(unix)]
        File::open(&self.root).and_then(|f|f.sync_all()).map_err(|_|"control_store_sync")?;
        Ok(())
    }
}
pub struct FreshControl{
    pub snapshot:Snapshot,
    maintenance_granted:bool,
    valid_until:Instant,
}
impl FreshControl{
    pub fn fresh(&self)->bool{Instant::now()<self.valid_until}
    pub fn maintenance_granted(&self)->bool{self.fresh()&&self.maintenance_granted}
}
pub struct ControlClient{http:Client,url:Url}
impl ControlClient{
    fn with_url(url:Url)->Result<Self,String>{
        let http=Client::builder().no_proxy().redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3)).timeout(Duration::from_secs(10))
            .build().map_err(|_|"control_http_client_failed")?;
        Ok(Self{http,url})
    }
    // Both origin and expected host must come from independently approved local
    // configuration, never a task, manifest URL, or server redirect.
    pub fn new_https(origin:&str,expected_host:&str)->Result<Self,String>{
        let base=Url::parse(origin).map_err(|_|"control_origin_invalid")?;
        if base.scheme()!="https"||base.host_str()!=Some(expected_host)||base.path()!="/"||
            !base.username().is_empty()||base.password().is_some()||base.query().is_some()||base.fragment().is_some(){
            return Err("control_origin_invalid".into());
        }
        Self::with_url(base.join("/v1/node/control/poll").map_err(|_|"control_origin_invalid")?)
    }
    // Development fixture only; never use real provider credentials.
    pub fn new_loopback_fixture(port:u16)->Result<Self,String>{
        if port==0||port==18081{return Err("control_fixture_port_invalid".into());}
        Self::with_url(Url::parse(&format!("http://127.0.0.1:{port}/v1/node/control/poll")).map_err(|_|"control_fixture_url")?)
    }
    pub(crate) fn request_auto_provision_v1(
        &self,store:&ControlStore,fresh:&FreshControl,
        wallet:&str,key:&str,bearer:&str,action:&str,
    )->Result<(),String>{
        use super::node_control_v1::{Mode,Operation};
        let s=&fresh.snapshot;
        let allowed=match action{
            "refresh"=>s.mode==Mode::Active&&s.operation==Operation::None,
            "resume"=>s.mode==Mode::Draining
                &&s.operation==Operation::RefreshModels
                &&fresh.maintenance_granted(),
            _=>false,
        };
        if !allowed||bearer.is_empty()||!fresh.fresh()
            ||store.saved()?.as_ref()!=Some(s){
            return Err("auto_provision_control_not_current".into());
        }
        let poll=ControlPoll{
            version:"node-control-poll-v1".into(),
            hardware_id:store.hardware_id.clone(),wallet:wallet.into(),
            nonce:uuid::Uuid::new_v4().simple().to_string(),
            known_revision:Some(s.revision),local_intent:"running".into(),
            issued_at_ms:now_ms()?,
        };
        let message=poll.auto_provision_message_v1(action)?;
        let signature=super::result_signing::sign_eip191_message_v1(&message,key)?;
        let url=self.url.join("/v1/node/control/auto-provision")
            .map_err(|_|"auto_provision_url_invalid")?;
        let response=self.http.post(url).bearer_auth(bearer)
            .json(&json!({"poll":poll,"action":action,"signature":signature}))
            .send().map_err(|_|"auto_provision_request_failed")?;
        if response.status().as_u16()!=200{
            return Err(format!("auto_provision_http_{}",response.status().as_u16()));
        }
        let mut bytes=Vec::new();
        response.take((MAX_BODY+1) as u64).read_to_end(&mut bytes)
            .map_err(|_|"auto_provision_response_failed")?;
        if bytes.len()>MAX_BODY{
            return Err("auto_provision_response_too_large".into());
        }
        let ack:serde_json::Value=serde_json::from_slice(&bytes)
            .map_err(|_|"auto_provision_ack_invalid")?;
        if ack["ok"].as_bool()!=Some(true)
            ||ack["action"].as_str()!=Some(action)
            ||ack["expectedRevision"].as_u64()!=Some(s.revision)
            ||!ack["commandId"].as_str().is_some_and(|v|hex(v,32)){
            return Err("auto_provision_ack_mismatch".into());
        }
        // Acknowledgement is not execution permission.
        // The dispatcher must obtain a fresh signed snapshot.
        Ok(())
    }

    pub fn report(&self,store:&ControlStore,fresh:&FreshControl,
        wallet:&str,key:&str,bearer:&str,intent:LocalIntent,
        outcome:&str,model:&str,runtime_sha:&str)->Result<(),String>{
        if bearer.is_empty() || !fresh.fresh()
            || store.saved()?.as_ref()!=Some(&fresh.snapshot){
            return Err("control_report_snapshot_not_current".into());
        }
        if outcome=="started" && (intent!=LocalIntent::Running
            || !fresh.maintenance_granted()){
            return Err("control_maintenance_grant_required".into());
        }
        let report=ControlReport{
            version:"node-control-report-v1".into(),
            hardware_id:store.hardware_id.clone(),wallet:wallet.into(),
            revision:fresh.snapshot.revision,command_id:fresh.snapshot.command_id.clone(),
            local_intent:match intent{LocalIntent::Running=>"running",
                LocalIntent::UserStopped=>"user_stopped"}.into(),
            outcome:outcome.into(),model_id:model.into(),runtime_sha256:runtime_sha.into(),
            nonce:uuid::Uuid::new_v4().simple().to_string(),issued_at_ms:now_ms()?,
        };
        let signature=report.sign(key)?;
        let url=self.url.join("/v1/node/control/report").map_err(|_|"control_report_url")?;
        let response=self.http.post(url).bearer_auth(bearer)
            .json(&json!({"report":report,"signature":signature}))
            .send().map_err(|_|"control_report_request_failed")?;
        if !response.status().is_success(){return Err(format!("control_report_http_{}",response.status().as_u16()));}
        let mut data=Vec::new();
        response.take((MAX_BODY+1) as u64).read_to_end(&mut data)
            .map_err(|_|"control_report_read_failed")?;
        if data.len()>MAX_BODY{return Err("control_report_response_too_large".into());}
        let ack:serde_json::Value=serde_json::from_slice(&data).map_err(|_|"control_report_ack_invalid")?;
        validate_report_ack_v1(&ack,fresh.snapshot.revision,outcome)?;
        if !fresh.fresh(){return Err("control_report_grant_expired".into());}
        Ok(())
    }
    pub fn poll(&self,store:&ControlStore,wallet:&str,key:&str,bearer:&str,intent:LocalIntent)
        ->Result<FreshControl,String>{
        if bearer.is_empty(){return Err("control_auth_missing".into());}
        let previous=store.saved()?;
        let poll=ControlPoll{version:"node-control-poll-v1".into(),hardware_id:store.hardware_id.clone(),
            wallet:wallet.into(),nonce:uuid::Uuid::new_v4().simple().to_string(),
            known_revision:previous.as_ref().map(|s|s.revision),
            local_intent:match intent{LocalIntent::Running=>"running",LocalIntent::UserStopped=>"user_stopped"}.into(),
            issued_at_ms:now_ms()?};
        let sig=poll.sign(key)?;
        let response=self.http.post(self.url.clone()).bearer_auth(bearer)
            .json(&json!({"poll":poll,"signature":sig})).send().map_err(|_|"control_poll_failed")?;
        if !response.status().is_success(){return Err(format!("control_poll_http_{}",response.status().as_u16()));}
        let mut data=Vec::new();
        response.take((MAX_BODY+1) as u64).read_to_end(&mut data).map_err(|_|"control_poll_read_failed")?;
        if data.len()>MAX_BODY{return Err("control_poll_body_too_large".into());}
        let signed:SignedControl=serde_json::from_slice(&data).map_err(|_|"control_poll_json_invalid")?;
        let (snapshot,ttl)=signed.verify_poll_response(&store.hardware_id,&poll.nonce,previous.as_ref(),
            now_ms()?,&store.signer)?;
        let valid_until=Instant::now()+Duration::from_millis(ttl);
        // Persistence precedes any side effect. A saved record alone is stale.
        store.persist(&signed)?;
        Ok(FreshControl{snapshot,maintenance_granted:signed.snapshot.maintenance_granted,valid_until})
    }
}
fn validate_report_ack_v1(ack:&serde_json::Value,revision:u64,
    outcome:&str)->Result<(),String>{
    if ack["ok"].as_bool()!=Some(true)
        || ack["revision"].as_u64()!=Some(revision)
        || ack["outcome"].as_str()!=Some(outcome)
        || ack["duplicate"].as_bool().is_none(){
        return Err("control_report_ack_mismatch".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    use super::super::{node_control_v1::{Mode,Operation},node_control_wire_v1::ControlWire,
        result_signing::{sign_eip191_message_v1,recover_eip191_signer_v1}};
    use std::{io::{BufRead,BufReader},net::TcpListener,thread};
    const KEY:&str="0000000000000000000000000000000000000000000000000000000000000001";
    const WALLET:&str="0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    fn serve(mode:&'static str,revision:u64,epoch:u64,wrong_nonce:bool)->(u16,thread::JoinHandle<()>){
        let l=TcpListener::bind(("127.0.0.1",0)).unwrap();
        let port=l.local_addr().unwrap().port();
        let t=thread::spawn(move||{
            let (mut socket,_)=l.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut b=BufReader::new(&mut socket);
            let mut line=String::new();
            b.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/node/control/poll "));
            let mut length=0usize;let mut auth=false;
            loop{
                line.clear();assert_ne!(b.read_line(&mut line).unwrap(),0);
                if line.trim().is_empty(){break;}
                if let Some((k,v))=line.split_once(':'){
                    if k.eq_ignore_ascii_case("content-length"){length=v.trim().parse().unwrap();}
                    if k.eq_ignore_ascii_case("authorization"){auth=v.trim()=="Bearer fixture";}
                }
            }
            assert!(auth);assert!(length<MAX_BODY);
            let mut raw=vec![0;length];b.read_exact(&mut raw).unwrap();drop(b);
            let v:serde_json::Value=serde_json::from_slice(&raw).unwrap();
            let p:ControlPoll=serde_json::from_value(v["poll"].clone()).unwrap();
            assert_eq!(recover_eip191_signer_v1(&p.message().unwrap(),v["signature"].as_str().unwrap()).unwrap(),WALLET);
            let now=now_ms().unwrap();
            let w=ControlWire{version:"node-control-snapshot-v1".into(),hardware_id:p.hardware_id,
                revision,lease_epoch:epoch,mode:mode.into(),operation:"none".into(),
                command_id:Some(format!("{revision:032x}")),maintenance_granted:false,
                request_nonce:if wrong_nonce{"f".repeat(32)}else{p.nonce},
                issued_at_ms:now,expires_at_ms:now+30_000};
            let signature=sign_eip191_message_v1(&w.message().unwrap(),KEY).unwrap();
            let data=serde_json::to_vec(&SignedControl{snapshot:w,signature}).unwrap();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",data.len()).unwrap();
            socket.write_all(&data).unwrap();
        });
        (port,t)
    }
    #[test]fn http_snapshot_persists_and_rejects_replay(){
        let dir=std::env::temp_dir().join(format!("swarm-control-{}",uuid::Uuid::new_v4()));
        let hw="a".repeat(64);
        {
            let store=ControlStore::open(&dir,&hw,WALLET).unwrap();
            let (p,t)=serve("active",1,0,false);
            let c=ControlClient::new_loopback_fixture(p).unwrap().poll(&store,WALLET,KEY,"fixture",LocalIntent::Running).unwrap();
            t.join().unwrap();assert!(c.fresh());assert_eq!(c.snapshot.mode,Mode::Active);
            let (p,t)=serve("quarantined",2,1,false);
            let q=ControlClient::new_loopback_fixture(p).unwrap().poll(&store,WALLET,KEY,"fixture",LocalIntent::Running).unwrap();
            t.join().unwrap();assert_eq!(q.snapshot.mode,Mode::Quarantined);
            let (p,t)=serve("active",1,0,false);
            assert!(ControlClient::new_loopback_fixture(p).unwrap().poll(&store,WALLET,KEY,"fixture",LocalIntent::Running).is_err());
            t.join().unwrap();
            let (p,t)=serve("active",3,1,true);
            assert!(ControlClient::new_loopback_fixture(p).unwrap().poll(&store,WALLET,KEY,"fixture",LocalIntent::Running).is_err());
            t.join().unwrap();assert_eq!(store.saved().unwrap().unwrap().revision,2);
        }
        {
            let store=ControlStore::open(&dir,&hw,WALLET).unwrap();
            let s=store.saved().unwrap().unwrap();
            assert_eq!(s.mode,Mode::Quarantined);assert_eq!(s.operation,Operation::None);
            fs::write(dir.join(ControlStore::name(2)),b"corrupt").unwrap();
            assert!(store.saved().is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]fn report_requires_exact_transactional_ack(){
        let good=json!({"ok":true,"duplicate":false,"revision":7,"outcome":"started"});
        assert!(validate_report_ack_v1(&good,7,"started").is_ok());
        assert!(validate_report_ack_v1(&good,8,"started").is_err());
        assert!(validate_report_ack_v1(&good,7,"succeeded").is_err());
        assert!(validate_report_ack_v1(&json!({"ok":true}),7,"started").is_err());
    }
    #[test]fn origin_is_not_redirectable_or_task_selected(){
        assert!(ControlClient::new_https("http://api.edgeswarm.io/","api.edgeswarm.io").is_err());
        assert!(ControlClient::new_https("https://other.invalid/","api.edgeswarm.io").is_err());
        assert!(ControlClient::new_https("https://api.edgeswarm.io/","api.edgeswarm.io").is_ok());
    }
}
