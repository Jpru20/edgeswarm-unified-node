use crate::core::{
    generation_policy::{
        production_generation_settings_adaptive_v1,
        production_generation_settings_v1,
        requested_json_root, JsonRoot,
    },
    vision_asset_fetch_v1::PreparedVisionAssetV1,
};
use base64::{
    engine::general_purpose::STANDARD as BASE64_STANDARD,
    Engine as _,
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "json_object_tests.rs"]
mod json_object_tests;

#[derive(Debug, Clone, Copy, Default)]
pub struct RuntimeContextV176 {
    pub generation_n_ctx: Option<u64>,
    pub runtime_n_ctx: Option<u64>,
    pub model_n_ctx_train: Option<u64>,
    pub total_slots: Option<u64>,
}

impl RuntimeContextV176 {
    fn from_props(v: &Value) -> Self {
        let read = |path: &str| v.pointer(path)
            .and_then(Value::as_u64).filter(|n| *n > 0);
        Self {
            generation_n_ctx: read("/default_generation_settings/n_ctx"),
            runtime_n_ctx: read("/n_ctx"),
            model_n_ctx_train: read("/n_ctx_train"),
            total_slots: read("/total_slots"),
        }
    }
}

#[derive(Debug, Default)]
pub struct RuntimeTelemetryV176 {
    pub context: RuntimeContextV176,
    pub prompt_n: Option<u64>,
    pub cache_n: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub first_content_ms: Option<u64>,
}

impl RuntimeTelemetryV176 {
    fn observe(&mut self, frame: &Value) {
        for (field, path) in [
            (&mut self.prompt_n, "/timings/prompt_n"),
            (&mut self.cache_n, "/timings/cache_n"),
            (&mut self.cached_tokens, "/usage/prompt_tokens_details/cached_tokens"),
        ] {
            if let Some(n) = frame.pointer(path).and_then(Value::as_u64) {
                *field = Some(n);
            }
        }
    }
}

#[derive(Debug)]
pub struct ProductionInferenceResult {
    pub runtime_telemetry_v176: RuntimeTelemetryV176,
    pub ai_output: String,
    pub latency_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub tokens_per_second: f64,
    pub prompt_eval_ms: Option<u64>,
    pub generation_ms: Option<u64>,
    pub max_tokens: u32,
    pub finish_reason: Option<String>,
    pub token_count_method: &'static str,
}

// Completion state is provider-reported; do not infer semantic completion from length.
fn completion_finish_reason_v1(message: &Value) -> Option<String> {
    message
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty() && reason.len() <= 64)
        .map(str::to_owned)
}

// SWARM_LOCAL_MULTIMODAL_INFERENCE_V1
fn vision_chat_content_v171(
    prompt: &str,
    assets: &[PreparedVisionAssetV1],
) -> Result<Value, String> {
    if assets.is_empty() {
        return Err(
            "vision_inference_assets_empty"
                .into()
        );
    }

    if assets.len() > 4 {
        return Err(
            "vision_inference_asset_count_exceeded"
                .into()
        );
    }

    let total_bytes =
        assets
            .iter()
            .try_fold(
                0_u64,
                |total, asset| {
                    total
                        .checked_add(
                            asset.size_bytes
                        )
                        .ok_or_else(|| {
                            "vision_inference_total_size_overflow"
                                .to_string()
                        })
                },
            )?;

    if total_bytes >
        40 * 1024 * 1024
    {
        return Err(
            "vision_inference_total_size_exceeded"
                .into()
        );
    }

    let mut content =
        Vec::with_capacity(
            assets.len() + 1
        );

    content.push(json!({
        "type": "text",
        "text": prompt
    }));

    for asset in assets {
        if !matches!(
            asset.media_type.as_str(),
            "image/jpeg"
                | "image/png"
                | "image/webp"
        ) {
            return Err(
                "vision_inference_media_type_unsupported"
                    .into()
            );
        }

        let bytes =
            fs::read(
                &asset.path
            )
            .map_err(|_| {
                "vision_inference_local_asset_read_failed"
                    .to_string()
            })?;

        if bytes.len() as u64
            != asset.size_bytes
        {
            return Err(
                "vision_inference_local_asset_size_mismatch"
                    .into()
            );
        }

        let encoded =
            BASE64_STANDARD.encode(
                &bytes
            );

        let data_uri =
            format!(
                "data:{};base64,{}",
                asset.media_type,
                encoded
            );

        content.push(json!({
            "type": "image_url",
            "image_url": {
                "url": data_uri
            }
        }));
    }

    Ok(
        Value::Array(content)
    )
}

use crate::runtime::multi_runtime_v1::{
    self as runtime_protocol_v190,Engine as InferenceEngineV190,
};

#[derive(Clone)]
pub struct ProductionLlamaClient {
    engine_v190:InferenceEngineV190,
    limits_v190:Option<(u32,u32)>,
    http: Client,
    base_url: String,
    context_v176: std::sync::Arc<std::sync::OnceLock<RuntimeContextV176>>,
    reasoning_support_v180: std::sync::Arc<std::sync::OnceLock<bool>>,
}

// ADAPTIVE_INFERENCE_TIMEOUT_V1
const LEGACY_INFERENCE_TIMEOUT_MS_V1: u64 = 105_000;

const ADAPTIVE_DEFAULT_ABSOLUTE_CEILING_MS_V1: u64 =
    900_000;

fn inference_request_timeout_v1(
    adaptive_execution: bool,
    absolute_ceiling_ms: Option<u64>,
) -> Duration {
    let timeout_ms =
        if adaptive_execution {
            absolute_ceiling_ms
                .unwrap_or(
                    ADAPTIVE_DEFAULT_ABSOLUTE_CEILING_MS_V1
                )
                .max(1)
        } else {
            LEGACY_INFERENCE_TIMEOUT_MS_V1
        };

    Duration::from_millis(timeout_ms)
}


fn select_generation_policy_v176(
    inference_prompt: &str,
    policy_prompt: Option<&str>,
    adaptive: bool,
    planner_json: bool,
    budget: Option<u32>,
) -> crate::core::generation_policy::GenerationSettings {
    if planner_json {
        return production_generation_settings_v1(
            "Return valid JSON only", None, budget
        );
    }

    let policy = policy_prompt.unwrap_or(inference_prompt);

    if adaptive {
        production_generation_settings_adaptive_v1(policy,None,budget)
    } else {
        production_generation_settings_v1(policy,None,budget)
    }
}

// Conservative expansion of the existing opt-in adaptive policy.
// Inspect the original customer instruction, not retrieved evidence.
// JSON formatting by itself is never permission to suppress reasoning.
fn routine_generation_instruction_v1(request: &str) -> bool {
    let request = request.trim_start();
    let request = request.strip_prefix("user:").unwrap_or(request).trim_start();
    let starts_routine = |s: &str| [
        "recommend ", "suggest ", "list ", "draft ",
        "rewrite ", "rephrase ", "proofread ", "summarize ", "summarise ",
        "write a short ", "write a brief ", "generate a short ", "create a short ",
        "extract ", "format ", "convert ", "reformat ", "translate "
    ].iter().any(|verb| s.trim_start().starts_with(verb));

    if starts_routine(request) {
        return true;
    }

    // Allow a short contextual preface followed by an explicit "based on ..."
    // instruction. Do not select direct mode from arbitrary quoted/evidence text.
    request.lines().take(8).map(str::trim).any(|line| {
        line.starts_with("based on ") &&
            line.split(',').skip(1).any(starts_routine)
    })
}

fn requires_reasoning_v180(p: &str) -> bool {
    // Preserve reasoning for complex or explicitly analytical work.
    [
        "code", "programming", "debug", "algorithm",
        "mathematical", "proof", "equation", "research",
        "analyze", "analyse", "compare", "trade-offs",
        "diagnose", "step by step", "think carefully",
        "reasoning", "think deeply", "complex",
        "medical", "legal", "financial",
        "calculate", "calculation", "solve", "derive", "evaluate",
        "optimize", "optimise", "prove", "tradeoff", "trade off",
        "step-by-step", "think hard", "think through", "reason through",
        "analysis", "in-depth", "in depth", "justify", "assess",
        "verify", "audit", "constraints", "medication", "treatment",
        "investment", "security", "architecture"
    ].iter().any(|term| p.contains(term))
}

