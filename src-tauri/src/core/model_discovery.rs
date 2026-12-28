use crate::core::model_registry::{
    effective_model_specs_v171,
    primary_model_priority_v171,
    EffectiveModelSpecV171,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct DiscoveredModelV1 {
    pub selected_model: String,
    pub capability: String,
    pub tier: u8,
    pub runtime: String,
    pub min_ram_gb: u16,
    pub default_ctx: u32,
    pub default_max_tokens: u32,
    pub experimental: bool,
    pub path: PathBuf,
    pub file_name: String,
    pub matched_pattern: String,
}

fn wildcard_match_ci(pattern: &str, value: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase().into_bytes();
    let value = value.to_ascii_lowercase().into_bytes();

    let mut dp = vec![false; value.len() + 1];
    dp[0] = true;

    for token in pattern {
        if token == b'*' {
            for index in 1..=value.len() {
                dp[index] = dp[index] || dp[index - 1];
            }
        } else {
            for index in (1..=value.len()).rev() {
                dp[index] =
                    dp[index - 1] && token == value[index - 1];
            }

            dp[0] = false;
        }
    }

    dp[value.len()]
}

fn pattern_specificity(pattern: &str) -> usize {
    pattern
        .chars()
        .filter(|character| *character != '*')
        .count()
}

fn best_registry_match(
    file_name: &str,
) -> Option<(
    EffectiveModelSpecV171,
    String,
)> {
    let mut best:
        Option<(
            EffectiveModelSpecV171,
            String,
            usize,
        )> =
        None;

    for spec in
        effective_model_specs_v171()
    {
        for pattern in &spec.patterns {
            if !wildcard_match_ci(
                pattern,
                file_name,
            ) {
                continue;
            }

            let specificity =
                pattern_specificity(
                    pattern,
                );

            let replace =
                match &best {
                    None =>
                        true,

                    Some((
                        _,
                        _,
                        existing_specificity,
                    )) =>
                        specificity
                            > *existing_specificity,
                };

            if replace {
                best = Some((
                    spec.clone(),
                    pattern.clone(),
                    specificity,
                ));
            }
        }
    }

    best.map(
        |(spec, pattern, _)| {
            (spec, pattern)
        },
    )
}

fn candidate_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();

    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return files,
    };

    for entry in entries.flatten() {
        let path = entry.path();

        if path.is_file() {
            if path
                .extension()
                .and_then(|value| value.to_str())
                .map(|value| value.eq_ignore_ascii_case("gguf"))
                == Some(true)
            {
                files.push(path);
            }

            continue;
        }

        if !path.is_dir() {
            continue;
        }

        if path
            .file_name()
            .and_then(|value| value.to_str())
            .map(|value| value.eq_ignore_ascii_case("_downloads"))
            == Some(true)
        {
            continue;
        }

        if let Ok(children) = fs::read_dir(&path) {
            for child in children.flatten() {
                let child_path = child.path();

                if child_path.is_file()
                    && child_path
                        .extension()
                        .and_then(|value| value.to_str())
                        .map(|value| value.eq_ignore_ascii_case("gguf"))
                        == Some(true)
                {
                    files.push(child_path);
                }
            }
        }
    }

    files
}

