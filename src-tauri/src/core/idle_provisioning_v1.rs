//! Conservative idle provisioning/activation policy and durable maintenance
//! journal. Download/certification remains the existing verified pipeline.
//! This code does not install a runtime or advertise a model by itself.
#![allow(dead_code)]

use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use fs2::FileExt;
use std::{fs::{self,File,OpenOptions},io::{Read,Write},path::{Path,PathBuf}};

#[derive(Clone,Debug,Eq,PartialEq)]
pub struct Candidate{
    pub identity:String,  // exact manifest-defined model/runtime/quantization identity
    pub bytes_to_stage:u64,
    pub approved:bool,
    pub compatible:bool,
    pub staged_and_verified:bool,
    pub certified:bool,
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub enum Work{
    KeepCurrent,WaitIdle,WaitSpace,StageAndVerify,CertifyStaged,ActivateCertified,
    RollbackApproved,RemainUnavailable
}
pub fn decide(local_running:bool,control_allows_maintenance:bool,backend_withdrawn:bool,
    local_active_attempts:u32,current_approved:bool,free_disk:u64,reserve_disk:u64,
    candidate:Option<&Candidate>,failed:bool)->Work{
    if !local_running||!control_allows_maintenance{
        return if current_approved {Work::KeepCurrent}else{Work::RemainUnavailable};
    }
    if local_active_attempts!=0||!backend_withdrawn{return Work::WaitIdle;}
    if failed{return if current_approved{Work::RollbackApproved}else{Work::RemainUnavailable};}
    let c=match candidate{
        Some(c) if c.approved&&c.compatible&&!c.identity.is_empty()=>c,
        _=>return if current_approved{Work::KeepCurrent}else{Work::RemainUnavailable},
    };
    if !c.staged_and_verified{
        if c.bytes_to_stage.checked_add(reserve_disk).map_or(true,|n|n>free_disk){return Work::WaitSpace;}
        return Work::StageAndVerify;
    }
    if !c.certified{return Work::CertifyStaged;}
    Work::ActivateCertified
}

#[derive(Clone,Copy,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Stage{Started,Verified,Certified,Activated,Failed,RolledBack}

#[derive(Clone,Debug,Eq,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct Record{
    pub hardware_id:String,
    pub revision:u64,
    pub command_id:String,
    pub target_identity:String,
    pub operation:super::node_control_v1::Operation,
    pub target_model:String,
    pub prior_identity:Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub activation_identity:Option<String>,
    pub stage:Stage,
}
impl Record {
    pub fn with_stage(&self,stage:Stage)->Self {
        Self{stage,..self.clone()}
    }

    pub fn activated(&self,identity:String)->Self{
        Self{stage:Stage::Activated,activation_identity:Some(identity),..self.clone()}
    }

    pub fn incomplete(&self)->bool {
        !terminal(self.stage)
    }

    pub fn matches_command(&self,s:&super::node_control_v1::Snapshot)->bool {
        self.hardware_id==s.hardware_id && self.revision==s.revision
            && s.command_id.as_deref()==Some(self.command_id.as_str())
            && self.operation==s.operation
    }

    pub fn policy_journal(&self)->super::node_control_v1::Journal {
        use super::node_control_v1::{Journal,Phase};
        Journal{
            hardware_id:self.hardware_id.clone(),revision:self.revision,
            command_id:self.command_id.clone(),operation:self.operation,
            phase:match self.stage {
                Stage::Activated=>Phase::Succeeded,
                Stage::Failed|Stage::RolledBack=>Phase::Failed,
                _=>Phase::Started,
            },
        }
    }
}

fn hex(s:&str,n:usize)->bool{s.len()==n&&s.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))}
fn valid(r:&Record)->bool{
    hex(&r.hardware_id,64)&&hex(&r.command_id,32)&&r.revision>0&&r.revision<=9_007_199_254_740_991
        &&r.operation!=super::node_control_v1::Operation::None
        &&!r.target_model.is_empty()&&r.target_model.len()<=128
        &&r.target_model.bytes().all(|b|b.is_ascii_alphanumeric()||b"._:/-".contains(&b))
        &&r.activation_identity.as_deref().map_or(true,|s|
            r.stage==Stage::Activated&&hex(s,64))
        &&hex(&r.target_identity,64)&&r.prior_identity.as_deref().map_or(true,|s|hex(s,64))
}
fn same_command(a:&Record,b:&Record)->bool{
    a.hardware_id==b.hardware_id&&a.revision==b.revision&&a.command_id==b.command_id&&
    a.target_identity==b.target_identity&&a.prior_identity==b.prior_identity&&a.operation==b.operation&&a.target_model==b.target_model
}
fn advance(a:Stage,b:Stage)->bool{
    matches!((a,b),(Stage::Started,Stage::Verified)|(Stage::Started,Stage::Failed)|
        (Stage::Verified,Stage::Certified)|(Stage::Verified,Stage::Failed)|
        (Stage::Certified,Stage::Activated)|(Stage::Certified,Stage::Failed)|
        (Stage::Failed,Stage::RolledBack))
}
fn sequence(s:Stage)->u8{match s{Stage::Started=>1,Stage::Verified=>2,Stage::Certified=>3,Stage::Activated=>4,Stage::Failed=>5,Stage::RolledBack=>6}}
fn terminal(s:Stage)->bool{matches!(s,Stage::Activated|Stage::RolledBack|Stage::Failed)}
fn hash(s:&[u8])->String{Sha256::digest(s).iter().map(|b|format!("{b:02x}")).collect()}

