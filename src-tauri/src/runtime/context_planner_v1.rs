//! Runtime-neutral, conservative memory planning. No silent input truncation.
//! A profile is supplied only by future exact-runtime/model certification.
#![allow(dead_code)]

#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub struct Pools { pub host:u64,pub device:u64 }
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub enum Topology { Discrete, Unified }
#[derive(Clone,Copy,Debug)]
pub struct Profile {
    pub topology:Topology,
    // These are measured/certified upper bounds, not model parameter estimates.
    pub fixed:Pools,
    pub bytes_per_token_per_slot:Pools,
    pub reserve:Pools,
    pub max_context_per_slot:u32,
    pub min_context_per_slot:u32,
    pub context_alignment:u32,
    pub max_slots:u16,
    // Native-context-only profiles (e.g. existing model-specific policies)
    // may not be silently reduced.
    pub native_context_only:bool,
}
#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub struct Plan { pub context_per_slot:u32,pub slots:u16,pub required:Pools }

fn add(a:u64,b:u64)->Result<u64,&'static str>{a.checked_add(b).ok_or("memory_overflow")}
fn mul(a:u64,b:u64)->Result<u64,&'static str>{a.checked_mul(b).ok_or("memory_overflow")}
fn pool_capacity(available:u64,fixed:u64,reserve:u64,per:u64,slots:u64)->Result<u64,&'static str>{
    let left=available.checked_sub(add(fixed,reserve)?).ok_or("fixed_memory_unavailable")?;
    if per==0 { Ok(u64::MAX) } else { Ok(left/mul(per,slots)?) }
}
pub(crate) fn native_fit_floor_v1(
    d:&crate::core::signed_model_registry::SignedModelDefinitionV1
)->Option<u32>{
    if d.runtime!="llama.cpp"||d.experimental
        ||d.vision_capability.is_some()||d.selected_model=="lfm3:1.7b"{
        return None;
    }
    let minimum=d.default_ctx?.max(required_context_v1(1,d.default_max_tokens).ok()?);
    minimum.checked_add(255).map(|n|n/256*256)
        .filter(|n|(256..=1048576).contains(n))
}

pub(crate) fn native_fit_memory_margin_v1(
    total:u64,available:u64,model_bytes:u64,acceleration:&str,
)->Result<(u64,u64),String>{
    const MIB:u64=1024*1024;
    if total==0||available>total||model_bytes==0{
        return Err("native_fit_memory_evidence_invalid".into());
    }
    let reserve=(total/8).max(1024*MIB);
    let host_weights=if matches!(acceleration,"cpu"|"metal"){model_bytes}else{0};
    if available<reserve.checked_add(host_weights).ok_or("native_fit_memory_overflow")?{
        return Err("native_fit_insufficient_host_memory".into());
    }
    let margin=match acceleration{
        "cpu"=>(total-available).checked_add(reserve).ok_or("native_fit_memory_overflow")?,
        "metal"=>reserve,
        "cuda"|"vulkan"=>1024*MIB,
        _=>return Err("native_fit_acceleration_unsupported".into()),
    };
    Ok((reserve,margin.div_ceil(MIB)))
}

pub fn required_context_v1(input:u32,output:u32)->Result<u32,&'static str>{
    if input==0||output==0{return Err("invalid_context_token_budget");}
    input.checked_add(output).ok_or("context_overflow")
}


// A full-context reservation funds natural completion.
// Actual rendered input determines remaining generation space.
pub(crate) fn natural_output_capacity_v190(
    context:u32,input:u32,reserved:u32,
)->Result<u32,&'static str>{
    if context<256||input==0||reserved!=context-1{
        return Err("natural_completion_reservation_invalid");
    }
    context.checked_sub(input)
        .filter(|n|*n>0&&*n<=reserved)
        .ok_or("natural_completion_context_exhausted")
}

#[test]
fn natural_completion_uses_remaining_context_v190(){
    assert_eq!(natural_output_capacity_v190(32768,56,32767),Ok(32712));
    assert_eq!(natural_output_capacity_v190(32768,16000,32767),Ok(16768));
    assert_eq!(natural_output_capacity_v190(32768,32000,32767),Ok(768));
    assert!(natural_output_capacity_v190(32768,32768,32767).is_err());
    assert!(natural_output_capacity_v190(32768,56,512).is_err());
    assert!(natural_output_capacity_v190(32768,0,32767).is_err());
}

pub fn require_slot_fit_v1(input:u32,output:u32,capacity:u32)
    ->Result<u32,&'static str>{
    let needed=required_context_v1(input,output)?;
    if capacity==0||needed>capacity{
        return Err("controlled_context_request_does_not_fit");
    }
    Ok(needed)
}

