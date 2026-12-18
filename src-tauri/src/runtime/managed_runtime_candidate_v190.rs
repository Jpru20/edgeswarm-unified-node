//! Executable development bridge for the pinned laboratory runtime profiles.
//! No customer jobs, credentials, capability advertisement or app release wiring.
#![allow(dead_code)]

#[cfg(windows)]
use crate::runtime::windows_giz_v190::native as win;
use crate::runtime::multi_runtime_v1::{self, CandidateModel, LaunchInputs, LaunchPlan, Protocol};
use reqwest::{blocking::{Client, Response}, redirect::Policy};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_RESPONSE: usize = 2 * 1024 * 1024;
const MAX_FRAME: usize = 128 * 1024;
const OUTPUT_LIMIT: u64 = 512;
const PROMPT: &str = "Calculate 17 times 3. Return only the integer, no explanation.";

#[derive(Debug)]
pub struct Completion {
    pub text: String,
    pub finish_reason: String,
    pub completion_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamOutcome { Complete, Cancelled }

pub struct ManagedCandidate {
    child: Child,
    client: Client,
    protocol: Protocol,
    port: u16,
    stopped: bool,
    #[cfg(target_os="linux")]
    _workspace_v190: Option<GizWorkspaceV190>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
    #[cfg(windows)]
    _workspace_v190: Option<win::Workspace>,
    base_url:String,
    pub(super) limits_v190:Option<(u32,u32)>,
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("artifact_open:{e}"))?;
    let mut digest = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("artifact_read:{e}"))?;
        if n == 0 { break; }
        digest.update(&buf[..n]);
    }
    Ok(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn within(root: &Path, path: &Path, directory: bool) -> Result<PathBuf, String> {
    let actual = fs::canonicalize(path).map_err(|_| "lab_path_missing".to_string())?;
    if !actual.starts_with(root) || actual == root ||
        (directory && !actual.is_dir()) || (!directory && !actual.is_file()) {
        return Err("lab_path_outside_verified_root".into());
    }
    Ok(actual)
}

fn valid_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn client(timeout: Duration) -> Result<Client,String> {
    Client::builder().no_proxy().redirect(Policy::none())
        .connect_timeout(Duration::from_secs(2)).timeout(timeout).build()
        .map_err(|_| "candidate_http_client_failed".into())
}

fn bounded_json(response: Response) -> Result<Value,String> {
    if !response.status().is_success() {
        return Err(format!("candidate_http_{}", response.status().as_u16()));
    }
    let mut bytes=Vec::new();
    response.take((MAX_RESPONSE+1) as u64).read_to_end(&mut bytes)
        .map_err(|_| "candidate_response_read_failed".to_string())?;
    if bytes.len()>MAX_RESPONSE { return Err("candidate_response_too_large".into()); }
    serde_json::from_slice(&bytes).map_err(|_| "candidate_json_invalid".into())
}

fn usage(v: &Value) -> Result<Option<u64>,String> {
    match v.pointer("/usage/completion_tokens") {
        None | Some(Value::Null) => Ok(None),
        Some(n) => {
            let n=n.as_u64().ok_or("candidate_usage_invalid")?;
            if n>OUTPUT_LIMIT { return Err("candidate_output_budget_exceeded".into()); }
            Ok(Some(n))
        }
    }
}

fn one_choice(v: &Value) -> Result<&Value,String> {
    let a=v.get("choices").and_then(Value::as_array).ok_or("candidate_choices_missing")?;
    if a.len()!=1 { return Err("candidate_choice_count_invalid".into()); }
    Ok(&a[0])
}

fn parse_completion(v: Value) -> Result<Completion,String> {
    let choice=one_choice(&v)?;
    let message=choice.get("message").ok_or("candidate_message_missing")?;
    if message.get("tool_calls").is_some_and(|x| !x.is_null() && x.as_array().map_or(true,|a| !a.is_empty())) {
        return Err("candidate_unexpected_tool_call".into());
    }
    let text=message.get("content").and_then(Value::as_str).ok_or("candidate_content_missing")?;
    let finish=choice.get("finish_reason").and_then(Value::as_str).ok_or("candidate_finish_missing")?;
    if text.trim().is_empty() || !matches!(finish,"stop"|"length") {
        return Err("candidate_incomplete_completion".into());
    }
    Ok(Completion{text:text.into(),finish_reason:finish.into(),completion_tokens:usage(&v)?})
}

// A bounded OpenAI SSE parser. This is intentionally a synthetic-text
// adapter; tool calls, multi-choice output and malformed terminal frames
// fail closed. Cancellation is observed on frame boundaries; the owner
// must terminate the single-slot process to ensure resource release.
fn read_sse<R: BufRead,F:FnMut(&str)->bool>(mut reader:R, mut on_text:F)
    -> Result<(StreamOutcome,Completion),String> {
    let mut result=Completion{text:String::new(),finish_reason:String::new(),completion_tokens:None};
    let mut total=0usize;
    let mut event=Vec::<u8>::new();
    let mut line=Vec::<u8>::new();
    loop {
        line.clear();
        // Take limits allocation even if a hostile runtime never sends a newline.
        let n=(&mut reader).take((MAX_FRAME+1) as u64).read_until(b'\n',&mut line)
            .map_err(|_| "candidate_sse_read_failed".to_string())?;
        if n==0 { return Err("candidate_sse_missing_done".into()); }
        total=total.checked_add(n).ok_or("candidate_sse_size_overflow")?;
        if n>MAX_FRAME || total>MAX_RESPONSE { return Err("candidate_sse_too_large".into()); }
        while matches!(line.last(),Some(b'\r'|b'\n')) { line.pop(); }
        if line.is_empty() {
            if event.is_empty() { continue; }
            let data=std::str::from_utf8(&event).map_err(|_| "candidate_sse_utf8_invalid")?;
            if data=="[DONE]" {
                if result.finish_reason.is_empty() || result.text.trim().is_empty() {
                    return Err("candidate_sse_incomplete".into());
                }
                return Ok((StreamOutcome::Complete,result));
            }
            let v:Value=serde_json::from_str(data).map_err(|_| "candidate_sse_json_invalid")?;
            if let Some(n)=usage(&v)? { result.completion_tokens=Some(n); }
            let choices=v.get("choices").and_then(Value::as_array).ok_or("candidate_choices_missing")?;
            if choices.is_empty() {
                if v.get("usage").is_none() { return Err("candidate_sse_empty_frame".into()); }
            } else {
                let c=one_choice(&v)?;
                let delta=c.get("delta").ok_or("candidate_delta_missing")?;
                if delta.get("tool_calls").is_some_and(|x| !x.is_null() && x.as_array().map_or(true,|a| !a.is_empty())) {
                    return Err("candidate_unexpected_tool_call".into());
                }
                if let Some(part)=delta.get("content") {
                    if !part.is_null() {
                        let part=part.as_str().ok_or("candidate_delta_invalid")?;
                        if !part.is_empty() {
                            if !result.finish_reason.is_empty() { return Err("candidate_content_after_finish".into()); }
                            result.text.push_str(part);
                            if !on_text(part) { return Ok((StreamOutcome::Cancelled,result)); }
                        }
                    }
                }
                if let Some(finish)=c.get("finish_reason").and_then(Value::as_str) {
                    if !matches!(finish,"stop"|"length") || !result.finish_reason.is_empty() {
                        return Err("candidate_finish_invalid".into());
                    }
                    result.finish_reason=finish.into();
                }
            }
            event.clear();
        } else if let Some(data)=line.strip_prefix(b"data:") {
            let data=data.strip_prefix(b" ").unwrap_or(data);
            if !event.is_empty() { event.push(b'\n'); }
            event.extend_from_slice(data);
            if event.len()>MAX_FRAME { return Err("candidate_sse_frame_too_large".into()); }
        }
        // SSE comments, event type and id fields are ignored.
    }
}

impl ManagedCandidate {
    fn start(plan: LaunchPlan, timeout:Duration) -> Result<Self,String> {
        Self::start_guarded_v190(plan,timeout,||Ok(()),None)
    }

    pub(super) fn start_guarded_v190(
        mut plan:LaunchPlan,timeout:Duration,
        mut check:impl FnMut()->Result<(),String>,
        _profile:Option<&crate::runtime::engine_profile_v190::EngineProfileV190>,
    )->Result<Self,String>{
        check()?;
        if plan.port==0 || plan.port==18081 { return Err("candidate_port_forbidden".into()); }
        let guard=TcpListener::bind(("127.0.0.1",plan.port))
            .map_err(|_| "candidate_port_occupied".to_string())?;
        let http=client(Duration::from_secs(120))?;
        #[cfg(target_os="linux")]
        let workspace=if plan.executable==plan.cwd.join(".giz/bin/giz"){
            Some(GizWorkspaceV190::prepare(&mut plan)?)
        }else{None};
        #[cfg(windows)]
        let (workspace,device)=if let Some(profile)=_profile {
            let (ws,id)=win::prepare(&mut plan,profile,&mut check)?;
            profile.require_resources()?;
            check()?;
            (Some(ws),Some(id))
        }else{(None,None)};
        let mut command=Command::new(&plan.executable);
        command.args(&plan.args).current_dir(&plan.cwd).env_clear()
            .env("LANG","C.UTF-8").envs(plan.env.iter().map(|(k,v)|(k,v)))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            if _profile.is_some(){ command.stdout(Stdio::piped()).stderr(Stdio::piped()); }
            if let Some(root)=std::env::var_os("SystemRoot") { command.env("SystemRoot",root); }
            command.creation_flags(0x08000000);
        }
        // All real lab children run in a dedicated outer systemd cgroup.
        // Never attach to, terminate, or adopt an unrelated listening process.
        drop(guard);
        let child=command.spawn().map_err(|e| format!("candidate_spawn_failed:{e}"))?;
        #[cfg(windows)]
        let mut child=child;
        #[cfg(windows)]
        let (job,ready)=if let (Some(p),Some(id))=(_profile,device){
            let owner=win::own(&mut child)?;
            let rx=win::readiness(&mut child,plan.port,&id,p.acceleration.as_deref().unwrap_or(""),p.context_tokens);
            (Some(owner),Some(rx))
        }else{(None,None)};
        let mut this=Self{child,client:http,protocol:plan.protocol,port:plan.port,stopped:false,
            #[cfg(windows)]
            job,
            #[cfg(any(target_os="linux",windows))]
            _workspace_v190:workspace,
            limits_v190:None,base_url:format!("http://127.0.0.1:{}",plan.port)};
        if let Err(e)=this.wait_ready(timeout,&mut check) {
            let cleanup=this.stop();
            return Err(format!("{e};cleanup={}",cleanup.is_ok()));
        }
        #[cfg(windows)]
        if let Some(rx)=ready{
            if rx.recv_timeout(Duration::from_secs(3))!=Ok(true){
                this.stop_verified_v1()?;
                return Err("windows_giz_gpu_unconfirmed".into());
            }
        }
        Ok(this)
    }

    fn wait_ready(&mut self,timeout:Duration,check:&mut impl FnMut()->Result<(),String>)->Result<(),String>{
        let deadline=Instant::now()+timeout;
        let http=client(Duration::from_secs(2))?;
        let url=format!("http://127.0.0.1:{}{}",self.port,self.protocol.readiness_path);
        while Instant::now()<deadline {
            check()?;
            if self.child.try_wait().map_err(|_| "candidate_child_status_failed")?.is_some() {
                return Err("candidate_exited_before_ready".into());
            }
            if let Ok(resp)=http.get(&url).send() {
                if let Ok(v)=bounded_json(resp) {
                    let matched=v.get("data").and_then(Value::as_array).is_some_and(|a|
                        a.iter().any(|m| m.get("id").and_then(Value::as_str)==Some(self.protocol.model_alias)
                            && m.pointer("/status/value").and_then(Value::as_str).map_or(true,|s| s=="loaded")));
                    if matched {
                        if self.child.try_wait().map_err(|_| "candidate_child_status_failed")?.is_none() {
                            return Ok(());
                        }
                        return Err("candidate_exited_before_ready".into());
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err("candidate_readiness_timeout".into())
    }

    pub fn start_verified_lab(inputs:LaunchInputs, expected_sha:&str) -> Result<Self,String> {
        if !cfg!(target_os="linux") { return Err("native_candidate_profile_not_certified".into()); }
        if !valid_digest(expected_sha) { return Err("candidate_binary_digest_required".into()); }
        let root=fs::canonicalize("/mnt/swarm-inference-lab").map_err(|_| "lab_root_missing")?;
        let home=within(&root,&inputs.home,true)?;
        #[cfg(target_os="linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let status=fs::read_to_string("/proc/self/status").map_err(|_| "lab_uid_unavailable")?;
            let effective=status.lines().find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2)).and_then(|s| s.parse::<u32>().ok())
                .ok_or("lab_uid_unavailable")?;
            if effective==0 || fs::metadata(&home).map_err(|_| "lab_home_metadata")?.uid()!=effective {
                return Err("dedicated_unprivileged_lab_user_required".into());
            }
            let cgroup=fs::read_to_string("/proc/self/cgroup").map_err(|_| "lab_cgroup_unavailable")?;
            if !cgroup.lines().any(|l| l.contains("/swarm-runtime-probe-") && l.ends_with(".service")) {
                return Err("dedicated_lab_systemd_unit_required".into());
            }
        }
        let executable=within(&root,&inputs.executable,false)?;
        if sha256_file(&executable)?!=expected_sha { return Err("candidate_binary_hash_mismatch".into()); }
        match &inputs.model {
            CandidateModel::Zinc{checkpoint,experts}=>{
                within(&root,checkpoint,true)?;
                within(&root,experts,false)?;
            },
            CandidateModel::GizInfer{directory}=>{ within(&root,directory,true)?; }
        }
        let port=match &inputs.model{
            CandidateModel::Zinc{..}=>18083,
            CandidateModel::GizInfer{..}=>18084,
        };
        let mut plan=multi_runtime_v1::linux_candidate_launch_v190(
            inputs,port,8192,12).map_err(str::to_string)?;
        plan.executable=executable;
        plan.cwd=within(&root,&plan.cwd,true)?;
        Self::start(plan,Duration::from_secs(180))
    }

    fn request(&mut self, stream:bool) -> Result<Response,String> {
        if self.stopped || self.child.try_wait().map_err(|_| "candidate_child_status_failed")?.is_some() {
            return Err("candidate_not_running".into());
        }
        let url=format!("http://127.0.0.1:{}{}",self.port,self.protocol.completion_path);
        let body=json!({"model":self.protocol.model_alias,"messages":[{"role":"user","content":PROMPT}],
            "temperature":0.0,"max_tokens":OUTPUT_LIMIT,"stream":stream});
        self.client.post(url).json(&body).send().map_err(|_| "candidate_request_failed".into())
    }

    pub fn complete_smoke(&mut self) -> Result<Completion,String> {
        parse_completion(bounded_json(self.request(false)?)?)
    }

    pub fn stream_smoke<F:FnMut(&str)->bool>(&mut self,on_text:F)
        -> Result<(StreamOutcome,Completion),String> {
        let resp=self.request(true)?;
        if !resp.status().is_success() { return Err(format!("candidate_http_{}",resp.status().as_u16())); }
        let mime=resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|h|h.to_str().ok()).unwrap_or("");
        if !mime.starts_with("text/event-stream") { return Err("candidate_sse_content_type".into()); }
        let result=read_sse(BufReader::new(resp),on_text);
        if matches!(result,Ok((StreamOutcome::Cancelled,_))) || result.is_err() {
            // Single-slot lab runtime only: do not claim per-request
            // cancellation or kill a shared production engine.
            self.stop()?;
        }
        result
    }


    pub(super) fn base_url(&self)->&str{&self.base_url}

    pub(super) fn observed_exit_v1(&mut self)
        ->Result<Option<std::process::ExitStatus>,String>{
        self.child.try_wait().map_err(|_|"candidate_exit_observation_failed".into())
    }

    pub(super) fn stop_verified_v1(&mut self)->Result<(),String>{
        self.stop()?;
        if self.observed_exit_v1()?.is_none(){
            return Err("candidate_exit_not_confirmed".into());
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(),String> {
        if !self.stopped {
            if self.child.try_wait().map_err(|_| "candidate_child_status_failed")?.is_none() {
                self.child.kill().map_err(|_| "candidate_stop_failed")?;
                self.child.wait().map_err(|_| "candidate_wait_failed")?;
            }
            #[cfg(windows)]
            drop(self.job.take());
            self.stopped=true;
        }
        let deadline=Instant::now()+Duration::from_secs(5);
        while Instant::now()<deadline {
            if TcpListener::bind(("127.0.0.1",self.port)).is_ok() { return Ok(()); }
            thread::sleep(Duration::from_millis(100));
        }
        Err("candidate_port_still_occupied".into())
    }

    // Only the standalone development probe can request this synthetic child.
    // No executable supplied by a remote task or model manifest is accepted.
    pub fn start_mock(executable:PathBuf,port:u16,wrong_alias:bool,timeout:Duration)
        ->Result<Self,String> {
        let mut args=vec!["--mock-child".into(),port.to_string().into()];
        if wrong_alias { args.push("--wrong-alias".into()); }
        let cwd=executable.parent().ok_or("mock_executable_path")?.to_owned();
        Self::start(LaunchPlan{executable,cwd,args,env:vec![],port,
            protocol:multi_runtime_v1::protocol(multi_runtime_v1::Engine::GizInfer)},timeout)
    }
}

impl Drop for ManagedCandidate {
    fn drop(&mut self) {
        if !self.stopped {
            // Never signal a PID by name or use a global process kill.
            let _=self.child.kill();
            let _=self.child.wait();
            self.stopped=true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_sse_rejects_missing_terminal() {
        let s=b"data: {\"choices\":[{\"delta\":{\"content\":\"51\"},\"finish_reason\":\"stop\"}]}\n\n";
        assert!(read_sse(&s[..], |_|true).is_err());
    }
    #[test]
    fn bounded_sse_supports_crlf_usage_and_cancel() {
        let s=b"data: {\"choices\":[{\"delta\":{\"content\":\"51\"},\"finish_reason\":null}]}\r\n\r\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: {\"choices\":[],\"usage\":{\"completion_tokens\":2}}\r\n\r\ndata: [DONE]\r\n\r\n";
        let (out,c)=read_sse(&s[..], |_|true).unwrap();
        assert_eq!(out,StreamOutcome::Complete);
        assert_eq!(c.text,"51");
        assert_eq!(c.completion_tokens,Some(2));
        assert_eq!(read_sse(&s[..], |_|false).unwrap().0,StreamOutcome::Cancelled);
    }
    #[test]
    fn bounded_sse_rejects_unterminated_giant_line() {
        let data=vec![b'x';MAX_FRAME+1];
        assert_eq!(read_sse(&data[..], |_|true).unwrap_err(),"candidate_sse_too_large");
    }
    #[test]
    fn completion_preserves_finish_and_budget() {
        let v=json!({"choices":[{"message":{"content":"51"},"finish_reason":"stop"}],"usage":{"completion_tokens":2}});
        assert_eq!(parse_completion(v.clone()).unwrap().text,"51");
        let mut v=v; v["usage"]["completion_tokens"]=json!(513);
        assert!(parse_completion(v).is_err());
    }
}

#[cfg(target_os="linux")]
struct GizWorkspaceV190(PathBuf);

#[cfg(target_os="linux")]
impl GizWorkspaceV190 {
    fn prepare(plan:&mut LaunchPlan)->Result<Self,String>{
        use std::os::unix::fs::{DirBuilderExt,MetadataExt,PermissionsExt,symlink};
        let root=plan.cwd.clone();
        let base=root.parent().ok_or("giz_workspace_parent")?.join("giz-workspaces");
        match fs::DirBuilder::new().mode(0o700).create(&base){
            Ok(())=>{},
            Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>{},
            Err(e)=>return Err(e.to_string()),
        }
        let m=fs::symlink_metadata(&base).map_err(|e|e.to_string())?;
        if !m.is_dir()||m.permissions().mode()&0o077!=0||
            m.uid()!=fs::metadata(&root).map_err(|e|e.to_string())?.uid(){
            return Err("giz_workspace_not_private".into());
        }
        let home=base.join(uuid::Uuid::new_v4().to_string());
        fs::DirBuilder::new().mode(0o700).create(&home).map_err(|e|e.to_string())?;
        let guard=Self(home.clone());
        for name in [".cache",".local","tmp"]{
            fs::DirBuilder::new().mode(0o700).create(home.join(name)).map_err(|e|e.to_string())?;
        }
        symlink(root.join(".giz"),home.join(".giz")).map_err(|e|e.to_string())?;
        plan.env.retain(|(k,_)|!matches!(k.to_str(),Some("HOME"|"PATH"|"TMPDIR")));
        let path=std::env::join_paths([home.join(".giz/bin"),"/usr/bin".into(),"/bin".into()])
            .map_err(|_|"giz_workspace_path")?;
        plan.env.extend([("HOME".into(),home.clone().into_os_string()),
            ("PATH".into(),path),("TMPDIR".into(),home.join("tmp").into_os_string())]);
        plan.cwd=home;
        Ok(guard)
    }
}
#[cfg(target_os="linux")]
impl Drop for GizWorkspaceV190{
    fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}
}
