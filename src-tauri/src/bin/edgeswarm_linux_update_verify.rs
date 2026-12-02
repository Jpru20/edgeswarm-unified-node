//! Verify a Linux release artifact using the same pinned Tauri update key.
//! No installation, network access, service control or credential access.
#[cfg(target_os = "linux")]
fn run() -> Result<(), String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use minisign_verify::{PublicKey, Signature};
    use sha2::{Digest, Sha256};
    use std::{fs::File, io::Read, path::PathBuf};

    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() != 3 {
        return Err("usage: edgeswarm-linux-update-verify <artifact> <tauri.sig> <sha256>".into());
    }
    let artifact = PathBuf::from(&args[0]);
    let sig_path = PathBuf::from(&args[1]);
    let expected = args[2].to_str().ok_or("invalid_expected_sha")?;
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid_expected_sha".into());
    }
    let config: serde_json::Value = serde_json::from_str(include_str!("../../tauri.conf.json"))
        .map_err(|_| "pinned_updater_config_invalid")?;
    let key_b64 = config["plugins"]["updater"]["pubkey"].as_str().ok_or("pinned_key_missing")?;
    let key_raw = STANDARD.decode(key_b64.trim()).map_err(|_| "pinned_key_encoding_invalid")?;
    let key = PublicKey::decode(std::str::from_utf8(&key_raw).map_err(|_| "pinned_key_text_invalid")?)
        .map_err(|_| "pinned_key_invalid")?;
    let sig_file = File::open(sig_path).map_err(|_| "signature_file_unavailable")?;
    let mut sig_text = String::new();
    sig_file.take(16385).read_to_string(&mut sig_text).map_err(|_| "signature_read_failed")?;
    if sig_text.len() > 16384 { return Err("signature_too_large".into()); }
    let sig_raw = STANDARD.decode(sig_text.trim()).map_err(|_| "signature_encoding_invalid")?;
    let sig = Signature::decode(std::str::from_utf8(&sig_raw).map_err(|_| "signature_text_invalid")?)
        .map_err(|_| "signature_invalid")?;
    let mut verifier = key.verify_stream(&sig).map_err(|_| "signature_stream_init_failed")?;
    let mut sha = Sha256::new();
    let mut file = File::open(artifact).map_err(|_| "artifact_unavailable")?;
    let mut buf = vec![0_u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|_| "artifact_read_failed")?;
        if n == 0 { break; }
        verifier.update(&buf[..n]);
        sha.update(&buf[..n]);
    }
    let actual: String = sha.finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect();
    if !actual.eq_ignore_ascii_case(expected) { return Err("artifact_sha256_mismatch".into()); }
    verifier.finalize().map_err(|_| "artifact_signature_verification_failed")?;
    println!("UPDATE_ARTIFACT_SHA256=PASS");
    println!("UPDATE_ARTIFACT_SIGNATURE=PASS");
    println!("ARTIFACT_SHA256={actual}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(e) = run() {
        eprintln!("UPDATE_ARTIFACT_REJECTED={e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() { std::process::exit(1); }
