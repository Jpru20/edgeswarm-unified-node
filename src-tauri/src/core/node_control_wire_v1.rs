//! Shared signed control/attempt wire contract (development gate).
//! The caller supplies existing authenticated identity and the approved server
//! signer. This module never accepts a signature as a substitute for a lease,
//! trust, funding, operator authorization or device-ownership check.
#![allow(dead_code)]

use super::node_control_v1::{self,Mode,Operation,Snapshot};
use super::result_signing::{sign_eip191_message_v1,recover_eip191_signer_v1};
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};

const MAX_INT:u64=9_007_199_254_740_991;
const MAX_TTL:u64=30_000;

fn hex(s:&str,n:usize)->bool{
    s.len()==n && s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))
}
fn safe_id(s:&str,max:usize)->bool{
    !s.is_empty() && s.len()<=max && s.bytes().all(|b|b.is_ascii_alphanumeric()||b"._:/-".contains(&b))
}
fn task_id(s:&str)->bool{
    s.len()<=19 && !s.starts_with('0') && s.bytes().all(|b|b.is_ascii_digit())
        && s.parse::<i64>().map_or(false,|n|n>0)
}
fn uuid4(s:&str)->bool{
    let b=s.as_bytes();
    if b.len()!=36 || b[8]!=b'-'||b[13]!=b'-'||b[18]!=b'-'||b[23]!=b'-'||b[14]!=b'4'||
       !b"89ab".contains(&b[19]){return false;}
    b.iter().enumerate().all(|(i,&c)|[8,13,18,23].contains(&i)||c.is_ascii_digit()||(b'a'..=b'f').contains(&c))
}
fn wallet(s:&str)->bool{s.strip_prefix("0x").is_some_and(|x|hex(x,40))}
fn signature(s:&str)->bool{s.strip_prefix("0x").is_some_and(|x|hex(x,130))}
fn signer(message:&str,sig:&str,expected:&str)->Result<(),String>{
    // Validate bytes before passing into the existing hex decoder.
    if !signature(sig)||!wallet(expected){return Err("wire_signature_format_invalid".into());}
    if recover_eip191_signer_v1(message,sig)?!=expected{return Err("wire_signer_mismatch".into());}
    Ok(())
}
pub fn digest(payload:&[u8])->String{
    Sha256::digest(payload).iter().map(|b|format!("{b:02x}")).collect()
}

#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct AttemptBinding{
    pub version:String,
    pub task_id:String,
    pub hardware_id:String,
    pub model_id:String,
    pub attempt_version:u64,
    pub lease_epoch:u64,
    pub lease_id:String,
}
impl AttemptBinding{
    pub fn validate(&self)->Result<(),String>{
        if self.version!="node-control-attempt-v1"||!task_id(&self.task_id)||!hex(&self.hardware_id,64)||
            !safe_id(&self.model_id,128)||!(1..=MAX_INT).contains(&self.attempt_version)||
            self.lease_epoch>MAX_INT||!uuid4(&self.lease_id){return Err("attempt_binding_invalid".into());}
        Ok(())
    }
    pub fn for_task(&self,task:&str,hardware:&str,model:&str)->Result<(),String>{
        self.validate()?;
        if self.task_id!=task||self.hardware_id!=hardware||self.model_id!=model{
            return Err("attempt_binding_wrong_assignment".into());
        }
        Ok(())
    }
}

#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct AttemptEvent{
    pub binding:AttemptBinding,
    pub event:String,
    pub execution_id:String,
    pub sequence:u64,
    pub payload_sha256:String,
}
impl AttemptEvent{
    pub fn message(&self)->Result<String,String>{
        self.binding.validate()?;
        if !matches!(self.event.as_str(),"generation.started"|"generation.progress"|"stream.frame"|"search.claim"|"result.submit"|"cancel.ack")
            ||!safe_id(&self.execution_id,160)||!(1..=MAX_INT).contains(&self.sequence)||!hex(&self.payload_sha256,64){
            return Err("attempt_event_invalid".into());
        }
        let b=&self.binding;
        Ok(format!("swarm-node-attempt-event-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            b.version,b.task_id,b.hardware_id,b.model_id,b.attempt_version,b.lease_epoch,b.lease_id,
            self.event,self.execution_id,self.sequence,self.payload_sha256))
    }
    pub fn sign(&self,payload:&[u8],private_key:&str)->Result<String,String>{
        if digest(payload)!=self.payload_sha256{return Err("attempt_payload_hash_mismatch".into());}
        sign_eip191_message_v1(&self.message()?,private_key)
    }
    pub fn verify(&self,payload:&[u8],sig:&str,expected_wallet:&str)->Result<(),String>{
        if digest(payload)!=self.payload_sha256{return Err("attempt_payload_hash_mismatch".into());}
        signer(&self.message()?,sig,expected_wallet)
    }
}

