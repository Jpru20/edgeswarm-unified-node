//! Offline post-build check only. No signing material, installations or HTTP.
use base64::{engine::general_purpose::STANDARD, Engine};
use minisign_verify::{PublicKey, Signature};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, path::Path};
fn decode(s: &str) -> Result<String, String> {
    String::from_utf8(STANDARD.decode(s.trim()).map_err(|_| "base64")?).map_err(|_| "utf8".into())
}
fn key() -> Result<PublicKey, String> {
    let conf: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).map_err(|_| "config")?;
    let encoded = conf["plugins"]["updater"]["pubkey"]
        .as_str()
        .ok_or("public_key")?;
    PublicKey::decode(&decode(encoded)?).map_err(|_| "invalid_pinned_public_key".into())
}
fn verify(file: &Path, txt: &str) -> Result<String, String> {
    let pk = key()?;
    let sig = Signature::decode(&decode(txt)?).map_err(|_| "invalid_signature")?;
    let mut verifier = pk
        .verify_stream(&sig)
        .map_err(|_| "unsupported_signature_or_key")?;
    let mut input = fs::File::open(file).map_err(|_| "open")?;
    let mut sha = Sha256::new();
    let mut chunk = vec![0u8; 1024 * 1024];
    loop {
        let n = input.read(&mut chunk).map_err(|_| "read")?;
        if n == 0 {
            break;
        }
        sha.update(&chunk[..n]);
        verifier.update(&chunk[..n]);
    }
    verifier.finalize().map_err(|_| "signature_mismatch")?;
    Ok(sha.finalize().iter().map(|b| format!("{b:02x}")).collect())
}
fn regular(p: &Path, max: u64) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= max)
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (path, internal_msi) = match args.as_slice() {
        [file] => (file, false),
        [flag, file] if flag == "--internal-msi" => (file, true),
        _ => return Err("expected_one_signed_updater".into()),
    };
    let p = Path::new(path);
    let name = p.file_name().and_then(|x| x.to_str()).ok_or("filename")?;
    // The internal MSI can be audited separately but never passes the updater path.
    if internal_msi {
        if !matches!(
            name,
            "EdgeSwarm Node_1.9.2_x64_en-US.msi" | "EdgeSwarm.Node_1.9.2_x64_en-US.msi"
        ) {
            return Err("unrecognized_internal_msi".into());
        }
    } else if !matches!(
        name,
        "EdgeSwarm.Node_1.9.2_x64-setup.exe"
            | "EdgeSwarm Node_1.9.2_x64-setup.exe"
            | "Swarm.app.tar.gz"
    ) {
        return Err("unrecognized_artifact".into());
    }
    let sig = p.with_file_name(format!("{name}.sig"));
    if !regular(p, 8u64 << 30) || !regular(&sig, 16384) {
        return Err("missing_or_invalid_artifact_or_signature".into());
    }
    let s = fs::read_to_string(sig).map_err(|_| "signature_read")?;
    let hash = verify(p, &s)?;
    println!("{hash}  {name}");
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("REJECTED={e}");
        std::process::exit(1);
    }
}
#[test]
fn pinned_key_decodes_and_malformed_signatures_fail() {
    assert!(key().is_ok());
    for bad in ["", "!", "d3Jvbmc="] {
        assert!(verify(Path::new("unused"), bad).is_err());
    }
}
