use serde::{Deserialize,Serialize};
use std::collections::HashSet;
use super::multi_runtime_v1::Engine;

#[derive(Debug,Clone,Deserialize,Serialize,PartialEq,Eq)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct EngineArtifactV190{
    pub path:String,
    pub bytes:u64,
    pub sha256:String,
    #[serde(default)]
    pub download_url:Option<String>,
    #[serde(default)]
    pub executable:bool,
}

#[derive(Debug,Clone,Deserialize,Serialize,PartialEq,Eq)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct EngineProfileV190{
    pub profile_id:String,
    pub engine:String,
    #[serde(default)]
    pub production_certified:bool,
    #[serde(default)]
    pub approved_gpu_name:Option<String>,
    #[serde(default)]
    pub acceleration:Option<String>,
    pub platform:String,
    pub architecture:String,
    pub selected_model:String,
    pub artifact_id:String,
    pub capability:String,
    pub quantization:String,
    pub context_tokens:u32,
    pub max_output_tokens:u32,
    pub min_available_ram_bytes:u64,
    pub min_available_vram_bytes:u64,
    pub runtime_files:Vec<EngineArtifactV190>,
    pub model_files:Vec<EngineArtifactV190>,
    pub model_path:String,
    #[serde(default)]
    pub experts_path:Option<String>,
}

fn safe_path(s:&str)->bool{
    !s.is_empty() && s.len()<=512 &&
    s.split('/').all(|p|!p.is_empty() && p!="." && p!=".." &&
        p.bytes().all(|b|b.is_ascii_alphanumeric()||b"._-".contains(&b)))
}

impl EngineProfileV190{
    pub(crate) fn launcher(&self)->&'static str {
        match (self.platform.as_str(),self.engine.as_str()){
            ("windows","gizinfer")=>super::windows_giz_v190::EXE,
            ("linux","gizinfer")=>".giz/bin/giz",
            ("linux","zinc")=>"zinc/zig-out/bin/zn",
            _=>"",
        }
    }

    pub(crate) fn for_this_host(&self)->bool {
        if self.platform!=std::env::consts::OS || self.architecture!="x64"
            || !cfg!(target_arch="x86_64") {return false;}
        #[cfg(windows)]
        {return super::windows_giz_v190::detect().is_some_and(|c|c.matches(self));}
        #[cfg(not(windows))]
        {cfg!(target_os="linux")}
    }

    pub(crate) fn tier_v190(&self)->Result<u8,String>{
        match self.capability.as_str(){
            "Neural-Inference-3B"|"Neural-Inference-4B"=>Ok(2),
            "Neural-Inference-7B"|"Neural-Inference-8B"=>Ok(3),
            "Neural-Inference-14B"=>Ok(4),
            "Neural-Inference-24B"|"Neural-Inference-27B"|
            "Neural-Inference-30B"=>Ok(5),
            "Neural-Inference-70B-Plus"=>Ok(6),
            _=>Err("engine_capability_invalid".into()),
        }
    }

    pub(crate) fn require_production_v190(&self)->Result<(),String>{
        self.validate()?;
        self.tier_v190()?;
        if !self.production_certified
            ||!self.approved_gpu_name.as_ref().is_some_and(|s|!s.trim().is_empty())
            ||!matches!((self.platform.as_str(),self.acceleration.as_deref()),
                ("linux",Some("cuda"|"vulkan"))|("windows",Some("cuda"|"hip"))){
            return Err("engine_production_profile_not_certified".into());
        }
        Ok(())
    }

    pub(crate) fn validate(&self)->Result<Engine,String>{
        let engine=match self.engine.as_str(){
            "zinc"=>Engine::Zinc,
            "gizinfer"=>Engine::GizInfer,
            _=>return Err("engine_profile_runtime_invalid".into()),
        };
        let windows=self.platform=="windows";
        if !safe_path(&self.profile_id)||self.profile_id.contains('/')
            ||!(self.platform=="linux" || super::windows_giz_v190::validate_profile(self))
            ||self.architecture!="x64"
            ||self.context_tokens<256
            ||self.context_tokens>if engine==Engine::GizInfer{32768}else{8192}
            ||self.max_output_tokens==0
            ||self.max_output_tokens>=self.context_tokens
            ||self.min_available_ram_bytes<1024*1024*1024
            ||self.min_available_vram_bytes<1024*1024*1024
            ||self.selected_model.is_empty()||self.artifact_id.is_empty()
            ||self.quantization.is_empty()
            ||!self.capability.starts_with("Neural-Inference-")
            ||self.runtime_files.is_empty()||self.model_files.is_empty(){
            return Err("engine_profile_invalid".into());
        }
        let mut paths=HashSet::new();
        for f in self.runtime_files.iter().chain(&self.model_files){
            if let Some(raw)=f.download_url.as_ref(){
                let url=reqwest::Url::parse(raw)
                    .map_err(|_|"engine_artifact_url_invalid")?;
                if url.scheme()!="https"||url.host_str().is_none()
                    ||!url.username().is_empty()||url.password().is_some()
                    ||url.fragment().is_some(){
                    return Err("engine_artifact_url_invalid".into());
                }
            }
            if f.bytes==0||!safe_path(&f.path)
                ||(windows&&!super::windows_giz_v190::safe_windows_path(&f.path))
                ||!paths.insert(if windows{f.path.to_ascii_lowercase()}else{f.path.clone()})
                ||f.sha256.len()!=64
                ||!f.sha256.bytes().all(|b|b.is_ascii_hexdigit()){
                return Err("engine_profile_artifact_invalid".into());
            }
        }
        let executable=self.launcher();
        if !self.runtime_files.iter().any(|f|f.path==executable){
            return Err("engine_profile_executable_missing".into());
        }
        if !self.runtime_files.iter().any(|f|
            f.path==executable&&f.executable)
            ||self.model_files.iter().any(|f|f.executable)
            ||!safe_path(&self.model_path)
            ||!self.model_files.iter().any(|f|
                f.path.starts_with(&format!("{}/",self.model_path))){
            return Err("engine_profile_entrypoint_invalid".into());
        }
        match (engine,self.experts_path.as_ref()){
            (Engine::Zinc,Some(path)) if safe_path(path)
                &&self.model_files.iter().any(|f|&f.path==path)=>{},
            (Engine::GizInfer,None)=>{},
            _=>return Err("engine_profile_model_layout_invalid".into()),
        }
        Ok(engine)
    }
}

