//! Exact-attempt cancellation registry for the shared worker supervisor.
//! The caller verifies the signed cancellation directive first. This module
//! cannot itself authorize a remote cancellation or settle a task.
#![allow(dead_code)]
use super::node_control_wire_v1::AttemptBinding;
use std::{collections::BTreeMap,sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}}};
#[derive(Clone)]
pub struct CancelToken(Arc<AtomicBool>);
impl CancelToken{pub fn cancelled(&self)->bool{self.0.load(Ordering::Acquire)}}
struct Entry{binding:AttemptBinding,token:CancelToken}
#[derive(Default)]
struct State{entries:BTreeMap<String,Entry>,admission_closed:bool}
#[derive(Default)]
pub struct ActiveAttempts{state:Mutex<State>}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub enum CancelAction{AbortExactRequest,StopDedicatedWorker,FenceAndDrain}
impl ActiveAttempts{
    pub fn register(&self,binding:AttemptBinding)->Result<CancelToken,String>{
        binding.validate()?;
        let mut state=self.state.lock().map_err(|_|"attempt_registry_poisoned")?;
        if state.admission_closed{return Err("worker_admission_closed".into());}
        let e=&mut state.entries;
        if e.contains_key(&binding.task_id){return Err("attempt_already_registered".into());}
        let token=CancelToken(Arc::new(AtomicBool::new(false)));
        e.insert(binding.task_id.clone(),Entry{binding,token:token.clone()});
        Ok(token)
    }
    pub fn cancel_exact(&self,binding:&AttemptBinding,per_request_abort_certified:bool,
        dedicated_single_slot_worker:bool)->Result<CancelAction,String>{
        binding.validate()?;
        let mut state=self.state.lock().map_err(|_|"attempt_registry_poisoned")?;
        let active=state.entries.get(&binding.task_id).ok_or("cancel_attempt_not_local")?;
        if active.binding!=*binding{return Err("cancel_attempt_stale".into());}
        active.token.0.store(true,Ordering::Release);
        // The entire process may be stopped only if it is independently
        // certified/owned as a dedicated single-slot worker and no other work
        // is registered. Shared/uncertified engines drain instead.
        Ok(if per_request_abort_certified{CancelAction::AbortExactRequest}
            else if dedicated_single_slot_worker&&state.entries.len()==1{
                state.admission_closed=true;
                CancelAction::StopDedicatedWorker
            }
            else{CancelAction::FenceAndDrain})
    }
    pub fn finish(&self,binding:&AttemptBinding)->Result<(),String>{
        let mut state=self.state.lock().map_err(|_|"attempt_registry_poisoned")?;
        let e=&mut state.entries;
        if e.get(&binding.task_id).map_or(true,|x|x.binding!=*binding){
            return Err("finish_attempt_stale".into());
        }
        e.remove(&binding.task_id);
        Ok(())
    }
    // Called only by the owner after process cleanup and a verified restart.
    pub fn reopen_after_verified_restart(&self,ready_verified:bool)->Result<(),String>{
        let mut state=self.state.lock().map_err(|_|"attempt_registry_poisoned")?;
        if !ready_verified||!state.entries.is_empty(){return Err("worker_restart_not_verified".into());}
        state.admission_closed=false;
        Ok(())
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    fn b(id:&str)->AttemptBinding{AttemptBinding{version:"node-control-attempt-v1".into(),task_id:id.into(),
        hardware_id:"a".repeat(64),model_id:"qwen4-35b-a3b".into(),attempt_version:1,lease_epoch:0,
        lease_id:"01234567-89ab-4cde-8fab-0123456789ab".into()}}
    #[test]fn exact_cancellation_never_aborts_other_slot(){
        let a=ActiveAttempts::default();let b1=b("1");let b2=b("2");
        let t1=a.register(b1.clone()).unwrap();let t2=a.register(b2.clone()).unwrap();
        assert_eq!(a.cancel_exact(&b1,false,true).unwrap(),CancelAction::FenceAndDrain);
        assert!(t1.cancelled());assert!(!t2.cancelled());
        assert_eq!(a.cancel_exact(&b1,true,false).unwrap(),CancelAction::AbortExactRequest);
        a.finish(&b1).unwrap();
        let mut newer=b1.clone();newer.attempt_version=2;
        newer.lease_id="01234567-89ab-4cde-8fab-0123456789ac".into();
        let t3=a.register(newer.clone()).unwrap();
        assert!(a.cancel_exact(&b1,true,false).is_err());assert!(!t3.cancelled());
        a.finish(&b2).unwrap();
        assert_eq!(a.cancel_exact(&newer,false,true).unwrap(),CancelAction::StopDedicatedWorker);
        assert!(t3.cancelled());
        assert_eq!(a.register(b("3")).err().as_deref(),Some("worker_admission_closed"));
        assert!(a.reopen_after_verified_restart(true).is_err());
        a.finish(&newer).unwrap();
        assert!(a.reopen_after_verified_restart(false).is_err());
        a.reopen_after_verified_restart(true).unwrap();
        assert!(a.register(b("3")).is_ok());
    }
}
