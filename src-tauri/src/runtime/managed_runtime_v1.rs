//! Shared production runtime ownership.
//! Uncertified candidate engines cannot enter customer execution.

use super::llama_process::{LlamaProcessConfig, ManagedLlamaProcess};
use super::multi_runtime_v1::Engine;

#[cfg(any(test, feature = "dev-tools"))]
#[path = "managed_runtime_lab_v1.rs"]
mod lab;

#[cfg(any(test, feature = "dev-tools"))]
pub use self::lab::*;

pub enum ManagedRuntimeV1 {
    LlamaCpp(ManagedLlamaProcess),
}

impl ManagedRuntimeV1 {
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
        match self { Self::LlamaCpp(runtime) => runtime.base_url() }
    }

    pub fn acceleration(&self) -> &str {
        match self { Self::LlamaCpp(runtime) => runtime.acceleration() }
    }

    pub fn stop_verified_v1(&mut self) -> Result<(), String> {
        match self { Self::LlamaCpp(runtime) => runtime.stop_verified_v1() }
    }

    pub fn observed_exit_v1(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
        match self { Self::LlamaCpp(runtime) => runtime.observed_exit_v1() }
    }
}
