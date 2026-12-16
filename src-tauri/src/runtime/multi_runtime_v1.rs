//! Development-only runtime contract for the measured Blackwell candidates.
//! Not a production authorization boundary. No process spawning, provisioning,
//! network calls, billing changes or task routing occur here.
#![allow(dead_code)]

use std::ffi::OsString;
use std::path::PathBuf;

pub const LAB_CONTEXT: u32 = 8192;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Engine {
    LlamaCpp,
    Zinc,
    GizInfer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelLayout {
    Gguf,
    CheckpointAndExperts,
    ModelDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Protocol {
    pub layout: ModelLayout,
    pub readiness_path: &'static str,
    pub completion_path: &'static str,
    // These are aliases for the existing/observed lab profiles, not a model registry.
    pub model_alias: &'static str,
}

pub fn protocol(engine: Engine) -> Protocol {
    let (layout, readiness_path, model_alias) = match engine {
        Engine::LlamaCpp => (ModelLayout::Gguf, "/health", "local-model"),
        Engine::Zinc => (ModelLayout::CheckpointAndExperts, "/v1/models", "qwen4-35b-a3b"),
        Engine::GizInfer => (ModelLayout::ModelDirectory, "/v1/models", "giztest"),
    };
    Protocol {
        layout,
        readiness_path,
        completion_path: "/v1/chat/completions",
        model_alias,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    SyntheticLab,
    Customer,
}

#[derive(Clone, Copy, Debug)]
pub struct Requirements {
    pub scope: Scope,
    pub dynamic_funding: bool,
    pub vision: bool,
    pub lora: bool,
    pub tool_calls: bool,
    pub strict_schema: bool,
    pub input_tokens: u32,
    pub max_output_tokens: Option<u32>,
}

// This deliberately admits only bounded synthetic text experiments.
// Input token counts must be supplied by a verified tokenizer in a future caller.
// It does not replace existing task authorization or certificate checks.
pub fn validate_lab_request(engine: Engine, req: Requirements) -> Result<u32, &'static str> {
    if req.scope != Scope::SyntheticLab {
        return Err("candidate_customer_execution_disabled");
    }
    if engine == Engine::LlamaCpp {
        return Err("legacy_llama_path_unchanged");
    }
    if req.dynamic_funding || req.vision || req.lora || req.tool_calls || req.strict_schema {
        return Err("candidate_feature_not_certified");
    }
    let output = req.max_output_tokens.ok_or("bounded_output_required")?;
    if output == 0 || output == u32::MAX || req.input_tokens == 0 {
        return Err("invalid_token_budget");
    }
    let total = req.input_tokens.checked_add(output).ok_or("context_overflow")?;
    if total > LAB_CONTEXT {
        return Err("context_limit_exceeded");
    }
    Ok(output)
}

#[derive(Clone, Debug)]
pub enum CandidateModel {
    Zinc {
        checkpoint: PathBuf,
        experts: PathBuf,
    },
    GizInfer {
        directory: PathBuf,
    },
}

#[derive(Clone, Debug)]
pub struct LaunchInputs {
    pub executable: PathBuf,
    pub home: PathBuf,
    pub model: CandidateModel,
}

#[derive(Clone, Debug)]
pub struct LaunchPlan {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub port: u16,
    pub protocol: Protocol,
}

fn strings(values: &[&str]) -> Vec<OsString> {
    values.iter().map(|value| OsString::from(*value)).collect()
}

fn absolute(path: &std::path::Path) -> Result<(), &'static str> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err("absolute_lab_path_required")
    }
}