fn direct_reasoning_eligible_v180(
    request: &str,
    grounded: bool,
) -> bool {
    let p = request.to_lowercase();
    if requires_reasoning_v180(&p) {
        return false;
    }

    if grounded && [
        "find", "list", "recommend", "suggest",
        "ideas", "what is", "who is", "when is",
        "where is", "how many", "how much"
    ].iter().any(|term| p.contains(term)) {
        return true;
    }

    routine_generation_instruction_v1(&p)
}

// Keep a small, explicit output budget available for the requested answer.
// An explicit array request needs its own root constraint. Keep the existing
// text response envelope, including streamed chunks, and allow empty arrays.
fn apply_short_answer_v190(body: &mut Value, original: &str, budget: Option<u64>) -> bool {
    if !matches!(budget, Some(1..=512)) {
        return false;
    }
    let text = original.trim().to_lowercase();
    if requires_reasoning_v180(&text) {
        return false;
    }
    if requested_json_root(original) == Some(JsonRoot::Array) {
        body["json_schema"] = json!({"type": "array"});
    } else {
        // Only the instruction line can request a word-limited, body-only draft.
        let instruction = text.lines().next().unwrap_or_default();
        let drafting = ["write ", "draft ", "rewrite ", "compose "]
            .iter().any(|verb| instruction.starts_with(verb));
        let word_limit = instruction.split_whitespace().zip(instruction.split_whitespace().skip(1))
            .any(|(qty, unit)| qty.parse::<u16>().is_ok_and(|n| n > 0) && unit.starts_with("words"));
        if !drafting || !word_limit ||
            !(instruction.contains("body only") || instruction.contains("only the body"))
        {
            return false;
        }
    }
    body["chat_template_kwargs"] = json!({"enable_thinking": false});
    true
}

// A reasoning-only length stop is classified only with positive runtime
// evidence: observed reasoning, no answer, length finish, and a measured
// completion count reaching the explicit authorized budget.
fn empty_output_failure_v1(
    reasoning_observed: bool,
    finish_reason: Option<&str>,
    requested_tokens: i64,
    completion_tokens: Option<u64>,
) -> &'static str {
    if reasoning_observed &&
        finish_reason == Some("length") &&
        requested_tokens > 0 &&
        completion_tokens == Some(requested_tokens as u64)
    {
        "production_reasoning_budget_exhausted"
    } else {
        "production_llama_empty_output"
    }
}

fn apply_direct_reasoning_v180(body: &mut Value) {
    body["reasoning_effort"] = json!("none");
    body["chat_template_kwargs"] =
        json!({"enable_thinking":false});
}

fn apply_object_schema(body: &mut Value, engine: InferenceEngineV190) {
    body["json_schema"] = json!({"type": "object"});
    // The Mac Gemma process also serves free-form requests with thinking
    // enabled. Keep the direct-answer setting local to the JSON request.
    if cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && engine == InferenceEngineV190::LlamaCpp
    {
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
    }
}

fn apply_gizinfer_reasoning_v190(body:&mut Value,direct:bool){
    body["reasoning_effort"]=json!(if direct{"off"}else{"high"});
    body["chat_template_kwargs"]=json!({"enable_thinking":!direct});
}

fn live_slot_context_v1(props:&Value,slots:&Value)->Result<u32,String>{
    crate::runtime::context_planner_v1::slot_layout_v1(props,slots)?
        .iter().map(|(_,n)|*n).min()
        .ok_or("controlled_context_slots_missing".into())
}

fn gizinfer_count_body_v190(body:&Value)->Result<Value,String>{
    let messages=body["messages"].as_array()
        .ok_or("gizinfer_chat_messages_missing")?;
    if messages.len()!=1||messages[0]["role"].as_str()!=Some("user")
        ||messages[0]["content"].as_str().is_none()
        ||body["model"].as_str()!=Some("giztest")
        ||["tools","json_schema","response_format"].iter()
            .any(|k|body.get(*k).is_some()){
        return Err("gizinfer_chat_profile_not_certified".into());
    }
    let mut count=json!({"model":body["model"],"messages":messages});
    match (body.get("reasoning_effort"),body.get("chat_template_kwargs")){
        (None,None)=>{},
        (Some(effort),Some(kwargs))=>{
            let thinking=match effort.as_str(){
                Some("off")=>false,
                Some("high")=>true,
                _=>return Err("gizinfer_reasoning_mode_not_certified".into()),
            };
            if kwargs!=&json!({"enable_thinking":thinking}){
                return Err("gizinfer_reasoning_settings_conflict".into());
            }
            count["reasoning_effort"]=effort.clone();
            count["chat_template_kwargs"]=kwargs.clone();
        }
        _=>return Err("gizinfer_reasoning_settings_incomplete".into()),
    }
    Ok(count)
}

fn require_controlled_live_context_v1(
    engine:InferenceEngineV190,
    limits:Option<(u32,u32)>,
    base:&str,body:&mut Value,authorized:Option<u64>,
    started:Instant,timeout:Duration,fence:&std::sync::atomic::AtomicBool,
    context_derived:bool,
)->Result<(u32,u32),String>{
    use crate::core::controlled_runtime_http_v1::ControlledHttpReader;
    let output=authorized.and_then(|n|u32::try_from(n).ok())
        .filter(|n|*n>0&&*n<u32::MAX)
        .ok_or("controlled_context_bounded_output_required")?;
    if body["max_tokens"].as_u64()!=Some(u64::from(output)){
        return Err("controlled_context_authorized_budget_changed".into());
    }
    let query=|path:&str,payload:Option<&Value>|->Result<Value,String>{
        let remaining=timeout.saturating_sub(started.elapsed());
        if remaining.is_zero(){return Err("controlled_context_deadline".into());}
        ControlledHttpReader::context_json_v1(base,path,payload,
            remaining.min(Duration::from_secs(12)),fence)
    };
    let counted=match engine{
        InferenceEngineV190::LlamaCpp=>
            query("/v1/chat/completions/input_tokens",Some(body))?,
        InferenceEngineV190::Zinc=>{
            let mut probe=body.clone();
            probe["n_predict"]=json!(0);
            probe["stream"]=json!(false);
            let result=query("/v1/chat/completions",Some(&probe))?;
            if result["usage"]["completion_tokens"].as_u64()!=Some(0){
                return Err("zinc_context_probe_generated_output".into());
            }
            json!({"input_tokens":result["usage"]["prompt_tokens"]})
        }
        InferenceEngineV190::GizInfer=>{
            let request=gizinfer_count_body_v190(body)?;
            query("/v1/messages/count_tokens",Some(&request))?
        }
    };
    let input=counted["input_tokens"].as_u64()
        .and_then(|n|u32::try_from(n).ok()).filter(|n|*n>0)
        .ok_or("controlled_context_input_count_missing")?;
    let signed_capacity=if engine==InferenceEngineV190::LlamaCpp{
        None
    }else{
        let (context,maximum)=limits.ok_or("engine_signed_limits_missing")?;
        if output>maximum{return Err("engine_output_budget_exceeded".into());}
        Some(context)
    };
    let capacity=if engine==InferenceEngineV190::GizInfer{
        let signed=signed_capacity.ok_or("gizinfer_signed_context_missing")?;
        let models=query("/v1/models",None)?;
        if !models["data"].as_array().is_some_and(|a|a.len()==1&&a[0]["id"].as_str()==Some("giztest")
            &&a[0]["max_model_len"].as_u64()==Some(u64::from(signed))){return Err("gizinfer_live_context_mismatch".into());}
        signed
    }else{
        let props=query("/props",None)?;
        let slots=query("/slots",None)?;
        let live=live_slot_context_v1(&props,&slots)?;
        signed_capacity.map_or(live,|limit|live.min(limit))
    };
    let output=if context_derived{
        if engine!=InferenceEngineV190::GizInfer{return Err("context_derived_runtime_denied".into());}
        crate::runtime::context_planner_v1::natural_output_capacity_v190(capacity,input,output).map_err(str::to_string)?
    }else{output};
    let needed=crate::runtime::context_planner_v1::require_slot_fit_v1(input,output,capacity).map_err(str::to_string)?;
    body["max_tokens"]=json!(output);
    println!("CONTROLLED_CONTEXT_FIT=PASS input={input} output={output} required={needed} capacity={capacity}");
    Ok((input,output))
}

