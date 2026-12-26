//! Joint evidence is an additional gate. Individual certificates are never rewritten.
use super::*;
use crate::core::{
    certification_workload::{bind_neural_realworld_pack_v1, built_in_neural_realworld_v1},
    generation_policy::production_generation_settings_v1,
    production_prompt::compile_certification_prompt,
    workload_validator::validate_output,
};
use std::collections::BTreeMap;
type Counts = BTreeMap<(u16, u64, String), u64>;
fn client(secs: u64) -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(secs))
        .build()
        .map_err(|_| "joint_http_client".into())
}
fn sample(entries: &[Lane], http: &Client) -> Result<Counts, String> {
    let mut result = Counts::new();
    for e in entries {
        let v: Value = http
            .get(format!("http://127.0.0.1:{}/slots", e.port))
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|_| "joint_slots")?;
        let slots = v.as_array().ok_or("joint_shape")?;
        if slots.len() != e.slots {
            return Err("joint_layout".into());
        }
        let mut ids = std::collections::BTreeSet::new();
        for row in slots {
            let slot = row["id"].as_u64().ok_or("joint_slot_id")?;
            if !ids.insert(slot)
                || !e
                    .layout
                    .iter()
                    .any(|&(id, ctx)| id == slot && row["n_ctx"].as_u64() == Some(u64::from(ctx)))
            {
                return Err("joint_context".into());
            }
            if !row["is_processing"].as_bool().ok_or("joint_slot_busy")? {
                continue;
            }
            let n = &row["next_token"];
            let val = n["n_decoded"]
                .as_u64()
                .or_else(|| n.as_array()?.iter().find_map(|x| x["n_decoded"].as_u64()))
                .or_else(|| row["n_decoded"].as_u64())
                .unwrap_or(0);
            let id = row["id_task"].as_u64().ok_or("joint_task_id")?;
            result.insert((e.port, slot, id.to_string()), val);
        }
    }
    Ok(result)
}
fn full(es: &[(u16, usize)], a: &Counts, b: &Counts) -> bool {
    es.iter().all(|&(port, need)| {
        need > 0
            && b.iter()
                .filter(|(k, n)| k.0 == port && a.get(*k).is_some_and(|last| last < *n))
                .count()
                == need
    })
}
fn batch(
    port: u16,
    cap: &str,
    cursor: &Count,
    stop: &AtomicBool,
    bad: &AtomicBool,
) -> Result<(Vec<u64>, u64), String> {
    let mut pack = built_in_neural_realworld_v1()?;
    bind_neural_realworld_pack_v1(&mut pack, cap)?;
    if pack.workloads.len() != 6 {
        return Err("joint_pack_changed".into());
    }
    let http = client(240)?;
    let mut times = Vec::new();
    let mut tokens = 0;
    // 12 cases per model, two passes over the same six prompts. Immediate refill.
    loop {
        let i = cursor.fetch_add(1, Ordering::AcqRel);
        if i >= 12 {
            break;
        }
        if stop.load(Ordering::Acquire) || bad.load(Ordering::Acquire) {
            return Err("joint_cancelled".into());
        }
        let w = &pack.workloads[i % 6];
        let prompt = compile_certification_prompt(w)?;
        let g = production_generation_settings_v1(&prompt.user_text, None, None);
        let mut body = json!({"model":"local-model","stream":false,"cache_prompt":false,
          "messages":[{"role":"system","content":prompt.system_text},{"role":"user","content":prompt.user_text}],
          "temperature":g.temperature,"top_p":g.top_p,"stop":g.stop});
        if g.mode == "json" {
            body["json_schema"] = json!({"type":"object"});
        }
        let task_start = Instant::now();
        let reply: Value = http
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .json(&body)
            .send()
            .and_then(|r| r.error_for_status())
            .and_then(|r| r.json())
            .map_err(|_| "joint_request")?;
        let c = &reply["choices"][0];
        let text = c["message"]["content"].as_str().ok_or("joint_empty")?;
        if c["finish_reason"] != "stop" || !validate_output(w, text).valid {
            return Err("joint_quality".into());
        }
        tokens = u64::checked_add(
            tokens,
            reply["usage"]["completion_tokens"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or("joint_usage")?,
        )
        .ok_or("joint_usage")?;
        times.push(task_start.elapsed().as_millis() as u64);
    }
    Ok((times, tokens))
}
fn measure(entries: &mut [Lane], stop: &AtomicBool) -> Result<Value, String> {
    let layout = entries
        .iter()
        .map(|e| (e.port, usize::from(e.limit)))
        .collect::<Vec<_>>();
    let monitor = client(3)?;
    if !sample(entries, &monitor)?.is_empty() {
        return Err("joint_not_idle".into());
    }
    let start = Instant::now();
    let fail = AtomicBool::new(false);
    let cancel = &fail;
    let cursors = (0..entries.len())
        .map(|_| Count::new(0))
        .collect::<Vec<_>>();
    let mut best = 0u32;
    let mut streak = 0u32;
    let mut completed = vec![(Vec::<u64>::new(), 0u64); entries.len()];
    let acc = entries[0].spec.accel.clone();
    thread::scope(|scope| -> Result<(), String> {
        let mut jobs = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            for _ in 0..e.limit {
                let (port, cap, cursor) = (e.port, e.spec.cap.clone(), &cursors[i]);
                jobs.push((
                    i,
                    scope.spawn(move || {
                        let r = batch(port, &cap, cursor, stop, cancel);
                        if r.is_err() {
                            cancel.store(true, Ordering::Release);
                        }
                        r
                    }),
                ));
            }
        }
        let mut prior = Counts::new();
        let mut next = Instant::now();
        while jobs.iter().any(|(_, j)| !j.is_finished()) {
            if stop.load(Ordering::Acquire)
                || start.elapsed() > Duration::from_secs(900)
                || cancel.load(Ordering::Acquire)
            {
                cancel.store(true, Ordering::Release);
                break;
            }
            if Instant::now() >= next {
                if !super::running(stop) || !Resources::read(&acc).is_some_and(|r| r.safe(false)) {
                    cancel.store(true, Ordering::Release);
                    break;
                }
                next = Instant::now() + Duration::from_secs(2);
            }
            let Ok(now) = sample(entries, &monitor) else {
                cancel.store(true, Ordering::Release);
                break;
            };
            streak = if full(&layout, &prior, &now) {
                streak + 1
            } else {
                0
            };
            best = best.max(streak);
            prior = now;
            thread::sleep(Duration::from_millis(70));
        }
        if cancel.load(Ordering::Acquire) {
            // Close our owned workers before joining blocked local HTTP clients.
            for e in entries.iter_mut() {
                e.runtime.stop_verified_v1()?;
            }
        }
        for (i, j) in jobs {
            let (n, t) = j.join().map_err(|_| "joint_panic")??;
            completed[i].0.extend(n);
            completed[i].1 += t;
        }
        Ok(())
    })?;
    if !super::running(stop)
        || start.elapsed() > Duration::from_secs(900)
        || best < 2
        || fail.load(Ordering::Acquire)
        || completed.iter().any(|(n, t)| n.len() != 12 || *t == 0)
        || !sample(entries, &monitor)?.is_empty()
    {
        return Err("joint_pool_unverified".into());
    }
    Ok(
        json!({"policy":"desktop-joint-v3","fullIntervals":best,"elapsedMs":start.elapsed().as_millis() as u64,
        "results":entries.iter().zip(completed).map(|(e,(mut n,t))|{
            n.sort_unstable();
            json!({"modelId":e.spec.id,"limit":e.limit,"valid":n.len(),"tokens":t,
                   "medianMs":(n[5]+n[6])/2,"p95Ms":n[11]})
        }).collect::<Vec<_>>() }),
    )
}
fn useful_step(low: &Value, high: &Value) -> bool {
    // Same case count and prompts. Reward jobs per second, never longer answers.
    let (Some(a), Some(b)) = (low["elapsedMs"].as_u64(), high["elapsedMs"].as_u64()) else {
        return false;
    };
    let (Some(l), Some(h)) = (low["results"].as_array(), high["results"].as_array()) else {
        return false;
    };
    a > 0
        && b > 0
        && u128::from(a) * 100 >= u128::from(b) * 115
        && l.len() == h.len()
        && !l.is_empty()
        && l.iter().zip(h).all(|(x, y)| {
            x["modelId"] == y["modelId"]
                && ["medianMs", "p95Ms"].iter().all(|&key| {
                    let old = x[key].as_u64().unwrap_or(0);
                    let new = y[key].as_u64().unwrap_or(0);
                    old > 0 && new > 0 && u128::from(new) * 100 <= u128::from(old) * 160
                })
        })
}
pub(super) fn qualify(entries: &mut [Lane], stop: &AtomicBool) -> Result<Value, String> {
    if !(2..=MAX_LANES).contains(&entries.len())
        || entries
            .iter()
            .any(|e| e.limit == 0 || e.limit > e.spec.certified)
        || entries.iter().map(|e| e.limit).sum::<u16>() > MAX_TOTAL
    {
        return Err("joint_layout".into());
    }
    let caps = entries.iter().map(|l| l.limit).collect::<Vec<_>>();
    // Never use a rejected fourth slot. Only compare higher levels already certified individually.
    if caps.iter().all(|&v| v <= 3) {
        return measure(entries, stop);
    }
    for l in entries.iter_mut() {
        l.limit = l.limit.min(3);
    }
    let base = measure(entries, stop)?;
    for (l, cap) in entries.iter_mut().zip(caps) {
        l.limit = cap;
    }
    let higher = measure(entries, stop)?;
    if useful_step(&base, &higher) {
        let mut result = higher;
        result["baseline"] = base;
        return Ok(result);
    }
    for l in entries.iter_mut() {
        l.limit = l.limit.min(3);
    }
    Ok(base)
}
#[test]
fn fourth_requires_useful_gain_and_stable_latency() {
    let low = json!({"elapsedMs":1200,"results":[{"modelId":"a","medianMs":100,"p95Ms":500}]});
    let mut high = low.clone();
    assert!(!useful_step(&low, &high));
    high["elapsedMs"] = json!(1000);
    assert!(useful_step(&low, &high));
    high["results"][0]["p95Ms"] = json!(801);
    assert!(!useful_step(&low, &high));
}
#[test]
fn decode_progress_needs_matching_tasks() {
    let mut a = Counts::new();
    a.insert((18081, 0, "1".into()), 1);
    let mut b = a.clone();
    *b.values_mut().next().unwrap() += 1;
    assert!(full(&[(18081, 1)], &a, &b));
    assert!(!full(&[(18081, 2)], &a, &b));
    assert!(!full(&[(18081, 1)], &b, &b));
    assert!(!full(&[(18081, 1), (18092, 1)], &a, &b));
}

