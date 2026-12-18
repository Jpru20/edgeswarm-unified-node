//! Shared production runtime ownership.
//! Uncertified candidate engines cannot enter customer execution.

use super::llama_process::{LlamaProcessConfig, ManagedLlamaProcess};
use super::multi_runtime_v1::Engine;

#[path = "managed_runtime_candidate_v190.rs"]
mod candidate;

#[cfg(any(test, feature = "dev-tools"))]
pub use self::candidate::*;

pub enum ManagedRuntimeV1 {
    LlamaCpp(ManagedLlamaProcess),
    Zinc(candidate::ManagedCandidate),
    GizInfer(candidate::ManagedCandidate),
}

impl ManagedRuntimeV1 {
    #[cfg(any(target_os="linux",windows))]
    pub(crate) fn start_approved_engine_v190(
        rec:&crate::core::model_provisioning::ModelRecommendationV1,
        registry:&crate::core::signed_model_registry::VerifiedSignedModelRegistryV1,
        port:u16,threads:u32,
        cancel:&std::sync::atomic::AtomicBool,
    )->Result<Self,String>{
        use super::multi_runtime_v1::{CandidateModel,LaunchInputs};
        use crate::core::model_provisioning as provisioning;
        let mut check=||{
            if cancel.load(std::sync::atomic::Ordering::Acquire){
                Err("engine_activation_cancelled".into())
            }else{Ok(())}
        };
        check()?;
        let profile=provisioning::approved_engine_profile_v190(rec,registry)?;
        #[cfg(windows)]
        if !crate::core::controlled_execution_v1::enabled(){
            return Err("windows_engine_control_required".into());
        }
        let engine=profile.validate()?;
        profile.require_resources()?;
        let root=provisioning::engine_pack_root_v190(profile)?;
        if std::fs::canonicalize(&root).ok()!=Some(root.clone()){
            return Err("engine_payload_root_changed".into());
        }
        profile.verify_payload(&root,&mut check)?;
        let (executable,model)=match engine{
            Engine::Zinc=>(
                root.join("zinc/zig-out/bin/zn"),
                CandidateModel::Zinc{
                    checkpoint:root.join(&profile.model_path),
                    experts:root.join(profile.experts_path.as_ref()
                        .ok_or("zinc_experts_missing")?),
                }),
            Engine::GizInfer=>(
                root.join(profile.launcher()),
                CandidateModel::GizInfer{
                    directory:root.join(&profile.model_path),
                }),
            _=>return Err("engine_profile_invalid".into()),
        };
        #[cfg(windows)]
        let plan=super::windows_giz_v190::launch(
            LaunchInputs{executable,home:root,model},profile,port,threads)?;
        #[cfg(target_os="linux")]
        let plan=super::multi_runtime_v1::linux_candidate_launch_v190(
            LaunchInputs{executable,home:root,model},
            port,profile.context_tokens,threads)
            .map_err(str::to_string)?;
        check()?;
        provisioning::approved_engine_profile_v190(rec,registry)?;
        profile.require_resources()?;
        let mut runtime=Self::start_candidate_owned_v190(
            engine,plan,std::time::Duration::from_secs(300),check,profile)?;
        match &mut runtime{
            Self::Zinc(r)|Self::GizInfer(r)=>{
                r.limits_v190=Some((profile.context_tokens,profile.max_output_tokens));
            }
            _=>return Err("engine_profile_owner_mismatch".into()),
        }
        if let Err(error)=crate::core::real_capacity_certification::
            qualify_owned_engine_v190(&runtime,cancel){
            runtime.stop_verified_v1()?;
            return Err(error);
        }
        check()?;
        Ok(runtime)
    }

    pub(crate) fn limits_v190(&self)->Option<(u32,u32)>{
        match self{
            Self::Zinc(r)|Self::GizInfer(r)=>r.limits_v190,
            Self::LlamaCpp(_)=>None,
        }
    }

    pub(crate) fn engine_v190(&self)->Engine{
        match self{
            Self::LlamaCpp(_)=>Engine::LlamaCpp,
            Self::Zinc(_)=>Engine::Zinc,
            Self::GizInfer(_)=>Engine::GizInfer,
        }
    }