impl EngineProfileV190{
    pub(crate) fn verify_payload(
        &self,root:&std::path::Path,
        mut check:impl FnMut()->Result<(),String>,
    )->Result<(),String>{
        use std::{fs,collections::HashMap,path::PathBuf};
        self.validate()?;
        if !fs::symlink_metadata(root).map_err(|_|"engine_pack_missing")?
            .file_type().is_dir(){
            return Err("engine_pack_root_invalid".into());
        }
        let mut expected=self.runtime_files.iter().chain(&self.model_files)
            .map(|f|(PathBuf::from(&f.path),f))
            .collect::<HashMap<_,_>>();
        let mut pending=vec![root.to_path_buf()];
        while let Some(dir)=pending.pop(){
            check()?;
            for entry in fs::read_dir(dir).map_err(|_|"engine_pack_read_failed")?{
                let entry=entry.map_err(|_|"engine_pack_entry_failed")?;
                let path=entry.path();
                let kind=entry.file_type().map_err(|_|"engine_pack_type_failed")?;
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if entry.metadata().map_err(|_|"engine_pack_metadata")?
                        .file_attributes()&0x400!=0{
                        return Err("engine_pack_reparse_point".into());
                    }
                }
                if kind.is_dir(){pending.push(path);continue;}
                if !kind.is_file(){
                    return Err("engine_pack_nonregular_artifact".into());
                }
                let rel=path.strip_prefix(root).map_err(|_|"engine_pack_path")?;
                let artifact=expected.remove(rel)
                    .ok_or("engine_pack_unapproved_file")?;
                if entry.metadata().map_err(|_|"engine_pack_metadata")?.len()
                    !=artifact.bytes {
                    return Err("engine_pack_size_mismatch".into());
                }
                let sha=crate::core::certificate_match::
                    sha256_file_guarded_v1(&path,&mut check)?;
                if !sha.eq_ignore_ascii_case(&artifact.sha256){
                    return Err("engine_pack_hash_mismatch".into());
                }
            }
        }
        if !expected.is_empty(){
            return Err("engine_pack_required_files_missing".into());
        }
        Ok(())
    }

    pub(crate) fn require_resources(&self)->Result<(),String>{
        #[cfg(windows)]
        {
            let card=super::windows_giz_v190::detect().ok_or("windows_giz_hardware_ineligible")?;
            return card.require(self,crate::core::hardware::HardwareInfo::detect().available_memory_bytes);
        }
        #[cfg(not(windows))]
        {
        if !self.for_this_host(){
            return Err("engine_profile_platform_unsupported".into());
        }
        let hw=crate::core::hardware::HardwareInfo::detect();
        if hw.available_memory_bytes<self.min_available_ram_bytes{
            return Err("engine_profile_insufficient_ram".into());
        }
        let out=std::process::Command::new("/usr/bin/timeout")
            .args(["5s","/usr/bin/nvidia-smi","--id=0",
                "--query-gpu=name,memory.free","--format=csv,noheader,nounits"])
            .output().map_err(|_|"engine_gpu_probe_unavailable")?;
        if !out.status.success(){
            return Err("engine_gpu_probe_failed".into());
        }
        let row=std::str::from_utf8(&out.stdout)
            .map_err(|_|"engine_gpu_probe_invalid")?.trim();
        let (name,memory)=row.rsplit_once(',')
            .ok_or("engine_gpu_probe_invalid")?;
        if self.approved_gpu_name.as_deref().is_some_and(|n|n!=name.trim()){
            return Err("engine_gpu_profile_mismatch".into());
        }
        let free=memory.trim().parse::<u64>()
            .map_err(|_|"engine_gpu_probe_invalid")?;
        if free.checked_mul(1024*1024).unwrap_or(0)<self.min_available_vram_bytes{
            return Err("engine_profile_insufficient_vram".into());
        }
        Ok(())
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    use serde_json::json;
    use std::{fs,path::Path};

    fn artifact(path:&str,data:&[u8],executable:bool)->EngineArtifactV190{
        EngineArtifactV190{
            path:path.into(),bytes:data.len() as u64,
            sha256:crate::core::node_control_wire_v1::digest(data),
            download_url:None,executable,
        }
    }

    fn profile(engine:&str)->EngineProfileV190{
        let zinc=engine=="zinc";
        let executable=if zinc{"zinc/zig-out/bin/zn"}else{".giz/bin/giz"};
        let mut files=vec![artifact("models/raw/weights.bin",b"weights",false)];
        if zinc{files.push(artifact("models/experts.q4x",b"experts",false));}
        serde_json::from_value(json!({
            "profileId":format!("{engine}-test"),
            "engine":engine,"platform":"linux","architecture":"x64",
            "selectedModel":format!("{engine}:test"),"artifactId":"test",
            "capability":"Neural-Inference-30B","quantization":"test",
            "contextTokens":8192,"maxOutputTokens":512,
            "minAvailableRamBytes":1073741824u64,
            "minAvailableVramBytes":1073741824u64,
            "runtimeFiles":[artifact(executable,b"runtime",true)],
            "modelFiles":files,"modelPath":"models/raw",
            "expertsPath":if zinc{Some("models/experts.q4x")}else{None}
        })).unwrap()
    }

    fn write(root:&Path,rel:&str,bytes:&[u8]){
        let p=root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p,bytes).unwrap();
    }

    #[test]
    fn exact_engine_packages_and_tampering(){
        for engine in ["zinc","gizinfer"]{
            let p=profile(engine);
            assert!(p.validate().is_ok());
            let root=std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            write(&root,&p.runtime_files[0].path,b"runtime");
            write(&root,"models/raw/weights.bin",b"weights");
            if engine=="zinc"{write(&root,"models/experts.q4x",b"experts");}
            assert!(p.verify_payload(&root,||Ok(())).is_ok());
            write(&root,"models/raw/weights.bin",b"altered");
            assert!(p.verify_payload(&root,||Ok(())).is_err());
            write(&root,"models/raw/weights.bin",b"weights");
            write(&root,"unapproved.bin",b"extra");
            assert!(p.verify_payload(&root,||Ok(())).is_err());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn unsafe_profile_rejected(){
        let mut p=profile("zinc");
        p.model_files[0].path="../escape".into();
        assert!(p.validate().is_err());
        let mut p=profile("gizinfer");
        p.runtime_files[0].download_url=Some("http://example.org/bin".into());
        assert!(p.validate().is_err());
    }
}
