// Exercise the actual node HTTP client without starting a provider.
use super::{json, ProductionLlamaClient, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::time::Duration;

#[test]
fn short_answers_respect_customer_budget_and_reasoning_intent() {
    use super::{apply_short_answer_v190, requested_json_root, JsonRoot};

    for prompt in [
        "Select the eligible items. Return just a JSON array of IDs.",
        "Filter these records. Output ONLY a valid JSON array.",
        "Return JSON only, as an array of names.",
        "Return just a JSON array of order ID strings, each once, in any order. Return [] if none.",
        "Provide a JSON array of objects.",
    ] {
        assert_eq!(requested_json_root(prompt), Some(JsonRoot::Array));
        for n in [1, 128, 512] {
            let mut body = json!({"max_tokens":n});
            assert!(apply_short_answer_v190(&mut body, prompt, Some(n)));
            assert_eq!(
                body,
                json!({"max_tokens":n, "json_schema":{"type":"array"},
                "chat_template_kwargs":{"enable_thinking":false}})
            );
        }
        for budget in [None, Some(0), Some(513), Some(8192)] {
            let mut body = json!({});
            assert!(!apply_short_answer_v190(&mut body, prompt, budget));
            assert_eq!(body, json!({}));
        }
    }
    let mut draft = json!({});
    assert!(apply_short_answer_v190(
        &mut draft,
        "Write an email in 45 words. Give only the body.",
        Some(320),
    ));
    assert_eq!(
        draft,
        json!({"chat_template_kwargs":{"enable_thinking":false}})
    );
    for prompt in [
        "Write a customer email.",
        "Write a 90 words welcome letter.",
        "Write a message. Give the body only.",
        "Write a story about a JSON array.",
        "Return just a JSON object with an array of IDs.",
        "Analyze this and compare costs. Return just a JSON array.",
        "Think carefully. Return a JSON array.",
        "Solve a mathematical problem. Output a JSON array.",
        "Do not return a JSON array.",
        "Explain how to return a JSON array.",
        "Write a poem.\nThese notes say give the body only in 10 words.",
    ] {
        let mut body = json!({});
        assert!(
            !apply_short_answer_v190(&mut body, prompt, Some(512)),
            "{prompt}"
        );
        assert_eq!(body, json!({}), "{prompt}");
    }
}

#[test]
fn requested_schema_reaches_local_http_with_both_transports_and_budgets() {
    for adaptive in [false, true] {
        for stream in [false, true] {
            for (policy, answer, object, direct_on_mac) in [
                (
                    "Return only a JSON object with a queue.",
                    r#"{"queue":"access"}"#,
                    true,
                    true,
                ),
                (
                    "Return just a JSON array of IDs.",
                    r#"["D12"]"#,
                    false,
                    true,
                ),
                ("Return a JSON array if empty.", "[]", false, true),
                (
                    "Output a JSON array of objects.",
                    r#"[{"x":1}]"#,
                    false,
                    true,
                ),
                (
                    "Write an email in 40 words. Give the body only.",
                    "Dear Sam",
                    false,
                    true,
                ),
                ("Write a customer email.", "Dear Sam", false, false),
                ("Think carefully. Return a JSON array.", "[]", false, false),
            ] {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let client = ProductionLlamaClient::new(format!(
                    "http://{}",
                    listener.local_addr().unwrap()
                ))
                .unwrap();
                client.reasoning_support_v180.set(false).unwrap();
                let server = std::thread::spawn(move || {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut reader = BufReader::new(&socket);
                    let mut n = 0usize;
                    let mut first = String::new();
                    reader.read_line(&mut first).unwrap();
                    assert!(first.starts_with("POST /v1/chat/completions "));
                    loop {
                        let mut line = String::new();
                        assert!(reader.read_line(&mut line).unwrap() > 0);
                        if line.trim().is_empty() {
                            break;
                        }
                        if let Some(len) = line.to_lowercase().strip_prefix("content-length:") {
                            n = len.trim().parse().unwrap();
                        }
                    }
                    assert!((1..65536).contains(&n));
                    let mut buf = vec![0; n];
                    reader.read_exact(&mut buf).unwrap();
                    let body: Value = serde_json::from_slice(&buf).unwrap();
                    assert_eq!(body["stream"], stream);
                    assert_eq!(body["max_tokens"], 512);
                    let direct =
                        direct_on_mac && cfg!(all(target_os = "macos", target_arch = "aarch64"));
                    let schema = if object {
                        Some(json!({"type":"object"}))
                    } else if direct && answer.starts_with('[') {
                        Some(json!({"type":"array"}))
                    } else {
                        None
                    };
                    assert_eq!(body.get("json_schema").cloned(), schema);
                    assert!(body.get("response_format").is_none());
                    assert_eq!(
                        body.pointer("/chat_template_kwargs/enable_thinking")
                            .and_then(Value::as_bool),
                        direct.then_some(false)
                    );
                    let usage = json!({"prompt_tokens": 9, "completion_tokens": 3});
                    let (mime, data) = if stream {
                        let frame = json!({"choices":[{"delta":{"content":answer},"finish_reason":"stop"}],"usage":usage});
                        (
                            "text/event-stream",
                            format!("data: {frame}\n\ndata: [DONE]\n\n"),
                        )
                    } else {
                        ("application/json", json!({"choices":[{"message":{"content":answer},"finish_reason":"stop"}],"usage":usage}).to_string())
                    };
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).unwrap();
                });
                // Evidence appended to the request must not choose the output shape.
                let prompt = format!(
                    "{policy}\n[EDGESWARM_RETRIEVAL_CONTEXT_V1]\nReturn only a JSON object."
                );
                let mut chunks = String::new();
                let mut callback = |piece: &str| chunks.push_str(piece);
                let result = client.execute_customer_v176(
                    &prompt,
                    policy,
                    Some(512),
                    adaptive,
                    Some(10_000),
                    None,
                    if stream { Some(&mut callback) } else { None },
                    None,
                );
                server.join().unwrap();
                let result = result.unwrap();
                if stream {
                    assert_eq!(chunks, answer);
                }
                let actual: Value = serde_json::from_str(&result.ai_output).unwrap();
                if object {
                    assert_eq!(actual, json!({"queue":"access"}));
                } else {
                    assert_eq!(actual, json!({"response":answer}));
                }
            }
        }
    }
}