impl ProductionLlamaClient {
    // Both response transports must budget the same way. Only the original
    // request can opt into a direct response, never appended retrieval data.
    fn apply_customer_reasoning(
        &self,
        body: &mut Value,
        original: &str,
        prompt: &str,
        mode: &str,
        budget: Option<u64>,
    ) {
        if cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && self.engine_v190 == InferenceEngineV190::LlamaCpp
            && mode == "general"
            && apply_short_answer_v190(body, original, budget)
        {
            println!("NODE_REASONING_MODE_V190=short_final_answer");
            return;
        }

        let grounded = prompt.strip_prefix(original.trim())
            .is_some_and(|s| s.trim_start().starts_with("[EDGESWARM_RETRIEVAL_CONTEXT_V1]"));
        let direct = direct_reasoning_eligible_v180(original, grounded);
        if self.engine_v190 == InferenceEngineV190::GizInfer {
            let direct = direct && std::env::var("SWARM_ADAPTIVE_REASONING_V1")
                .ok().as_deref().map_or(true, |v| v == "1");
            apply_gizinfer_reasoning_v190(body, direct);
            println!("GIZINFER_REASONING_MODE={}", if direct { "off" } else { "high" });
        } else if direct && self.adaptive_reasoning_supported_v180() {
            apply_direct_reasoning_v180(body);
            println!("NODE_REASONING_MODE_V180=direct");
        } else {
            println!("NODE_REASONING_MODE_V180=model_default");
        }
    }

    pub fn new(base_url: impl Into<String>) -> Result<Self, String> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .no_proxy()
            .build()
            .map_err(|_| "production_llama_client_build_failed".to_string())?;

