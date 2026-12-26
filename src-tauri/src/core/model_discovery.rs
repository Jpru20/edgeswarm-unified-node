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

// Explicit offline diagnostics only. Use the same signed registry verifier and discovery
// code as the running node, with no network refresh or fingerprint-cache writes.
#[cfg(feature = "dev-tools")]
pub fn verify_single_local_v191(root: &Path, expected: &str) -> Result<(), String> {
    use crate::core::signed_model_registry::{
        install_verified_model_registry_v171, verify_signed_model_registry_v171,
    };
    let envelope_path = root
        .parent()
        .ok_or("model_data_root_missing")?
        .join("signed_model_registry_v1.json");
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
    let file = def.artifacts[0].clone();
    install_verified_model_registry_v171(registry);
    let discovered = discover_models(root);
    println!("DISCOVERED_MODEL_COUNT={}", discovered.len());
    let [model] = discovered.as_slice() else {
        return Err("expected_one_discovered_model".into());
    };
    if model.selected_model != expected || model.file_name != file.filename {
        return Err("discovered_model_identity_mismatch".into());
    }
    println!(
        "MODEL={} CAPABILITY={} TIER={} RUNTIME={}",
        model.selected_model, model.capability, model.tier, model.runtime
    );
    verify_local_artifact_v191(root, &file.filename, &file.sha256)?;
    // An expired or replaced registry must not pass after a long disk read.
    if fs::read_to_string(envelope_path).ok().as_deref() != Some(envelope.as_str()) {
        return Err("model_registry_changed_during_check".into());
    }
    verify_signed_model_registry_v171(&envelope)?;
    println!("SINGLE_MODEL_VERIFIED=PASS");
    Ok(())
}

#[cfg(feature = "dev-tools")]
fn verify_local_artifact_v191(root: &Path, name: &str, digest: &str) -> Result<(), String> {
    use std::time::{Duration, Instant};
    let path = root.join(name);
    let stamp = || -> Result<_, String> {
        if candidate_files(root) != [path.as_path()] {
            return Err("expected_one_local_gguf".into());
        }
        let meta = fs::symlink_metadata(&path).map_err(|_| "model_metadata_unavailable")?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("expected_regular_model_file".into());
        }
        Ok((
            meta.len(),
            meta.modified()
                .map_err(|_| "model_modified_time_unavailable")?,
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
    assert!(verify_local_artifact_v191(&dir, name, &sha).is_ok());
    assert_eq!(
        verify_local_artifact_v191(&dir, name, &"0".repeat(64)).unwrap_err(),
        "model_sha256_mismatch"
    );
    let other = dir.join("old");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("unexpected.GGUF"), b"second").unwrap();
    assert_eq!(
        verify_local_artifact_v191(&dir, name, &sha).unwrap_err(),
        "expected_one_local_gguf"
    );
    assert_eq!(fs::read(path).unwrap(), b"synthetic model");
    assert_eq!(fs::read(other.join("unexpected.GGUF")).unwrap(), b"second");
    fs::remove_dir_all(dir).unwrap();
}