#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct ControlPoll{
    pub version:String,
    pub hardware_id:String,
    pub wallet:String,
    pub nonce:String,
    pub known_revision:Option<u64>,
    pub local_intent:String,
    pub issued_at_ms:u64,
}
impl ControlPoll{
    pub fn message(&self)->Result<String,String>{
        if self.version!="node-control-poll-v1"||!hex(&self.hardware_id,64)||!wallet(&self.wallet)||
            !hex(&self.nonce,32)||self.known_revision.is_some_and(|n|n>MAX_INT)||
            !matches!(self.local_intent.as_str(),"running"|"user_stopped")||
            !(1..=MAX_INT).contains(&self.issued_at_ms){
            return Err("control_poll_invalid".into());
        }
        Ok(format!("swarm-node-control-poll-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.version,self.hardware_id,self.wallet,self.nonce,
            self.known_revision.map(|x|x.to_string()).unwrap_or_else(||"-".into()),
            self.local_intent,self.issued_at_ms))
    }
    pub(crate) fn auto_provision_message_v1(
        &self,action:&str,
    )->Result<String,String>{
        if !matches!(action,"refresh"|"resume")
            ||self.local_intent!="running"
            ||self.known_revision.unwrap_or(0)==0{
            return Err("auto_provision_request_invalid".into());
        }
        Ok(format!("swarm-node-auto-provision-v1\n{action}\n{}",
            self.message()?))
    }

    pub fn sign(&self,key:&str)->Result<String,String>{
        sign_eip191_message_v1(&self.message()?,key)
    }
}

#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct ControlWire{
    pub version:String,
    pub hardware_id:String,
    pub revision:u64,
    pub lease_epoch:u64,
    pub mode:String,
    pub operation:String,
    pub command_id:Option<String>,
    pub maintenance_granted:bool,
    pub request_nonce:String,
    pub issued_at_ms:u64,
    pub expires_at_ms:u64,
}
impl ControlWire{
    pub fn snapshot(&self)->Result<Snapshot,String>{
        let mode=match self.mode.as_str(){
            "active"=>Mode::Active,"draining"=>Mode::Draining,"suspended"=>Mode::Suspended,
            "quarantined"=>Mode::Quarantined,_=>return Err("control_mode_invalid".into())
        };
        let operation=match self.operation.as_str(){
            "none"=>Operation::None,"refresh_models"=>Operation::RefreshModels,
            "restart_worker"=>Operation::RestartWorker,_=>return Err("control_operation_invalid".into())
        };
        let s=Snapshot{hardware_id:self.hardware_id.clone(),revision:self.revision,
            lease_epoch:self.lease_epoch,mode,operation,command_id:self.command_id.clone()};
        node_control_v1::validate_verified_snapshot(&self.hardware_id,None,&s).map_err(str::to_string)?;
        Ok(s)
    }
    pub fn message(&self)->Result<String,String>{
        self.snapshot()?;
        if self.version!="node-control-snapshot-v1"||!hex(&self.request_nonce,32)||
            (self.maintenance_granted && (!matches!(self.mode.as_str(),"draining"|"suspended")||self.operation=="none"))||
            self.issued_at_ms==0||self.expires_at_ms>MAX_INT||
            self.expires_at_ms.checked_sub(self.issued_at_ms).map_or(true,|ttl|ttl==0||ttl>MAX_TTL){
            return Err("control_snapshot_wire_invalid".into());
        }
        Ok(format!("swarm-node-control-snapshot-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.version,self.hardware_id,self.revision,self.lease_epoch,self.mode,self.operation,
            self.command_id.as_deref().unwrap_or("-"),self.maintenance_granted,self.request_nonce,self.issued_at_ms,self.expires_at_ms))
    }
}
#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct SignedControl{
    pub snapshot:ControlWire,
    pub signature:String,
}
impl SignedControl{
    // Saved records authenticate durable state but NEVER establish freshness.
    // Always use control_fresh=false after loading from disk.
    pub fn verify_saved(&self,hardware:&str,approved_server_signer:&str)->Result<Snapshot,String>{
        signer(&self.snapshot.message()?,&self.signature,approved_server_signer)?;
        let s=self.snapshot.snapshot()?;
        node_control_v1::validate_verified_snapshot(hardware,None,&s).map_err(str::to_string)?;
        Ok(s)
    }
    pub fn verify_poll_response(&self,hardware:&str,nonce:&str,previous:Option<&Snapshot>,
        now_ms:u64,approved_server_signer:&str)->Result<(Snapshot,u64),String>{
        let s=self.verify_saved(hardware,approved_server_signer)?;
        if self.snapshot.request_nonce!=nonce||!hex(nonce,32)||
            self.snapshot.issued_at_ms>now_ms.saturating_add(5_000)||
            self.snapshot.expires_at_ms<=now_ms{
            return Err("control_response_stale_or_unbound".into());
        }
        node_control_v1::validate_verified_snapshot(hardware,previous,&s).map_err(str::to_string)?;
        // Use this remaining TTL with a monotonic timer, capped at MAX_TTL.
        Ok((s,(self.snapshot.expires_at_ms-now_ms).min(MAX_TTL)))
    }
}

