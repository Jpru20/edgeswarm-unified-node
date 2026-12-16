//! Development-only bound task envelope and signed event HTTP path.
//! Does not dispatch customer tasks or acknowledge a completed result.
//! Supports the development-only signed dynamic-funding transport.
#![allow(dead_code)]
use super::{
    node_control_wire_v1::{AttemptBinding,AttemptEvent,digest},
    task_client::TaskEnvelope,
};
use base64::{Engine as _,engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::{json,Value};
use reqwest::{blocking::Client,redirect::Policy,Url};
use std::{io::Read,time::Duration};

const MAX_PAYLOAD:usize=16*1024;
// Transport bounds for the development result route, not a token budget.
const MAX_RESULT_PAYLOAD:usize=16*1024*1024;
const MAX_RESPONSE:usize=64*1024;
const MAX_SAFE_INT:u64=9_007_199_254_740_991;

pub struct BoundAssignment{
    task:TaskEnvelope,
    binding:AttemptBinding,
}

impl BoundAssignment{
    pub fn from_task_value(value:Value,hardware:&str)->Result<Self,String>{
        let obj=value.as_object().ok_or("controlled_task_not_object")?;
        if obj.contains_key("node_control_v1"){return Err("controlled_task_noncanonical_binding".into());}
        let task:TaskEnvelope=serde_json::from_value(value).map_err(|_|"controlled_task_envelope_invalid")?;
        Self::from_task(task,hardware)
    }
    pub fn from_task(task:TaskEnvelope,hardware:&str)->Result<Self,String>{
        let binding=task.node_control_v1.clone().ok_or("controlled_task_binding_missing")?;
        let id=match &task.task_id{
            Value::String(s)=>s.clone(),
            Value::Number(n)=>n.as_u64().filter(|x|*x>0&&*x<=MAX_SAFE_INT)
                .map(|x|x.to_string()).ok_or("controlled_task_id_precision")?,
            _=>return Err("controlled_task_id_invalid".into()),
        };
        let model=task.selected_model.as_deref().ok_or("controlled_task_model_missing")?;
        binding.for_task(&id,hardware,model)?;
        if let Some(version)=task.tool_contract.as_ref().and_then(|t|t.node_owned_retrieval_v1.as_ref()).and_then(|r|r.attempt_version){
            if version!=binding.attempt_version{return Err("controlled_task_retrieval_attempt_mismatch".into());}
        }
        Ok(Self{task,binding})
    }
    pub fn task(&self)->&TaskEnvelope{&self.task}
    pub fn binding(&self)->&AttemptBinding{&self.binding}

    // Preparation is deterministic for the original lease/event/sequence/payload.
    // Retry callers reuse the exact PreparedEvent, never reconstruct against a new lease.
    pub fn prepare(&self,execution_id:&str,sequence:u64,kind:EventPayload,key:&str)
        ->Result<PreparedEvent,String>{
        let funding=self.task.dynamic_funding_v176.is_some();
        match &kind {
            EventPayload::Started{..}|EventPayload::Progress{..} if funding=>
                return Err("controlled_funding_measurement_required".into()),
            EventPayload::FundedProgress{..} if !funding=>
                return Err("controlled_funding_delivery_missing".into()),
            _=>{}
        }
        let (event,payload)=kind.parts(sequence)?;
        let bytes=serde_json::to_vec(&payload).map_err(|_|"controlled_event_encode")?;
        self.prepare_exact_bytes(execution_id,sequence,event,&bytes,MAX_PAYLOAD,key)
    }

    // Preserve the complete existing result envelope, including its legacy
    // output signature and supplementary runtime/token telemetry. No result
    // is reconstructed from a newer assignment. The new outer signature
    // covers the exact original bytes.
    pub fn prepare_result(&self,execution_id:&str,sequence:u64,original:&[u8],key:&str)
        ->Result<PreparedEvent,String>{
        if sequence==0||sequence>10_000_000||original.len()>MAX_RESULT_PAYLOAD{
            return Err("controlled_result_transport_invalid".into());
        }
        let v:Value=serde_json::from_slice(original).map_err(|_|"controlled_result_json_invalid")?;
        let root=v.as_object().ok_or("controlled_result_envelope_invalid")?;
        if root.len()!=2||!root.contains_key("fileHash")||!root.contains_key("payload"){
            return Err("controlled_result_envelope_invalid".into());
        }
        let p=&v["payload"];
        let task_id=match &p["taskId"]{
            Value::String(s)=>s.clone(),
            Value::Number(n)=>n.as_u64().filter(|x|*x>0&&*x<=MAX_SAFE_INT)
                .map(|x|x.to_string()).ok_or("controlled_task_id_precision")?,
            _=>return Err("controlled_result_task_id_invalid".into()),
        };
        let model=p["modelIdUsed"].as_str().ok_or("controlled_result_model_missing")?;
        let hardware=p["hardwareId"].as_str().ok_or("controlled_result_hardware_missing")?;
        self.binding.for_task(&task_id,hardware,model)?;
        let output=p["aiOutput"].as_str().filter(|x|!x.trim().is_empty())
            .ok_or("controlled_result_output_invalid")?;
        if p["status"].as_str()!=Some("success")||!p["attemptId"].is_null()||
            p["requiredModel"].as_str()!=self.task.required_model.as_deref()||
            v["fileHash"].as_str()!=Some(digest(output.as_bytes()).as_str()){
            return Err("controlled_result_identity_invalid".into());
        }
        // Verify the existing wallet signature before signing the whole
        // envelope. Server still checks authenticated ownership and lease.
        let score=p["score"].as_u64().filter(|x|*x<=100).ok_or("controlled_result_score_invalid")?;
        let signature=p["signature"].as_str().ok_or("controlled_result_signature_missing")?;
        let worker=p["worker"].as_str().ok_or("controlled_result_wallet_missing")?;
        if signature.len()!=132||!signature.starts_with("0x")||
            !signature[2..].bytes().all(|b|b.is_ascii_hexdigit()) {
            return Err("controlled_result_signature_invalid".into());
        }
        let message=super::result_signing::result_message(&task_id,score as u16,
            v["fileHash"].as_str().unwrap(),hardware);
        if !super::result_signing::recover_eip191_signer_v1(&message,signature)?.eq_ignore_ascii_case(worker){
            return Err("controlled_result_wallet_mismatch".into());
        }
        self.prepare_exact_bytes(execution_id,sequence,"result.submit",original,MAX_RESULT_PAYLOAD,key)
    }

    fn prepare_exact_bytes(&self,execution_id:&str,sequence:u64,event:&str,bytes:&[u8],max:usize,key:&str)
        ->Result<PreparedEvent,String>{
        if bytes.len()>max||sequence==0||sequence>10_000_000{
            return Err("controlled_event_payload_too_large_or_sequence_invalid".into());
        }
        let signed=AttemptEvent{binding:self.binding.clone(),event:event.into(),execution_id:execution_id.into(),
            sequence,payload_sha256:digest(bytes)};
        let signature=signed.sign(bytes,key)?;
        let wire=SignedEvent{event:signed.clone(),signature,payload_base64:STANDARD.encode(bytes)};
        let body=serde_json::to_vec(&wire).map_err(|_|"controlled_event_encode")?;
        Ok(PreparedEvent{body,event:signed})
    }
}
pub enum EventPayload{
    Started{elapsed_ms:u64},
    Progress{output_chars:u64,elapsed_ms:u64},
    FundedProgress{output_chars:u64,output_billing_chars:u64,elapsed_ms:u64},
    SearchClaim{query_sha256:String},
    CancelAck{stopped:bool},
    CancelDirectiveAck{request_id:String},
    StreamFrame{event:String,payload:Value},
}
impl EventPayload{
    fn parts(self,seq:u64)->Result<(&'static str,Value),String>{
        if seq==0||seq>10_000_000{return Err("controlled_event_sequence_invalid".into());}
        match self{
            Self::Started{elapsed_ms} if seq==1&&elapsed_ms<=MAX_SAFE_INT=>
                Ok(("generation.started",json!({"outputChars":0,"elapsedMs":elapsed_ms}))),
            Self::Progress{output_chars,elapsed_ms} if seq>1&&output_chars<=10_000_000&&elapsed_ms<=MAX_SAFE_INT=>
                Ok(("generation.progress",json!({"outputChars":output_chars,"elapsedMs":elapsed_ms}))),
            Self::FundedProgress{output_chars,output_billing_chars,elapsed_ms}
                if output_chars<=10_000_000&&output_billing_chars<=output_chars*6+15&&elapsed_ms<=MAX_SAFE_INT&&
                    (seq>1||(output_chars==0&&output_billing_chars==0))=>
                Ok((if seq==1{"generation.started"}else{"generation.progress"},
                    json!({"outputChars":output_chars,"outputBillingChars":output_billing_chars,"elapsedMs":elapsed_ms}))),
            Self::SearchClaim{query_sha256} if seq<=8&&query_sha256.len()==64&&
                query_sha256.bytes().all(|b|b.is_ascii_digit()||(b'a'..=b'f').contains(&b))=>
                Ok(("search.claim",json!({"querySha256":query_sha256}))),
            Self::CancelAck{stopped}=>Ok(("cancel.ack",json!({"outcome":if stopped{"stopped"}else{"unsupported"}}))),
            Self::CancelDirectiveAck{request_id} if seq==1&&request_id.len()==32&&request_id.bytes().all(|b|b.is_ascii_digit()||b"abcdef".contains(&b))=>
                Ok(("cancel.ack",json!({"outcome":"unsupported","requestId":request_id}))),
            Self::StreamFrame{event,payload} if payload.is_object()&&
                matches!(event.as_str(),"generation.started"|"chunk"|"generation.completed"|"generation.error")&&
                ((seq==1)==(event=="generation.started"))=>
                Ok(("stream.frame",json!({"event":event,"payload":payload}))),
            _=>Err("controlled_event_payload_invalid".into())
        }
    }
}
#[derive(Serialize,serde::Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct SignedEvent{
    event:AttemptEvent,
    signature:String,
    payload_base64:String,
}
pub struct PreparedEvent{body:Vec<u8>,event:AttemptEvent}
impl PreparedEvent{
    pub fn exact_body(&self)->&[u8]{&self.body}

