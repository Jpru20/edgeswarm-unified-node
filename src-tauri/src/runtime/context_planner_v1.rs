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
pub fn required_context_v1(input:u32,output:u32)->Result<u32,&'static str>{
    if input==0||output==0{return Err("invalid_context_token_budget");}
    input.checked_add(output).ok_or("context_overflow")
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
