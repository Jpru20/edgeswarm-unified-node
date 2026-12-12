//! Exact signed cancel poll/directive; shares the existing control signer
//! and provider wallet. No request may supply its own trust anchor.
use super::{node_control_wire_v1::AttemptBinding,result_signing::{sign_eip191_message_v1,recover_eip191_signer_v1}};
use serde::{Deserialize,Serialize};
use std::time::{SystemTime,UNIX_EPOCH};
const TTL:u64=10_000;
const MAX:u64=9_007_199_254_740_991;
fn hex(s:&str,n:usize)->bool{s.len()==n&&s.bytes().all(|b|b.is_ascii_digit()||b"abcdef".contains(&b))}
fn id(s:&str)->bool{!s.is_empty()&&s.len()<=160&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b"._:/-".contains(&b))}
pub(crate) fn wallet(s:&str)->bool{s.strip_prefix("0x").is_some_and(|x|hex(x,40))}
pub(crate) fn now_ms()->Result<u64,String>{
    let n=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_|"cancel_poll_clock_invalid")?.as_millis();
    u64::try_from(n).map_err(|_|"cancel_poll_clock_invalid".into())
}
fn fields(b:&AttemptBinding)->Result<String,String>{
    b.validate()?;
    Ok(format!("{}\n{}\n{}\n{}\n{}\n{}\n{}",b.version,b.task_id,b.hardware_id,b.model_id,b.attempt_version,b.lease_epoch,b.lease_id))
}
#[derive(Clone,Debug,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub(crate) struct CancelPoll{
    pub version:String,pub binding:AttemptBinding,pub execution_id:String,pub nonce:String,pub issued_at_ms:u64,
}
impl CancelPoll{
    pub fn new(binding:&AttemptBinding,execution_id:&str)->Result<Self,String>{
        let p=Self{version:"node-control-cancel-poll-v1".into(),binding:binding.clone(),execution_id:execution_id.into(),
            nonce:uuid::Uuid::new_v4().simple().to_string(),issued_at_ms:now_ms()?};
        p.message()?;Ok(p)
    }
    pub fn message(&self)->Result<String,String>{
        if self.version!="node-control-cancel-poll-v1"||!id(&self.execution_id)||!hex(&self.nonce,32)
            ||!(1..=MAX).contains(&self.issued_at_ms){return Err("cancel_poll_invalid".into());}
        Ok(format!("swarm-node-cancel-poll-v1\n{}\n{}\n{}\n{}\n{}",self.version,fields(&self.binding)?,self.execution_id,self.nonce,self.issued_at_ms))
    }
    pub fn sign(&self,key:&str)->Result<String,String>{sign_eip191_message_v1(&self.message()?,key)}
}
#[derive(Clone,Debug,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub(crate) struct CancelDirective{
    pub version:String,pub binding:AttemptBinding,pub execution_id:String,pub request_nonce:String,
    pub issued_at_ms:u64,pub expires_at_ms:u64,pub action:String,pub request_id:Option<String>,
}
#[derive(Debug,Eq,PartialEq)]
pub(crate) enum Action{Continue,Cancel(String),Fenced}
impl CancelDirective{
    pub fn message(&self)->Result<String,String>{
        if self.version!="node-control-cancel-directive-v1"||!id(&self.execution_id)||!hex(&self.request_nonce,32)
            ||!(1..=MAX).contains(&self.issued_at_ms)||self.expires_at_ms>MAX
            ||self.expires_at_ms.checked_sub(self.issued_at_ms).map_or(true,|n|n==0||n>TTL)
            ||!matches!(self.action.as_str(),"continue"|"cancel"|"fenced")
            ||(if self.action=="cancel"{!self.request_id.as_deref().is_some_and(|x|hex(x,32))}else{self.request_id.is_some()}){
            return Err("cancel_directive_invalid".into());
        }
        Ok(format!("swarm-node-cancel-directive-v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",self.version,fields(&self.binding)?,
            self.execution_id,self.request_nonce,self.issued_at_ms,self.expires_at_ms,self.action,self.request_id.as_deref().unwrap_or("-")))
    }
}
#[derive(Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub(crate) struct SignedCancelDirective{pub directive:CancelDirective,pub signature:String}
impl SignedCancelDirective{
    pub fn verify(&self,p:&CancelPoll,now:u64,approved_signer:&str)->Result<Action,String>{
        p.message()?;
        let d=&self.directive;
        let msg=d.message()?;
        if !wallet(approved_signer)||!self.signature.strip_prefix("0x").is_some_and(|x|hex(x,130))
            ||recover_eip191_signer_v1(&msg,&self.signature)?!=approved_signer{
            return Err("cancel_directive_signer_mismatch".into());
        }
        if d.binding!=p.binding||d.execution_id!=p.execution_id||d.request_nonce!=p.nonce
            ||d.issued_at_ms< p.issued_at_ms.saturating_sub(5_000)
            ||d.issued_at_ms>now.saturating_add(5_000)||d.expires_at_ms<=now
            ||now.saturating_sub(p.issued_at_ms)>TTL{
            return Err("cancel_directive_stale_or_unbound".into());
        }
        Ok(match d.action.as_str(){
            "continue"=>Action::Continue,"cancel"=>Action::Cancel(d.request_id.clone().ok_or("cancel_directive_request_missing")?),
            _=>Action::Fenced
        })
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    const KEY:&str="0000000000000000000000000000000000000000000000000000000000000002";
    const SERVER:&str="0x2b5ad5c4795c026514f8317c7a215e218dccd6cf";
    fn poll()->CancelPoll{CancelPoll{version:"node-control-cancel-poll-v1".into(),binding:AttemptBinding{
        version:"node-control-attempt-v1".into(),task_id:"9007199254740993".into(),hardware_id:"a".repeat(64),model_id:"qwen2.5:3b".into(),
        attempt_version:1,lease_epoch:0,lease_id:"01234567-89ab-4cde-8fab-0123456789ab".into()},
        execution_id:"ctl-test".into(),nonce:"b".repeat(32),issued_at_ms:100_000}}
    fn directive(p:&CancelPoll)->SignedCancelDirective{
        let d=CancelDirective{version:"node-control-cancel-directive-v1".into(),binding:p.binding.clone(),
            execution_id:p.execution_id.clone(),request_nonce:p.nonce.clone(),issued_at_ms:100_100,expires_at_ms:110_100,
            action:"cancel".into(),request_id:Some("c".repeat(32))};
        let signature=sign_eip191_message_v1(&d.message().unwrap(),KEY).unwrap();
        SignedCancelDirective{directive:d,signature}
    }
    #[test]fn exact_signed_cancel_directive(){
        let p=poll();let d=directive(&p);
        assert_eq!(d.verify(&p,100_200,SERVER).unwrap(),Action::Cancel("c".repeat(32)));
        assert!(d.verify(&p,110_100,SERVER).is_err());
        assert!(d.verify(&p,100_200,&format!("0x{}","f".repeat(40))).is_err());
        let mut other=p.clone();other.nonce="d".repeat(32);assert!(d.verify(&other,100_200,SERVER).is_err());
        other=p.clone();other.binding.attempt_version=2;assert!(d.verify(&other,100_200,SERVER).is_err());
        other=p.clone();other.execution_id="other".into();assert!(d.verify(&other,100_200,SERVER).is_err());
        let mut bad=directive(&p);bad.directive.action="fenced".into();bad.directive.request_id=None;
        assert!(bad.verify(&p,100_200,SERVER).is_err());
        println!("NATIVE_CANCEL_DIRECTIVE_EXACT_SIGNER_NONCE_LEASE_AND_EXPIRY=PASS");
    }
}
