use crate::core::capacity::CapacityBenchmarkSample;

pub const CAPACITY_POLICY_VERSION_V1: &str = "realworld-capacity-policy-v1";
pub const CAPACITY_POLICY_VERSION_V2: &str = "realworld-capacity-policy-v2";

#[derive(Debug, Clone)]
pub struct CapacityPolicy {
    pub required_workloads: usize,
    pub minimum_quality_pass_rate: f64,
    pub minimum_incremental_throughput_gain: f64,
    pub maximum_median_latency_multiplier: f64,
    pub maximum_ttft_multiplier: f64,
    pub maximum_concurrency: u16,
}

impl Default for CapacityPolicy {
    fn default() -> Self {
        Self {
            required_workloads: 6,
            minimum_quality_pass_rate: 1.0,
            minimum_incremental_throughput_gain: 0.15,
            maximum_median_latency_multiplier: 1.60,
            maximum_ttft_multiplier: 1.75,
            maximum_concurrency: 5,
        }
    }
}

impl CapacityPolicy {
    // Recompute existing v1 certificates under the policy that issued them.
    // New capacity certifications use the more throughput-friendly v2 policy.
    pub fn for_version(version: &str) -> Option<Self> {
        match version {
            CAPACITY_POLICY_VERSION_V1 => Some(Self {
                maximum_median_latency_multiplier: 1.50,
                ..Self::default()
            }),
            CAPACITY_POLICY_VERSION_V2 => Some(Self::default()),
            _ => None,
        }
    }

    fn sample_is_reliable(&self, sample: &CapacityBenchmarkSample) -> bool {
        let expected = self.required_workloads as u16;

        sample.task_results.len() == self.required_workloads
            && sample.successful_tasks == expected
            && sample.failed_tasks == 0
            && sample.valid_outputs == expected
            && sample.quality_pass_rate >= self.minimum_quality_pass_rate
            && !sample.thermal_throttled
            && sample.aggregate_tokens_per_second > 0.0
            && sample.median_task_wall_time_ms > 0
            && sample
                .task_results
                .iter()
                .all(|result| result.success && result.output_valid)
    }

    pub fn recommend(&self, samples: &[CapacityBenchmarkSample]) -> u16 {
        let Some(baseline) = samples
            .iter()
            .find(|sample| sample.concurrency == 1)
        else {
            return 1;
        };

        if !self.sample_is_reliable(baseline) {
            return 1;
        }

        let baseline_latency = baseline.median_task_wall_time_ms as f64;
        let baseline_ttft = baseline.median_first_token_ms;
        let mut previous_throughput = baseline.aggregate_tokens_per_second;
        let mut certified = 1;

        for concurrency in 2..=self.maximum_concurrency {
            let Some(candidate) = samples
                .iter()
                .find(|sample| sample.concurrency == concurrency)
            else {
                break;
            };

            if !self.sample_is_reliable(candidate) {
                break;
            }

            let incremental_gain =
                candidate.aggregate_tokens_per_second / previous_throughput - 1.0;

            let latency_multiplier =
                candidate.median_task_wall_time_ms as f64 / baseline_latency;

            let ttft_ok = match (
                baseline_ttft,
                candidate.median_first_token_ms,
            ) {
                (Some(base), Some(current)) if base > 0 => {
                    current as f64 / base as f64
                        <= self.maximum_ttft_multiplier
                }
                _ => true,
            };

            if incremental_gain < self.minimum_incremental_throughput_gain
                || latency_multiplier > self.maximum_median_latency_multiplier
                || !ttft_ok
            {
                break;
            }

            certified = concurrency;
            previous_throughput = candidate.aggregate_tokens_per_second;
        }

        certified
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        capacity::CapacityTaskResult,
        certification_workload::CertificationProfile,
    };

    fn task_result(id: usize) -> CapacityTaskResult {
        CapacityTaskResult {
            workload_id: format!("workload-{id}"),
            profile: match id % 3 {
                0 => CertificationProfile::Normal,
                1 => CertificationProfile::Heavy,
                _ => CertificationProfile::Structured,
            },
            success: true,
            output_valid: true,
            wall_time_ms: 7000,
            first_token_ms: Some(300),
            output_tokens: 256,
            tokens_per_second: 20.0,
        }
    }

    fn sample(
        concurrency: u16,
        median_latency_ms: u64,
        ttft_ms: u64,
        throughput: f64,
    ) -> CapacityBenchmarkSample {
        CapacityBenchmarkSample {
            certification_pack_id: "edgeswarm-3b-realworld-v1".into(),
            concurrency,
            wall_time_ms: 40000,
            median_task_wall_time_ms: median_latency_ms,
            median_first_token_ms: Some(ttft_ms),
            aggregate_tokens_per_second: throughput,
            peak_memory_bytes: Some(4_000_000_000),
            thermal_throttled: false,
            successful_tasks: 6,
            failed_tasks: 0,
            valid_outputs: 6,
            quality_pass_rate: 1.0,
            task_results: (0..6).map(task_result).collect(),
        }
    }

