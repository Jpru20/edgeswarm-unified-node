#[derive(Debug, Clone)]
pub struct GenerationSettings {
    pub mode: String,
    pub max_tokens: u32,
    pub temperature: f64,
    pub top_p: f64,
    pub stop: Vec<String>,
}

const QWEN_EXACT_MAX_TOKENS: u32 = 120;

fn is_code_generation_prompt_v2(prompt: &str) -> bool {
    let text = prompt.to_lowercase();

    let wants_code_only = [
        "return code only",
        "code only",
        "no markdown fences",
        "no language label",
    ]
    .iter()
    .any(|token| text.contains(token));

    let looks_like_code_task = [
        "react",
        "component",
        "javascript",
        "typescript",
        "jsx",
        "tsx",
        "code",
        "function",
        "fetch",
        "api",
        "export default",
    ]
    .iter()
    .any(|token| text.contains(token));

    wants_code_only && looks_like_code_task
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JsonRoot {
    Object,
    Array,
}

pub(crate) fn requested_json_root(prompt: &str) -> Option<JsonRoot> {
    use regex::Regex;
    use std::sync::LazyLock;

    // The local schema fixes the root to an object. Match the requested
    // output shape, not quoted field names, example data or nested arrays.
    static REQUEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?im)(?:^|[.!?;:,]\s+|\b(?:and|then)\s+)\s*(?:[-*]\s+)?",
            r"(?:(?:can|could|would)\s+you\s+)?(?:please\s+)?",
            r"(?:return|output|respond\s+with|provide|produce|emit)\s+",
            r"(?:(?<prefix>only|just)\s+)?(?:(?:a\s+single|a|an|one|single)\s+)?",
            r"(?:raw\s+)?(?:valid\s+)?json\b(?:\s+(?<suffix>only)\b)?",
            r"(?:\s*[,;:]?\s+(?:(?:as|in)\s+)?(?:(?:a|an|one)\s+)?",
            r"(?:(?:top[- ]level|root|json)\s+)*",
            r"(?<shape>objects?|arrays?|lists?|lines?|strings?|values?|numbers?|booleans?)\b)?"
        )).expect("JSON output instruction")
    });
    let Some(request) = REQUEST.captures(prompt) else {
        // Preserve the explicit key-list contract used by earlier adapters.
        return prompt.to_lowercase().contains("use keys:").then_some(JsonRoot::Object);
    };
    match request.name("shape") {
        Some(shape) if shape.as_str().eq_ignore_ascii_case("array") => Some(JsonRoot::Array),
        Some(shape) if shape.as_str().eq_ignore_ascii_case("object") => Some(JsonRoot::Object),
        None if request.name("prefix").is_some() || request.name("suffix").is_some() => Some(JsonRoot::Object),
        _ => None,
    }
}

pub fn production_generation_settings_v1(
    prompt: &str,
    task_mode: Option<&str>,
    max_tokens: Option<u32>,
) -> GenerationSettings {
    let mode = task_mode.unwrap_or("").trim().to_lowercase();

    // Respect the task's requested budget for customer-facing generation.
    // Exact extraction retains a small structured-output safety boundary.
    let (generation_mode, budget, temperature, top_p) = if mode == "exact_extraction" {
        ("exact_extraction", max_tokens.unwrap_or(QWEN_EXACT_MAX_TOKENS).max(1).min(QWEN_EXACT_MAX_TOKENS), 0.0, 0.1)
    } else if is_code_generation_prompt_v2(prompt) {
        ("code", max_tokens.unwrap_or(u32::MAX).max(1), 0.10, 0.85)
    } else if requested_json_root(prompt) == Some(JsonRoot::Object) {
        ("json", max_tokens.unwrap_or(u32::MAX).max(1), 0.05, 0.75)
    } else {
        ("general", max_tokens.unwrap_or(u32::MAX).max(1), 0.15, 0.8)
    };
    GenerationSettings {
        mode: generation_mode.into(),
        max_tokens: budget.max(1),
        temperature,
        top_p,
        stop: vec!["<|im_end|>".into(), "<|endoftext|>".into()],
    }
}