        Ok(Self {
            engine_v190:InferenceEngineV190::LlamaCpp,
            limits_v190:None,
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            context_v176: Default::default(),
            reasoning_support_v180: Default::default(),
        })
    }


    pub(crate) fn new_owned_v190(
        runtime:&crate::runtime::managed_runtime_v1::ManagedRuntimeV1,
    )->Result<Self,String>{
        let mut client=Self::new(runtime.base_url())?;
        client.engine_v190=runtime.engine_v190();
        client.limits_v190=runtime.limits_v190();
        Ok(client)
    }

    fn adaptive_reasoning_supported_v180(&self) -> bool {
        if self.engine_v190!=InferenceEngineV190::LlamaCpp{return false;}

        if std::env::var("SWARM_ADAPTIVE_REASONING_V1")
            .ok().as_deref().map_or(!cfg!(any(target_os="windows", target_os="linux")), |v| v != "1") {
            return false;
        }

        if !crate::core::swarm_token_context_v1::
            is_loopback_runtime_v176(&self.base_url) {
            return false;
        }

        *self.reasoning_support_v180.get_or_init(|| {
            self.http.get(format!("{}/props",self.base_url))
                .timeout(Duration::from_secs(3))
                .send().ok()
                .and_then(|r|r.error_for_status().ok())
                .and_then(|r|r.json::<Value>().ok())
                .and_then(|v|v["chat_template"].as_str()
                    .map(|t|t.contains("enable_thinking")))
                .unwrap_or(false)
        })
    }


    pub fn health_check(&self) -> Result<(), String> {
        if self.engine_v190!=InferenceEngineV190::LlamaCpp{
            let protocol=runtime_protocol_v190::protocol(self.engine_v190);
            let fence=std::sync::atomic::AtomicBool::new(false);
            let data=crate::core::controlled_runtime_http_v1::
                ControlledHttpReader::context_json_v1(
                    &self.base_url,protocol.readiness_path,None,
                    Duration::from_secs(5),&fence)?;
            let ready=data["data"].as_array().is_some_and(|models|
                models.len()==1&&models[0]["id"].as_str()==Some(protocol.model_alias)
                &&models[0].pointer("/status/value").and_then(Value::as_str)
                    .map_or(true,|v|v=="loaded"));
            let ready=ready&&(self.engine_v190!=InferenceEngineV190::GizInfer||
                self.limits_v190.is_some_and(|(ctx,_)|data["data"][0]["max_model_len"].as_u64()==Some(u64::from(ctx))));
            return if ready{Ok(())}else{Err("candidate_model_not_ready".into())};
        }

        let response = self
            .http
            .get(format!("{}/health", self.base_url))
            .timeout(Duration::from_secs(20))
            .send()
            .map_err(|_| "production_llama_health_request_failed".to_string())?;

        if !response.status().is_success() {
            return Err(format!(
                "production_llama_not_ready_http_{}",
                response.status().as_u16()
            ));
        }

        if crate::core::swarm_token_context_v1::is_loopback_runtime_v176(&self.base_url) {
            self.context_v176.get_or_init(|| {
                let context = self.http
                    .get(format!("{}/props", self.base_url))
                    .timeout(Duration::from_secs(3))
                    .send().ok()
                    .and_then(|r| r.error_for_status().ok())
                    .and_then(|r| r.json::<Value>().ok())
                    .map(|v| RuntimeContextV176::from_props(&v))
                    .unwrap_or_default();
                println!("RUNTIME_CONTEXT_V176={context:?}");
                context
            });
        }
        Ok(())
    }


    pub(crate) fn gizinfer_evidence_count_v190(
        &self,prompt:&str,original:&str,
        timeout_ms:u64,fence:&std::sync::atomic::AtomicBool,
    )->Option<usize>{
        if self.engine_v190!=InferenceEngineV190::GizInfer||timeout_ms==0{
            return None;
        }
        let grounded=prompt.strip_prefix(original.trim())
            .is_some_and(|s|s.trim_start().starts_with("[EDGESWARM_RETRIEVAL_CONTEXT_V1]"));
        let direct=direct_reasoning_eligible_v180(original,grounded)
            &&std::env::var("SWARM_ADAPTIVE_REASONING_V1")
                .ok().as_deref().map_or(true,|v|v=="1");
        let mut body=json!({"model":"giztest","messages":[
            {"role":"user","content":prompt.trim()}]});
        apply_gizinfer_reasoning_v190(&mut body,direct);
        let count=gizinfer_count_body_v190(&body).ok()?;
        let response=crate::core::controlled_runtime_http_v1::
            ControlledHttpReader::context_json_v1(
                &self.base_url,"/v1/messages/count_tokens",Some(&count),
                Duration::from_millis(timeout_ms.min(12000)),fence).ok()?;
        response["input_tokens"].as_u64()
            .and_then(|n|usize::try_from(n).ok()).filter(|n|*n>0)
    }

    pub(crate) fn diagnostic_token_count_v176(&self, prompt: &str) -> Option<usize> {
        crate::core::swarm_token_context_v1::count_tokens_at_v176(
            &self.base_url, prompt
        ).ok()
    }

    // TRUE_NODE_CHUNK_STREAMING_V1
    // Reads llama.cpp OpenAI-compatible SSE deltas while preserving
    // the same complete final result used by normal consensus.
    pub fn execute_streaming<F>(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
        on_chunk: F,
    ) -> Result<ProductionInferenceResult, String>
    where
        F: FnMut(&str),
    {
        self.execute_streaming_with_policy(
            prompt,
            max_output_tokens,
            false,
            None,
            on_chunk,
            None,
            None,
            None,
            false,
            false,
        )
    }

    pub fn execute_streaming_adaptive<F>(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
        absolute_ceiling_ms: Option<u64>,
        on_chunk: F,
    ) -> Result<ProductionInferenceResult, String>
    where
        F: FnMut(&str),
    {
        self.execute_streaming_with_policy(
            prompt,
            max_output_tokens,
            true,
            absolute_ceiling_ms,
            on_chunk,
            None,
            None,
            None,
            false,
            false,
        )
    }

    fn execute_streaming_with_policy<F>(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
        adaptive_execution: bool,
        absolute_ceiling_ms: Option<u64>,
        mut on_chunk: F,
        policy_prompt: Option<&str>,
        funding_v176: Option<&crate::core::dynamic_funding_v176::FundingSessionV176>,
        controlled_fence: Option<&std::sync::atomic::AtomicBool>,
        giz_planner_v190: bool,
        context_derived_v190: bool,
    ) -> Result<ProductionInferenceResult, String>
    where
        F: FnMut(&str),
    {

        if self.engine_v190!=InferenceEngineV190::LlamaCpp &&
            (controlled_fence.is_none()||funding_v176.is_some()){
            return Err("candidate_execution_profile_not_certified".into());
        }

        if self.engine_v190!=InferenceEngineV190::LlamaCpp{
            let (_,maximum)=self.limits_v190.ok_or("engine_signed_limits_missing")?;
            if !max_output_tokens.is_some_and(|n|n>0&&n<=u64::from(maximum)){
                return Err("engine_output_budget_exceeded".into());
            }
        }
        let check_controlled_fence=||->Result<(),String>{
            if controlled_fence.is_some_and(|f|f.load(std::sync::atomic::Ordering::Acquire)){
                return Err("controlled_execution_fenced".into());
            }
            Ok(())
        };
        check_controlled_fence()?;
        let prompt = prompt.trim();

        if prompt.is_empty() {
            return Err("production_task_prompt_empty".into());
        }
        // No hidden task-length ceiling. A supplied budget remains authoritative;
        // otherwise the llama.cpp runtime stops naturally at EOS or context limit.
        let requested_u64 = max_output_tokens.unwrap_or(u32::MAX as u64).max(1);

        let requested =
            u32::try_from(requested_u64)
                .unwrap_or(u32::MAX);

        let generation = select_generation_policy_v176(
            prompt, policy_prompt, adaptive_execution, false,
            max_output_tokens.map(|_| requested),
        );

        let mut request_max_tokens: i64 =
            if generation.max_tokens == u32::MAX
            {
                -1
            } else {
                generation.max_tokens.max(1) as i64
            };

        let mut max_tokens =
            if request_max_tokens < 0 {
                0
            } else {
                request_max_tokens as u32
            };

        println!(
            "INFERENCE_OUTPUT_TOKEN_LIMIT={}",
            if request_max_tokens < 0 {
                "unbounded".to_string()
            } else {
                request_max_tokens.to_string()
            }
        );

        let mut body = json!({
            "model": runtime_protocol_v190::protocol(self.engine_v190).model_alias,
            "messages": [
                {
                    "role": "user",
                    "content": prompt
                }
            ],
            "temperature": generation.temperature,
            "top_p": generation.top_p,
            "max_tokens": request_max_tokens,
            "cache_prompt": !cfg!(any(target_os = "macos", target_os = "windows")),
            "stop": generation.stop,
            "stream": true,
            "stream_options": {
                "include_usage": true
            }
        });

        if let Some(funding) = funding_v176 {
            if request_max_tokens != -1 || !adaptive_execution {
                return Err("funding_inference_policy_conflict".into());
            }
            funding.check()?;
            body["swarmFundingV176"] = funding.request();
        }

        if funding_v176.is_none() {
            if let Some(original) = policy_prompt {
                self.apply_customer_reasoning(
                    &mut body, original, prompt, &generation.mode, max_output_tokens,
                );
            }
        }

        if giz_planner_v190 {
            apply_gizinfer_reasoning_v190(&mut body,true);
        }
        // llama.cpp accepts the same object constraint with or without
        // adaptive execution. Preserve the existing gates for other engines.
        if !giz_planner_v190 && generation.mode == "json"
            && (self.engine_v190 == InferenceEngineV190::LlamaCpp
                || (self.engine_v190 == InferenceEngineV190::Zinc && adaptive_execution))
        {
            apply_object_schema(&mut body, self.engine_v190);
        }

        let started = Instant::now();

        let request_timeout_v1 =
            inference_request_timeout_v1(
                adaptive_execution,
                absolute_ceiling_ms,
            );

        println!(
            "INFERENCE_REQUEST_TIMEOUT_MS={}",
            request_timeout_v1.as_millis()
        );

        check_controlled_fence()?;
        // Controlled requests use an interruptible, isolated local HTTP
        // connection. The legacy transport and existing SSE parser remain.
        let mut preflight_input_v190=None;
        let response:Box<dyn std::io::Read+'_>=if let Some(fence)=controlled_fence{
            use std::io::Read;
            let (input,output)=require_controlled_live_context_v1(
                self.engine_v190,self.limits_v190,&self.base_url,&mut body,max_output_tokens,
                started,request_timeout_v1,fence,context_derived_v190)?;
            preflight_input_v190=Some(input);
            request_max_tokens=i64::from(output);
            max_tokens=output;
            check_controlled_fence()?;
            let remaining=request_timeout_v1.saturating_sub(started.elapsed());
            if remaining.is_zero(){
                return Err("controlled_context_deadline".into());
            }
            let (status,mut reader)=crate::core::controlled_runtime_http_v1::ControlledHttpReader::open(
                &self.base_url,&body,remaining,fence)?;
            if !(200..300).contains(&status){
                let mut raw=Vec::new();
                let _=reader.by_ref().take(64*1024).read_to_end(&mut raw);
                check_controlled_fence()?;
                let body:String=String::from_utf8_lossy(&raw).replace('\r'," ").replace('\n'," ")
                    .chars().take(800).collect();
                return Err(runtime_http_failure_v176(status,&body));
            }
            Box::new(reader)
        }else{
            let response=self.http.post(format!("{}/v1/chat/completions",self.base_url))
                .header("Authorization","Bearer no-key").json(&body).timeout(request_timeout_v1)
                .send().map_err(|error|if error.is_timeout(){
                    "production_llama_stream_timeout".to_string()
                }else{"production_llama_stream_request_failed".to_string()})?;
            let status=response.status();
            if !status.is_success(){
                let body=response.text().unwrap_or_default().replace('\r'," ").replace('\n'," ");
                let body:String=body.chars().take(800).collect();
                return Err(runtime_http_failure_v176(status.as_u16(),&body));
            }
            Box::new(response)
        };
        let reader=BufReader::new(response);

        let mut output = String::new();

        let mut input_tokens = 0_u64;
        let mut output_tokens = 0_u64;
        let mut runtime_tps = None::<f64>;
        let mut telemetry = RuntimeTelemetryV176 {
            context: self.context_v176.get().copied().unwrap_or_default(),
            ..Default::default()
        };
        let mut prompt_eval_ms = None::<u64>;
        let mut generation_ms = None::<u64>;
        let mut finish_reason = None::<String>;
        let mut runtime_token_count_reported = false;
        let mut reasoning_observed_v1 = false;
        let mut completion_tokens_v1 = None::<u64>;

        let mut stream_done_v176 = false;
        for line_result in reader.lines() {
            check_controlled_fence()?;
            if let Some(funding) = funding_v176 { funding.check()?; }
            let line =
                line_result.map_err(|_| "production_llama_stream_read_failed".to_string())?;

            let line = line.trim();

            if line.is_empty() || line.starts_with(':') {
                continue;
            }

            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };

            let data = data.trim();

            if data == "[DONE]" {
                stream_done_v176 = true;
                break;
            }

            let parsed: Value = serde_json::from_str(data)
                .map_err(|_| "production_llama_stream_json_failed".to_string())?;

            if parsed.get("error").is_some() {
                return Err(if funding_v176.is_some() {
                    "funding_runtime_stream_error".into()
                } else {
                    "production_llama_stream_error".into()
                });
            }
            // Retain presence and counts only; never log or forward reasoning text.
            reasoning_observed_v1 |= parsed.pointer("/choices/0/delta/reasoning_content")
                .and_then(Value::as_str).map_or(false, |s| !s.is_empty());
            if let Some(n) = parsed.pointer("/usage/completion_tokens").and_then(Value::as_u64) {
                completion_tokens_v1 = Some(n);
            }
            telemetry.observe(&parsed);
            if let Some(reason) = completion_finish_reason_v1(&parsed) {
                finish_reason = Some(reason);
            }

            let delta = parsed
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
                .or_else(|| parsed.pointer("/choices/0/text").and_then(Value::as_str))
                .unwrap_or("");

            if !delta.is_empty() {
                if telemetry.first_content_ms.is_none() {
                    telemetry.first_content_ms = Some(started.elapsed().as_millis() as u64);
                }
                output.push_str(delta);
                on_chunk(delta);
            }

            if let Some(value) = parsed
                .pointer("/usage/prompt_tokens")
                .and_then(Value::as_u64)
                .or_else(|| parsed.pointer("/timings/prompt_n").and_then(Value::as_u64))
            {
                input_tokens = value;
            }

            if let Some(value) = parsed
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64)
                .or_else(|| {
                    parsed
                        .pointer("/timings/predicted_n")
                        .and_then(Value::as_u64)
                })
            {
                output_tokens = value;
                runtime_token_count_reported = true;
            }

            if let Some(value) = parsed
                .pointer("/timings/predicted_per_second")
                .and_then(Value::as_f64)
            {
                runtime_tps = Some(value);
            }

            if let Some(value) = parsed.pointer("/timings/prompt_ms").and_then(Value::as_f64) {
                prompt_eval_ms = Some(value.round() as u64);
            }

            if let Some(value) = parsed
                .pointer("/timings/predicted_ms")
                .and_then(Value::as_f64)
            {
                generation_ms = Some(value.round() as u64);
            }
        }

        if let Some(funding) = funding_v176 {
            funding.check()?;
            if !stream_done_v176 || !matches!(finish_reason.as_deref(), Some("stop" | "length")) {
                return Err("funding_runtime_stream_incomplete".into());
            }
        }
        check_controlled_fence()?;
        if controlled_fence.is_some() && (!stream_done_v176 || !matches!(finish_reason.as_deref(),Some("stop"|"length"))){
            return Err("controlled_runtime_stream_incomplete".into());
        }
        let output = output.trim();

        if output.is_empty() {
            return Err(empty_output_failure_v1(
                reasoning_observed_v1, finish_reason.as_deref(),
                request_max_tokens, completion_tokens_v1,
            ).into());
        }

        let ai_output = if output.starts_with('{') {
            match serde_json::from_str::<Value>(output) {
                Ok(Value::Object(object)) => serde_json::to_string(&Value::Object(object))
                    .map_err(|_| "production_output_encode_failed".to_string())?,

                _ => json!({
                    "response": output
                })
                .to_string(),
            }
        } else {
            json!({
                "response": output
            })
            .to_string()
        };

        let latency_ms = started.elapsed().as_millis() as u64;

        if self.engine_v190!=InferenceEngineV190::LlamaCpp{
            if preflight_input_v190.map(u64::from)!=Some(input_tokens)
                ||!runtime_token_count_reported
                ||completion_tokens_v1!=Some(output_tokens)
                ||output_tokens==0||output_tokens>u64::from(max_tokens){
                return Err("engine_exact_token_accounting_failed".into());
            }
        }

        if output_tokens == 0 {
            output_tokens = ((output.chars().count() as u64) + 3) / 4;
        }

        let tokens_per_second = runtime_tps.unwrap_or_else(|| {
            if latency_ms > 0 {
                output_tokens as f64 / (latency_ms as f64 / 1000.0)
            } else {
                0.0
            }
        });

        Ok(ProductionInferenceResult {
            runtime_telemetry_v176: telemetry,
            ai_output,
            latency_ms,
            input_tokens,
            output_tokens,
            tokens_per_second,
            prompt_eval_ms,
            generation_ms,
            max_tokens,
            finish_reason,
            token_count_method: if runtime_token_count_reported {
                "runtime-reported"
            } else {
                "node-char-estimate"
            },
        })
    }

    pub fn execute(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
    ) -> Result<ProductionInferenceResult, String> {
        self.execute_with_policy(
            prompt,
            max_output_tokens,
            false,
            None,
            None,
            false,
            None,
        )
    }

    pub fn execute_vision(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
        assets: &[PreparedVisionAssetV1],
    ) -> Result<ProductionInferenceResult, String> {
        self.execute_with_policy(
            prompt,
            max_output_tokens,
            false,
            None,
            Some(assets),
            false,
            None,
        )
    }

    pub fn execute_adaptive(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
        absolute_ceiling_ms: Option<u64>,
    ) -> Result<ProductionInferenceResult, String> {
        self.execute_with_policy(
            prompt,
            max_output_tokens,
            true,
            absolute_ceiling_ms,
            None,
            false,
            None,
        )
    }


    pub(crate) fn execute_gizinfer_web_planner_v190(
        &self,prompt:&str,ceiling:u64,
        fence:&std::sync::atomic::AtomicBool,
    )->Result<ProductionInferenceResult,String>{
        if self.engine_v190!=InferenceEngineV190::GizInfer{
            return Err("gizinfer_planner_runtime_mismatch".into());
        }
        let result=self.execute_streaming_with_policy(
            prompt,Some(512),true,Some(ceiling),|_|{},
            None,None,Some(fence),true,false
        )?;
        if result.finish_reason.as_deref()!=Some("stop"){
            return Err("gizinfer_planner_incomplete".into());
        }
        Ok(result)
    }

    pub(crate) fn execute_web_planner_v176(
        &self, prompt: &str,
    ) -> Result<ProductionInferenceResult, String> {
        self.execute_with_policy(
            prompt, Some(96), false, None, None, true, None,
        )
    }


    pub(crate) fn funding_base_url_v176(&self) -> &str { &self.base_url }

    pub(crate) fn execute_customer_v176(
        &self,
        prompt: &str,
        policy_prompt: &str,
        budget: Option<u64>,
        adaptive: bool,
        ceiling: Option<u64>,
        vision: Option<&[PreparedVisionAssetV1]>,
        callback: Option<&mut dyn FnMut(&str)>,
        funding_v176: Option<&crate::core::dynamic_funding_v176::FundingSessionV176>,
    ) -> Result<ProductionInferenceResult,String> {
        if funding_v176.is_some() && (vision.is_some() || callback.is_none()) {
            return Err("funding_runtime_mode_unsupported".into());
        }
        if let Some(assets) = vision {
            self.execute_with_policy(
                prompt,budget,false,None,Some(assets),
                false,Some(policy_prompt)
            )
        } else if let Some(callback) = callback {
            self.execute_streaming_with_policy(
                prompt,budget,adaptive,ceiling,callback,
                Some(policy_prompt),funding_v176,None,false,false,
            )
        } else {
            self.execute_with_policy(
                prompt,budget,adaptive,ceiling,None,
                false,Some(policy_prompt)
            )
        }
    }

    // Same production rendering, policy, usage and streaming parser. A
    // fence closes the local response at the next readable boundary; this
    // is not a certified physical abort of the shared runtime.
    pub(crate) fn execute_customer_controlled_v1(
        &self,prompt:&str,policy_prompt:&str,budget:Option<u64>,ceiling:Option<u64>,
        callback:&mut dyn FnMut(&str),fence:&std::sync::atomic::AtomicBool
    )->Result<ProductionInferenceResult,String>{
        self.execute_streaming_with_policy(prompt,budget,true,ceiling,callback,Some(policy_prompt),None,Some(fence),false,false)
    }

    pub(crate) fn execute_customer_controlled_budget_v190(
        &self,prompt:&str,policy_prompt:&str,budget:Option<u64>,ceiling:Option<u64>,
        callback:&mut dyn FnMut(&str),fence:&std::sync::atomic::AtomicBool,context_derived:bool,
    )->Result<ProductionInferenceResult,String>{
        if context_derived&&self.engine_v190!=InferenceEngineV190::GizInfer{return Err("context_derived_runtime_denied".into());}
        self.execute_streaming_with_policy(prompt,budget,true,ceiling,callback,Some(policy_prompt),None,Some(fence),false,context_derived)
    }

    pub(crate) fn gizinfer_context_v190(&self)->Option<u32>{
        if self.engine_v190==InferenceEngineV190::GizInfer{self.limits_v190.map(|x|x.0)}else{None}
    }

    fn execute_with_policy(
        &self,
        prompt: &str,
        max_output_tokens: Option<u64>,
        adaptive_execution: bool,
        absolute_ceiling_ms: Option<u64>,
        vision_assets:
            Option<&[PreparedVisionAssetV1]>,
        planner_json: bool,
        policy_prompt: Option<&str>,
    ) -> Result<ProductionInferenceResult, String> {
        if self.engine_v190!=InferenceEngineV190::LlamaCpp{
            return Err("candidate_legacy_execution_not_certified".into());
        }
        let prompt = prompt.trim();

        if prompt.is_empty() {
            return Err("production_task_prompt_empty".into());
        }
        // No hidden task-length ceiling. A supplied budget remains authoritative;
        // otherwise the llama.cpp runtime stops naturally at EOS or context limit.
        let requested_u64 = max_output_tokens.unwrap_or(u32::MAX as u64).max(1);

        let requested =
            u32::try_from(requested_u64)
                .unwrap_or(u32::MAX);

        let generation = select_generation_policy_v176(
            prompt, policy_prompt, adaptive_execution, planner_json,
            max_output_tokens.map(|_| requested),
        );

        let request_max_tokens: i64 =
            if generation.max_tokens == u32::MAX
            {
                -1
            } else {
                generation.max_tokens.max(1) as i64
            };

        let max_tokens =
            if request_max_tokens < 0 {
                0
            } else {
                request_max_tokens as u32
            };

        println!(
            "INFERENCE_OUTPUT_TOKEN_LIMIT={}",
            if request_max_tokens < 0 {
                "unbounded".to_string()
            } else {
                request_max_tokens.to_string()
            }
        );

        let user_content_v171 =
            match vision_assets {
                Some(assets) => {
                    println!(
                        "VISION_INFERENCE_ASSET_COUNT={}",
                        assets.len()
                    );

                    vision_chat_content_v171(
                        prompt,
                        assets,
                    )?
                }

                None =>
                    Value::String(
                        prompt.to_string()
                    ),
            };

        let mut body = json!({
            "model": runtime_protocol_v190::protocol(self.engine_v190).model_alias,
            "messages": [
                {
                    "role": "user",
                    "content": user_content_v171
                }
            ],
            "temperature": generation.temperature,
            "top_p": generation.top_p,
            "max_tokens": request_max_tokens,
            "cache_prompt": !cfg!(any(target_os = "macos", target_os = "windows")),
            "stop": generation.stop,
            "stream": false
        });

        if !planner_json && vision_assets.is_none() {
            if let Some(original) = policy_prompt {
                self.apply_customer_reasoning(
                    &mut body, original, prompt, &generation.mode, max_output_tokens,
                );
            }
        }

        // JSON_CONSTRAINED_GENERATION_V1
        // Keep live customer execution aligned with certification:
        // JSON-mode tasks use llama.cpp constrained JSON generation.
        // WEB_PLANNER_THINKING_ISOLATION_V176
        if planner_json {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
            body["json_schema"] = json!({
    "oneOf": [
        {
            "type": "object",
            "properties": {
                "action": {
                    "const": "search"
                },
                "query": {
                    "type": "string"
                }
            },
            "required": [
                "action",
                "query"
            ],
            "additionalProperties": false
        },
        {
            "type": "object",
            "properties": {
                "action": {
                    "const": "done"
                }
            },
            "required": [
                "action"
            ],
            "additionalProperties": false
        }
    ]
});
        } else if generation.mode == "json" {
            apply_object_schema(&mut body, self.engine_v190);
        }

        let started = Instant::now();

        let response = self
            .http
            .post(format!("{}/v1/chat/completions", self.base_url))
            .header("Authorization", "Bearer no-key")
            .json(&body)
            .timeout(
                inference_request_timeout_v1(
                    adaptive_execution,
                    absolute_ceiling_ms,
                )
            )
            .send()
            .map_err(|error| {
                if error.is_timeout() {
                    "production_llama_timeout".to_string()
                } else {
                    "production_llama_request_failed".to_string()
                }
            })?;

        let status = response.status();

        let raw = response
            .text()
            .map_err(|_| "production_llama_response_read_failed".to_string())?;

        if !status.is_success() {
            let body =
                raw
                    .replace('\r', " ")
                    .replace('\n', " ");

            let body: String =
                body
                    .chars()
                    .take(800)
                    .collect();

            return Err(runtime_http_failure_v176(status.as_u16(), &body));
        }let parsed: Value = serde_json::from_str(&raw)
            .map_err(|_| "production_llama_response_invalid".to_string())?;

        let output = parsed
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        if output.is_empty() {
            let reasoning_observed = parsed.pointer("/choices/0/message/reasoning_content")
                .and_then(Value::as_str).map_or(false, |s| !s.is_empty());
            let finish_reason = completion_finish_reason_v1(&parsed);
            let completion_tokens = parsed.pointer("/usage/completion_tokens")
                .and_then(Value::as_u64);
            return Err(empty_output_failure_v1(
                reasoning_observed, finish_reason.as_deref(),
                request_max_tokens, completion_tokens,
            ).into());
        }

        let ai_output = if generation.mode == "json" {
            match serde_json::from_str::<Value>(output) {
                Ok(Value::Object(object)) => serde_json::to_string(&Value::Object(object))
                    .map_err(|_| "production_output_encode_failed".to_string())?,
                Ok(_) => {
                    return Err("production_json_output_not_object".into());
                }
                Err(_) => {
                    return Err("production_json_output_invalid".into());
                }
            }
        } else if output.starts_with('{') {
            match serde_json::from_str::<Value>(output) {
                Ok(Value::Object(object)) => serde_json::to_string(&Value::Object(object))
                    .map_err(|_| "production_output_encode_failed".to_string())?,
                _ => json!({"response": output}).to_string(),
            }
        } else {
            json!({"response": output}).to_string()
        };

        let latency_ms = started.elapsed().as_millis() as u64;

        let input_tokens = parsed
            .pointer("/usage/prompt_tokens")
            .and_then(Value::as_u64)
            .or_else(|| parsed.pointer("/timings/prompt_n").and_then(Value::as_u64))
            .unwrap_or(0);

        let mut telemetry = RuntimeTelemetryV176 {
            context: self.context_v176.get().copied().unwrap_or_default(),
            ..Default::default()
        };
        telemetry.observe(&parsed);
        let finish_reason = completion_finish_reason_v1(&parsed);

        let output_tokens = parsed
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_u64)
            .or_else(|| {
                parsed
                    .pointer("/timings/predicted_n")
                    .and_then(Value::as_u64)
            })
            .unwrap_or(0);

        let tokens_per_second = parsed
            .pointer("/timings/predicted_per_second")
            .and_then(Value::as_f64)
            .unwrap_or_else(|| {
                if latency_ms > 0 {
                    output_tokens as f64 / (latency_ms as f64 / 1000.0)
                } else {
                    0.0
                }
            });

        let prompt_eval_ms = parsed
            .pointer("/timings/prompt_ms")
            .and_then(Value::as_f64)
            .map(|value| value.round() as u64);

        let generation_ms = parsed
            .pointer("/timings/predicted_ms")
            .and_then(Value::as_f64)
            .map(|value| value.round() as u64);

        Ok(ProductionInferenceResult {
            runtime_telemetry_v176: telemetry,
            ai_output,
            latency_ms,
            input_tokens,
            output_tokens,
            tokens_per_second,
            prompt_eval_ms,
            generation_ms,
            max_tokens,
            finish_reason,
            token_count_method: if output_tokens > 0 {
                "runtime-reported"
            } else {
                "node-unavailable"
            },
        })
    }
}

