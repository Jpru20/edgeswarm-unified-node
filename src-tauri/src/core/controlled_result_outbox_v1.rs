//! Encrypted exact-result outbox beneath the existing execution receipt.
//! No customer prompt, bearer, wallet secret or plaintext result on disk.
//! Encryption at rest is not protection against the running device owner.
use super::{controlled_attempt_transport_v1::{AttemptTransport,PreparedEvent},
    node_control_wire_v1::{AttemptBinding,digest},production_task_http::LocalAuth,
    wallet_account::DeviceWallet};
use ring::{aead,hkdf,rand::{SystemRandom,SecureRandom}};
use serde::Deserialize;
use std::{fs::{self,File,OpenOptions},io::{Read,Write},path::{Path,PathBuf},
    sync::atomic::{AtomicBool,Ordering}};
use zeroize::Zeroizing;
const MAGIC:&[u8;8]=b"SWROUT01";
const MAX_WIRE:usize=(16*1024*1024usize).div_ceil(3)*4+65536;
const MAX_FILE:usize=MAX_WIRE+8+16+12+16;
const MAX_RECORDS:usize=16;
#[derive(Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct Marker{binding:AttemptBinding,execution_id:String}
struct KeyLength;
impl hkdf::KeyType for KeyLength{fn len(&self)->usize{32}}
struct Owner{
    namespace:String,wallet:String,email:String,secret:Zeroizing<[u8;32]>,
}
impl Owner{
    fn new(hardware:&str,key:&str,email:&str)->Result<Self,String>{
        let email=email.trim().to_ascii_lowercase();
        if hardware.len()!=64||!hardware.bytes().all(|b|b.is_ascii_digit()||b"abcdef".contains(&b))
            ||email.is_empty()||email.len()>320||email.chars().any(|c|c.is_control()){
            return Err("controlled_outbox_owner_invalid".into());
        }
        let device=DeviceWallet::from_private_key(key)?;
        let wallet=device.wallet_address().to_ascii_lowercase();
        let normalized=device.private_key().strip_prefix("0x").ok_or("controlled_outbox_key_invalid")?;
        let mut secret=Zeroizing::new([0u8;32]);
        for (i,b) in secret.iter_mut().enumerate(){
            *b=u8::from_str_radix(&normalized[i*2..i*2+2],16).map_err(|_|"controlled_outbox_key_invalid")?;
        }
        let namespace=digest(format!("swarm-result-outbox-v1\n{hardware}\n{wallet}\n{email}").as_bytes());
        Ok(Self{namespace,wallet,email,secret})
    }
    fn cipher(&self,salt:&[u8])->Result<aead::LessSafeKey,String>{
        let salt=hkdf::Salt::new(hkdf::HKDF_SHA256,salt);
        let prk=salt.extract(&self.secret[..]);
        let context=[b"swarm-exact-result-encryption-v1".as_slice(),self.namespace.as_bytes()];
        let okm=prk.expand(&context,KeyLength).map_err(|_|"controlled_outbox_key_derivation")?;
        let mut bytes=Zeroizing::new([0u8;32]);
        okm.fill(&mut bytes[..]).map_err(|_|"controlled_outbox_key_derivation")?;
        let key=aead::UnboundKey::new(&aead::AES_256_GCM,&bytes[..]).map_err(|_|"controlled_outbox_cipher")?;
        Ok(aead::LessSafeKey::new(key))
    }
    fn aad(&self,lease:&str)->String{format!("SWROUT01\n{}\n{lease}",self.namespace)}
    fn path(&self,root:&Path)->PathBuf{root.join(format!("outbox-{}",self.namespace))}
}
fn canonical_lease(s:&str)->bool{
    uuid::Uuid::parse_str(s).ok().is_some_and(|u|u.get_version_num()==4&&u.to_string()==s)
}
fn checked_dir(p:&Path,create:bool)->Result<bool,String>{
    if !p.is_absolute(){return Err("controlled_outbox_path_invalid".into());}
    if create{
        let mut builder=fs::DirBuilder::new();
        #[cfg(unix)] {use std::os::unix::fs::DirBuilderExt;builder.mode(0o700);}
        match builder.create(p){
            Ok(())=>{},
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
            Err(_)=>return Err("controlled_outbox_directory_failed".into())
        }
    }
    match fs::symlink_metadata(p){
        Ok(m) if m.file_type().is_dir()=>Ok(true),
        Ok(_)=>Err("controlled_outbox_directory_invalid".into()),
        Err(e) if e.kind()==std::io::ErrorKind::NotFound&&!create=>Ok(false),
        Err(_)=>Err("controlled_outbox_directory_failed".into())
    }
}
fn read_limited(path:&Path,max:usize)->Result<Vec<u8>,String>{
    let metadata=fs::symlink_metadata(path).map_err(|_|"controlled_outbox_read_failed")?;
    if !metadata.file_type().is_file()||metadata.len()>max as u64{return Err("controlled_outbox_file_invalid".into());}
    let mut bytes=Vec::new();
    File::open(path).map_err(|_|"controlled_outbox_read_failed")?.take((max+1) as u64)
        .read_to_end(&mut bytes).map_err(|_|"controlled_outbox_read_failed")?;
    if bytes.len()>max{return Err("controlled_outbox_file_invalid".into());}
    Ok(bytes)
}
fn marker(root:&Path,lease:&str,hardware:&str)->Result<Marker,String>{
    if !canonical_lease(lease){return Err("controlled_outbox_lease_invalid".into());}
    let m:Marker=serde_json::from_slice(&read_limited(&root.join(format!("{lease}.start")),4096)?)
        .map_err(|_|"controlled_outbox_marker_invalid")?;
    m.binding.validate()?;
    if m.binding.lease_id!=lease||m.binding.hardware_id!=hardware{return Err("controlled_outbox_marker_mismatch".into());}
    Ok(m)
}
fn write_new(path:&Path,bytes:&[u8])->Result<(),String>{
    let mut options=OpenOptions::new();options.create_new(true).write(true);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
    let mut file=options.open(path).map_err(|_|"controlled_outbox_create_failed")?;
    file.write_all(bytes).and_then(|_|file.sync_all()).map_err(|_|"controlled_outbox_write_failed".to_string())
}
fn sync_dir(_path:&Path)->Result<(),String>{
    #[cfg(unix)] File::open(_path).and_then(|f|f.sync_all()).map_err(|_|"controlled_outbox_sync_failed")?;
    Ok(())
}
fn lock_outbox(dir:&Path)->Result<File,String>{
    use fs2::FileExt;
    let path=dir.join("outbox.lock");
    if fs::symlink_metadata(&path).is_ok_and(|m|!m.file_type().is_file()){
        return Err("controlled_outbox_lock_invalid".into());
    }
    let mut options=OpenOptions::new();options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)] {use std::os::unix::fs::OpenOptionsExt;options.mode(0o600);}
    let lock=options.open(path).map_err(|_|"controlled_outbox_lock_failed")?;
    FileExt::lock_exclusive(&lock).map_err(|_|"controlled_outbox_lock_failed")?;
    Ok(lock)
}
fn clean_interrupted_temp(dir:&Path)->Result<(),String>{
    // Only on the idle recovery path under the same lock as publication.
    // These are encrypted uncommitted temporaries, not replayable results.
    for entry in fs::read_dir(dir).map_err(|_|"controlled_outbox_list_failed")?{
        let entry=entry.map_err(|_|"controlled_outbox_list_failed")?;
        let name=entry.file_name().into_string().map_err(|_|"controlled_outbox_file_invalid")?;
        if let Some(id)=name.strip_prefix('.').and_then(|s|s.strip_suffix(".tmp")){
            if canonical_lease(id)&&entry.file_type().map_err(|_|"controlled_outbox_file_invalid")?.is_file(){
                fs::remove_file(entry.path()).map_err(|_|"controlled_outbox_temp_cleanup_failed")?;
            }
        }
    }
    Ok(())
}
fn records(dir:&Path)->Result<Vec<String>,String>{
    let mut leases=Vec::new();
    for entry in fs::read_dir(dir).map_err(|_|"controlled_outbox_list_failed")?{
        let entry=entry.map_err(|_|"controlled_outbox_list_failed")?;
        let name=entry.file_name().into_string().map_err(|_|"controlled_outbox_file_invalid")?;
        if let Some(lease)=name.strip_suffix(".result"){
            if !canonical_lease(lease)||!entry.file_type().map_err(|_|"controlled_outbox_file_invalid")?.is_file(){
                return Err("controlled_outbox_file_invalid".into());
            }
            leases.push(lease.into());
        }
    }
    if leases.len()>MAX_RECORDS{return Err("controlled_outbox_capacity_exceeded".into());}
    leases.sort();Ok(leases)
}
// Called after the existing runtime and stream worker have finished and
// before the first result HTTP request. Atomic no-clobber publication.
// The old .start marker remains even after acknowledgement.
pub(crate) fn stage(root:&Path,hardware:&str,key:&str,auth:&LocalAuth,event:&PreparedEvent)->Result<PathBuf,String>{
    if !checked_dir(root,false)?{return Err("controlled_outbox_journal_missing".into());}
    let owner=Owner::new(hardware,key,&auth.provider_email)?;
    let identity=event.identity();
    let lease=&identity.binding.lease_id;
    let m=marker(root,lease,hardware)?;
    if identity.binding!=m.binding||identity.execution_id!=m.execution_id
        ||identity.event!="result.submit"||identity.sequence!=1||event.exact_body().len()>MAX_WIRE{
        return Err("controlled_outbox_event_invalid".into());
    }
    let dir=owner.path(root);checked_dir(&dir,true)?;
    sync_dir(root)?;
    let _lock=lock_outbox(&dir)?;
    if records(&dir)?.len()>=MAX_RECORDS{return Err("controlled_outbox_capacity_exceeded".into());}
    let mut salt=[0u8;16];let mut nonce=[0u8;12];let rng=SystemRandom::new();
    rng.fill(&mut salt).and_then(|_|rng.fill(&mut nonce)).map_err(|_|"controlled_outbox_rng_failed")?;
    let cipher=owner.cipher(&salt)?;
    let mut encrypted=Zeroizing::new(event.exact_body().to_vec());
    cipher.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(owner.aad(lease).as_bytes()),&mut *encrypted).map_err(|_|"controlled_outbox_encrypt_failed")?;
    let mut bytes=Vec::with_capacity(MAX_FILE.min(encrypted.len()+36));
    bytes.extend_from_slice(MAGIC);bytes.extend_from_slice(&salt);bytes.extend_from_slice(&nonce);
    bytes.extend_from_slice(&encrypted);
    let dst=dir.join(format!("{lease}.result"));
    let tmp=dir.join(format!(".{}.tmp",uuid::Uuid::new_v4()));
    write_new(&tmp,&bytes)?;
    let link=fs::hard_link(&tmp,&dst).map_err(|_|"controlled_outbox_publish_failed");
    let _=fs::remove_file(&tmp);
    link?;sync_dir(&dir)?;
    Ok(dst)
}
fn acknowledged_locked(path:&Path)->Result<(),String>{
    fs::remove_file(path).map_err(|_|"controlled_outbox_ack_cleanup_failed")?;
    sync_dir(path.parent().ok_or("controlled_outbox_path_invalid")?)
}
pub(crate) fn acknowledged(path:&Path)->Result<(),String>{
    let dir=path.parent().ok_or("controlled_outbox_path_invalid")?;
    let _lock=lock_outbox(dir)?;
    acknowledged_locked(path)
}
fn load(root:&Path,dir:&Path,owner:&Owner,hardware:&str,lease:&str)->Result<PreparedEvent,String>{
    let m=marker(root,lease,hardware)?;
    let raw=read_limited(&dir.join(format!("{lease}.result")),MAX_FILE)?;
    if raw.len()<52||&raw[..8]!=MAGIC{return Err("controlled_outbox_format_invalid".into());}
    let cipher=owner.cipher(&raw[8..24])?;
    let nonce:[u8;12]=raw[24..36].try_into().map_err(|_|"controlled_outbox_format_invalid")?;
    let mut encrypted=Zeroizing::new(raw[36..].to_vec());
    let plain=cipher.open_in_place(aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(owner.aad(lease).as_bytes()),&mut encrypted[..]).map_err(|_|"controlled_outbox_authentication_failed")?;
    PreparedEvent::recover_exact_result(plain.to_vec(),&m.binding,&m.execution_id,&owner.wallet,&owner.email)
}
fn hold(dir:&Path,lease:&str)->Result<(),String>{
    let path=dir.join(format!("{lease}.hold"));
    write_new(&path,b"reconciliation_required\n")?;
    sync_dir(dir)
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub(crate) enum Recovery{Idle,Admitted,Pending,Held,AuthRefresh}
/// Run at most one HTTP submission from an idle dispatcher, never launch
/// a generation. Cursor rotates past pending/held records. The existing
/// server exact-lease admission remains the only replay authority.
pub(crate) fn recover_one(root:&Path,hardware:&str,key:&str,auth:&LocalAuth,transport:&AttemptTransport,
    stop:&AtomicBool,cursor:&mut String)->Result<Recovery,String>{
    if stop.load(Ordering::Acquire)||auth.access_token.is_empty()||!checked_dir(root,false)?{
        return Ok(Recovery::Idle);
    }
    let owner=Owner::new(hardware,key,&auth.provider_email)?;
    let dir=owner.path(root);
    if !checked_dir(&dir,false)?{return Ok(Recovery::Idle);}
    let _lock=lock_outbox(&dir)?;
    clean_interrupted_temp(&dir)?;
    let mut leases=records(&dir)?;
    // Holds are content-free and never replayed automatically.
    leases.retain(|l|fs::symlink_metadata(dir.join(format!("{l}.hold"))).is_err_and(|e|e.kind()==std::io::ErrorKind::NotFound));
    if leases.is_empty(){cursor.clear();return Ok(Recovery::Idle);}
    let lease=leases.iter().find(|l|l.as_str()>cursor.as_str()).unwrap_or(&leases[0]);
    *cursor=lease.clone();
    let event=match load(root,&dir,&owner,hardware,lease){
        Ok(event)=>event,
        Err(_)=>{hold(&dir,lease)?;return Ok(Recovery::Held);}
    };
    if stop.load(Ordering::Acquire){return Ok(Recovery::Pending);}
    match transport.send(&event,&auth.access_token){
        Ok(reply) if reply.status==200=>{
            if event.received_for_verification(&reply).is_err(){return Ok(Recovery::Pending);}
            acknowledged_locked(&dir.join(format!("{lease}.result")))?;
            Ok(Recovery::Admitted)
        }
        Ok(reply) if reply.status==401=>Ok(Recovery::AuthRefresh),
        Ok(reply) if matches!(reply.status,400|403|404|409|410|422)=>{
            // Preserve ciphertext for reconciliation. Never infer payment,
            // cancellation or an uncommitted result from generic HTTP status.
            hold(&dir,lease)?;Ok(Recovery::Held)
        }
        _=>Ok(Recovery::Pending)
    }
}