pub fn plan(p:Profile,free:Pools,input:u32,authorized_output:u32,slots:u16)->Result<Plan,&'static str>{
    if input==0 || authorized_output==0 || slots==0 || slots>p.max_slots ||
        p.context_alignment==0 || p.min_context_per_slot==0 || p.max_context_per_slot<p.min_context_per_slot ||
        (p.bytes_per_token_per_slot.host==0 && p.bytes_per_token_per_slot.device==0) {
        return Err("uncertified_or_invalid_context_profile");
    }
    // A verified upper bound for complete rendered input and authorized
    // output is required. No arbitrary default, cap, or tokenizer guess.
    let needed=required_context_v1(input,authorized_output)?.max(p.min_context_per_slot);
    let align=p.context_alignment as u64;
    let aligned=add(needed as u64,align-1)?/align*align;
    let slots64=slots as u64;
    let capacity=match p.topology{
        Topology::Discrete=>pool_capacity(free.host,p.fixed.host,p.reserve.host,p.bytes_per_token_per_slot.host,slots64)?
            .min(pool_capacity(free.device,p.fixed.device,p.reserve.device,p.bytes_per_token_per_slot.device,slots64)?),
        Topology::Unified=>{
            // Available unified bytes are reported once in host. Device
            // bytes must not be added as a second independent pool.
            if free.device!=0{return Err("unified_memory_double_count");}
            pool_capacity(free.host,add(p.fixed.host,p.fixed.device)?,add(p.reserve.host,p.reserve.device)?,
                add(p.bytes_per_token_per_slot.host,p.bytes_per_token_per_slot.device)?,slots64)?
        }
    }.min(p.max_context_per_slot as u64);
    let cap=capacity/align*align;
    let chosen=if p.native_context_only {
        if p.max_context_per_slot as u64%align!=0{return Err("native_context_alignment");}
        p.max_context_per_slot as u64
    } else { aligned };
    if chosen>cap || chosen<aligned{return Err("request_requires_larger_certified_profile");}
    let tokens=mul(chosen,slots64)?;
    let host=add(add(p.fixed.host,p.reserve.host)?,mul(tokens,p.bytes_per_token_per_slot.host)?)?;
    let device=add(add(p.fixed.device,p.reserve.device)?,mul(tokens,p.bytes_per_token_per_slot.device)?)?;
    let required=if p.topology==Topology::Unified{Pools{host:add(host,device)?,device:0}}else{Pools{host,device}};
    Ok(Plan{context_per_slot:chosen as u32,slots,required})
}
pub(crate) fn slot_layout_v1(props:&serde_json::Value,slots:&serde_json::Value)->Result<Vec<(u64,u32)>,String>{
    let count=props["total_slots"].as_u64()
        .filter(|n|(1..=1024).contains(n))
        .ok_or("controlled_context_slot_count_missing")?;
    let slots=slots.as_array()
        .ok_or("controlled_context_slots_invalid")?;
    if slots.len() as u64!=count{
        return Err("controlled_context_slot_count_mismatch".into());
    }
    let mut ids=std::collections::HashSet::new();
    let mut layout=Vec::new();
    for slot in slots{
        let id=slot["id"].as_u64().ok_or("controlled_context_slot_id_missing")?;
        if !ids.insert(id){
            return Err("controlled_context_duplicate_slot".into());
        }
        let capacity=slot["n_ctx"].as_u64()
            .and_then(|n|u32::try_from(n).ok()).filter(|n|*n>0)
            .ok_or("controlled_context_slot_capacity_missing")?;
        layout.push((id,capacity));
    }
    layout.sort_unstable();
    Ok(layout)
}

pub const FIT_BENCHMARK_MODE_V1:&str="no_cache_prompt_context_fit_v1";

#[derive(Clone,Debug,Eq,PartialEq,serde::Serialize,serde::Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct NativeFitEvidenceV1{
    pub hardware_id:String,
    pub model_sha256:String,
    pub runtime_sha256:String,
    pub minimum_per_slot:u32,
    pub threads:u32,
    pub gpu_layers:i32,
    pub slots:Vec<(u64,u32)>,
}

impl NativeFitEvidenceV1{
    pub fn valid(&self,certified_slots:u16)->bool{
        let hex=|s:&str|s.len()==64&&s.bytes().all(|b|b.is_ascii_hexdigit());
        hex(&self.hardware_id)&&hex(&self.model_sha256)&&hex(&self.runtime_sha256)
            &&self.minimum_per_slot>0&&self.threads>0&&certified_slots>0
            &&self.slots.len()>=usize::from(certified_slots)
            &&self.slots.len()<=1024
            &&self.slots.windows(2).all(|p|p[0].0<p[1].0)
            &&self.slots.iter().all(|(_,n)|*n>=self.minimum_per_slot)
    }
}