    #[test]
    fn v190_single_gguf_preserves_two_certified_jobs_v191() {
        use crate::core::{
            capacity::CapacityCertificateV1,
            certificate_match::{certificate_match_failures, CertificateMatchContext},
            certification_workload::NEURAL_REALWORLD_PACK_ID_V1,
            model_registry::OUTPUT_LIMIT_POLICY_VERSION,
        };
        let digest = "f".repeat(64);
        let id = "Qwen2.5-3B-Instruct-Q4_K_M";
        let capability = "Neural-Inference-3B";
        let mut samples = vec![sample(1, 6000, 300, 20.0), sample(2, 7750, 370, 30.0)];
        for s in &mut samples {
            s.certification_pack_id = NEURAL_REALWORLD_PACK_ID_V1.into();
            s.peak_memory_bytes = None;
        }
        let mut c = CapacityCertificateV1 {
            certificate_version: "edgeswarm-capacity-certificate-v1".into(),
            certification_pack_id: NEURAL_REALWORLD_PACK_ID_V1.into(),
            installation_id: "fixture".into(), model_id: id.into(), model_sha256: digest.clone(),
            model_capability: capability.into(), quantization: "Q4_K_M".into(),
            runtime: "llama.cpp".into(), runtime_version: "fixture-runtime".into(),
            acceleration: "vulkan".into(), benchmark_mode: "no_cache_prompt".into(),
            native_fit_v1: None, capacity_policy_version: CAPACITY_POLICY_VERSION_V2.into(),
            output_limit_policy_version: OUTPUT_LIMIT_POLICY_VERSION.into(),
            tested_concurrency_levels: vec![1, 2], rejected_concurrency: None,
            certified_concurrency: 2, burst_concurrency: None, baseline_tokens_per_second: 20.0,
            certified_tokens_per_second: 30.0, latency_multiplier: 7750.0 / 6000.0,
            quality_pass_rate: 1.0, app_version: "1.9.0".into(), created_at_unix_ms: 1, samples,
        };
        let ctx = CertificateMatchContext {
            installation_id: "fixture", model_id: id, model_sha256: &digest,
            model_capability: capability, quantization: "Q4_K_M", runtime: "llama.cpp",
            runtime_version: "fixture-runtime", acceleration: "vulkan",
            certification_pack_id: NEURAL_REALWORLD_PACK_ID_V1, benchmark_mode: "no_cache_prompt",
            capacity_policy_version: CAPACITY_POLICY_VERSION_V2,
            output_limit_policy_version: OUTPUT_LIMIT_POLICY_VERSION,
        };
        assert!(certificate_match_failures(&c, &ctx).is_empty());
        c.runtime_version.push('x');
        assert!(!certificate_match_failures(&c, &ctx).is_empty());
        c.runtime_version.pop();
        c.model_sha256 = "b".repeat(64);
        assert!(!certificate_match_failures(&c, &ctx).is_empty());
        c.model_sha256 = digest.clone();
        c.samples[1].task_results[0].output_valid = false;
        assert!(!certificate_match_failures(&c, &ctx).is_empty());
    }

    #[test]
    fn lfm3_measured_two_slots_pass_v2_but_not_v1() {
        let samples = vec![
            sample(1, 2256, 300, 26.800429953421713),
            sample(2, 3394, 400, 32.6519777010884),
        ];

        assert_eq!(CapacityPolicy::default().recommend(&samples), 2);
        assert_eq!(
            CapacityPolicy::for_version(CAPACITY_POLICY_VERSION_V1)
                .unwrap()
                .recommend(&samples),
            1
        );
    }

    #[test]
    fn v2_still_rejects_insufficient_throughput_gain() {
        let samples = vec![
            sample(1, 2256, 300, 26.8),
            sample(2, 3394, 400, 29.0),
        ];
        assert_eq!(CapacityPolicy::default().recommend(&samples), 1);
    }

    #[test]
    fn v2_still_rejects_latency_above_160_percent() {
        let samples = vec![
            sample(1, 2256, 300, 26.8),
            sample(2, 3610, 400, 32.7),
        ];
        assert_eq!(CapacityPolicy::default().recommend(&samples), 1);
    }

    #[test]
    fn realistic_three_b_example_certifies_two_slots() {
        let samples = vec![
            sample(1, 6600, 300, 20.2),
            sample(2, 8490, 380, 30.2),
            sample(3, 11470, 520, 33.5),
        ];

        assert_eq!(CapacityPolicy::default().recommend(&samples), 2);
    }

    #[test]
    fn quality_failure_blocks_higher_concurrency() {
        let baseline = sample(1, 6600, 300, 20.2);
        let mut overloaded = sample(2, 8000, 360, 35.0);

        overloaded.valid_outputs = 5;
        overloaded.quality_pass_rate = 5.0 / 6.0;
        overloaded.task_results[5].output_valid = false;

        assert_eq!(
            CapacityPolicy::default().recommend(&[baseline, overloaded]),
            1
        );
    }

    #[test]
    fn thermal_throttling_blocks_higher_concurrency() {
        let baseline = sample(1, 6600, 300, 20.2);
        let mut hot = sample(2, 8000, 360, 35.0);

        hot.thermal_throttled = true;

        assert_eq!(
            CapacityPolicy::default().recommend(&[baseline, hot]),
            1
        );
    }
}