#[cfg(test)]
mod vision_payload_tests_v171 {
    use super::*;

    #[test]
    fn vision_payload_v171_uses_data_uri_not_file_path() {
        let root =
            std::env::temp_dir()
                .join(
                    "swarm-vision-payload-v171"
                );

        let _ =
            std::fs::remove_dir_all(
                &root
            );

        std::fs::create_dir_all(
            &root
        )
        .unwrap();

        let path =
            root.join(
                "image.png"
            );

        std::fs::write(
            &path,
            b"png-test"
        )
        .unwrap();

        let asset =
            PreparedVisionAssetV1 {
                asset_id:
                    "img_test".into(),
                media_type:
                    "image/png".into(),
                sha256:
                    "a".repeat(64),
                size_bytes:
                    8,
                path,
            };

        let content =
            vision_chat_content_v171(
                "Describe this image.",
                &[asset],
            )
            .unwrap();

        assert_eq!(
            content[0]["type"],
            "text"
        );

        let url =
            content[1]
                ["image_url"]
                ["url"]
                .as_str()
                .unwrap();

        assert!(
            url.starts_with(
                "data:image/png;base64,"
            )
        );

        assert!(
            !url.contains(
                "swarm-vision-payload-v171"
            )
        );

        let _ =
            std::fs::remove_dir_all(
                root
            );
    }
}