#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct ControlReport {
    pub version:String,
    pub hardware_id:String,
    pub wallet:String,
    pub revision:u64,
    pub command_id:Option<String>,
    pub local_intent:String,
    pub outcome:String,
    pub model_id:String,
    pub runtime_sha256:String,
    pub nonce:String,
    pub issued_at_ms:u64,
}

impl ControlReport {
    pub fn message(&self)->Result<String,String>{
        if self.version!="node-control-report-v1" || !hex(&self.hardware_id,64)
            || !wallet(&self.wallet) || self.revision>MAX_INT
            || (self.revision==0 && self.command_id.is_some())
            || (self.revision>0 && !self.command_id.as_deref().is_some_and(|s|hex(s,32)))
            || !matches!(self.local_intent.as_str(),"running"|"user_stopped")
            || !matches!(self.outcome.as_str(),"received"|"started"|"succeeded"|"failed"|"ready")
            || !safe_id(&self.model_id,128) || !hex(&self.runtime_sha256,64)
            || !hex(&self.nonce,32) || !(1..=MAX_INT).contains(&self.issued_at_ms){
            return Err("control_report_invalid".into());
        }
        Ok(format!("swarm-node-control-report-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.version,self.hardware_id,self.wallet,self.revision,
            self.command_id.as_deref().unwrap_or("-"),self.local_intent,
            self.outcome,self.model_id,self.runtime_sha256,self.nonce,self.issued_at_ms))
    }
    pub fn sign(&self,key:&str)->Result<String,String>{
        let message=self.message()?;
        let signature=sign_eip191_message_v1(&message,key)?;
        signer(&message,&signature,&self.wallet)?;
        Ok(signature)
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    const KEY:&str="0000000000000000000000000000000000000000000000000000000000000001";
    const WALLET:&str="0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    fn binding()->AttemptBinding{
        AttemptBinding{version:"node-control-attempt-v1".into(),task_id:"9007199254740993".into(),
            hardware_id:"a".repeat(64),model_id:"qwen4-35b-a3b".into(),attempt_version:2,
            lease_epoch:1,lease_id:"01234567-89ab-4cde-8fab-0123456789ab".into()}
    }
    #[test]fn event_exact_binding_and_payload(){
        let payload=b"51";
        let e=AttemptEvent{binding:binding(),event:"result.submit".into(),execution_id:"execution-1".into(),
            sequence:3,payload_sha256:digest(payload)};
        let expected=format!("swarm-node-attempt-event-v1\nnode-control-attempt-v1\n9007199254740993\n{}\nqwen4-35b-a3b\n2\n1\n01234567-89ab-4cde-8fab-0123456789ab\nresult.submit\nexecution-1\n3\n{}","a".repeat(64),digest(payload));
        assert_eq!(e.message().unwrap(),expected);
        let sig=e.sign(payload,KEY).unwrap();
        assert!(e.verify(payload,&sig,WALLET).is_ok());
        assert!(e.verify(b"52",&sig,WALLET).is_err());
        let mut old=e.clone();old.binding.attempt_version=1;
        assert!(old.verify(payload,&sig,WALLET).is_err());
        let mut wrong=e.clone();wrong.binding.lease_id="01234567-89ab-4cde-8fab-0123456789ac".into();
        assert!(wrong.verify(payload,&sig,WALLET).is_err());
        assert!(e.verify(payload,&sig,&format!("0x{}","0".repeat(40))).is_err());
    }
    #[test]fn reject_noncanonical_fields(){
        let mut b=binding();b.task_id="01".into();assert!(b.validate().is_err());
        b=binding();b.model_id="bad\nmodel".into();assert!(b.validate().is_err());
        b=binding();b.lease_id="01234567-89ab-3cde-8fab-0123456789ab".into();assert!(b.validate().is_err());
        assert!(binding().for_task("9007199254740993",&"b".repeat(64),"qwen4-35b-a3b").is_err());
    }
    fn control(mode:&str,rev:u64,epoch:u64)->SignedControl{
        let w=ControlWire{version:"node-control-snapshot-v1".into(),hardware_id:"a".repeat(64),
            revision:rev,lease_epoch:epoch,mode:mode.into(),operation:"none".into(),
            command_id:Some(format!("{rev:032x}")),maintenance_granted:false,request_nonce:"b".repeat(32),
            issued_at_ms:100_000,expires_at_ms:130_000};
        let sig=sign_eip191_message_v1(&w.message().unwrap(),KEY).unwrap();
        SignedControl{snapshot:w,signature:sig}
    }
    #[test]fn control_nonce_expiry_and_quarantine_replay(){
        let a=control("active",1,0);let q=control("quarantined",2,1);
        let (old,ttl)=a.verify_poll_response(&"a".repeat(64),&"b".repeat(32),None,100_000,WALLET).unwrap();
        assert_eq!(ttl,30_000);
        let (blocked,_)=q.verify_poll_response(&"a".repeat(64),&"b".repeat(32),Some(&old),100_001,WALLET).unwrap();
        assert!(a.verify_poll_response(&"a".repeat(64),&"b".repeat(32),Some(&blocked),100_002,WALLET).is_err());
        assert!(q.verify_poll_response(&"a".repeat(64),&"c".repeat(32),None,100_001,WALLET).is_err());
        assert!(q.verify_poll_response(&"a".repeat(64),&"b".repeat(32),None,130_000,WALLET).is_err());
        assert_eq!(q.verify_saved(&"a".repeat(64),WALLET).unwrap().mode,Mode::Quarantined);
    }
    #[test]fn report_matches_backend_canonical_contract(){
        let mut r=ControlReport{version:"node-control-report-v1".into(),
            hardware_id:"a".repeat(64),wallet:WALLET.into(),revision:7,
            command_id:Some("c".repeat(32)),local_intent:"running".into(),
            outcome:"started".into(),model_id:"qwen2.5:7b".into(),
            runtime_sha256:"d".repeat(64),nonce:"e".repeat(32),issued_at_ms:100_000};
        let expected=format!("swarm-node-control-report-v1\nnode-control-report-v1\n{}\n{}\n7\n{}\nrunning\nstarted\nqwen2.5:7b\n{}\n{}\n100000",
            "a".repeat(64),WALLET,"c".repeat(32),"d".repeat(64),"e".repeat(32));
        assert_eq!(r.message().unwrap(),expected);
        assert!(signer(&expected,&r.sign(KEY).unwrap(),WALLET).is_ok());
        assert_eq!(expected.lines().count(),12);
        assert_eq!(digest(expected.as_bytes()),
            "e485d164975e0577897040b061397512ba1314b697b582b9c2e1cde063bfc9aa");
        r.command_id=None;
        assert!(r.message().is_err());
    }
    #[test]fn poll_message_is_domain_separated(){
        let p=ControlPoll{version:"node-control-poll-v1".into(),hardware_id:"a".repeat(64),wallet:WALLET.into(),
            nonce:"b".repeat(32),known_revision:Some(2),local_intent:"user_stopped".into(),issued_at_ms:100_000};
        assert_eq!(p.message().unwrap(),format!("swarm-node-control-poll-v1\nnode-control-poll-v1\n{}\n{}\n{}\n2\nuser_stopped\n100000","a".repeat(64),WALLET,"b".repeat(32)));
        assert!(signer(&p.message().unwrap(),&p.sign(KEY).unwrap(),WALLET).is_ok());
    }
}