    pub(crate) fn identity(&self)->&AttemptEvent{&self.event}

    // A restart may replay a persisted result, never regenerate it or
    // reconstruct its signature against the current assignment.
    pub(crate) fn recover_exact_result(body:Vec<u8>,binding:&AttemptBinding,execution_id:&str,
        wallet:&str,email:&str)->Result<Self,String>{
        let body=zeroize::Zeroizing::new(body);
        if body.len()>MAX_RESULT_PAYLOAD.div_ceil(3)*4+65536{
            return Err("controlled_recovered_wire_too_large".into());
        }
        let wire:SignedEvent=serde_json::from_slice(&body).map_err(|_|"controlled_recovered_wire_invalid")?;
        if wire.event.binding!=*binding||wire.event.execution_id!=execution_id
            ||wire.event.event!="result.submit"||wire.event.sequence!=1{
            return Err("controlled_recovered_identity_mismatch".into());
        }
        let payload=zeroize::Zeroizing::new(STANDARD.decode(&wire.payload_base64)
            .map_err(|_|"controlled_recovered_payload_invalid")?);
        if payload.len()>MAX_RESULT_PAYLOAD||STANDARD.encode(&*payload)!=wire.payload_base64{
            return Err("controlled_recovered_payload_invalid".into());
        }
        wire.event.verify(&payload,&wire.signature,wallet)?;
        let v:Value=serde_json::from_slice(&payload).map_err(|_|"controlled_recovered_payload_invalid")?;
        let root=v.as_object().ok_or("controlled_recovered_payload_invalid")?;
        if root.len()!=2||!root.contains_key("fileHash")||!root.contains_key("payload"){
            return Err("controlled_recovered_payload_invalid".into());
        }
        let p=&v["payload"];
        let task_id=match &p["taskId"]{
            Value::String(s)=>s.clone(),
            Value::Number(n)=>n.as_u64().filter(|x|*x>0&&*x<=MAX_SAFE_INT)
                .map(|x|x.to_string()).ok_or("controlled_result_id_precision")?,
            _=>return Err("controlled_result_task_id_invalid".into())
        };
        binding.for_task(&task_id,p["hardwareId"].as_str().unwrap_or(""),
            p["modelIdUsed"].as_str().unwrap_or(""))?;
        let output=p["aiOutput"].as_str().filter(|s|!s.trim().is_empty())
            .ok_or("controlled_recovered_output_invalid")?;
        let hash=digest(output.as_bytes());
        if p["status"].as_str()!=Some("success")||!p["attemptId"].is_null()
            ||!p["requiredModel"].as_str().is_some_and(|s|s.starts_with("Neural-Inference-"))
            ||!p["providerEmail"].as_str().is_some_and(|s|s.trim().eq_ignore_ascii_case(email))
            ||!p["worker"].as_str().is_some_and(|s|s.eq_ignore_ascii_case(wallet))
            ||v["fileHash"].as_str()!=Some(hash.as_str()){
            return Err("controlled_recovered_result_mismatch".into());
        }
        let score=p["score"].as_u64().filter(|x|*x<=100).ok_or("controlled_recovered_score_invalid")?;
        let sig=p["signature"].as_str().ok_or("controlled_recovered_signature_missing")?;
        if sig.len()!=132||!sig.starts_with("0x")||!sig[2..].bytes().all(|b|b.is_ascii_hexdigit()){
            return Err("controlled_recovered_signature_invalid".into());
        }
        let message=super::result_signing::result_message(&task_id,score as u16,&hash,&binding.hardware_id);
        if !super::result_signing::recover_eip191_signer_v1(&message,sig)?.eq_ignore_ascii_case(wallet){
            return Err("controlled_recovered_signature_mismatch".into());
        }
        Ok(Self{body:body.to_vec(),event:wire.event})
    }