// ADAPTIVE_GENERATION_BUDGET_V1
// Legacy and adaptive neural tasks respect the authorized output budget.
// Without an explicit limit, llama.cpp decides when to stop naturally.
pub fn production_generation_settings_adaptive_v1(
    prompt: &str,
    task_mode: Option<&str>,
    max_tokens: Option<u32>,
) -> GenerationSettings {
    let mode =
        task_mode
            .unwrap_or("")
            .trim()
            .to_lowercase();

    let (
        generation_mode,
        temperature,
        top_p,
    ) = if mode == "exact_extraction" {
        (
            "exact_extraction",
            0.0,
            0.1,
        )
    } else if is_code_generation_prompt_v2(prompt) {
        (
            "code",
            0.10,
            0.85,
        )
    } else if requested_json_root(prompt) == Some(JsonRoot::Object) {
        (
            "json",
            0.05,
            0.75,
        )
    } else {
        (
            "general",
            0.15,
            0.8,
        )
    };

    let mut budget =
        max_tokens
            .unwrap_or(u32::MAX)
            .max(1);

    // Exact extraction is intrinsically small. Preserve the
    // specialized output boundary rather than encouraging prose.
    if generation_mode == "exact_extraction" {
        budget =
            budget.min(
                QWEN_EXACT_MAX_TOKENS
            );
    }

    GenerationSettings {
        mode:
            generation_mode.into(),
        max_tokens:
            budget.max(1),
        temperature,
        top_p,
        stop:
            vec![
                "<|im_end|>".into(),
                "<|endoftext|>".into(),
            ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        certification_workload::built_in_3b_realworld_v2,
        production_prompt::compile_certification_prompt,
    };

    #[test]
    fn legacy_general_no_longer_caps_at_384() {
        let settings = production_generation_settings_v1(
            "Write a detailed 1500 word explanation.", None, Some(4096),
        );
        assert_eq!(settings.max_tokens, 4096);
    }

    #[test]
    fn legacy_code_and_json_honor_request_budget() {
        assert_eq!(production_generation_settings_v1(
            "Return code only. Build a React component.", None, Some(4096),
        ).max_tokens, 4096);
        assert_eq!(production_generation_settings_v1(
            "Return valid JSON only using keys: summary.", None, Some(4096),
        ).max_tokens, 4096);
    }

    #[test]
    fn missing_customer_budget_does_not_invent_a_hidden_limit() {
        assert_eq!(production_generation_settings_v1(
            "Write a complete technical report.", None, None,
        ).max_tokens, u32::MAX);
        assert_eq!(production_generation_settings_adaptive_v1(
            "Write a complete technical report.", None, None,
        ).max_tokens, u32::MAX);
    }

    #[test]
    fn exact_extraction_keeps_its_structured_output_contract() {
        let settings = production_generation_settings_v1(
            "Extract the ID only.", Some("exact_extraction"), Some(4096),
        );
        assert_eq!(settings.max_tokens, 120);
    }

    #[test]
    fn adaptive_general_honors_backend_budget() {
        let settings =
            production_generation_settings_adaptive_v1(
                "Plan a detailed three-day Lisbon itinerary.",
                None,
                Some(4096),
            );

        assert_eq!(settings.mode, "general");
        assert_eq!(settings.max_tokens, 4096);
    }

    #[test]
    fn adaptive_code_is_not_limited_to_legacy_1024() {
        let settings =
            production_generation_settings_adaptive_v1(
                "Return code only. Build a React component.",
                None,
                Some(4096),
            );

        assert_eq!(settings.mode, "code");
        assert_eq!(settings.max_tokens, 4096);
    }

    #[test]
    fn adaptive_json_is_not_limited_to_legacy_640() {
        let settings =
            production_generation_settings_adaptive_v1(
                "Return valid JSON only using keys: \"summary\", \"risks\".",
                None,
                Some(4096),
            );

        assert_eq!(settings.mode, "json");
        assert_eq!(settings.max_tokens, 4096);
    }

    #[test]
    fn adaptive_explicit_one_sentence_is_prompt_not_hidden_token_cap() {
        let settings =
            production_generation_settings_adaptive_v1(
                "Answer in one concise sentence.",
                None,
                Some(4096),
            );

        assert_eq!(settings.max_tokens, 4096);
    }

    #[test]
    fn three_b_v2_uses_production_json_generation_policy() {
        let pack = built_in_3b_realworld_v2().unwrap();
        let workload = &pack.workloads[0];

        let compiled = compile_certification_prompt(workload).unwrap();

        let settings = production_generation_settings_v1(
            &compiled.user_text,
            None,
            Some(workload.max_output_tokens),
        );

        assert_eq!(settings.mode, "json");
        assert_eq!(settings.max_tokens, workload.max_output_tokens);
        assert!((settings.temperature - 0.05).abs() < 0.0001);
        assert!((settings.top_p - 0.75).abs() < 0.0001);
    }
}


#[cfg(test)]
mod explicit_json_order_budget_v1_tests {
    use super::*;

    #[test]
    fn object_directives_preserve_budget_and_leave_other_outputs_alone() {
        for policy in [production_generation_settings_v1, production_generation_settings_adaptive_v1] {
            for prompt in [
                "Route this ticket. Return only a JSON object with string fields queue and priority.",
                "Return JSON only with fields sentiment and renew.",
                "Return just a JSON object with action and seats.",
                "Return only one JSON object. Each value is an array.",
                "Please OUTPUT a single valid JSON object containing an array of IDs.",
                "Provide just one JSON object.\nUse keys: a, b.",
                "Return raw valid JSON only.",
                "Extract fields and return a JSON object.",
                "Extract fields. Use keys: id, date.",
                "From the message, return just a JSON object.",
            ] {
                let settings = policy(prompt, None, Some(512));
                assert_eq!(settings.mode, "json", "{prompt}");
                assert_eq!(settings.max_tokens, 512);
                assert_eq!(policy(prompt, Some("exact_extraction"), Some(512)).mode, "exact_extraction");
            }
            for prompt in [
                "Return just a JSON array of order ID strings.",
                "Return only JSON arrays.",
                "Return a JSON array of records. Use keys: id, date.",
                "Output only valid JSON as an array of objects.",
                "Return JSON only, as a top-level array.",
                "Return only JSON Lines.",
                "Return only JSON strings.",
                "Write a customer email. Explain how to return a JSON object.",
                "Please do not return only a JSON object.",
                "Explain \"return only a JSON object\" in prose.",
                "Write a story about \"risks\" and \"summary\".",
                "Convert this JSON object to a plain text paragraph.",
            ] {
                assert_eq!(policy(prompt, None, Some(512)).mode, "general", "{prompt}");
            }
            assert_eq!(policy("Return code only. Write a function. Return JSON only.", None, Some(512)).mode, "code");
        }
    }

    #[test]
    fn equivalent_json_instructions_preserve_budget() {
        for prompt in [
            "Return valid JSON only, no markdown.",
            "Return ONLY valid JSON, no markdown.",
            "Return only JSON.",
            "Output only valid JSON."
        ] {
            for policy in [production_generation_settings_v1, production_generation_settings_adaptive_v1] {
                let settings = policy(prompt, None, Some(1024));
                assert_eq!(settings.mode, "json");
                assert_eq!(settings.max_tokens, 1024);
            }
        }
        let general = production_generation_settings_adaptive_v1(
            "Explain how a JSON document is stored.", None, Some(1024));
        assert_eq!(general.mode, "general");
    }
}
