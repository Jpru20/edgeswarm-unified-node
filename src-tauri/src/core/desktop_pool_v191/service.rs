//! Only non-controlled text pools enter this loop. Worker execution, authentication,
//! polling, validation, corrections and result signing reuse the ordinary node.
use super::*;
use crate::core::production_task_http::{heartbeat_response_v191, LocalAuth};
use std::{io::Read, time::SystemTime};

const RENEW: Duration = Duration::from_secs(8);
const STALE: Duration = Duration::from_secs(25);

// On some systems the monotonic timer excludes time spent asleep.
// Expiry, backward wall-clock jumps and excessive round-trip time all hold admission.
fn fresh(monotonic: Duration, received: SystemTime, now: SystemTime, bound: Duration) -> bool {
    monotonic < bound && now.duration_since(received).is_ok_and(|wall| wall < bound)
}

fn approved(want: &Value, body: &Value) -> bool {
    let got = &body["desktopResidentApprovalV191"];
    body["ok"] == true
        && got["approved"] == true
        && got["version"] == "desktop-resident-approval-v191"
        && [
            "hardwareId",
            "runtimeSha256",
            "platform",
            "architecture",
            "challenge",
            "models",
            "sharedLimit",
            "paused",
        ]
        .iter()
        .all(|&k| !want[k].is_null() && got[k] == want[k])
}
fn publish(
    pool: &mut Dispatch,
    base: &ProductionHeartbeatV1,
    http: &Client,
    auth_client: &SupabaseAuthClient,
    auth: &mut LocalAuth,
    hold: bool,
) -> Result<Vec<String>, String> {
    let mut h = base.clone();
    pool.snapshot(&mut h, hold)?;
    let p = h.metadata.resident_pool_v1.as_ref().ok_or("pool_missing")?;
    let want = json!({"hardwareId":h.hardware_id,"runtimeSha256":h.metadata.runtime_sha256,
        "platform":h.platform,"architecture":h.metadata.architecture,
        "challenge":p["challenge"],"models":p["models"],"sharedLimit":p["sharedLimit"],"paused":p["paused"]});
    let response = heartbeat_response_v191(http, auth_client, auth, &h)?;
    let mut bytes = Vec::new();
    response
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| "pool_approval_read")?;
    if bytes.len() > 65536
        || !serde_json::from_slice::<Value>(&bytes)
            .ok()
            .is_some_and(|body| approved(&want, &body))
    {
        return Err("pool_not_approved".into());
    }
    Ok(h.capabilities)
}
fn local_gate(pool: &mut Dispatch) -> bool {
    pool.paused = !Resources::read(&pool.lanes[0].spec.accel).is_some_and(|s| s.safe(pool.paused));
    !pool.paused
}
fn registry_valid() -> bool {
    crate::core::signed_model_registry::active_or_cached_model_registry_v171().is_some_and(|reg| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|t| t.as_secs() < reg.payload.expires_at_unix)
    })
}
fn terminal(error: &str) -> bool {
    matches!(
        error,
        "pool_registry_expired"
            | "pool_registry_missing"
            | "pool_definition_withdrawn"
            | "pool_signed_model_changed"
            | "pool_registry_changed"
            | "node_update_required_http_426"
            | "heartbeat_auth_failed_after_refresh"
            | "task_poll_auth_failed_after_refresh"
            | "heartbeat_http_401"
            | "heartbeat_http_403"
            | "task_poll_http_401"
            | "task_poll_http_403"
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn serve(
    pool: &mut Dispatch,
    state: &NodeState,
    base: &ProductionHeartbeatV1,
    auth_client: &SupabaseAuthClient,
    auth: &mut LocalAuth,
    wallet: &str,
    key: &str,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "pool_client")?;
    if !registry_valid() {
        return Err("pool_registry_expired".into());
    }
    if !running(stop) {
        return Ok(());
    }
    // Probe with every lane paused. A stock 2xx, stale echo or bad binding cannot unblock polling.
    if let Err(e) = publish(pool, base, &http, auth_client, auth, true) {
        if terminal(&e) {
            return Err(e);
        }
        println!("DESKTOP_POOL=single_model_unapproved");
        return Ok(());
    }
    let hardware = &state.hardware_identity.hardware_id;
    let (tx, rx) = mpsc::channel::<(String, bool)>();
    let mut jobs: HashMap<String, thread::JoinHandle<()>> = HashMap::new();
    let mut renewed = Instant::now();
    let mut wall = SystemTime::now();
    let mut check_registry = renewed;
    let mut dirty = true;
    let mut caps = Vec::new();
    let mut pause_started = None;
    let mut correction_birth = HashMap::new();
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let mut mac_memory = crate::core::mac_memory192::Monitor::new();
    let result = (|| -> Result<(), String> {
        while running(stop) {
            while let Ok((id, retry)) = rx.try_recv() {
                let job = jobs.remove(&id).ok_or("unknown_completion")?;
                job.join().map_err(|_| "worker_panicked")?;
                pool.finish(&id, retry);
                if retry {
                    correction_birth.insert(id, Instant::now());
                }
                dirty = true;
            }
            // Never change a correction's model. Expired unresolved affinity
            // withdraws the pool instead of silently reassigning the task.
            if correction_birth
                .values()
                .any(|t| t.elapsed() > Duration::from_secs(120))
            {
                break;
            }
            if jobs.len() != pool.total_used()
                || jobs
                    .keys()
                    .any(|id| !pool.held.contains_key(id) && !pool.deterministic.contains(id))
            {
                return Err("pool_accounting".into());
            }
            if !registry_valid() {
                return Err("pool_registry_expired".into());
            }
            if check_registry.elapsed() >= Duration::from_secs(300) && jobs.is_empty() {
                let old =
                    crate::core::signed_model_registry::active_or_cached_model_registry_v171()
                        .ok_or("registry_missing")?;
                let fresh = crate::core::signed_model_registry::fetch_signed_model_registry_v171()?;
                if fresh.payload.issued_at_unix < old.payload.issued_at_unix
                    || fresh.signer_address != old.signer_address
                    || fresh.payload.models != old.payload.models
                    || fresh.payload.windows_model_retirements_v177
                        != old.payload.windows_model_retirements_v177
                    || fresh.payload.macos_model_retirements_v177
                        != old.payload.macos_model_retirements_v177
                {
                    return Err("pool_registry_changed".into());
                }
                crate::core::signed_model_registry::install_verified_model_registry_v171(fresh);
                check_registry = Instant::now();
                dirty = true;
            }
            let before = pool.paused;
            local_gate(pool);
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let mac_sample = mac_memory.poll();
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if mac_sample.held() { pool.paused = true; }
            if before != pool.paused {
                dirty = true
            }
            if dirty || !fresh(renewed.elapsed(), wall, SystemTime::now(), RENEW) {
                renewed = Instant::now();
                wall = SystemTime::now();
                caps = publish(pool, base, &http, auth_client, auth, false)?;
                dirty = false;
            }
            if pool.paused {
                if pause_started.get_or_insert_with(Instant::now).elapsed()
                    > Duration::from_secs(30)
                {
                    break;
                }
                thread::sleep(Duration::from_millis(800));
                continue;
            }
            pause_started = None;
            let spare = usize::from(pool.limit()).saturating_sub(jobs.len());
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let spare = spare.min(mac_sample.spare(pool.limit(), jobs.len()));
            if spare == 0 || !fresh(renewed.elapsed(), wall, SystemTime::now(), RENEW) {
                thread::sleep(Duration::from_millis(200));
                continue;
            }
            let reply = poll_once_with_limit_worker_v1(
                &http,
                auth_client,
                auth,
                hardware,
                &caps,
                spare.min(10) as u16,
            )?;
            if reply.blocked {
                break;
            }
            let tasks = tasks_from_poll_v1(reply);
            if tasks.is_empty() {
                thread::sleep(Duration::from_millis(500));
                continue;
            }
            // A poll can outlive a session or sleep/wake. Recheck before starting any worker.
            let safe = local_gate(pool)
                && pool
                    .lanes
                    .iter_mut()
                    .all(|l| matches!(l.runtime.observed_exit_v1(), Ok(None)));
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let safe = if mac_memory.poll().held() {
                pool.paused = true;
                false
            } else { safe };
            if !safe {
                dirty = true;
            }
            for task in tasks {
                let id = task.task_id_text();
                if jobs.contains_key(&id) {
                    continue;
                }
                if reject_invalid_task_admission_v171(
                    &http,
                    auth_client,
                    auth,
                    &task,
                    wallet,
                    hardware,
                    key,
                )? {
                    continue;
                }
                let admitted = if !safe
                    || !running(stop)
                    || !fresh(renewed.elapsed(), wall, SystemTime::now(), STALE)
                    || !registry_valid()
                {
                    Err("resident_assignment_held".into())
                } else {
                    pool.acquire(state, &task)
                };
                if let Err(reason) = admitted {
                    let code = if reason == "model_busy" {
                        "model_busy"
                    } else {
                        "resident_assignment_held"
                    };
                    let payload =
                        failure_payload(&task, &auth.provider_email, wallet, hardware, key, code)?;
                    submit_with_retry(
                        &http,
                        auth_client,
                        auth,
                        &payload,
                        task.swct_result_ready_v170,
                    )?;
                    dirty = true;
                    continue;
                }
                correction_birth.remove(&id);
                let (llama, model, cap, runtime, accel) = pool.args(&task)?;
                let (a, w, hw, sender, task_id, secret, available, cancel) = (
                    auth.clone(),
                    wallet.to_owned(),
                    hardware.clone(),
                    tx.clone(),
                    id.clone(),
                    Zeroizing::new(key.to_owned()),
                    caps.clone(),
                    stop.clone(),
                );
                let job = thread::spawn(move || {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_claimed_task_worker_v1(
                            task, llama, a, w, hw, secret, model, cap, runtime, accel, available,
                            None, cancel,
                        )
                    }));
                    let retry = matches!(
                        outcome,
                        Ok(Ok(TaskWorkerOutcomeV1 {
                            correction_requested: true
                        }))
                    );
                    let _ = sender.send((task_id, retry));
                });
                jobs.insert(id, job);
                dirty = true;
            }
        }
        Ok(())
    })();
    // Suspend further admissions while existing workers complete or honour local Stop.
    // The parent owns all child runtimes until every worker has joined.
    let _ = publish(pool, base, &http, auth_client, auth, true);
    for (id, job) in jobs {
        let _ = job.join();
        pool.finish(&id, false);
    }
    let _ = send_heartbeat(
        &http,
        auth_client,
        auth,
        &controlled_held_heartbeat_v1(base),
    );
    for lane in &mut pool.lanes {
        lane.runtime.stop_verified_v1()?;
    }
    match result {
        Err(e) if terminal(&e) => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suspend_and_clock_jumps_require_new_approval() {
        let t = SystemTime::now();
        assert!(fresh(Duration::ZERO, t, t, STALE));
        assert!(!fresh(Duration::ZERO, t, t + STALE, STALE));
        assert!(!fresh(Duration::ZERO, t, t - Duration::from_secs(1), STALE));
        assert!(!fresh(STALE, t, t, STALE));
    }
    #[test]
    fn ordinary_heartbeat_success_never_grants_new_capacity() {
        let w = json!({"hardwareId":"abc","runtimeSha256":"build","challenge":"unique",
          "platform":"windows","architecture":"x64","sharedLimit":4,"models":["a","b"],"paused":false});
        assert!(!approved(&w, &json!({"ok":true})));
        let mut grant = w.clone();
        grant["approved"] = json!(true);
        grant["version"] = json!("desktop-resident-approval-v191");
        let body = json!({"ok":true,"desktopResidentApprovalV191":grant});
        assert!(approved(&w, &body));
        for key in [
            "hardwareId",
            "runtimeSha256",
            "challenge",
            "platform",
            "architecture",
            "sharedLimit",
            "models",
            "paused",
            "version",
            "approved",
        ] {
            let mut other = body.clone();
            other["desktopResidentApprovalV191"][key] = Value::Null;
            assert!(!approved(&w, &other));
        }
    }
}