    fn exact_output_ack(&self,reply:&EventReply)->Result<(),String>{
        let v=&reply.body;
        let binding:AttemptBinding=serde_json::from_value(v["nodeControlV1"].clone())
            .map_err(|_|"controlled_output_ack_binding_missing")?;
        if reply.status!=200||v["ok"].as_bool()!=Some(true)||binding!=self.event.binding||
            v["requestPayloadSha256"].as_str()!=Some(self.event.payload_sha256.as_str())||
            v["event"].as_str()!=Some(self.event.event.as_str())||
            v["executionId"].as_str()!=Some(self.event.execution_id.as_str())||
            v["sequence"].as_u64()!=Some(self.event.sequence){
            return Err("controlled_output_ack_identity_mismatch".into());
        }
        Ok(())
    }

    // Generation is permitted only after a response to this exact request.
    // Funded grants retain their separate existing receipt validation.
    pub(crate) fn admitted_cancel_directive_ack(&self,reply:&EventReply)->Result<(),String>{
        self.exact_output_ack(reply)?;
        if self.event.event!="cancel.ack"||reply.body["duplicate"].as_bool().is_none(){
            return Err("controlled_cancel_ack_invalid".into());
        }
        Ok(())
    }
    pub fn admitted_progress(&self,reply:&EventReply)->Result<(),String>{
        self.exact_output_ack(reply)?;
        if !matches!(self.event.event.as_str(),"generation.started"|"generation.progress")||
            reply.body["duplicate"].as_bool().is_none()||reply.body.get("funding").is_some(){
            return Err("controlled_progress_receipt_invalid".into());
        }
        Ok(())
    }