pub(crate) fn probe_slot_layout_v1(base:&str,model:&std::path::Path)
    ->Result<Vec<(u64,u32)>,String>{
    if !crate::core::swarm_token_context_v1::is_loopback_runtime_v176(base){
        return Err("native_fit_runtime_not_local".into());
    }
    let http=reqwest::blocking::Client::builder().no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build().map_err(|e|e.to_string())?;
    let get=|path:&str|->Result<serde_json::Value,String>{
        http.get(format!("{base}{path}")).send()
            .and_then(|r|r.error_for_status()).and_then(|r|r.json())
            .map_err(|e|e.to_string())
    };
    let props=get("/props")?;
    let actual=props["model_path"].as_str().ok_or("native_fit_model_path_missing")?;
    if std::fs::canonicalize(actual).ok()!=Some(std::fs::canonicalize(model)
        .map_err(|e|e.to_string())?){
        return Err("native_fit_model_path_mismatch".into());
    }
    slot_layout_v1(&props,&get("/slots")?)
}

#[cfg(test)]
mod tests{
    use super::*;
    fn profile()->Profile{
        Profile{topology:Topology::Discrete,fixed:Pools{host:1000,device:1000},
            bytes_per_token_per_slot:Pools{host:1,device:2},reserve:Pools{host:100,device:100},
            max_context_per_slot:8192,min_context_per_slot:512,context_alignment:256,max_slots:2,native_context_only:false}
    }
    #[test]fn live_slot_admission_preserves_authorized_budget(){
        assert_eq!(require_slot_fit_v1(1000,500,1500),Ok(1500));
        assert_eq!(require_slot_fit_v1(1000,500,1499),
            Err("controlled_context_request_does_not_fit"));
        assert_eq!(require_slot_fit_v1(u32::MAX,1,u32::MAX),
            Err("context_overflow"));
        assert!(require_slot_fit_v1(1000,0,4096).is_err());
        assert!(require_slot_fit_v1(1000,500,0).is_err());
    }

    #[test]fn native_fit_reserves_host_memory_without_double_counting(){
        let gib=1024u64*1024*1024;
        assert_eq!(native_fit_memory_margin_v1(16*gib,12*gib,4*gib,"cpu"),
            Ok((2*gib,6144)));
        assert_eq!(native_fit_memory_margin_v1(16*gib,12*gib,4*gib,"metal"),
            Ok((2*gib,2048)));
        assert_eq!(native_fit_memory_margin_v1(16*gib,12*gib,4*gib,"cuda"),
            Ok((2*gib,1024)));
        assert!(native_fit_memory_margin_v1(16*gib,3*gib,4*gib,"metal").is_err());
    }

    #[test]fn observed_context_layout_is_exact(){
        use serde_json::json;
        let props=json!({"total_slots":2});
        let slots=json!([{"id":1,"n_ctx":8192},{"id":0,"n_ctx":4096}]);
        assert_eq!(slot_layout_v1(&props,&slots).unwrap(),vec![(0,4096),(1,8192)]);
        assert!(slot_layout_v1(&props,&json!([
            {"id":0,"n_ctx":4096},{"id":0,"n_ctx":8192}
        ])).is_err());
        assert!(slot_layout_v1(&props,&json!([{"id":0,"n_ctx":4096}])).is_err());
    }

    #[test]fn discrete_context_preserves_full_budget(){
        let p=profile();let free=Pools{host:5000,device:6000};
        let r=plan(p,free,1000,500,1).unwrap();
        assert_eq!(r.context_per_slot,1536);
        assert_eq!(plan(p,free,1000,500,2),Err("request_requires_larger_certified_profile"));
        assert_eq!(plan(p,free,8000,1000,1),Err("request_requires_larger_certified_profile"));
    }
    #[test]fn unified_memory_is_one_pool(){
        let mut p=profile();p.topology=Topology::Unified;
        assert_eq!(plan(p,Pools{host:7000,device:1},1000,500,1),Err("unified_memory_double_count"));
        assert_eq!(plan(p,Pools{host:7000,device:0},1000,500,1).unwrap().required,Pools{host:6808,device:0});
    }
    #[test]fn native_and_overflow_fail_closed(){
        let mut p=profile();p.native_context_only=true;
        assert_eq!(plan(p,Pools{host:5000,device:6000},1000,500,1),Err("request_requires_larger_certified_profile"));
        assert_eq!(plan(p,Pools{host:u64::MAX,device:u64::MAX},u32::MAX,1,1),Err("context_overflow"));
    }
}
