//! Interruptible loopback HTTP for the *existing* controlled SSE parser.
//! Closing an HTTP request is not a GPU-stop attestation. Never kill a
//! shared runtime or authorize financial closeout from this transport.
use reqwest::{redirect::Policy,Url};
use serde_json::Value;
use std::{future::Future,io::{self,Read},sync::atomic::{AtomicBool,Ordering},time::Duration};

const CHECK:Duration=Duration::from_millis(25);
fn fenced(f:&AtomicBool)->bool{f.load(Ordering::Acquire)}
async fn until_fenced<F:Future>(future:F,fence:&AtomicBool)->Result<F::Output,()>{
    let mut future=Box::pin(future);
    loop{
        if fenced(fence){return Err(());}
        if let Ok(value)=tokio::time::timeout(CHECK,future.as_mut()).await{
            return if fenced(fence){Err(())}else{Ok(value)};
        }
    }
}

pub(crate) struct ControlledHttpReader<'a>{
    response:reqwest::Response,
    _client:reqwest::Client,
    runtime:tokio::runtime::Runtime,
    fence:&'a AtomicBool,
    pending:std::io::Cursor<Vec<u8>>,
}
impl<'a> ControlledHttpReader<'a>{
    pub(crate) fn open(base:&str,body:&Value,timeout:Duration,fence:&'a AtomicBool)
        ->Result<(u16,Self),String>{
        Self::open_path_v1(base,"/v1/chat/completions",Some(body),timeout,fence)
    }

    pub(crate) fn context_json_v1(base:&str,path:&str,body:Option<&Value>,
        timeout:Duration,fence:&'a AtomicBool)->Result<Value,String>{
        if path=="/v1/chat/completions" &&
            !body.is_some_and(|b|
                b["n_predict"].as_u64()==Some(0)
                &&b["stream"].as_bool()==Some(false)
                &&b["max_tokens"].as_u64().is_some_and(|n|n>0)){
            return Err("controlled_context_endpoint_denied".into());
        }
        let (status,reader)=Self::open_path_v1(base,path,body,timeout,fence)?;
        if status!=200{
            return Err(format!("controlled_context_probe_http_{status}"));
        }
        const LIMIT:u64=2*1024*1024;
        let mut bytes=Vec::new();
        reader.take(LIMIT+1).read_to_end(&mut bytes)
            .map_err(|_|"controlled_context_probe_read_failed")?;
        if bytes.len() as u64>LIMIT||fenced(fence){
            return Err("controlled_context_probe_invalid".into());
        }
        serde_json::from_slice(&bytes)
            .map_err(|_|"controlled_context_probe_json_invalid".into())
    }

    fn open_path_v1(base:&str,path:&str,body:Option<&Value>,
        timeout:Duration,fence:&'a AtomicBool)->Result<(u16,Self),String>{
        if !matches!((path,body.is_some()),
            ("/v1/chat/completions",true)|
            ("/v1/chat/completions/input_tokens",true)|
            ("/v1/messages/count_tokens",true)|
            ("/props",false)|("/slots",false)|("/v1/models",false)){
            return Err("controlled_runtime_endpoint_denied".into());
        }
        if fenced(fence){return Err("controlled_execution_fenced".into());}
        let mut url=Url::parse(base).map_err(|_|"controlled_runtime_origin_invalid")?;
        if url.scheme()!="http"||!matches!(url.host_str(),Some("127.0.0.1"|"[::1]"|"::1"))
            ||url.path()!="/"||!url.username().is_empty()||url.password().is_some()
            ||url.query().is_some()||url.fragment().is_some(){
            return Err("controlled_runtime_origin_invalid".into());
        }
        url.set_path(path);
        // New isolated HTTP/1 connection for this request. A cancelled
        // response must never share or retire a sibling's connection.
        let client=reqwest::Client::builder().no_proxy().redirect(Policy::none())
            .http1_only().pool_max_idle_per_host(0).connect_timeout(Duration::from_secs(20))
            .build().map_err(|_|"controlled_runtime_client_failed")?;
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build()
            .map_err(|_|"controlled_runtime_executor_failed")?;
        let request=match body{
            Some(body)=>client.post(url).json(body),
            None=>client.get(url),
        }.header("Authorization","Bearer no-key")
            .header("Connection","close").timeout(timeout);
        let response=runtime.block_on(async { until_fenced(request.send(),fence).await })
            .map_err(|_|"controlled_execution_fenced")?
            .map_err(|e|if e.is_timeout(){"production_llama_stream_timeout"}else{"production_llama_stream_request_failed"})?;
        let status=response.status().as_u16();
        Ok((status,Self{response,_client:client,runtime,fence,pending:std::io::Cursor::new(Vec::new())}))
    }
}
impl Read for ControlledHttpReader<'_>{
    fn read(&mut self,buf:&mut [u8])->io::Result<usize>{
        if buf.is_empty(){return Ok(0);}
        loop{
            if fenced(self.fence){return Err(io::Error::other("controlled_execution_fenced"));}
            let n=self.pending.read(buf)?;
            if n>0{return Ok(n);}
            let next=self.runtime.block_on(until_fenced(self.response.chunk(),self.fence))
                .map_err(|_|io::Error::other("controlled_execution_fenced"))?
                .map_err(|_|io::Error::other("production_llama_stream_read_failed"))?;
            match next{
                None=>return Ok(0),
                Some(chunk)=>self.pending=std::io::Cursor::new(chunk.to_vec())
            }
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::{io::{BufRead,BufReader,Write},net::TcpListener,sync::{Arc,mpsc},thread,time::Instant};
    fn stalled(after_headers:bool){
        let listener=TcpListener::bind("127.0.0.1:0").unwrap();
        let base=format!("http://{}",listener.local_addr().unwrap());
        let (ready,wait)=mpsc::channel();
        let server=thread::spawn(move||{
            let (mut socket,_)=listener.accept().unwrap();
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut reader=BufReader::new(&mut socket);
            let mut line=String::new();let mut size=0usize;
            loop{
                line.clear();assert_ne!(reader.read_line(&mut line).unwrap(),0);
                if line.trim().is_empty(){break;}
                if let Some((k,v))=line.split_once(':'){
                    if k.eq_ignore_ascii_case("content-length"){size=v.trim().parse().unwrap();}
                }
            }
            let mut body=vec![0;size];reader.read_exact(&mut body).unwrap();drop(reader);
            if after_headers{
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n").unwrap();
                socket.flush().unwrap();
            }
            ready.send(()).unwrap();
            // The peer must close this exact connection, not just ignore
            // data until the full generation deadline expires.
            let mut b=[0;1];
            match socket.read(&mut b){
                Ok(0)=>{},
                Err(e) if matches!(e.kind(),io::ErrorKind::ConnectionReset|io::ErrorKind::ConnectionAborted|io::ErrorKind::BrokenPipe)=>{},
                other=>panic!("cancelled local HTTP connection did not close: {other:?}")
            }
        });
        let fence=Arc::new(AtomicBool::new(false));
        let f=fence.clone();
        let canceller=thread::spawn(move||{
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            thread::sleep(Duration::from_millis(80));
            f.store(true,Ordering::Release);
            Instant::now()
        });
        let result=ControlledHttpReader::open(&base,&serde_json::json!({"stream":true}),Duration::from_secs(30),&fence);
        if after_headers{
            let (_,mut reader)=result.unwrap();
            let err=reader.read(&mut [0;16]).unwrap_err();
            assert_eq!(err.to_string(),"controlled_execution_fenced");
            drop(reader);
        }else{assert_eq!(result.err().as_deref(),Some("controlled_execution_fenced"));}
        assert!(canceller.join().unwrap().elapsed()<Duration::from_secs(2));
        server.join().unwrap();
    }
    #[test]fn cancellation_interrupts_waiting_for_headers(){stalled(false);}
    #[test]fn cancellation_interrupts_stalled_sse(){stalled(true);}
    #[test]fn rejects_remote_redirectable_origins(){
        let f=AtomicBool::new(false);
        for url in ["https://example.com","http://localhost:1234","http://127.0.0.1:1234/x","http://127.0.0.1:1234?x=1"]{
            assert_eq!(ControlledHttpReader::open(url,&serde_json::json!({}),Duration::from_secs(1),&f).err().as_deref(),
                Some("controlled_runtime_origin_invalid"));
        }
    }
}