// Completion/length tests reuse the production parser; no synthetic executor.
#[cfg(test)]
mod finish_reason_tests {
    use super::*;
    #[test]
    fn records_natural_stop_and_token_exhaustion() {
        assert_eq!(
            completion_finish_reason_v1(&json!({"choices":[{"finish_reason":"stop"}]})),
            Some("stop".to_string())
        );
        assert_eq!(
            completion_finish_reason_v1(&json!({"choices":[{"finish_reason":"length"}]})),
            Some("length".to_string())
        );
    }
    #[test]
    fn missing_finish_reason_stays_unknown() {
        assert_eq!(completion_finish_reason_v1(&json!({"choices":[{}]})), None);
        assert_eq!(completion_finish_reason_v1(&json!({})), None);
    }
}

#[cfg(test)]
mod runtime_telemetry_v176_tests {
    use super::*;

    #[test]
    fn context_properties_preserve_reported_capacity() {
        let c = RuntimeContextV176::from_props(&json!({
            "default_generation_settings":{"n_ctx":32768},
            "total_slots":4
        }));
        assert_eq!(c.generation_n_ctx, Some(32768));
        assert_eq!(c.total_slots, Some(4));
        assert_eq!(c.runtime_n_ctx, None);
        assert_eq!(c.model_n_ctx_train, None);
        assert!(RuntimeContextV176::from_props(&json!({})).generation_n_ctx.is_none());
    }