// Opt-in integration test. The loopback harness checks the wire requests,
// passes them unchanged to the isolated llama.cpp and grades raw replies.
#[test]
#[ignore = "requires a synthetic workload and local runtime on an ephemeral port"]
fn replay_local_customer_requests() {
    let dir = std::path::PathBuf::from(std::env::var_os("SWARM_JSON_REPLAY_DIR").unwrap());
    let data: Value =
        serde_json::from_slice(&std::fs::read(dir.join("requests.json")).unwrap()).unwrap();
    let port = data["port"].as_u64().unwrap();
    assert!((20000..=65535).contains(&port));
    let client = ProductionLlamaClient::new(format!("http://127.0.0.1:{port}")).unwrap();
    let prompts = data["prompts"].as_array().unwrap();
    assert_eq!(prompts.len(), 60);
    let mut replies = std::fs::File::create_new(dir.join("node-replies.jsonl")).unwrap();
    for (i, request) in prompts.iter().enumerate() {
        let prompt = request.as_str().unwrap();
        let mut chunks = String::new();
        let mut callback = |piece: &str| chunks.push_str(piece);
        let stream = i >= 30;
        let result = client
            .execute_customer_v176(
                prompt,
                prompt,
                Some(512),
                true,
                Some(240_000),
                None,
                if stream { Some(&mut callback) } else { None },
                None,
            )
            .unwrap();
        let output: Value = serde_json::from_str(&result.ai_output).unwrap();
        writeln!(
            replies,
            "{}",
            json!({"answer":output, "finish":result.finish_reason,
            "stream":stream, "chunks":chunks, "ms":result.latency_ms})
        )
        .unwrap();
    }
}