#[derive(Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored{record:Record,sha256:String}

// Journal is append-only, one immutable file per stage. Create a temp file,
// fsync, then rename to a previously nonexistent filename, which avoids
// non-atomic delete-and-replace on Windows. The lock protects local writers.
// Files are not a security boundary against a malicious device owner.
pub struct JournalStore{root:PathBuf,_lock:File,hardware_id:String}
impl JournalStore{
    pub fn open(root:&Path,hardware_id:&str)->Result<Self,String>{
        if !hex(hardware_id,64)||!root.is_absolute(){return Err("invalid_journal_identity".into());}
        fs::create_dir_all(root).map_err(|_|"journal_directory_failed")?;
        if fs::symlink_metadata(root).map_err(|_|"journal_directory_failed")?.file_type().is_symlink(){
            return Err("journal_symlink_rejected".into());
        }
        let lock_path=root.join("journal.lock");
        if fs::symlink_metadata(&lock_path).is_ok_and(|m|m.file_type().is_symlink()){
            return Err("journal_symlink_rejected".into());
        }
        let lock=OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path)
            .map_err(|_|"journal_lock_open")?;
        lock.try_lock_exclusive().map_err(|_|"journal_already_owned")?;
        Ok(Self{root:root.into(),_lock:lock,hardware_id:hardware_id.into()})
    }
    fn filename(r:&Record)->String{format!("{:016}-{}-{}.json",r.revision,r.command_id,sequence(r.stage))}
    pub fn latest(&self)->Result<Option<Record>,String>{
        let mut records=Vec::new();
        for entry in fs::read_dir(&self.root).map_err(|_|"journal_read_failed")?{
            let entry=entry.map_err(|_|"journal_read_failed")?;
            let name=entry.file_name().into_string().map_err(|_|"journal_filename_invalid")?;
            if !name.ends_with(".json"){continue;}
            if !entry.file_type().map_err(|_|"journal_read_failed")?.is_file(){return Err("journal_file_invalid".into());}
            let mut data=Vec::new();
            File::open(entry.path()).map_err(|_|"journal_read_failed")?.take(8193).read_to_end(&mut data)
                .map_err(|_|"journal_read_failed")?;
            if data.len()>8192{return Err("journal_record_too_large".into());}
            let stored:Stored=serde_json::from_slice(&data).map_err(|_|"journal_corrupt")?;
            let raw=serde_json::to_vec(&stored.record).map_err(|_|"journal_encode")?;
            if hash(&raw)!=stored.sha256||!valid(&stored.record)||stored.record.hardware_id!=self.hardware_id||
                name!=Self::filename(&stored.record){return Err("journal_corrupt".into());}
            records.push(stored.record);
        }
        records.sort_by_key(|r|(r.revision,sequence(r.stage)));
        let mut prev:Option<Record>=None;
        for r in records{
            match &prev{
                None if r.stage==Stage::Started=>{},
                Some(p) if p.revision==r.revision&&same_command(p,&r)&&advance(p.stage,r.stage)=>{},
                Some(p) if p.revision<r.revision&&terminal(p.stage)&&r.stage==Stage::Started=>{},
                _=>return Err("journal_transition_invalid".into())
            }
            prev=Some(r);
        }
        Ok(prev)
    }
    pub fn append(&self,r:Record)->Result<(),String>{
        if r.stage==Stage::Activated&&r.activation_identity.is_none(){
            return Err("maintenance_activation_identity_required".into());
        }
        if !valid(&r)||r.hardware_id!=self.hardware_id{return Err("journal_identity_invalid".into());}
        match self.latest()?{
            Some(old) if old==r=>return Ok(()),
            Some(old) if old.revision==r.revision&&same_command(&old,&r)&&advance(old.stage,r.stage)=>{},
            Some(old) if old.revision<r.revision&&terminal(old.stage)&&r.stage==Stage::Started=>{},
            None if r.stage==Stage::Started=>{},
            _=>return Err("journal_transition_invalid".into()),
        }
        let raw=serde_json::to_vec(&r).map_err(|_|"journal_encode")?;
        let target=self.root.join(Self::filename(&r));
        if target.exists(){return Err("journal_target_exists".into());}
        let stored=serde_json::to_vec(&Stored{sha256:hash(&raw),record:r}).map_err(|_|"journal_encode")?;
        let tmp=self.root.join(format!(".{}.tmp",uuid::Uuid::new_v4()));
        let mut f=OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|_|"journal_temp_open")?;
        f.write_all(&stored).and_then(|_|f.sync_all()).map_err(|_|"journal_temp_write")?;
        drop(f);
        fs::rename(&tmp,&target).map_err(|_|"journal_commit_failed")?;
        #[cfg(unix)]
        File::open(&self.root).and_then(|f|f.sync_all()).map_err(|_|"journal_directory_sync")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    fn candidate()->Candidate{Candidate{identity:"c".repeat(64),bytes_to_stage:100,approved:true,compatible:true,staged_and_verified:false,certified:false}}
    #[test]fn idle_gate_space_and_certification(){
        let mut c=candidate();
        assert_eq!(decide(true,true,true,1,true,500,50,Some(&c),false),Work::WaitIdle);
        assert_eq!(decide(true,true,false,0,true,500,50,Some(&c),false),Work::WaitIdle);
        assert_eq!(decide(true,true,true,0,true,120,50,Some(&c),false),Work::WaitSpace);
        assert_eq!(decide(true,true,true,0,true,500,50,Some(&c),false),Work::StageAndVerify);
        c.staged_and_verified=true;
        assert_eq!(decide(true,true,true,0,true,500,50,Some(&c),false),Work::CertifyStaged);
        c.certified=true;
        assert_eq!(decide(true,true,true,0,true,500,50,Some(&c),false),Work::ActivateCertified);
        assert_eq!(decide(false,true,true,0,true,500,50,Some(&c),false),Work::KeepCurrent);
        assert_eq!(decide(true,true,true,0,false,500,50,Some(&c),true),Work::RemainUnavailable);
        assert_eq!(decide(true,true,true,0,true,500,50,Some(&c),true),Work::RollbackApproved);
    }
    fn record()->Record{Record{hardware_id:"a".repeat(64),revision:4,command_id:"b".repeat(32),
        operation:crate::core::node_control_v1::Operation::RestartWorker,target_model:"qwen2.5:7b".into(),target_identity:"c".repeat(64),prior_identity:Some("d".repeat(64)),activation_identity:None,stage:Stage::Started}}
    #[test]fn durable_restart_never_replays_as_new_work(){
        use crate::core::node_control_v1::{self,Mode,Operation,Phase,Plan,Inputs,LocalIntent,Worker,Snapshot};
        let r=record();
        let snapshot=Snapshot{hardware_id:r.hardware_id.clone(),
            revision:r.revision,lease_epoch:1,mode:Mode::Suspended,
            operation:Operation::RestartWorker,command_id:Some(r.command_id.clone())};
        assert!(r.matches_command(&snapshot));
        for (stage,phase,expected) in [
            (Stage::Started,Phase::Started,Plan::ReconcileMaintenance),
            (Stage::Activated,Phase::Succeeded,Plan::AwaitVerifiedResume),
            (Stage::Failed,Phase::Failed,Plan::AwaitVerifiedResume)
        ]{
            let j=r.with_stage(stage).policy_journal();
            assert_eq!(j.phase,phase);
            assert_eq!(node_control_v1::decide(Inputs{
                hardware_id:&r.hardware_id,local_intent:LocalIntent::Running,
                verified_snapshot:Some(&snapshot),control_fresh:true,
                maintenance_granted:true,worker:Worker::Stopped,
                active_attempts:0,journal:Some(&j)
            }),expected);
        }
    }
    #[test]fn journal_survives_reopen_and_never_skips_stages(){
        let dir=std::env::temp_dir().join(format!("swarm-maintenance-{}",uuid::Uuid::new_v4()));
        let r=record();
        {
            let j=JournalStore::open(&dir,&r.hardware_id).unwrap();
            j.append(r.clone()).unwrap();
            j.append(r.clone()).unwrap();
            assert!(JournalStore::open(&dir,&r.hardware_id).is_err());
            assert!(j.append(Record{stage:Stage::Activated,..r.clone()}).is_err());
        }
        {
            let j=JournalStore::open(&dir,&r.hardware_id).unwrap();
            assert_eq!(j.latest().unwrap(),Some(r.clone()));
            for stage in [Stage::Verified,Stage::Certified]{
                j.append(Record{stage,..r.clone()}).unwrap();
            }
            assert!(j.append(r.with_stage(Stage::Activated)).is_err());
            let activated=r.activated("e".repeat(64));
            j.append(activated.clone()).unwrap();
            assert_eq!(j.latest().unwrap(),Some(activated.clone()));
            j.append(activated).unwrap();
            assert!(j.append(r.activated("f".repeat(64))).is_err());
            assert!(j.append(r.clone()).is_err());
            let file=dir.join(JournalStore::filename(&Record{stage:Stage::Activated,..r.clone()}));
            fs::write(file,b"corrupt").unwrap();
            assert!(j.latest().is_err());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