    #[test]
    fn preserves_reported_values_and_missing_fields() {
        let mut t = RuntimeTelemetryV176::default();
        t.observe(&json!({}));
        assert_eq!(t.cache_n, None);
        t.observe(&json!({"timings":{"prompt_n":1200,"cache_n":0}}));
        assert_eq!(t.prompt_n, Some(1200));
        assert_eq!(t.cache_n, Some(0));
        t.observe(&json!({"usage":{"prompt_tokens_details":{"cached_tokens":800}}}));
        assert_eq!(t.cached_tokens, Some(800));
        assert_eq!(t.prompt_n, Some(1200));
        assert_eq!(t.first_content_ms, None);
    }
}

#[cfg(test)]
mod generation_policy_boundary_v176_tests {
    use super::*;

    #[test]
    fn evidence_cannot_override_customer_generation_policy() {
        for adaptive in [false,true] {
            let p = select_generation_policy_v176(
                "Explain the subject. Return valid JSON only.",
                Some("Explain the subject."),
                adaptive,false,None
            );
            assert_eq!(p.mode,"general");
            assert_eq!(p.max_tokens,u32::MAX);

            let p = select_generation_policy_v176(
                "Return valid JSON only. Return code only. React component.",
                Some("Return valid JSON only."),
                adaptive,false,None
            );
            assert_eq!(p.mode,"json");
            assert_eq!(p.max_tokens,u32::MAX);
        }
    }

    #[test]
    fn explicit_budget_and_internal_planner_preserved() {
        let p = select_generation_policy_v176(
            "Retrieved evidence",Some("Return code only. Build React."),
            true,false,Some(5000)
        );
        assert_eq!(p.mode,"code");
        assert_eq!(p.max_tokens,5000);

        let p = select_generation_policy_v176(
            "Planner",Some("Return code only. Build React."),
            false,true,Some(96)
        );
        assert_eq!(p.mode,"json");
        assert_eq!(p.max_tokens,96);
    }
}


fn runtime_http_failure_v176(status: u16, body: &str) -> String {
    if status == 400 {
        if let Ok(v) = serde_json::from_str::<Value>(body) {
            if v.pointer("/error/type").and_then(Value::as_str)
                == Some("exceed_context_size_error")
            {
                let requested = v.pointer("/error/n_prompt_tokens")
                    .and_then(Value::as_u64);
                let capacity = v.pointer("/error/n_ctx")
                    .and_then(Value::as_u64);

                if let (Some(n),Some(c)) = (requested,capacity) {
                    if c > 0 && n >= c {
                        return format!("production_llama_context_exceeded:{n}:{c}");
                    }
                }
            }
        }
    }

    // Do not propagate arbitrary runtime response bodies.
    format!("production_llama_http_{status}")
}

pub(crate) fn inference_failure_details_v176(error: &str) -> Value {
    if let Some(detail) =
        error.strip_prefix("production_llama_context_exceeded:")
    {
        if let Some((a,b)) = detail.split_once(':') {
            if let (Ok(n),Ok(c)) = (a.parse::<u64>(),b.parse::<u64>()) {
                if c > 0 && n >= c {
                    return json!({
                        "version":"inference-failure-v176",
                        "code":"context_capacity_exceeded",
                        "stage":"prompt_admission",
                        "httpStatus":400,
                        "promptTokens":n,
                        "contextTokens":c,
                        "excessTokens":n-c
                    });
                }
            }
        }
    }

    if let Some(status) = error.strip_prefix("production_llama_http_")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| (100..=599).contains(s))
    {
        return json!({
            "version":"inference-failure-v176",
            "code":"runtime_http_error",
            "httpStatus":status
        });
    }

    let code = match error {
        "dynamic_funding_reload_required" => "dynamic_funding_reload_required",
        "dynamic_funding_execution_deadline" => "dynamic_funding_execution_deadline",
        "dynamic_funding_progress_fenced" => "dynamic_funding_progress_fenced",
        "funding_start_unconfirmed" => "funding_service_unconfirmed",
        "funding_runtime_stream_incomplete" => "funding_runtime_stream_incomplete",
        "funding_runtime_stream_error" => "funding_runtime_stream_error",
        "production_llama_timeout" |
        "production_llama_stream_timeout" => "runtime_timeout",
        "production_llama_request_failed" |
        "production_llama_stream_request_failed" => "runtime_request_failed",
        "production_reasoning_budget_exhausted" => "reasoning_budget_exhausted",
        "production_llama_empty_output" => "runtime_empty_output",
        "production_json_output_invalid" |
        "production_json_output_not_object" => "runtime_invalid_json",
        "production_llama_response_read_failed" => "runtime_response_read_failed",
        "production_llama_response_invalid" => "runtime_response_invalid",
        "production_llama_stream_read_failed" => "runtime_stream_read_failed",
        "production_llama_stream_json_failed" => "runtime_stream_json_failed",
        "production_llama_stream_error" => "runtime_stream_error",
        _ => "runtime_inference_failed"
    };

    json!({
        "version":"inference-failure-v176",
        "code":code
    })
}

#[cfg(test)]
mod runtime_failure_v176_tests {
    use super::*;

    #[test]
    fn preserves_measured_context_failure() {
        let raw = r#"{"error":{"code":400,"message":"request exceeds context","type":"exceed_context_size_error","n_prompt_tokens":2077,"n_ctx":1024}}"#;
        let failure = runtime_http_failure_v176(400,raw);
        let d = inference_failure_details_v176(&failure);

        assert_eq!(d["code"],"context_capacity_exceeded");
        assert_eq!(d["promptTokens"],2077);
        assert_eq!(d["contextTokens"],1024);
        assert_eq!(d["excessTokens"],1053);
    }

    #[test]
    fn unknown_errors_do_not_leak_runtime_body() {
        let failure = runtime_http_failure_v176(
            500,"PRIVATE_CUSTOMER_CONTENT"
        );
        let d = inference_failure_details_v176(&failure);
        assert_eq!(d["code"],"runtime_http_error");
        assert_eq!(d["httpStatus"],500);
        assert!(!d.to_string().contains("PRIVATE_CUSTOMER_CONTENT"));
    }