pub fn discover_models(
    root: &Path,
) -> Vec<DiscoveredModelV1> {
    let mut discovered = Vec::new();

    for path in candidate_files(root) {
        let Some(file_name) =
            path.file_name()
                .and_then(|value| value.to_str())
                .map(str::to_owned)
        else {
            continue;
        };

        let Some((spec, matched_pattern)) =
            best_registry_match(&file_name)
        else {
            continue;
        };

        discovered.push(
            DiscoveredModelV1 {
                selected_model:
                    spec.selected_model,
                capability:
                    spec.capability,
                tier:
                    spec.tier,
                runtime:
                    spec.runtime,
                min_ram_gb:
                    spec.min_ram_gb,
                default_ctx:
                    spec.default_ctx,
                default_max_tokens:
                    spec.default_max_tokens,
                experimental:
                    spec.experimental,
                path,
                file_name,
                matched_pattern,
            },
        );
    }

    discovered.sort_by(
        |left, right| {
            primary_model_priority_v171(
                &left.selected_model,
            )
            .cmp(
                &primary_model_priority_v171(
                    &right.selected_model,
                ),
            )
            .then_with(|| {
                left.path
                    .cmp(&right.path)
            })
        },
    );


    discovered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coder_14b_wins_over_broad_14b_pattern() {
        let (spec, _) = best_registry_match(
            "Qwen2.5-Coder-14B-Instruct-Q4_K_M.gguf"
        )
        .unwrap();

        assert_eq!(
            spec.selected_model,
            "qwen2.5-coder:14b"
        );
    }

    #[test]
    fn regular_14b_maps_to_regular_model() {
        let (spec, _) = best_registry_match(
            "Qwen2.5-14B-Instruct-Q4_K_M.gguf"
        )
        .unwrap();

        assert_eq!(
            spec.selected_model,
            "qwen2.5:14b"
        );
    }

    #[test]
    fn qwen3_a3b_filename_matches_30b_registry() {
        let (spec, _) = best_registry_match(
            "Qwen_Qwen3-30B-A3B-Instruct-2507-Q4_K_M.gguf"
        )
        .unwrap();

        assert_eq!(
            spec.selected_model,
            "qwen3:30b"
        );
    }
}

// The Mac normally keeps models next to unified-node. The signed registry,
// identity and stop intent always belong to the node data directory.
#[cfg(feature = "dev-tools")]
fn supported_probe_root_v191(data: &Path, root: &Path, mac: bool) -> bool {
    root == data.join("models")
        || (mac && data.parent().is_some_and(|p| root == p.join("models")))
}

#[cfg(feature = "dev-tools")]
pub(crate) fn require_probe_root_v191(root: &Path) -> Result<(), String> {
    let data = crate::adapters::app_data_dir();
    let mac = cfg!(all(target_os = "macos", target_arch = "aarch64"));
    if !supported_probe_root_v191(&data, root, mac)
        || crate::runtime::llama_process::resolve_model_root_v1()?.as_path() != root
        || !fs::symlink_metadata(root).is_ok_and(|m| m.is_dir())
    {
        return Err("comparison_model_root_mismatch".into());
    }
    Ok(())
}

#[cfg(all(test, feature = "dev-tools"))]
#[test]
fn offline_mac_layout_v191() {
    let data = Path::new("EdgeSwarm/unified-node");
    let shared = Path::new("EdgeSwarm/models");
    assert!(supported_probe_root_v191(data, shared, true));
    assert!(!supported_probe_root_v191(data, shared, false));
    for mac in [false, true] {
        assert!(supported_probe_root_v191(data, &data.join("models"), mac));
        assert!(!supported_probe_root_v191(data, Path::new("other/models"), mac));
        assert!(!supported_probe_root_v191(data, &data.join("../models"), mac));
        assert!(!supported_probe_root_v191(data, data, mac));
    }
}

// Explicit offline diagnostics only. No refresh or fingerprint-cache writes.
#[cfg(feature = "dev-tools")]
pub fn verify_single_local_v191(root: &Path, expected: &str) -> Result<(), String> {
    verify_installed_v191(root, expected, true).map(|_| ())
}

// A saved certificate describes one exact artifact. A second artifact may
// share its routing class, but cannot supply its bytes or its certificate.
#[cfg(feature = "dev-tools")]
fn exact_candidate_v191<'a>(
    inventory: &'a [DiscoveredModelV1],
    root: &Path,
    expected: &str,
    name: &str,
    single: bool,
) -> Result<&'a DiscoveredModelV1, String> {
    if single && inventory.len() != 1 {
        return Err("expected_one_discovered_model".into());
    }
    let mut matches = inventory.iter().filter(|m| m.selected_model == expected);
    let entry = matches.next().ok_or("discovered_model_identity_mismatch")?;
    if matches.next().is_some() || entry.file_name != name || entry.path != root.join(name) {
        return Err("ambiguous_or_misplaced_model".into());
    }
    Ok(entry)
}