    // Admission does not mean verification, delivery, or payment.
    pub fn received_for_verification(&self,reply:&EventReply)->Result<(),String>{
        self.exact_output_ack(reply)?;
        if self.event.event!="result.submit"||reply.body["status"].as_str()!=Some("received_for_verification")||
            reply.body["answerReady"].as_bool()!=Some(false){
            return Err("controlled_result_receipt_invalid".into());
        }
        Ok(())
    }

    pub(crate) fn admitted_stream_delivery(&self,reply:&EventReply)->Result<(),String>{
        self.exact_output_ack(reply)?;

        let wire:SignedEvent=serde_json::from_slice(&self.body)
            .map_err(|_|"controlled_stream_wire_invalid")?;
        let original=zeroize::Zeroizing::new(
            STANDARD.decode(&wire.payload_base64)
                .map_err(|_|"controlled_stream_payload_invalid")?);
        let frame:Value=serde_json::from_slice(&original)
            .map_err(|_|"controlled_stream_payload_invalid")?;

        let expected=match frame["event"].as_str(){
            Some("generation.started"|"chunk")=>true,
            Some("generation.completed"|"generation.error")=>false,
            _=>return Err("controlled_stream_event_invalid".into())
        };

        let v=&reply.body;
        if self.event.event!="stream.frame"
            ||v["status"].as_str()!=Some("frame_admitted_for_delivery")
            ||v["duplicate"].as_bool().is_none()
            ||v["published"].as_bool()!=Some(expected)
            ||v["publicationEligible"].as_bool()!=Some(expected)
            ||v.get("answerReady").is_some()
            ||v.get("paymentAuthorized").is_some(){
            return Err("controlled_stream_delivery_receipt_invalid".into());
        }
        Ok(())
    }

    pub fn admitted_stream_review(&self,reply:&EventReply)->Result<(),String>{
        self.exact_output_ack(reply)?;
        if self.event.event!="stream.frame"||reply.body["status"].as_str()!=Some("frame_admitted_for_review")||
            reply.body["published"].as_bool()!=Some(false){
            return Err("controlled_stream_review_receipt_invalid".into());
        }
        Ok(())
    }

