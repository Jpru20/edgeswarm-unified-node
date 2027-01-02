//! Apple Silicon admission controller. Sample locally at the point of admission.
//! The application retains the certified limit, model and context at all times.
use super::hardware::{apple_hold, available_memory_v191};
use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState as Thermal};
use std::collections::VecDeque;
use std::time::Instant;

const MIB: u64 = 1 << 20;
const GRACE_MS: u64 = 5_000;
const RECOVERY_MS: u64 = 3_000;
const SWAP_WINDOW_MS: u64 = 10_000;
const SWAP_GROWTH: u64 = 64 * MIB;

pub fn reserve(total: u64) -> u64 {
    (total / 8).max(2048 * MIB)
}

// From Darwin's sys/sysctl.h. The kernel writes the entire xsw_usage record.
#[derive(Default)]
#[repr(C)]
struct SwapUsage {
    total: u64,
    avail: u64,
    used: u64,
    page_size: u32,
    encrypted: i32,
}
fn native_pressure() -> Option<i32> {
    let mut value = 0i32;
    let mut len = std::mem::size_of_val(&value);
    // SAFETY: NUL-terminated constant, exactly sized writable i32, no writes to the kernel.
    let rc = unsafe {
        libc::sysctlbyname(
            b"kern.memorystatus_vm_pressure_level\0".as_ptr().cast(),
            std::ptr::addr_of_mut!(value).cast(), &mut len, std::ptr::null_mut(), 0,
        )
    };
    (rc == 0 && len == std::mem::size_of_val(&value) && matches!(value, 1 | 2 | 4))
        .then_some(value)
}
fn swap_used() -> Option<u64> {
    let mut value = SwapUsage::default();
    let mut len = std::mem::size_of_val(&value);
    // SAFETY: xsw_usage consists only of C integer fields. No kernel changes.
    let rc = unsafe {
        libc::sysctlbyname(
            b"vm.swapusage\0".as_ptr().cast(),
            std::ptr::addr_of_mut!(value).cast(), &mut len, std::ptr::null_mut(), 0,
        )
    };
    (rc == 0 && len == std::mem::size_of_val(&value) && value.used <= value.total)
        .then_some(value.used)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode { Normal, Caution, Hold }
#[derive(Clone, Copy, Debug)]
pub struct Decision {
    pub mode: Mode,
    pub reason: &'static str,
    pub pressure: Option<i32>,
    pub swap_growth: u64,
}
impl Decision {
    pub fn held(self) -> bool { self.mode == Mode::Hold }
    pub fn slots(self, certified: u16) -> u16 {
        match self.mode {
            Mode::Hold => 0,
            Mode::Caution => certified.div_ceil(2),
            Mode::Normal => certified,
        }
    }
    pub fn spare(self, certified: u16, busy: usize) -> usize {
        usize::from(self.slots(certified)).saturating_sub(busy)
    }
}
#[derive(Default)]
struct State {
    low_since: Option<u64>,
    recovering: Option<u64>,
    held: bool,
    saw_pressure: bool,
    saw_swap: bool,
    swap: VecDeque<(u64, u64)>,
}
impl State {
    fn observe(&mut self, now: u64, total: u64, free: u64, hot: bool,
               pressure: Option<i32>, used: Option<u64>) -> Decision {
        // Never charge previously allocated swap to a new workload.
        while self.swap.front().is_some_and(|(t, _)| now.saturating_sub(*t) > SWAP_WINDOW_MS) {
            self.swap.pop_front();
        }
        let growth = if let Some(bytes) = used {
            let low = self.swap.iter().map(|(_, b)| *b).min().unwrap_or(bytes);
            // Bound the sample count even if polling much faster than the smoke test.
            if self.swap.back().is_some_and(|(t, _)| now.saturating_sub(*t) < 100) {
                if let Some((_, b)) = self.swap.back_mut() { *b = (*b).min(bytes); }
            } else {
                self.swap.push_back((now, bytes));
            }
            bytes.saturating_sub(low)
        } else { 0 };
        self.saw_pressure |= pressure.is_some();
        self.saw_swap |= used.is_some();
        let goal = reserve(total);
        let low_ms = if free < goal {
            now.saturating_sub(*self.low_since.get_or_insert(now))
        } else {
            self.low_since = None;
            0
        };
        let blocked = if total == 0 || free == 0 || free > total {
            Some("invalid_memory")
        } else if hot {
            Some("thermal")
        } else if pressure == Some(4) {
            Some("critical")
        } else if pressure == Some(2) {
            Some("warning")
        } else if free < goal - goal / 4 {
            Some("hard_floor")
        } else if growth >= SWAP_GROWTH {
            Some("swap_growth")
        } else if (pressure != Some(1) || used.is_none()) && apple_hold(total, free, false, false) {
            // Missing native data never grants a grace period.
            Some("strict_fallback")
        } else if low_ms >= GRACE_MS {
            Some("sustained_low")
        } else { None };
        let result = |mode: Mode, reason: &'static str| Decision { mode, reason, pressure, swap_growth: growth };
        if let Some(reason) = blocked {
            self.held = true;
            self.recovering = None;
            return result(Mode::Hold, reason);
        }
        if self.held {
            if (self.saw_pressure && pressure != Some(1)) || (self.saw_swap && used.is_none())
                || apple_hold(total, free, hot, true) {
                self.recovering = None;
            } else if now.saturating_sub(*self.recovering.get_or_insert(now)) >= RECOVERY_MS {
                self.held = false;
                self.recovering = None;
            }
            if self.held { return result(Mode::Hold, "recovery"); }
        }
        if free < goal {
            result(Mode::Caution, "brief_low")
        } else {
            result(Mode::Normal, if pressure == Some(1) && used.is_some() { "normal" } else { "strict" })
        }
    }
}

pub struct Monitor {
    start: Instant,
    state: State,
    last: Option<(Mode, &'static str)>,
}
impl Monitor {
    pub fn new() -> Self {
        Self { start: Instant::now(), state: State::default(), last: None }
    }
    pub fn poll(&mut self) -> Decision {
        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        self.sample(&sys)
    }
    pub fn sample(&mut self, sys: &sysinfo::System) -> Decision {
        let heat = NSProcessInfo::processInfo().thermalState();
        let hot = heat != Thermal::Nominal && heat != Thermal::Fair;
        let free = available_memory_v191(sys);
        let d = self.state.observe(self.start.elapsed().as_millis() as u64,
            sys.total_memory(), free, hot, native_pressure(), swap_used());
        if self.last != Some((d.mode, d.reason)) {
            println!("MAC_MEMORY_MODE={:?} REASON={} AVAILABLE_MIB={} PRESSURE={:?} SWAP_GROWTH_MIB={}",
                d.mode, d.reason, free / MIB, d.pressure, d.swap_growth / MIB);
            self.last = Some((d.mode, d.reason));
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RAM: u64 = 16384 * MIB;
    fn read(s: &mut State, ms: u64, free: u64) -> Decision {
        s.observe(ms, RAM, free * MIB, false, Some(1), Some(0))
    }
    #[test]
    fn short_dips_do_not_cancel_a_healthy_workload() {
        let mut s = State::default();
        for (now, m) in [(0, 2043), (110, 2040), (600, 2033), (4999, 2047)] {
            let d = read(&mut s, now, m);
            assert_eq!(d.mode, Mode::Caution);
            assert_eq!(d.slots(1), 1);
            assert_eq!(d.slots(4), 2);
            assert_eq!(d.spare(4, 3), 0);
        }
        assert_eq!(read(&mut s, 5000, 2048).slots(4), 4);
        assert!(!read(&mut s, 5500, 2040).held());
    }
    #[test]
    fn continuous_low_holds_until_stable_above_release_threshold() {
        let mut s = State::default();
        read(&mut s, 0, 2033);
        assert_eq!(read(&mut s, 5000, 2040).reason, "sustained_low");
        assert!(read(&mut s, 5400, 2559).held());
        assert!(read(&mut s, 5500, 2560).held());
        assert!(read(&mut s, 8499, 2650).held());
        assert!(read(&mut s, 8500, 2280).held());
        assert!(read(&mut s, 8800, 2600).held());
        assert_eq!(read(&mut s, 11800, 2560).mode, Mode::Normal);
    }
    #[test]
    fn no_grace_with_missing_telemetry() {
        for (pressure, swap) in [(None, Some(0)), (Some(1), None)] {
            let mut s = State::default();
            assert!(s.observe(0, RAM, 2047*MIB, false, pressure, swap).held());
        }
        let mut s = State::default();
        s.observe(0, RAM, RAM/2, false, Some(2), Some(0));
        s.observe(1000, RAM, RAM/2, false, Some(1), Some(0));
        assert!(s.observe(6000, RAM, RAM/2, false, None, Some(0)).held());
    }
    #[test]
    fn emergencies_pause_immediately_even_on_large_hosts() {
        for (t, free, hot, level) in [(0, 0, false, 1), (RAM, RAM+1, false, 1),
              (RAM, 0, false, 1), (RAM, 1536*MIB-1, false, 1), (RAM*4, 6100*MIB, false, 1),
              (RAM, RAM/2, true, 1), (RAM, RAM/2, false, 2), (RAM, RAM/2, false, 4)] {
            let mut s = State::default();
            assert_eq!(s.observe(0,t,free,hot,Some(level),Some(0)).slots(4), 0);
        }
    }
    #[test]
    fn pressure_is_relative_to_host_size_and_cannot_raise_a_certificate() {
        for t in [8, 16, 32, 64, 96] {
            let total = t * 1024 * MIB;
            let goal = (t * 128).max(2048) * MIB;
            assert_eq!(reserve(total), goal);
            let mut s = State::default();
            for n in 0..=8 {
                assert_eq!(s.observe(0,total,goal,false,Some(1),Some(0)).slots(n), n);
                assert!(s.observe(1,total,goal-1,false,Some(1),Some(0)).slots(n) <= n);
            }
        }
    }
    #[test]
    fn swap_growth_not_existing_allocation() {
        let mut s = State::default();
        for (now, mb, expected) in [(0,2048,false),(4000,2048,false),(4600,2111,false),(8000,2112,true)] {
            assert_eq!(s.observe(now, RAM, RAM/2, false, Some(1), Some(mb*MIB)).held(), expected);
        }
        let mut stale = State::default();
        read(&mut stale, 0, 5000);
        assert!(!stale.observe(10001, RAM, RAM/2, false, Some(1), Some(1024*MIB)).held());
    }
    #[test]
    fn native_signal_report() {
        let p = native_pressure();
        let s = swap_used();
        println!("MAC_MEMORY_NATIVE={p:?} SWAP_READ={}", s.is_some());
        // A missing probe is safe only under strict admission.
        if p.is_none() || s.is_none() {
            assert!(State::default().observe(0, RAM, 2047*MIB, false, p, s).held());
        }
    }
}
