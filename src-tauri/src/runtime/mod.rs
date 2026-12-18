pub mod llama_process;
pub mod llama_cpp;

// Shared engine identity; candidate execution remains development-only.
pub mod multi_runtime_v1;

pub mod managed_runtime_v1;
pub mod context_planner_v1;

pub mod engine_profile_v190;

#[cfg_attr(not(any(test, windows)),allow(dead_code))]
pub(crate) mod windows_giz_v190;

#[cfg(all(windows, feature = "dev-tools"))]
pub fn windows_giz_candidate_v190() -> Option<serde_json::Value> {
    windows_giz_v190::detect()?.hint()
}