    pub(super) fn start_candidate_owned_v190(
        engine:Engine,plan:super::multi_runtime_v1::LaunchPlan,
        timeout:std::time::Duration,
        check:impl FnMut()->Result<(),String>,
        profile:&super::engine_profile_v190::EngineProfileV190,
    )->Result<Self,String>{
        if engine==Engine::LlamaCpp ||
            plan.protocol!=super::multi_runtime_v1::protocol(engine){
            return Err("candidate_runtime_identity_mismatch".into());
        }
        let r=candidate::ManagedCandidate::start_guarded_v190(plan,timeout,check,Some(profile))?;
        match engine{
            Engine::Zinc=>Ok(Self::Zinc(r)),
            Engine::GizInfer=>Ok(Self::GizInfer(r)),
            Engine::LlamaCpp=>Err("candidate_engine_invalid".into()),
        }
    }

    pub fn start(engine: Engine, config: &LlamaProcessConfig) -> Result<Self, String> {
        Self::start_guarded_v1(engine,config,||Ok(()))
    }

    pub(crate) fn start_guarded_v1(engine:Engine,config:&LlamaProcessConfig,
        check:impl FnMut()->Result<(),String>)->Result<Self,String>{

        match engine {
            Engine::LlamaCpp => ManagedLlamaProcess::start_guarded_v1(config,check).map(Self::LlamaCpp),
            Engine::Zinc | Engine::GizInfer => Err("production_runtime_not_certified".into()),
        }
    }

    pub(crate) fn start_context_fitted_v1(config:&LlamaProcessConfig,floor:u32,
        check:impl FnMut()->Result<(),String>)->Result<Self,String>{
        ManagedLlamaProcess::start_context_fitted_v1(config,floor,check)
            .map(Self::LlamaCpp)
    }

    pub fn base_url(&self) -> &str {
        match self { Self::LlamaCpp(r)=>r.base_url(), Self::Zinc(r)|Self::GizInfer(r)=>r.base_url() }
    }

    pub fn acceleration(&self) -> &str {
        match self { Self::LlamaCpp(r)=>r.acceleration(), Self::Zinc(_)|Self::GizInfer(_)=>"unverified" }
    }

    pub fn stop_verified_v1(&mut self) -> Result<(), String> {
        match self { Self::LlamaCpp(r)=>r.stop_verified_v1(), Self::Zinc(r)|Self::GizInfer(r)=>r.stop_verified_v1() }
    }

    pub fn observed_exit_v1(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
        match self { Self::LlamaCpp(r)=>r.observed_exit_v1(), Self::Zinc(r)|Self::GizInfer(r)=>r.observed_exit_v1() }
    }
}

#[cfg(feature="dev-tools")]
impl ManagedRuntimeV1{
    pub fn qualify_verified_lab_v190(
        inputs:super::multi_runtime_v1::LaunchInputs,sha:&str,
    )->Result<(),String>{
        use super::multi_runtime_v1::CandidateModel;
        use std::sync::atomic::{AtomicBool,Ordering};
        let engine=match &inputs.model{
            CandidateModel::Zinc{..}=>Engine::Zinc,
            CandidateModel::GizInfer{..}=>Engine::GizInfer,
        };
        let mut child=candidate::ManagedCandidate::start_verified_lab(inputs,sha)?;
        child.limits_v190=Some((8192,512));
        let mut runtime=match engine{
            Engine::Zinc=>Self::Zinc(child),
            Engine::GizInfer=>Self::GizInfer(child),
            _=>return Err("invalid_lab_engine".into()),
        };
        let fence=AtomicBool::new(false);
        crate::core::real_capacity_certification::
            qualify_owned_engine_v190(&runtime,&fence)?;
        let client=crate::core::production_inference::
            ProductionLlamaClient::new_owned_v190(&runtime)?;
        let mut observed=false;
        let result=client.execute_customer_controlled_v1(
            "Write a long explanation of the history of computing.",
            "Write a long explanation of the history of computing.",
            Some(512),Some(120_000),
            &mut |_|{observed=true;fence.store(true,Ordering::Release);},
            &fence);
        runtime.stop_verified_v1()?;
        if !observed||result.is_ok()||runtime.observed_exit_v1()?.is_none(){
            return Err("engine_lab_cancellation_failed".into());
        }
        println!("V190_PHYSICAL_CONTEXT_AND_STREAMING=PASS");
        println!("V190_OWNED_PROCESS_EXIT_AFTER_CANCEL=PASS");
        Ok(())
    }
}