#[cfg(test)]
mod transport {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    // Exercise the real prompt compiler, HTTP client, validation and refill
    // using synthetic replies only. A fixture cannot issue a certificate.
    fn trial(invalid: bool) -> Result<(Vec<u64>, u64), String> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let quit = done.clone();
        let server = thread::spawn(move || {
            let start = Instant::now();
            let mut n = 0;
            while !quit.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(10) {
                let Ok((mut sock, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                };
                sock.set_nonblocking(false).unwrap();
                sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut buf = Vec::new();
                let mut part = [0u8; 4096];
                loop {
                    let k = sock.read(&mut part).unwrap();
                    assert!(k > 0 && buf.len() < 65536);
                    buf.extend_from_slice(&part[..k]);
                    let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let header = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                    assert!(header.starts_with("post /v1/chat/completions "));
                    let len = header
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    if buf.len() < end + 4 + len {
                        continue;
                    }
                    let request: Value = serde_json::from_slice(&buf[end + 4..]).unwrap();
                    assert_eq!(request["stream"], false);
                    assert_eq!(request["cache_prompt"], false);
                    assert_eq!(request["messages"].as_array().unwrap().len(), 2);
                    break;
                }
                let text = match n % 6 {
                    0 | 1 => {
                        json!({"sentiment":if n%6==0 {"mixed"}else{"negative"},"confidence":0.95,"reason":"The report export failed and disrupted the customer workflow."})
                    }
                    2 | 3 => {
                        json!({"category":if n%6==2 {"billing"}else{"technical"},"priority":"high","summary":"A customer cannot complete a time-sensitive task.","next_action":"Escalate immediately to the responsible team."})
                    }
                    _ => {
                        json!({"subject":"Friday budget and onboarding","body":"Please review the budget before Friday and prepare the onboarding documents for tomorrow. Thank you."})
                    }
                };
                let content = if invalid {
                    "{}".to_owned()
                } else {
                    text.to_string()
                };
                let payload=json!({"choices":[{"finish_reason":"stop","message":{"content":content}}],"usage":{"completion_tokens":12}}).to_string();
                write!(sock,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",payload.len(),payload).unwrap();
                n += 1;
            }
            n
        });
        let result = batch(
            port,
            "Neural-Inference-7B",
            &Count::new(0),
            &AtomicBool::new(false),
            &AtomicBool::new(false),
        );
        done.store(true, Ordering::Release);
        let seen = server.join().unwrap();
        assert_eq!(seen, if invalid { 1 } else { 12 });
        result
    }
    #[test]
    fn accepts_two_passes_only_with_valid_outputs() {
        let (times, tokens) = trial(false).unwrap();
        assert_eq!((times.len(), tokens), (12, 144));
    }
    #[test]
    fn rejects_successful_http_with_invalid_output() {
        assert_eq!(trial(true).unwrap_err(), "joint_quality");
    }
    #[test]
    fn cancellation_precedes_network() {
        assert_eq!(
            batch(
                0,
                "Neural-Inference-7B",
                &Count::new(0),
                &AtomicBool::new(true),
                &AtomicBool::new(false)
            )
            .unwrap_err(),
            "joint_cancelled"
        );
    }
}