// Reproduce the measured Linux one-slot, non-speculative profiles. This only
// builds argument vectors; a future supervisor must verify artifacts, reserve
// resources, own the port/process, isolate the child and check model readiness.
// Windows and macOS launch recipes intentionally remain unavailable.
pub fn linux_lab_launch(inputs: LaunchInputs) -> Result<LaunchPlan, &'static str> {
    if !cfg!(target_os = "linux") {
        return Err("native_candidate_profile_not_certified");
    }
    absolute(&inputs.executable)?;
    absolute(&inputs.home)?;
    let mut env = vec![(OsString::from("HOME"), inputs.home.as_os_str().to_os_string())];
    let (engine, cwd, args, port) = match inputs.model {
        CandidateModel::Zinc { checkpoint, experts } => {
            absolute(&checkpoint)?;
            absolute(&experts)?;
            let mut args = strings(&["serve", "--model"]);
            args.push(checkpoint.into_os_string());
            args.push("--experts".into());
            args.push(experts.into_os_string());
            args.extend(strings(&[
                "--gpu", "0", "--threads", "12", "--ctx", "8192", "--spec", "0",
                "--host", "127.0.0.1", "--port", "18083", "--sessions", "1",
                "--no-tools", "--conv-budget", "0",
            ]));
            for key in ["ZINC_VRAM_ADAPT", "ZINC_XCACHE_MB", "ZINC_XRES_LAYERS"] {
                env.push((key.into(), "0".into()));
            }
            (Engine::Zinc, inputs.home.join("zinc"), args, 18083)
        }
        CandidateModel::GizInfer { directory } => {
            absolute(&directory)?;
            let mut model_arg = OsString::from("giztest=");
            model_arg.push(directory.as_os_str());
            let mut args = strings(&["ai", "serve"]);
            args.push(model_arg);
            args.extend(strings(&[
                "--host", "127.0.0.1", "--port", "18084", "--slots", "1",
                "--context", "8192", "--drafts", "0", "--kv", "16",
                "--reserve", "8589934592",
            ]));
            let path = std::env::join_paths([
                inputs.home.join(".giz/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
            ]).map_err(|_| "invalid_lab_path")?;
            env.push(("PATH".into(), path));
            env.push(("TMPDIR".into(), inputs.home.join("tmp").into_os_string()));
            (Engine::GizInfer, inputs.home.clone(), args, 18084)
        }
    };
    Ok(LaunchPlan {
        executable: inputs.executable,
        cwd,
        args,
        env,
        port,
        protocol: protocol(engine),
    })
}