    // Match the exact signed request, not just the task or current execution.
    // The existing controller consumes its own legacy receipt shape only
    // after this controlled response has been independently validated.
    pub(crate) fn existing_funding_ack(&self,reply:&EventReply)->Result<Value,String>{
        let v=&reply.body;
        let binding:AttemptBinding=serde_json::from_value(v["nodeControlV1"].clone())
            .map_err(|_|"controlled_funding_ack_binding_missing")?;
        if reply.status!=200||v["ok"].as_bool()!=Some(true)||binding!=self.event.binding||
            v["requestPayloadSha256"].as_str()!=Some(self.event.payload_sha256.as_str())||
            v["event"].as_str()!=Some(self.event.event.as_str())||
            v["sequence"].as_u64()!=Some(self.event.sequence){
            return Err("controlled_funding_ack_identity_mismatch".into());
        }
        let f=&v["funding"];
        if f["protocol"].as_str()!=Some("dynamic-funding-v176")||
            !matches!(f["status"].as_str(),Some("funded"|"funding_limited"))||
            f["executionId"].as_str()!=Some(self.event.execution_id.as_str())||
            f["sequence"].as_u64()!=Some(self.event.sequence)||
            f["authorizedOutputBillingTokens"].as_u64().map_or(true,|x|x>MAX_SAFE_INT)||
            f["reloadRequired"].as_bool().is_none(){
            return Err("controlled_funding_receipt_invalid".into());
        }
        Ok(json!({"ok":true,"event":self.event.event,"sequence":self.event.sequence,
            "executionId":self.event.execution_id,"dynamicFundingV176":f}))
    }
}
impl Drop for PreparedEvent{
    fn drop(&mut self){use zeroize::Zeroize;self.body.zeroize();}
}
#[derive(Debug)]
pub struct EventReply{pub status:u16,pub body:Value}
pub struct AttemptTransport{http:Client,url:Url,cancel_signer:Option<String>}
impl AttemptTransport{
    fn new(url:Url)->Result<Self,String>{
        let http=Client::builder().no_proxy().redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3)).timeout(Duration::from_secs(15))
            .build().map_err(|_|"controlled_event_client_failed")?;
        Ok(Self{http,url,cancel_signer:None})
    }
    pub fn approved_https(origin:&str,approved_host:&str)->Result<Self,String>{
        let u=Url::parse(origin).map_err(|_|"controlled_event_origin_invalid")?;
        if u.scheme()!="https"||u.host_str()!=Some(approved_host)||u.path()!="/"||
            !u.username().is_empty()||u.password().is_some()||u.query().is_some()||u.fragment().is_some(){
            return Err("controlled_event_origin_invalid".into());
        }
        Self::new(u.join("/v1/node/control/attempt-event").map_err(|_|"controlled_event_origin_invalid")?)
    }
    pub fn loopback_fixture(port:u16)->Result<Self,String>{
        if port==0||port==18081{return Err("controlled_event_fixture_port_invalid".into());}
        Self::new(Url::parse(&format!("http://127.0.0.1:{port}/v1/node/control/attempt-event")).map_err(|_|"controlled_event_origin_invalid")?)
    }
    pub(crate) fn with_cancel_signer(mut self,signer:&str)->Result<Self,String>{
        if !super::cancel_directive_v1::wallet(signer){return Err("cancel_directive_signer_invalid".into());}
        self.cancel_signer=Some(signer.into());Ok(self)
    }
    pub(crate) fn poll_cancel(&self,binding:&AttemptBinding,execution_id:&str,key:&str,bearer:&str)
        ->Result<Option<super::cancel_directive_v1::Action>,String>{
        use super::cancel_directive_v1::{CancelPoll,SignedCancelDirective,now_ms};
        let Some(signer)=self.cancel_signer.as_deref() else{return Ok(None);};
        if bearer.is_empty(){return Err("cancel_poll_auth_missing".into());}
        let poll=CancelPoll::new(binding,execution_id)?;
        let signature=poll.sign(key)?;
        let mut url=self.url.clone();url.set_path("/v1/node/control/cancel-poll");
        let response=self.http.post(url).bearer_auth(bearer).timeout(Duration::from_secs(3))
            .json(&json!({"poll":poll,"signature":signature})).send().map_err(|_|"cancel_poll_unavailable")?;
        if response.status().as_u16()!=200{return Err("cancel_poll_denied".into());}
        let mut data=Vec::new();
        response.take((MAX_RESPONSE+1) as u64).read_to_end(&mut data).map_err(|_|"cancel_poll_read_failed")?;
        if data.len()>MAX_RESPONSE{return Err("cancel_poll_response_too_large".into());}
        let directive:SignedCancelDirective=serde_json::from_slice(&data).map_err(|_|"cancel_directive_invalid")?;
        directive.verify(&poll,now_ms()?,signer).map(Some)
    }
    // A transport failure may be an ambiguous commit. Do not automatically
    // retry, fallback to legacy submission, or mark cancellation complete.

    pub(crate) fn search_v190(
        &self,a:&BoundAssignment,id:&str,key:&str,
        auth:&super::production_task_http::LocalAuth,
        query:&str,limit:u64,sequence:u64,
        fence:&std::sync::atomic::AtomicBool,
    )->Result<super::web_retrieval_tool_v1::SearchBrokerResponseV1,String>{
        use std::sync::atomic::Ordering;
        if fence.load(Ordering::Acquire)||auth.access_token.is_empty()
            ||query.is_empty()||query.encode_utf16().count()>500
            ||query.chars().any(char::is_control)
            ||!(1..=10).contains(&limit)||!(1..=8).contains(&sequence){
            return Err("controlled_search_request_invalid".into());
        }
        let event=a.prepare(id,sequence,EventPayload::SearchClaim{
            query_sha256:digest(query.as_bytes())},key)?;
        let signed:Value=serde_json::from_slice(event.exact_body())
            .map_err(|_|"controlled_search_encode_failed")?;
        let b=a.binding();
        let mut url=self.url.clone();url.set_path("/swarm/search");
        let response=self.http.post(url).bearer_auth(&auth.access_token)
            .timeout(Duration::from_secs(20)).json(&json!({
                "taskId":b.task_id,"hardwareId":b.hardware_id,
                "providerEmail":auth.provider_email.trim().to_lowercase(),
                "attemptVersion":b.attempt_version,"searchSequence":sequence,
                "query":query,"limit":limit,"signedSearchV190":signed
            })).send().map_err(|_|"controlled_search_outcome_unknown")?;
        if response.status().as_u16()!=200{return Err("controlled_search_denied".into());}
        let mut raw=Vec::new();
        response.take(2097153).read_to_end(&mut raw)
            .map_err(|_|"controlled_search_response_invalid")?;
        if raw.len()>2097152||fence.load(Ordering::Acquire){
            return Err("controlled_search_response_fenced".into());
        }
        let value:Value=serde_json::from_slice(&raw).map_err(|_|"controlled_search_response_invalid")?;
        if value["ok"].as_bool()!=Some(true)||value["query"].as_str()!=Some(query){
            return Err("controlled_search_response_query_mismatch".into());
        }
        serde_json::from_value(value).map_err(|_|"controlled_search_response_invalid".into())
    }

    pub fn send(&self,event:&PreparedEvent,bearer:&str)->Result<EventReply,String>{
        if bearer.is_empty(){return Err("controlled_event_auth_missing".into());}
        let mut url=self.url.clone();
        match event.event.event.as_str(){
            "result.submit"=>url.set_path("/v1/node/control/result"),
            "stream.frame"=>url.set_path("/v1/node/control/stream-frame"),
            _=>{}
        }
        let r=self.http.post(url).bearer_auth(bearer)
            .header(reqwest::header::CONTENT_TYPE,"application/json").body(event.body.clone())
            .send().map_err(|_|"controlled_event_transport_outcome_unknown")?;
        let status=r.status().as_u16();
        let mut bytes=Vec::new();
        r.take((MAX_RESPONSE+1) as u64).read_to_end(&mut bytes)
            .map_err(|_|"controlled_event_response_unknown")?;
        if bytes.len()>MAX_RESPONSE{return Err("controlled_event_response_too_large".into());}
        let body=serde_json::from_slice(&bytes).map_err(|_|"controlled_event_response_unknown")?;
        Ok(EventReply{status,body})
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::{io::{BufRead,BufReader,Write},net::TcpListener,thread};
    const KEY:&str="0000000000000000000000000000000000000000000000000000000000000001";
    const WALLET:&str="0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    fn task()->Value{json!({"taskId":"9007199254740993","selectedModel":"fixture-model","prompt":"synthetic only",
        "nodeControlV1":{"version":"node-control-attempt-v1","taskId":"9007199254740993","hardwareId":"a".repeat(64),
        "modelId":"fixture-model","attemptVersion":2,"leaseEpoch":1,"leaseId":"01234567-89ab-4cde-8fab-0123456789ab"}})}
    #[test]fn task_binding_cannot_be_dropped_or_reconstructed(){
        let a=BoundAssignment::from_task_value(task(),&"a".repeat(64)).unwrap();
        assert_eq!(a.binding().task_id,"9007199254740993");
        let mut wrong=task();wrong["taskId"]=json!(9007199254740993u64);
        assert!(BoundAssignment::from_task_value(wrong,&"a".repeat(64)).is_err());
        let mut wrong=task();wrong["selectedModel"]=json!("other");
        assert!(BoundAssignment::from_task_value(wrong,&"a".repeat(64)).is_err());
        let mut wrong=task();wrong["nodeControlV1"]=Value::Null;
        assert!(BoundAssignment::from_task_value(wrong,&"a".repeat(64)).is_err());
        assert!(BoundAssignment::from_task_value(task(),&"b".repeat(64)).is_err());
        assert!(a.prepare("exec",2,EventPayload::Started{elapsed_ms:1},KEY).is_err());
    }
    #[test]fn exact_signed_bytes_travel_over_http_without_legacy_fallback(){
        let a=BoundAssignment::from_task_value(task(),&"a".repeat(64)).unwrap();
        let prepared=a.prepare("fixture-exec",1,EventPayload::Started{elapsed_ms:10},KEY).unwrap();
        let expected=prepared.exact_body().to_vec();
        let listener=TcpListener::bind(("127.0.0.1",0)).unwrap();
        let port=listener.local_addr().unwrap().port();
        let server=thread::spawn(move||{
            let(mut socket,_)=listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader=BufReader::new(&mut socket);
            let mut line=String::new();reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/node/control/attempt-event "));
            let mut n=0usize;let mut authed=false;
            loop{
                line.clear();assert_ne!(reader.read_line(&mut line).unwrap(),0);
                if line.trim().is_empty(){break;}
                if let Some((k,v))=line.split_once(':'){
                    if k.eq_ignore_ascii_case("content-length"){n=v.trim().parse().unwrap();}
                    if k.eq_ignore_ascii_case("authorization"){authed=v.trim()=="Bearer fixture";}
                }
            }
            assert!(authed&&n<MAX_RESPONSE);
            let mut raw=vec![0;n];reader.read_exact(&mut raw).unwrap();drop(reader);
            assert_eq!(raw,expected);
            let v:Value=serde_json::from_slice(&raw).unwrap();
            let event:AttemptEvent=serde_json::from_value(v["event"].clone()).unwrap();
            let payload=STANDARD.decode(v["payloadBase64"].as_str().unwrap()).unwrap();
            assert!(event.verify(&payload,v["signature"].as_str().unwrap(),WALLET).is_ok());
            assert_eq!(serde_json::from_slice::<Value>(&payload).unwrap(),json!({"outputChars":0,"elapsedMs":10}));
            let response=b"{\"ok\":false,\"reason\":\"node_control_attempt_fenced\"}";
            write!(socket,"HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",response.len()).unwrap();
            socket.write_all(response).unwrap();
        });
        let r=AttemptTransport::loopback_fixture(port).unwrap().send(&prepared,"fixture").unwrap();
        assert_eq!(r.status,409);
        assert_eq!(r.body["reason"],"node_control_attempt_fenced");
        server.join().unwrap();
    }
    #[test]fn funding_ack_binds_exact_measurement_and_lease(){
        let mut v=task();
        v["dynamicFundingV176"]=json!({"protocol":"dynamic-funding-v176","status":"funded"});
        let a=BoundAssignment::from_task_value(v,&"a".repeat(64)).unwrap();
        assert!(a.prepare("exec",1,EventPayload::Started{elapsed_ms:0},KEY).is_err());
        let p=a.prepare("exec",1,EventPayload::FundedProgress{output_chars:0,output_billing_chars:0,elapsed_ms:0},KEY).unwrap();
        let body=json!({"ok":true,"sequence":1,"event":"generation.started","nodeControlV1":a.binding(),
            "requestPayloadSha256":p.event.payload_sha256,"funding":{"protocol":"dynamic-funding-v176",
            "status":"funded","authorizedOutputBillingTokens":200,"reloadRequired":false,
            "sequence":1,"executionId":"exec"}});
        assert_eq!(p.existing_funding_ack(&EventReply{status:200,body:body.clone()}).unwrap()
            ["dynamicFundingV176"]["authorizedOutputBillingTokens"],200);
        let mut wrong=body.clone();wrong["nodeControlV1"]["leaseId"]=json!("01234567-89ab-4cde-8fab-0123456789ac");
        assert!(p.existing_funding_ack(&EventReply{status:200,body:wrong}).is_err());
        let mut wrong=body.clone();wrong["requestPayloadSha256"]=json!("f".repeat(64));
        assert!(p.existing_funding_ack(&EventReply{status:200,body:wrong}).is_err());
        let mut wrong=body.clone();wrong["funding"]["status"]=json!("funding_unconfirmed");
        assert!(p.existing_funding_ack(&EventReply{status:200,body:wrong}).is_err());
        assert!(p.existing_funding_ack(&EventReply{status:409,body}).is_err());
    }

    #[test]fn result_transport_preserves_existing_signature_and_exact_envelope(){
        let mut v=task();v["requiredModel"]=json!("Neural-Inference-3B");
        let a=BoundAssignment::from_task_value(v,&"a".repeat(64)).unwrap();
        let original=super::super::task_client::build_submit_result(a.task(),"51","fixture@example.invalid",WALLET,
            &"a".repeat(64),KEY,12,"fixture-model","llama.cpp","cpu").unwrap();
        let mut value=serde_json::to_value(original).unwrap();
        value["payload"]["output_tokens"]=json!(2);
        // Keep whitespace in the original result, rather than normalizing it.
        let raw=serde_json::to_vec_pretty(&value).unwrap();
        let prepared=a.prepare_result("exec",1,&raw,KEY).unwrap();
        let envelope:Value=serde_json::from_slice(prepared.exact_body()).unwrap();
        let bytes=STANDARD.decode(envelope["payloadBase64"].as_str().unwrap()).unwrap();
        assert_eq!(bytes,raw);
        let event:AttemptEvent=serde_json::from_value(envelope["event"].clone()).unwrap();
        assert_eq!(event.event,"result.submit");
        assert!(event.verify(&raw,envelope["signature"].as_str().unwrap(),WALLET).is_ok());
        let reply=json!({"ok":true,"nodeControlV1":a.binding(),"requestPayloadSha256":event.payload_sha256,
            "event":"result.submit","executionId":"exec","sequence":1,"status":"received_for_verification","answerReady":false});
        assert!(prepared.received_for_verification(&EventReply{status:200,body:reply.clone()}).is_ok());
        let mut wrong=reply.clone();wrong["answerReady"]=json!(true);
        assert!(prepared.received_for_verification(&EventReply{status:200,body:wrong}).is_err());
        let mut wrong=reply.clone();wrong["nodeControlV1"]["attemptVersion"]=json!(3);
        assert!(prepared.received_for_verification(&EventReply{status:200,body:wrong}).is_err());
        value["payload"]["aiOutput"]=json!("52");
        assert!(a.prepare_result("exec",1,&serde_json::to_vec(&value).unwrap(),KEY).is_err());
    }

    #[test]fn exact_stream_delivery_ack_requires_publication_policy(){
        let a=BoundAssignment::from_task_value(task(),&"a".repeat(64)).unwrap();

        for (name,payload,published) in [
            ("chunk",json!({"text":"51"}),true),
            ("generation.completed",json!({"outputComplete":true}),false)
        ] {
            let p=a.prepare("exec",2,
                EventPayload::StreamFrame{event:name.into(),payload},KEY).unwrap();
            let v=json!({"ok":true,"duplicate":false,
                "nodeControlV1":a.binding(),
                "requestPayloadSha256":p.event.payload_sha256,
                "event":"stream.frame","executionId":"exec","sequence":2,
                "status":"frame_admitted_for_delivery",
                "published":published,"publicationEligible":published});

            assert!(p.admitted_stream_delivery(
                &EventReply{status:200,body:v.clone()}).is_ok());

            let mut bad=v.clone();
            bad["published"]=json!(!published);
            assert!(p.admitted_stream_delivery(
                &EventReply{status:200,body:bad}).is_err());

            let mut bad=v.clone();
            bad["status"]=json!("frame_admitted_for_review");
            assert!(p.admitted_stream_delivery(
                &EventReply{status:200,body:bad}).is_err());

            let mut bad=v.clone();
            bad["sequence"]=json!(3);
            assert!(p.admitted_stream_delivery(
                &EventReply{status:200,body:bad}).is_err());
        }
        println!("NATIVE_EXACT_STREAM_DELIVERY_ACK=PASS");
    }

    #[test]fn stream_review_ack_is_never_customer_delivery(){
        let a=BoundAssignment::from_task_value(task(),&"a".repeat(64)).unwrap();
        let p=a.prepare("exec",2,EventPayload::StreamFrame{event:"chunk".into(),payload:json!({"text":"51"})},KEY).unwrap();
        let mut v=json!({"ok":true,"nodeControlV1":a.binding(),"requestPayloadSha256":p.event.payload_sha256,
            "event":"stream.frame","executionId":"exec","sequence":2,"status":"frame_admitted_for_review","published":false});
        assert!(p.admitted_stream_review(&EventReply{status:200,body:v.clone()}).is_ok());
        v["published"]=json!(true);
        assert!(p.admitted_stream_review(&EventReply{status:200,body:v}).is_err());
        assert!(a.prepare("exec",2,EventPayload::StreamFrame{event:"ready".into(),payload:json!({})},KEY).is_err());
    }

}