#[cfg(feature = "dev-tools")]
pub(crate) fn verify_installed_v191(
    root: &Path, expected: &str, single: bool,
) -> Result<DiscoveredModelV1, String> {
    use crate::core::signed_model_registry::{
        install_verified_model_registry_v171, verify_signed_model_registry_v171, cache_path_v171,
    };
    require_probe_root_v191(root)?;
    let envelope_path = cache_path_v171();
    let envelope =
        fs::read_to_string(&envelope_path).map_err(|_| "model_registry_cache_unavailable")?;
    let registry = verify_signed_model_registry_v171(&envelope)?;
    println!("CACHED_REGISTRY_SIGNATURE_AND_TIME=PASS");
    let def = registry
        .payload
        .models
        .iter()
        .find(|m| m.selected_model == expected)
        .ok_or("expected_model_missing_from_signed_registry")?;
    if def.artifacts.len() != 1 || def.artifacts[0].artifact_role != "model" {
        return Err("single_text_model_required".into());
    }
    let file = &def.artifacts[0];
    let retired = !single && registry.payload.macos_model_retirements_v177.iter().any(|r| {
        r.retired_model == expected && r.artifact_sha256.eq_ignore_ascii_case(&file.sha256)
    });
    install_verified_model_registry_v171(registry.clone());
    let discovered = discover_models(root);
    println!("DISCOVERED_MODEL_COUNT={}", discovered.len());
    let model = exact_candidate_v191(&discovered, root, expected, &file.filename, single)?;
    if model.capability != def.capability || model.runtime != def.runtime || model.tier != def.tier {
        return Err("signed_model_metadata_mismatch".into());
    }
    println!(
        "MODEL={} CAPABILITY={} TIER={} RUNTIME={}",
        model.selected_model, model.capability, model.tier, model.runtime
    );
    verify_local_artifact_v191(root, &file.filename, &file.sha256, single)?;
    // An expired or replaced registry must not pass after a long disk read.
    if fs::read_to_string(envelope_path).ok().as_deref() != Some(envelope.as_str()) {
        return Err("model_registry_changed_during_check".into());
    }
    verify_signed_model_registry_v171(&envelope)?;
    if single {
        println!("SINGLE_MODEL_VERIFIED=PASS");
    } else {
        println!("EXACT_MODEL_VERIFIED=PASS ID={expected} MAC_RETIREMENT_DIRECTIVE={retired}");
    }
    if retired {
        return Err("signed_mac_retirement_directive".into());
    }
    Ok(model.clone())
}

#[cfg(feature = "dev-tools")]
fn verify_local_artifact_v191(root: &Path, name: &str, digest: &str, single: bool) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let path = root.join(name);
    let stamp = || -> Result<_, String> {
        let mut files = candidate_files(root);
        files.sort();
        if single && files != [path.as_path()] {
            return Err("expected_one_local_gguf".into());
        }
        let mut matches = files.iter().filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name))
        });
        if matches.next() != Some(&path) || matches.next().is_some() {
            return Err("expected_unique_local_artifact".into());
        }
        let meta = fs::symlink_metadata(&path).map_err(|_| "model_metadata_unavailable")?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("expected_regular_model_file".into());
        }
        Ok((
            meta.len(),
            meta.modified()
                .map_err(|_| "model_modified_time_unavailable")?,
            files,
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        ))
    };
    let before = stamp()?;
    println!("HASHING_MODEL_BYTES={}", before.0);
    let start = Instant::now();
    let mut last = start;
    let actual = crate::core::certificate_match::sha256_file_guarded_v1(&path, || {
        if last.elapsed() >= Duration::from_secs(5) {
            println!("HASHING_MODEL_SECONDS={}", start.elapsed().as_secs());
            last = Instant::now();
        }
        Ok(())
    })?;
    if stamp()? != before {
        return Err("model_file_changed_during_check".into());
    }
    if !actual.eq_ignore_ascii_case(digest) {
        return Err("model_sha256_mismatch".into());
    }
    println!("MODEL_SHA256={actual}");
    Ok(())
}