pub(crate) fn linux_candidate_launch_v190(
    inputs:LaunchInputs,port:u16,context:u32,threads:u32,
)->Result<LaunchPlan,&'static str>{
    if !cfg!(all(target_os="linux",target_arch="x86_64")){
        return Err("native_candidate_platform_not_certified");
    }
    if port<1024||matches!(port,18081|18082)
        ||context<256||context>match &inputs.model{
            CandidateModel::GizInfer{..}=>32768,
            _=>LAB_CONTEXT,
        }||threads==0||threads>64{
        return Err("native_candidate_resource_profile_invalid");
    }
    let mut plan=linux_lab_launch(inputs)?;
    fn arg(args:&mut [OsString],flag:&str,value:String)
        ->Result<(),&'static str>{
        let i=args.iter().position(|v|v==std::ffi::OsStr::new(flag))
            .ok_or("candidate_argument_missing")?;
        *args.get_mut(i+1).ok_or("candidate_argument_invalid")?=value.into();
        Ok(())
    }
    arg(&mut plan.args,"--port",port.to_string())?;
    match plan.protocol.layout{
        ModelLayout::CheckpointAndExperts=>{
            arg(&mut plan.args,"--ctx",context.to_string())?;
            arg(&mut plan.args,"--threads",threads.to_string())?;
        }
        ModelLayout::ModelDirectory=>{
            arg(&mut plan.args,"--context",context.to_string())?;
            plan.args.extend(strings(&["--device","gpu:0","--whole"]));
        }
        _=>return Err("candidate_layout_invalid"),
    }
    plan.port=port;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Requirements {
        Requirements {
            scope: Scope::SyntheticLab,
            dynamic_funding: false,
            vision: false,
            lora: false,
            tool_calls: false,
            strict_schema: false,
            input_tokens: 1024,
            max_output_tokens: Some(512),
        }
    }

    #[test]
    fn legacy_protocol_preserved() {
        let p = protocol(Engine::LlamaCpp);
        assert_eq!(p.layout, ModelLayout::Gguf);
        assert_eq!(p.readiness_path, "/health");
        assert_eq!(p.model_alias, "local-model");
    }

    #[test]
    fn candidate_protocols_are_distinct() {
        assert_eq!(protocol(Engine::Zinc).layout, ModelLayout::CheckpointAndExperts);
        assert_eq!(protocol(Engine::GizInfer).layout, ModelLayout::ModelDirectory);
        for engine in [Engine::Zinc, Engine::GizInfer] {
            assert_eq!(protocol(engine).readiness_path, "/v1/models");
            assert_eq!(protocol(engine).completion_path, "/v1/chat/completions");
        }
    }

    #[test]
    fn candidate_customer_and_funding_are_blocked() {
        for engine in [Engine::Zinc, Engine::GizInfer] {
            let mut req = request();
            req.scope = Scope::Customer;
            assert_eq!(validate_lab_request(engine, req), Err("candidate_customer_execution_disabled"));
            req.scope = Scope::SyntheticLab;
            req.dynamic_funding = true;
            assert_eq!(validate_lab_request(engine, req), Err("candidate_feature_not_certified"));
        }
    }

    #[test]
    fn unsupported_features_are_blocked() {
        for req in [
            Requirements { vision: true, ..request() },
            Requirements { lora: true, ..request() },
            Requirements { tool_calls: true, ..request() },
            Requirements { strict_schema: true, ..request() },
        ] {
            for engine in [Engine::Zinc, Engine::GizInfer] {
                assert_eq!(validate_lab_request(engine, req), Err("candidate_feature_not_certified"));
            }
        }
    }

    #[test]
    fn output_budget_must_be_finite_and_fit_context() {
        for engine in [Engine::Zinc, Engine::GizInfer] {
            for limit in [None, Some(0), Some(u32::MAX), Some(8192)] {
                assert!(validate_lab_request(engine, Requirements {
                    max_output_tokens: limit, ..request()
                }).is_err());
            }
            assert!(validate_lab_request(engine, Requirements {
                input_tokens: 0, ..request()
            }).is_err());
            assert!(validate_lab_request(engine, Requirements {
                input_tokens: u32::MAX, ..request()
            }).is_err());
            assert_eq!(validate_lab_request(engine, request()), Ok(512));
            assert_eq!(validate_lab_request(engine, Requirements {
                input_tokens: 7680, ..request()
            }), Ok(512));
        }
    }

    #[test]
    fn legacy_execution_not_replaced() {
        assert_eq!(validate_lab_request(Engine::LlamaCpp, request()), Err("legacy_llama_path_unchanged"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zinc_launch_is_loopback_and_non_speculative() {
        let plan = linux_lab_launch(LaunchInputs {
            executable: "/lab/home/zinc/zig-out/bin/zn".into(),
            home: "/lab/home".into(),
            model: CandidateModel::Zinc {
                checkpoint: "/lab/home/.zinc/models/raw".into(),
                experts: "/lab/home/.zinc/models/experts.q4x".into(),
            },
        }).unwrap();
        assert_eq!(plan.port, 18083);
        assert_eq!(plan.cwd, PathBuf::from("/lab/home/zinc"));
        assert_eq!(plan.args, strings(&[
            "serve", "--model", "/lab/home/.zinc/models/raw",
            "--experts", "/lab/home/.zinc/models/experts.q4x",
            "--gpu", "0", "--threads", "12", "--ctx", "8192", "--spec", "0",
            "--host", "127.0.0.1", "--port", "18083", "--sessions", "1",
            "--no-tools", "--conv-budget", "0",
        ]));
        assert_eq!(plan.protocol.model_alias, "qwen4-35b-a3b");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn giz_launch_is_loopback_and_non_speculative() {
        let plan = linux_lab_launch(LaunchInputs {
            executable: "/lab/giz-home/.giz/bin/giz".into(),
            home: "/lab/giz-home".into(),
            model: CandidateModel::GizInfer {
                directory: "/lab/giz-home/models/checkpoint".into(),
            },
        }).unwrap();
        assert_eq!(plan.port, 18084);
        assert_eq!(plan.args, strings(&[
            "ai", "serve", "giztest=/lab/giz-home/models/checkpoint",
            "--host", "127.0.0.1", "--port", "18084", "--slots", "1",
            "--context", "8192", "--drafts", "0", "--kv", "16",
            "--reserve", "8589934592",
        ]));
        assert_eq!(plan.protocol.model_alias, "giztest");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn relative_paths_are_rejected() {
        assert!(linux_lab_launch(LaunchInputs {
            executable: "giz".into(),
            home: "/lab/giz-home".into(),
            model: CandidateModel::GizInfer { directory: "/lab/models".into() },
        }).is_err());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn native_launch_is_not_claimed_on_other_platforms() {
        assert_eq!(linux_lab_launch(LaunchInputs {
            executable: PathBuf::new(),
            home: PathBuf::new(),
            model: CandidateModel::GizInfer { directory: PathBuf::new() },
        }).unwrap_err(), "native_candidate_profile_not_certified");
    }
}
