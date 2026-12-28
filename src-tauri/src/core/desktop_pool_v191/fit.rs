//! Platform-independent resident fit policy. Budgets are in MiB.
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
pub(super) const MAX_TOTAL: u16 = 12;
pub(super) const MAX_LANES: usize = 3;
#[derive(Clone, Debug)]
pub(super) struct Candidate {
    pub id: String,
    pub cap: String,
    pub size: u64,
    pub certified: u16,
    pub accel: String,
}
pub(super) fn allowed(id: &str, cap: &str) -> bool {
    // Public text models supported by the W10 execution classes only.
    let tier = match id {
        "qwen2.5:3b" => 3,
        "qwen2.5:7b" | "gemma4:e4b" => 7,
        "llama3.1:8b" => 8,
        "qwen2.5-coder:14b" | "qwen2.5:14b" | "gpt-oss:20b" => 14,
        "mistral-small:24b" => 24,
        "qwen3:30b" | "qwen3.6:35b-a3b" | "nemotron3.5-bolt:74b-a9b" => 30,
        _ => return false,
    };
    cap == format!("Neural-Inference-{tier}B")
}
#[derive(Clone, Copy, Debug)]
pub(super) struct Resources {
    pub ram: u64,
    pub ram_total: u64,
    pub free: u64,
    pub total: u64,
    pub heat: u64,
    pub cpus: usize,
    metal_limit_mib: Option<u64>,
}
fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}
// nvidia-smi --format=csv,noheader,nounits can emit a decimal temperature.
// The only thermal comparisons are strict upper bounds in whole degrees.
// For nonnegative t and integral k, floor(t) < k exactly when t < k.
pub(super) fn gpu_row_v191(raw: &str) -> Option<(u64, u64, u64)> {
    let s = raw.trim();
    if s.lines().count() != 1 {
        return None;
    }
    let mut fields = s.split(',').map(str::trim);
    let free = fields.next().filter(|s| digits(s))?.parse::<u64>().ok()?;
    let total = fields.next().filter(|s| digits(s))?.parse::<u64>().ok()?;
    let temperature = fields.next()?;
    if fields.next().is_some() || free > total || total == 0 {
        return None;
    }
    let whole = match temperature.split_once('.') {
        Some((integer, fraction)) if digits(fraction) => integer,
        Some(_) => return None,
        None => temperature,
    };
    if !digits(whole) {
        return None;
    }
    Some((free, total, whole.parse().ok()?))
}
impl Candidate {
    pub(super) fn estimate_mib(&self) -> u64 {
        self.size.saturating_mul(3).div_ceil(2).saturating_add(1024)
    }
}
impl Resources {
    pub fn read(acc: &str) -> Option<Self> {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        let ram_total = sys.total_memory() >> 20;
        let ram = crate::core::hardware::available_memory_v191(&sys) >> 20;
        let cpus = std::thread::available_parallelism().ok()?.get();
        if ram == 0 || ram > ram_total {
            return None;
        }
        let (free, total, heat) = super::platform::budget(acc, ram, ram_total, cpus)?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let metal_limit_mib = if acc == "metal" {
            Some(crate::adapters::metal_limit_mib()?.min(ram_total))
        } else {
            None
        };
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let metal_limit_mib = None;
        Some(Self {
            metal_limit_mib,
            ram,
            ram_total,
            free,
            total,
            heat,
            cpus,
        })
    }
    pub fn safe(self, paused: bool) -> bool {
        let extra = if paused { 512 } else { 0 };
        self.cpus >= 2
            && self.ram <= self.ram_total
            && self.free <= self.total
            && self.heat < if paused { 78 } else { 85 }
            && self.ram >= 2048.max(self.ram_total / 10) + extra
            && self.free >= 2048.max(self.total / 10) + extra
    }
    pub fn fits(self, c: &Candidate) -> bool {
        self.fits_after(c, 0)
    }
    pub fn fits_after(self, c: &Candidate, resident_mib: u64) -> bool {
        let need = c.estimate_mib();
        // Fresh host RAM already reflects loaded lanes. Count those lanes
        // again only when comparing with the independent Metal ceiling.
        if c.accel == "metal"
            && !self
                .metal_limit_mib
                .is_some_and(|max| max.saturating_sub(resident_mib) >= need)
        {
            return false;
        }
        self.safe(false)
            && c.size > 0
            && self.free.saturating_sub(2048.max(self.total / 10)) >= need
            && self.ram.saturating_sub(2048.max(self.ram_total / 10))
                >= if matches!(c.accel.as_str(), "cpu" | "metal") {
                    need
                } else {
                    1024
                }
    }
}
pub(super) fn order(mut xs: Vec<Candidate>, primary: &str) -> Vec<Candidate> {
    xs.retain(|c| allowed(&c.id, &c.cap) && (1..=5).contains(&c.certified) && c.size > 0);
    // Keep the existing recommendation. Favour code and general coverage, then marginal capacity per MiB.
    xs.sort_by_key(|c| {
        (
            c.id != primary,
            match c.id.as_str() {
                "qwen2.5-coder:14b" => 0,
                "mistral-small:24b" => 1,
                _ => 2,
            },
            c.size / u64::from(c.certified),
            c.id.clone(),
        )
    });
    // Deduplicate only once a model has actually loaded. A skipped large
    // candidate need not eliminate a smaller signed option for that capability.
    if xs.first().map(|c| c.id.as_str()) != Some(primary) {
        xs.clear();
    }
    xs
}
// Single-model recovery is only for idle selection. A specific routed job
// must never be treated as permission to substitute a smaller model.
pub(super) fn smaller<'a>(xs: &'a [Candidate], budget: Resources) -> Vec<&'a Candidate> {
    let Some(primary) = xs.first() else {
        return vec![];
    };
    if budget.fits(primary) {
        return vec![];
    }
    let mut alternatives = xs
        .iter()
        .skip(1)
        .filter(|m| m.size < primary.size && m.accel == primary.accel && budget.fits(m))
        .collect::<Vec<_>>();
    alternatives.sort_by_key(|m| std::cmp::Reverse(m.size));
    alternatives
}
pub(super) struct Permit(Arc<AtomicUsize>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
pub(super) fn reserve(n: &Arc<AtomicUsize>, limit: u16) -> Result<Permit, String> {
    n.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
        (v < usize::from(limit)).then_some(v + 1)
    })
    .map_err(|_| "model_busy")?;
    Ok(Permit(n.clone()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nvidia_blackwell_reading() {
        assert_eq!(
            gpu_row_v191("37359, 97887, 25.70\n"),
            Some((37359, 97887, 25))
        );
        assert_eq!(gpu_row_v191("37359, 97887, 26"), Some((37359, 97887, 26)));
        for bad in [
            "0,0,20",
            "99,98,25",
            "1.5,2,20",
            "1,2.0,20",
            "1,2",
            "1,2,20,1",
            "1,2,20\n1,2,21",
        ] {
            assert!(gpu_row_v191(bad).is_none());
        }
        for bad in [
            "",
            "N/A",
            "nan",
            "inf",
            "-0.1",
            "+1",
            ".5",
            "25.",
            "25..0",
            "8e1",
            "25 C",
            "25.70x",
            "18446744073709551616",
        ] {
            assert!(gpu_row_v191(&format!("1,2,{bad}")).is_none());
        }
    }
    #[test]
    fn strict_thermal_limits() {
        for (t, running, resume) in [
            ("77.99", true, true),
            ("78.00", true, false),
            ("84.999", true, false),
            ("85", false, false),
            ("85.01", false, false),
        ] {
            let (free, total, heat) = gpu_row_v191(&format!("37359,97887,{t}")).unwrap();
            let r = Resources {
                ram: 50000,
                ram_total: 64000,
                free,
                total,
                heat,
                cpus: 4,
                metal_limit_mib: Some(12288),
            };
            assert_eq!(r.safe(false), running);
            assert_eq!(r.safe(true), resume);
        }
    }
    fn model(id: &str, t: u8) -> Candidate {
        Candidate {
            id: id.into(),
            cap: format!("Neural-Inference-{t}B"),
            certified: 3,
            size: 9000,
            accel: "cuda".into(),
        }
    }
    #[test]
    fn selection() {
        let mut xs = vec![
            model("qwen2.5:14b", 14),
            model("qwen2.5-coder:14b", 14),
            model("qwen3.6:35b-a3b", 30),
            model("mistral-small:24b", 24),
        ];
        for bad in [
            "lfm3:1.7b",
            "granite4.1:3b",
            "tinyllama",
            "qwen3-vl:30b-a3b",
        ] {
            xs.push(model(bad, 3));
        }
        assert!(order(xs.clone(), "tinyllama").is_empty());
        let chosen = order(xs, "qwen3.6:35b-a3b");
        assert_eq!(chosen.len(), 4);
        assert_eq!(chosen[1].id, "qwen2.5-coder:14b");
        assert!(!allowed("mistral-small:24b", "Neural-Inference-30B"));
    }
    #[test]
    fn headroom_and_hysteresis() {
        let mut r = Resources {
            ram: 10000,
            ram_total: 32000,
            free: 36000,
            total: 96000,
            cpus: 4,
            metal_limit_mib: Some(12288),
            heat: 60,
        };
        assert!(r.fits(&model("qwen2.5:14b", 14)));
        r.free = 9900;
        assert!(r.safe(false));
        assert!(!r.safe(true));
        assert!(!r.fits(&model("qwen2.5:14b", 14)));
        r.heat = 88;
        assert!(!r.safe(false));
    }
    #[test]
    fn smaller_only_when_required_on_unified_memory() {
        let mut r = Resources {
            ram: 12100,
            ram_total: 16384,
            free: 11076,
            total: 16384,
            cpus: 10,
            metal_limit_mib: Some(12288),
            heat: 0,
        };
        let mut xs = vec![
            model("qwen2.5:14b", 14),
            model("qwen2.5:3b", 3),
            model("qwen2.5:7b", 7),
        ];
        for x in &mut xs {
            x.accel = "metal".into();
        }
        xs[1].size = 2100;
        xs[2].size = 4300;
        assert_eq!(smaller(&xs, r)[0].id, "qwen2.5:7b");
        r.free = 7400;
        assert_eq!(smaller(&xs, r)[0].id, "qwen2.5:3b");
        r.free = 3000;
        assert!(smaller(&xs, r).is_empty());
        r.free = 11076;
        xs[0].size = 4900;
        assert!(smaller(&xs, r).is_empty());
    }
    #[test]
    fn capacity_bound_and_refill() {
        for n in 1..=5 {
            let counter = Arc::new(AtomicUsize::new(0));
            let mut held = (0..n)
                .map(|_| reserve(&counter, n).unwrap())
                .collect::<Vec<_>>();
            assert!(reserve(&counter, n).is_err());
            held.pop();
            let p = reserve(&counter, n).unwrap();
            drop((held, p));
            assert_eq!(counter.load(Ordering::Acquire), 0);
        }
    }
}

#[cfg(test)]
mod desktop {
    use super::*;
    #[test]
    fn metal_working_set_is_a_ceiling_and_never_extra_ram() {
        let mut r = Resources {
            ram: 10000,
            ram_total: 16384,
            free: 8976,
            total: 16384,
            cpus: 10,
            heat: 0,
            metal_limit_mib: Some(8192),
        };
        let model = Candidate {
            id: "qwen2.5:3b".into(),
            cap: "Neural-Inference-3B".into(),
            certified: 2,
            size: 2048,
            accel: "metal".into(),
        };
        assert!(r.fits_after(&model, 4096));
        assert!(!r.fits_after(&model, 4097));
        assert!(!r.fits_after(&model, u64::MAX));
        r.metal_limit_mib = None;
        assert!(!r.fits(&model));
        r.metal_limit_mib = Some(16384);
        r.ram = 7167;
        r.free = r.ram - 1024;
        assert!(!r.fits(&model));
        r.ram += 1;
        r.free += 1;
        assert!(r.fits(&model));
    }
    #[test]
    fn unified_memory_is_one_budget() {
        let mut r = Resources {
            ram: 7000,
            ram_total: 16384,
            free: 7000,
            total: 16384,
            heat: 0,
            cpus: 10,
            metal_limit_mib: Some(12288),
        };
        let m = Candidate {
            id: "qwen2.5:7b".into(),
            cap: "Neural-Inference-7B".into(),
            certified: 2,
            size: 4096,
            accel: "metal".into(),
        };
        assert!(!r.fits(&m));
        r.free = 13000;
        assert!(!r.fits(&m));
        r.ram = 13000;
        assert!(r.fits(&m));
    }
    #[test]
    fn windows_dedicated_memory_cannot_borrow_host_ram() {
        let mut r = Resources {
            ram: 50000,
            ram_total: 64000,
            free: 6100,
            total: 8192,
            heat: 55,
            cpus: 12,
            metal_limit_mib: Some(12288),
        };
        let m = Candidate {
            id: "qwen2.5:7b".into(),
            cap: "Neural-Inference-7B".into(),
            certified: 2,
            size: 4096,
            accel: "cuda".into(),
        };
        assert!(!r.fits(&m));
        r.total = 24576;
        r.free = 18000;
        assert!(r.fits(&m));
        r.ram = 6000;
        assert!(!r.fits(&m));
    }
}