    #[test]
    fn inconsistent_capacity_is_not_fabricated() {
        let raw = r#"{"error":{"type":"exceed_context_size_error","n_prompt_tokens":50,"n_ctx":1024}}"#;
        let failure = runtime_http_failure_v176(400,raw);
        let d = inference_failure_details_v176(&failure);
        assert_eq!(d["code"],"runtime_http_error");
        assert!(d.get("excessTokens").is_none());
    }
}

#[cfg(test)]
mod adaptive_reasoning_v180_tests {
    use super::*;

    #[test]
    fn workload_selection() {
        for prompt in [
            "Find five date-night ideas.",
            "What is the current population?",
            "List the available events."
        ] {
            assert!(direct_reasoning_eligible_v180(prompt,true));
        }

        for prompt in [
            "Write code for a distributed scheduler.",
            "Debug this Python function.",
            "Compare competing research findings.",
            "Solve this complex mathematical problem.",
            "Think carefully before recommending a solution."
        ] {
            assert!(!direct_reasoning_eligible_v180(prompt,true));
        }

        for streaming in [true,false] {
            let mut body=json!({"max_tokens":3000,"stream":streaming});
            apply_direct_reasoning_v180(&mut body);
            assert_eq!(body["max_tokens"],3000);
            assert_eq!(body["stream"],streaming);
            assert_eq!(body["reasoning_effort"],"none");
        }

        println!("WORKLOAD_REASONING_SELECTION=PASS");
        println!("EXISTING_OUTPUT_BUDGETS=PRESERVED");
    }

    #[test]
    #[ignore]
    fn stockholm_adaptive_reasoning() {
        let request=fs::read_to_string(
            "/tmp/swarm-original-collection-request.txt").unwrap();
        let evidence=fs::read_to_string(format!(
            "{}/swarm-autonomous-collection-v2.json",
            std::env::var("HOME").unwrap())).unwrap();

        let llama=ProductionLlamaClient::new(
            "http://127.0.0.1:18082").unwrap();
        llama.health_check().unwrap();

        assert!(llama.adaptive_reasoning_supported_v180(),
            "RUNTIME_THINKING_CONTROL_NOT_DETECTED");
        assert!(direct_reasoning_eligible_v180(&request,true),
            "DIRECT_MODE_NOT_SELECTED");

        let prompt=format!(
            "{}\n\n[EDGESWARM_RETRIEVAL_CONTEXT_V1]\n\
             SOURCE-BACKED CANDIDATES:\n{}\n\
             Preserve supported facts and links. \
             Do not invent missing prices. \
             Return the requested complete JSON only.",
            request,evidence);

        let mut callback=|_: &str| {};
        let r=llama.execute_customer_v176(
            &prompt,&request,Some(3000),true,Some(900000),
            None,Some(&mut callback),None).unwrap();

        println!("FIRST_CONTENT_MS={:?}",r.runtime_telemetry_v176.first_content_ms);
        println!("TOTAL_MS={}",r.latency_ms);
        println!("INPUT_TOKENS={}",r.input_tokens);
        println!("OUTPUT_TOKENS={}",r.output_tokens);
        println!("FINISH_REASON={:?}",r.finish_reason);
        println!("ANSWER={}",r.ai_output);

        assert_eq!(r.finish_reason.as_deref(),Some("stop"));
        let mut answer:Value=serde_json::from_str(&r.ai_output).unwrap();
        if let Some(s)=answer["response"].as_str() {
            answer=serde_json::from_str(s).unwrap();
        }
        assert_eq!(answer["ideas"].as_array().unwrap().len(),5);
        println!("JSON_COMPLETION=PASS");
    }
}

#[test]
#[ignore]
fn adaptive_reasoning_code_replay_v180() {
    let prompt = "Write Python code implementing merge_intervals(intervals). \
        Merge overlapping closed intervals, handle empty input, \
        nested intervals and unsorted input without mutating the input. \
        Return valid JSON only with the key \"code\".";

    assert!(!direct_reasoning_eligible_v180(prompt,false));

    let llama=ProductionLlamaClient::new(
        "http://127.0.0.1:18082").unwrap();
    llama.health_check().unwrap();

    let mut callback=|_: &str| {};
    let r=llama.execute_customer_v176(
        prompt,prompt,Some(3000),true,Some(900000),
        None,Some(&mut callback),None).unwrap();

    println!("TOTAL_MS={}",r.latency_ms);
    println!("OUTPUT_TOKENS={}",r.output_tokens);
    println!("FINISH_REASON={:?}",r.finish_reason);
    println!("ANSWER={}",r.ai_output);
    assert_eq!(r.finish_reason.as_deref(),Some("stop"));
}


#[cfg(test)]
mod adaptive_reasoning_budget_v1_tests {
    use super::*;

    #[test]
    fn routine_generation_with_context_is_eligible() {
        for request in [
            "Recommend exactly five books. Return only valid JSON.",
            "USER:\nA reader has a book in their library.\n\nBased on its themes, subjects, and authors, recommend five books.\nReturn ONLY valid JSON, no markdown.",
            "Suggest five short captions.",
            "Rewrite this email in a friendly tone.",
            "Draft a brief welcome note.",
            "Summarize this paragraph."
        ] {
            assert!(direct_reasoning_eligible_v180(request, false), "{request}");
        }
    }

    #[test]
    fn complex_and_ambiguous_requests_keep_model_reasoning() {
        for request in [
            "Return ONLY valid JSON. Solve a mathematical problem.",
            "Recommend a financial investment.",
            "Recommend an optimal solution and justify the trade-offs.",
            "Write code for a distributed scheduler.",
            "Think carefully and recommend five actions.",
            "Return only valid JSON.",
            "Explain the cause of the event."
        ] {
            assert!(!direct_reasoning_eligible_v180(request, false), "{request}");
        }
    }

    #[test]
    fn exhaustion_requires_measured_evidence() {
        assert_eq!(empty_output_failure_v1(true, Some("length"), 1024, Some(1024)),
            "production_reasoning_budget_exhausted");
        for (observed, reason, budget, used) in [
            (false, Some("length"), 1024, Some(1024)),
            (true, Some("stop"), 1024, Some(1024)),
            (true, Some("length"), 1024, None),
            (true, Some("length"), 1024, Some(512)),
            (true, Some("length"), -1, Some(1024)),
        ] {
            assert_eq!(empty_output_failure_v1(observed, reason, budget, used),
                "production_llama_empty_output");
        }
    }

    #[test]
    fn diagnostic_codes_are_distinct_and_redacted() {
        for (internal, expected) in [
            ("production_reasoning_budget_exhausted", "reasoning_budget_exhausted"),
            ("production_llama_empty_output", "runtime_empty_output"),
            ("production_json_output_invalid", "runtime_invalid_json"),
            ("production_json_output_not_object", "runtime_invalid_json"),
            ("production_llama_response_read_failed", "runtime_response_read_failed"),
            ("production_llama_response_invalid", "runtime_response_invalid"),
            ("production_llama_stream_read_failed", "runtime_stream_read_failed"),
            ("production_llama_stream_json_failed", "runtime_stream_json_failed"),
            ("production_llama_stream_error", "runtime_stream_error"),
            ("unknown private diagnostic", "runtime_inference_failed"),
        ] {
            let value = inference_failure_details_v176(internal);
            assert_eq!(value["code"], expected);
            assert!(!value.to_string().contains("unknown private diagnostic"));
        }
    }
}

#[cfg(test)]
mod gizinfer_token_count_v190_tests {
    use super::*;

    #[test]
    fn gizinfer_token_count_preserves_exact_messages(){
        let body=json!({
            "model":"giztest",
            "messages":[{"role":"user","content":"Calculate 17 times 3."}],
            "max_tokens":128,"stream":true
        });
        let count=gizinfer_count_body_v190(&body).unwrap();
        assert_eq!(count["messages"],body["messages"]);
        assert_eq!(count["model"],body["model"]);
        assert!(count.get("max_tokens").is_none());
        assert!(count.get("stream").is_none());

        let mut bad=body.clone();
        bad["json_schema"]=json!({"type":"object"});
        assert!(gizinfer_count_body_v190(&bad).is_err());

        let mut bad=body.clone();
        bad["model"]=json!("unapproved-model");
        assert!(gizinfer_count_body_v190(&bad).is_err());
    }
}
