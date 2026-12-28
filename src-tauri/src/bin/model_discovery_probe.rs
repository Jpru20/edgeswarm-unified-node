use edgeswarm_unified_node_lib::core::model_discovery::discover_models;
use std::path::Path;

fn main() -> Result<(), String> {
    let root = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/home/jeff/swarm-data/models".into());

    let extra: Vec<_> = std::env::args().skip(2).collect();
    if let [mode, expected] = extra.as_slice() {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if mode == "--audit-metal" {
            use edgeswarm_unified_node_lib::core::per_model_state::local_comparison_v191;
            let file = std::env::var_os("EDGESWARM_MODEL_PATH").ok_or("model_path_required")?;
            let path = Path::new(&file);
            if path.parent() != Some(Path::new(&root)) {
                return Err("audit_directory_mismatch".into());
            }
            println!("EDGESWARM_VERSION={} MODE=READ_ONLY", env!("CARGO_PKG_VERSION"));
            let (_, state) = local_comparison_v191(path, expected, "metal")?;
            println!("EXACT_CERTIFICATE=PASS MODEL={} BACKEND={} SAVED_CONCURRENCY={} FITTED={}",
                state.selected_model, state.acceleration,
                state.certified_concurrency.ok_or("saved_capacity_missing")?,
                state.native_fit_v1.is_some());
            return Ok(());
        }
        if mode == "--verify-single" {
            println!(
                "EDGESWARM_VERSION={} MODE=READ_ONLY",
                env!("CARGO_PKG_VERSION")
            );
            return edgeswarm_unified_node_lib::core::model_discovery::verify_single_local_v191(
                Path::new(&root),
                expected,
            );
        }
    }
    if !extra.is_empty() {
        return Err("usage: model_discovery_probe ROOT [--verify-single MODEL_ID]".into());
    }

    let models = discover_models(Path::new(&root));

    println!("MODEL_ROOT={root}");
    println!("DISCOVERED_MODEL_COUNT={}", models.len());

    for model in models {
        println!(
            "{} | capability={} | tier={} | runtime={} | ctx={} | max_tokens={} | experimental={} | file={}",
            model.selected_model,
            model.capability,
            model.tier,
            model.runtime,
            model.default_ctx,
            model.default_max_tokens,
            model.experimental,
            model.file_name
        );
    }
    Ok(())
}