#[cfg(all(test, feature = "dev-tools"))]
#[test]
fn single_local_model_check_is_read_only_v191() {
    let dir = std::env::temp_dir().join(format!("model-inventory-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let name = "Qwen2.5-3B-Instruct-Q4_K_M.gguf";
    let path = dir.join(name);
    fs::write(&path, b"synthetic model").unwrap();
    let sha = crate::core::certificate_match::sha256_file(&path).unwrap();
    assert!(verify_local_artifact_v191(&dir, name, &sha, true).is_ok());
    assert_eq!(
        verify_local_artifact_v191(&dir, name, &"0".repeat(64), true).unwrap_err(),
        "model_sha256_mismatch"
    );
    let other = dir.join("old");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("unexpected.GGUF"), b"second").unwrap();
    assert_eq!(
        verify_local_artifact_v191(&dir, name, &sha, true).unwrap_err(),
        "expected_one_local_gguf"
    );
    assert_eq!(fs::read(path).unwrap(), b"synthetic model");
    assert_eq!(fs::read(other.join("unexpected.GGUF")).unwrap(), b"second");
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(all(test, feature = "dev-tools"))]
#[test]
fn shared_capability_does_not_identify_a_model_v191() {
    let dir = std::env::temp_dir().join(format!("model-pair-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let make = |id: &str, file: &str| DiscoveredModelV1 {
        selected_model: id.into(), file_name: file.into(), path: dir.join(file),
        capability: "Neural-Inference-7B".into(), runtime: "llama.cpp".into(),
        min_ram_gb: 8, default_ctx: 0, default_max_tokens: 512, tier: 3,
        experimental: false, matched_pattern: file.into(),
    };
    let q = make("qwen2.5:7b", "qwen.gguf");
    let g = make("gemma4:e4b", "gemma.gguf");
    let mut items = vec![q.clone(), g.clone()];
    for m in &items {
        fs::write(&m.path, m.selected_model.as_bytes()).unwrap();
        let found = exact_candidate_v191(&items, &dir, &m.selected_model, &m.file_name, false).unwrap();
        assert_eq!(found.path, m.path);
        assert!(exact_candidate_v191(&items, &dir, &m.selected_model, &m.file_name, true).is_err());
    }
    assert!(exact_candidate_v191(&items, &dir, &q.selected_model, &g.file_name, false).is_err());
    assert!(exact_candidate_v191(&items, &dir, &g.capability, &g.file_name, false).is_err());
    items.push(make("gemma4:e4b", "alias.gguf"));
    assert!(exact_candidate_v191(&items, &dir, &g.selected_model, &g.file_name, false).is_err());
    let sha = crate::core::certificate_match::sha256_file(&q.path).unwrap();
    verify_local_artifact_v191(&dir, &q.file_name, &sha, false).unwrap();
    assert_eq!(verify_local_artifact_v191(&dir, &g.file_name, &sha, false).unwrap_err(), "model_sha256_mismatch");
    fs::create_dir(dir.join("nested")).unwrap();
    fs::write(dir.join("nested/QWEN.GGUF"), b"duplicate").unwrap();
    assert_eq!(verify_local_artifact_v191(&dir, &q.file_name, &sha, false).unwrap_err(), "expected_unique_local_artifact");
    #[cfg(unix)] {
        fs::remove_file(&g.path).unwrap();
        std::os::unix::fs::symlink(&q.path, &g.path).unwrap();
        assert_eq!(verify_local_artifact_v191(&dir, &g.file_name, &sha, false).unwrap_err(), "expected_regular_model_file");
    }
    fs::remove_dir_all(dir).unwrap();
}
