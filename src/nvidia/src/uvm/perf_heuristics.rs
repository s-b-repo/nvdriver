//! UVM Thrashing Detection (`uvm_perf_thrashing.c`) & Tree Prefetch (`uvm_perf_prefetch.c`).
//!
//! Matches stock `580.178.04` unified-memory performance heuristics:
//! - Detects rapid CPU<->GPU or GPU<->GPU page ping-pong within `lapse_ns` and escalates
//!   to `MapRemote` / `Pin` / `Throttle` to prevent livelock under oversubscription.
//! - Computes density-based prefetch expansion (`>= 51%` resident sub-region threshold)
//!   across 64 KiB pages within a 2 MiB VA block.

/// Thrashing mitigation decision (`uvm_perf_thrashing_hint_type_t`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThrashingAction {
    None,
    Pin,
    Throttle,
    MapRemote,
}

/// Per-page thrashing detector matching `uvm_perf_thrashing.c` defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThrashingDetector {
    pub lapse_ns: u64,
    pub threshold: u16,
    pub pin_threshold: u16,
    pub last_timestamp_ns: u64,
    pub last_processor: u8,
    pub count: u16,
}

impl Default for ThrashingDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl ThrashingDetector {
    pub const fn new() -> Self {
        Self {
            lapse_ns: 500_000, // 500 us stock default
            threshold: 3,
            pin_threshold: 10,
            last_timestamp_ns: 0,
            last_processor: u8::MAX,
            count: 0,
        }
    }

    /// Records a fault/migration from `processor` at `now_ns` and returns the mitigation action.
    pub fn record_fault(
        &mut self,
        processor: u8,
        now_ns: u64,
        remote_map_supported: bool,
    ) -> ThrashingAction {
        if self.last_processor != u8::MAX {
            if let Some(elapsed_ns) = now_ns.checked_sub(self.last_timestamp_ns) {
                if self.last_processor != processor && elapsed_ns <= self.lapse_ns {
                    self.count = self.count.saturating_add(1);
                } else if elapsed_ns > self.lapse_ns {
                    self.count = 0;
                }
            }
        }
        // Never rewind the high-water timestamp on out-of-order SMP fault delivery.
        if self.last_processor == u8::MAX || now_ns >= self.last_timestamp_ns {
            self.last_timestamp_ns = now_ns;
            self.last_processor = processor;
        }

        if self.count >= self.pin_threshold {
            if remote_map_supported {
                ThrashingAction::MapRemote
            } else {
                ThrashingAction::Pin
            }
        } else if self.count >= self.threshold {
            ThrashingAction::Throttle
        } else {
            ThrashingAction::None
        }
    }
}

/// Computes `uvm_perf_prefetch.c` tree-based prefetch range over a 32-page (2 MiB / 64 KiB)
/// resident bitmap using the stock `51%` (`> 50%`) density threshold.
///
/// Given `resident_mask` (bit `i` = 1 if 64 KiB page `i` is already resident on target GPU)
/// and `fault_page` (`0..32`), returns the widest power-of-two aligned `[start_page, end_page)`
/// containing `fault_page` whose density exceeds the stock 51% threshold (`uvm_perf_prefetch.c:118`).
pub fn compute_prefetch_region(resident_mask: u32, fault_page: u8) -> (u8, u8) {
    let page = fault_page.min(31);
    let mask_with_fault = resident_mask | (1u32 << page);
    let mut best = (page, page + 1);

    let mut width = 2u8;
    while width <= 32 {
        let start = page & !(width - 1);
        let region_mask: u32 = if width == 32 {
            u32::MAX
        } else {
            ((1u32 << width) - 1) << start
        };
        let pop = (mask_with_fault & region_mask).count_ones();
        // Stock uvm_perf_prefetch.c:118: counter * 100 > subregion_pages * g_uvm_perf_prefetch_threshold (51).
        if pop * 100 > (width as u32) * 51 {
            best = (start, start + width);
        }
        width = width.saturating_mul(2);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thrashing_detector_escalates_and_prefetch_expands_above_51_pct() {
        let mut det = ThrashingDetector::new();
        assert_eq!(det.record_fault(0, 1000, true), ThrashingAction::None);
        assert_eq!(det.record_fault(1, 2000, true), ThrashingAction::None);
        assert_eq!(det.record_fault(0, 3000, true), ThrashingAction::None);
        assert_eq!(det.record_fault(1, 4000, true), ThrashingAction::Throttle);

        for i in 0..8u64 {
            let proc_id = (i % 2) as u8;
            crate::discard::status(det.record_fault(proc_id, 5000 + i * 1000, true));
        }
        assert_eq!(
            det.record_fault(1, 20_000, true),
            ThrashingAction::MapRemote
        );

        // 3 of 4 pages resident in [0..4) -> 75% > 51% -> prefetch [0..4)
        let (s, e) = compute_prefetch_region(0b0000_1101, 1);
        assert_eq!((s, e), (0, 4));
        // Only 1 of 4 pages resident -> stay at single page [1..2)
        let (s2, e2) = compute_prefetch_region(0, 1);
        assert_eq!((s2, e2), (1, 2));
    }

    #[test]
    fn thrashing_detector_ignores_out_of_order_timestamps_without_rewinding() {
        let mut det = ThrashingDetector::new();
        assert_eq!(det.record_fault(0, 10_000, false), ThrashingAction::None);
        assert_eq!(det.record_fault(1, 20_000, false), ThrashingAction::None);
        assert_eq!(det.count, 1);
        // Stale SMP delivery with older timestamp must not count as thrashing or rewind last_timestamp_ns.
        assert_eq!(det.record_fault(0, 5_000, false), ThrashingAction::None);
        assert_eq!(det.count, 1);
        assert_eq!(det.last_timestamp_ns, 20_000);
        assert_eq!(det.last_processor, 1);
        // Fault beyond lapse_ns from 20_000 resets count.
        assert_eq!(
            det.record_fault(0, 20_000 + det.lapse_ns + 1, false),
            ThrashingAction::None
        );
        assert_eq!(det.count, 0);
    }
}
