//! Pure `#![no_std]` allocation lifecycle & budget registry for RMAPI OS memory
//! records (`struct nv_rs_rmapi_alloc` in `kernel-open/nvidia/rmapi_node.c`).
//!
//! Replaces C's manual `struct list_head`, hand-rolled `users` refcount, `freed`
//! tombstone, and page-budget globals so `LIST_POISON` double-unlink bugs (#118,
//! #126) and refcount underflows/overflows are impossible by construction.

/// One tracked OS memory allocation record owned by the registry until its
/// reference count reaches zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocRecord {
    pub token: u64,
    pub ptr: usize,
    pub count: u64,
    pub users: u32,
    pub user_pinned: bool,
    pub freed: bool,
}

/// Result of releasing the RM-object hold on a token (`free_pages` / `unlock_user_pages`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleaseResult {
    /// Opaque C `struct nv_rs_rmapi_alloc *` pointer (0 if token was unknown or already freed).
    pub ptr: usize,
    /// `true` iff `users` reached 0 and the caller must destroy & free `ptr`.
    pub destroy: bool,
}

/// Slice-backed allocation lifecycle & budget state machine.
///
/// Storage is owned by the caller (e.g. a growable `KernelVec<Option<AllocRecord>>`
/// in kernel mode or a fixed array in host unit tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllocLedger {
    next_token: u64,
    total_pages: u64,
    user_pinned_pages: u64,
}

impl AllocLedger {
    pub const fn new() -> Self {
        Self {
            next_token: 0,
            total_pages: 0,
            user_pinned_pages: 0,
        }
    }

    #[inline]
    pub const fn total_pages(&self) -> u64 {
        self.total_pages
    }

    #[inline]
    pub const fn user_pinned_pages(&self) -> u64 {
        self.user_pinned_pages
    }

    /// Checks whether a new allocation of `count` pages fits within the combined
    /// ceiling (`total_max`) and, for driver-allocated pages, the driver RAM budget
    /// (`mem_max`), accounting for pages retained in the sysmem page pool (`pool_pages`).
    pub const fn can_admit(
        &self,
        count: u64,
        user_pinned: bool,
        pool_pages: u64,
        total_max: u64,
        mem_max: u64,
    ) -> bool {
        if count == 0 || count > total_max {
            return false;
        }
        if user_pinned {
            self.total_pages.saturating_add(pool_pages) <= total_max - count
        } else {
            let driver_pages = self.total_pages.saturating_sub(self.user_pinned_pages);
            if count > mem_max.saturating_sub(driver_pages) {
                return false;
            }
            let effective_pool = if pool_pages > count {
                pool_pages
            } else {
                count
            };
            self.total_pages.saturating_add(effective_pool) <= total_max
        }
    }

    /// Inserts a newly allocated record into the first free slot in `slots`.
    /// Returns `None` if `slots` has no free slot (caller should grow storage and retry)
    /// or `ptr == 0` or `count == 0`.
    pub fn insert(
        &mut self,
        slots: &mut [Option<AllocRecord>],
        ptr: usize,
        count: u64,
        user_pinned: bool,
    ) -> Option<u64> {
        if ptr == 0 || count == 0 {
            return None;
        }
        let free_idx = slots.iter().position(|s| s.is_none())?;
        // Advance next_token past 0 and past any still-live token in case of u64 wrap.
        let mut token = self.next_token;
        let mut unique = false;
        for _ in 0..=slots.len() {
            token = token.wrapping_add(1);
            if token == 0 {
                token = 1;
            }
            if !slots.iter().flatten().any(|r| r.token == token) {
                unique = true;
                break;
            }
        }
        if !unique {
            return None;
        }
        self.next_token = token;
        slots[free_idx] = Some(AllocRecord {
            token,
            ptr,
            count,
            users: 1,
            user_pinned,
            freed: false,
        });
        self.total_pages = self.total_pages.saturating_add(count);
        if user_pinned {
            self.user_pinned_pages = self.user_pinned_pages.saturating_add(count);
        }
        Some(token)
    }

    /// Looks up a live (`!freed`) allocation by `token`, returning its C pointer.
    pub fn find_live(&self, slots: &[Option<AllocRecord>], token: u64) -> usize {
        if token == 0 {
            return 0;
        }
        for rec in slots.iter().flatten() {
            if !rec.freed && rec.token == token {
                return rec.ptr;
            }
        }
        0
    }

    /// Retains a file-context reference on a live (`!freed`) allocation by `token`.
    /// Returns its C pointer on success, or `0` if absent, freed, or refcount saturated.
    pub fn retain_live(&self, slots: &mut [Option<AllocRecord>], token: u64) -> usize {
        if token == 0 {
            return 0;
        }
        for rec in slots.iter_mut().flatten() {
            if !rec.freed && rec.token == token {
                let Some(next) = rec.users.checked_add(1) else {
                    return 0;
                };
                rec.users = next;
                return rec.ptr;
            }
        }
        0
    }

    /// Retains a use of the allocation whose C pointer is `ptr`, freed by its RM object or not, for a range of user
    /// memory pinned (class 0x71) through a user mapping of it: the pinned record keeps the allocation, and with it
    /// the pages' cache attribute and their place outside the page pool, until the record is destroyed
    /// ([`AllocLedger::put_ptr`]). The caller knows the record exists because the user mapping holds its file, whose
    /// mapping context holds a use. `false` if no record has `ptr` or its count is saturated.
    pub fn retain_ptr(&self, slots: &mut [Option<AllocRecord>], ptr: usize) -> bool {
        if ptr == 0 {
            return false;
        }
        for rec in slots.iter_mut().flatten() {
            if rec.ptr == ptr {
                let Some(next) = rec.users.checked_add(1) else {
                    return false;
                };
                rec.users = next;
                return true;
            }
        }
        false
    }

    /// Marks the live allocation named by `token` as `freed` and drops the RM-object
    /// reference. A second call for the same `token` is a safe no-op (`ptr = 0, destroy = false`).
    pub fn mark_freed_and_put(
        &mut self,
        slots: &mut [Option<AllocRecord>],
        token: u64,
    ) -> ReleaseResult {
        if token == 0 {
            return ReleaseResult {
                ptr: 0,
                destroy: false,
            };
        }
        for slot in slots.iter_mut() {
            let Some(rec) = slot else {
                continue;
            };
            if rec.freed || rec.token != token {
                continue;
            }
            rec.freed = true;
            let ptr = rec.ptr;
            if rec.users <= 1 {
                let count = rec.count;
                let user_pinned = rec.user_pinned;
                *slot = None;
                self.account_remove(count, user_pinned);
                return ReleaseResult { ptr, destroy: true };
            }
            rec.users -= 1;
            return ReleaseResult {
                ptr,
                destroy: false,
            };
        }
        ReleaseResult {
            ptr: 0,
            destroy: false,
        }
    }

    /// Drops one file-context reference for `ptr`. Returns `true` iff `users` reached 0
    /// and the caller must destroy `ptr`.
    pub fn put_ptr(&mut self, slots: &mut [Option<AllocRecord>], ptr: usize) -> bool {
        if ptr == 0 {
            return false;
        }
        for slot in slots.iter_mut() {
            let Some(rec) = slot else {
                continue;
            };
            if rec.ptr != ptr {
                continue;
            }
            if rec.users <= 1 {
                let count = rec.count;
                let user_pinned = rec.user_pinned;
                *slot = None;
                self.account_remove(count, user_pinned);
                return true;
            }
            rec.users -= 1;
            return false;
        }
        false
    }

    /// Drains one remaining record (for module exit cleanup), returning its C pointer.
    pub fn pop_any(&mut self, slots: &mut [Option<AllocRecord>]) -> usize {
        for slot in slots.iter_mut() {
            if let Some(rec) = slot.take() {
                self.account_remove(rec.count, rec.user_pinned);
                return rec.ptr;
            }
        }
        0
    }

    #[inline]
    fn account_remove(&mut self, count: u64, user_pinned: bool) {
        self.total_pages = self.total_pages.saturating_sub(count);
        if user_pinned {
            self.user_pinned_pages = self.user_pinned_pages.saturating_sub(count);
        }
    }
}

/// One per-GPU DMA mapping record attached to an `AllocRecord` (replaces C's
/// `struct list_head dma_maps` / `struct list_head link` in `rmapi_node.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaMapRecord {
    pub alloc_ptr: usize,
    pub gpu_id: u32,
    pub dev_ptr: usize,
    pub dm_ptr: usize,
}

/// Pure slice-backed DMA-map registry keyed by `(alloc_ptr, gpu_id, dev_ptr)`.
pub struct DmaMapLedger;

impl DmaMapLedger {
    pub fn find(
        slots: &[Option<DmaMapRecord>],
        alloc_ptr: usize,
        gpu_id: u32,
        dev_ptr: usize,
    ) -> usize {
        if alloc_ptr == 0 || dev_ptr == 0 {
            return 0;
        }
        for rec in slots.iter().flatten() {
            if rec.alloc_ptr == alloc_ptr && rec.gpu_id == gpu_id && rec.dev_ptr == dev_ptr {
                return rec.dm_ptr;
            }
        }
        0
    }

    pub fn insert(
        slots: &mut [Option<DmaMapRecord>],
        alloc_ptr: usize,
        gpu_id: u32,
        dev_ptr: usize,
        dm_ptr: usize,
    ) -> bool {
        if alloc_ptr == 0 || dev_ptr == 0 || dm_ptr == 0 {
            return false;
        }
        if Self::find(slots, alloc_ptr, gpu_id, dev_ptr) != 0 {
            return false;
        }
        let Some(slot) = slots.iter_mut().find(|s| s.is_none()) else {
            return false;
        };
        *slot = Some(DmaMapRecord {
            alloc_ptr,
            gpu_id,
            dev_ptr,
            dm_ptr,
        });
        true
    }

    pub fn pop_for_alloc(slots: &mut [Option<DmaMapRecord>], alloc_ptr: usize) -> usize {
        if alloc_ptr == 0 {
            return 0;
        }
        for slot in slots.iter_mut() {
            if slot.is_some_and(|r| r.alloc_ptr == alloc_ptr) {
                return slot.take().map_or(0, |r| r.dm_ptr);
            }
        }
        0
    }

    pub fn pop_for_dev(slots: &mut [Option<DmaMapRecord>], dev_ptr: usize) -> usize {
        if dev_ptr == 0 {
            return 0;
        }
        for slot in slots.iter_mut() {
            if slot.is_some_and(|r| r.dev_ptr == dev_ptr) {
                return slot.take().map_or(0, |r| r.dm_ptr);
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_double_free_and_file_ref_retention() {
        let mut ledger = AllocLedger::new();
        let mut slots = [None; 8];

        // 1. Insert user-pinned allocation (class 0x71): token=1, users=1.
        assert!(ledger.can_admit(16, true, 0, 100, 50));
        let tok = ledger.insert(&mut slots, 0x1000, 16, true).unwrap();
        assert_eq!(tok, 1);
        assert_eq!(ledger.total_pages(), 16);
        assert_eq!(ledger.user_pinned_pages(), 16);
        assert_eq!(ledger.find_live(&slots, tok), 0x1000);

        // 2. File context retains a second reference (users=2).
        assert_eq!(ledger.retain_live(&mut slots, tok), 0x1000);

        // 3. RM object frees the token: hidden from find_live, NOT destroyed yet (users=1).
        assert_eq!(
            ledger.mark_freed_and_put(&mut slots, tok),
            ReleaseResult {
                ptr: 0x1000,
                destroy: false
            }
        );
        assert_eq!(ledger.find_live(&slots, tok), 0);
        assert_eq!(ledger.retain_live(&mut slots, tok), 0);
        assert_eq!(ledger.total_pages(), 16);

        // 4. Double free of same token is a safe no-op (never double-unlinks / LIST_POISON).
        assert_eq!(
            ledger.mark_freed_and_put(&mut slots, tok),
            ReleaseResult {
                ptr: 0,
                destroy: false
            }
        );

        // 5. File context closes: users hits 0 -> destroy=true, accounting returns to 0.
        assert!(ledger.put_ptr(&mut slots, 0x1000));
        assert!(!ledger.put_ptr(&mut slots, 0x1000)); // second put_ptr is a safe no-op
        assert_eq!(ledger.total_pages(), 0);
        assert_eq!(ledger.user_pinned_pages(), 0);
    }

    /// CodeRabbit on #388: a range pinned (class 0x71) through a user mapping of an allocation holds a use of it, so
    /// releasing the allocation's RM object and then its mapping file does not destroy it (restore write-back, pool or
    /// free its pages) while the pinned record still maps and pins them. It goes when the pinned record does.
    #[test]
    fn pinned_record_keeps_the_allocation_it_was_pinned_through() {
        let mut ledger = AllocLedger::new();
        let mut slots = [None; 4];
        let (source, pinned) = (0x1000, 0x2000);

        // class 0x3e allocation (RM object), mapped through a file context
        let source_token = ledger.insert(&mut slots, source, 16, false).unwrap();
        assert_eq!(ledger.retain_live(&mut slots, source_token), source);
        // class 0x71 record pinned through that mapping: it holds the allocation
        let pinned_token = ledger.insert(&mut slots, pinned, 16, true).unwrap();
        assert!(ledger.retain_ptr(&mut slots, source));

        // RM object freed, then the mapping's file released: the allocation stays
        assert!(!ledger.mark_freed_and_put(&mut slots, source_token).destroy);
        assert!(!ledger.put_ptr(&mut slots, source));
        assert_eq!(ledger.total_pages(), 32);
        assert_eq!(ledger.find_live(&slots, source_token), 0);

        // the pinned record goes (unpin first), then it drops its use: the allocation is destroyed now
        let released = ledger.mark_freed_and_put(&mut slots, pinned_token);
        assert_eq!(
            released,
            ReleaseResult {
                ptr: pinned,
                destroy: true
            }
        );
        assert!(ledger.put_ptr(&mut slots, source));
        assert_eq!(ledger.total_pages(), 0);
        assert_eq!(ledger.user_pinned_pages(), 0);
    }

    #[test]
    fn retain_ptr_needs_a_record_and_a_free_count() {
        let mut ledger = AllocLedger::new();
        let mut slots = [None; 2];
        assert!(!ledger.retain_ptr(&mut slots, 0));
        assert!(!ledger.retain_ptr(&mut slots, 0x1000));
        ledger.insert(&mut slots, 0x1000, 1, false).unwrap();
        if let Some(rec) = slots.iter_mut().flatten().next() {
            rec.users = u32::MAX;
        }
        assert!(!ledger.retain_ptr(&mut slots, 0x1000));
        assert_eq!(
            slots.iter().flatten().next().map(|rec| rec.users),
            Some(u32::MAX)
        );
    }

    #[test]
    fn budget_and_drain_enforce_limits() {
        let mut ledger = AllocLedger::new();
        let mut slots = [None; 4];

        // Driver allocation respects both mem_max and total_max.
        assert!(ledger.can_admit(40, false, 10, 100, 50));
        assert!(!ledger.can_admit(51, false, 0, 100, 50));
        let t1 = ledger.insert(&mut slots, 0x2000, 40, false).unwrap();
        assert_eq!(ledger.total_pages(), 40);
        assert_eq!(ledger.user_pinned_pages(), 0);

        // User-pinned allocation bypasses mem_max (50) while staying under total_max (100).
        assert!(ledger.can_admit(55, true, 5, 100, 50));
        assert!(!ledger.can_admit(56, true, 5, 100, 50));
        let t2 = ledger.insert(&mut slots, 0x3000, 55, true).unwrap();
        assert_ne!(t1, t2);
        assert_eq!(ledger.total_pages(), 95);
        assert_eq!(ledger.user_pinned_pages(), 55);

        // Module-exit drain pops every remaining record cleanly.
        assert_eq!(ledger.pop_any(&mut slots), 0x2000);
        assert_eq!(ledger.pop_any(&mut slots), 0x3000);
        assert_eq!(ledger.pop_any(&mut slots), 0);
        assert_eq!(ledger.total_pages(), 0);
        assert_eq!(ledger.user_pinned_pages(), 0);
    }

    #[test]
    fn dma_map_ledger_tracks_per_alloc_and_hot_unplug_dev_teardown() {
        let mut slots = [None; 8];
        assert!(DmaMapLedger::insert(&mut slots, 0x1000, 1, 0xd1, 0xa1));
        assert!(DmaMapLedger::insert(&mut slots, 0x1000, 2, 0xd2, 0xa2));
        assert!(DmaMapLedger::insert(&mut slots, 0x2000, 1, 0xd1, 0xb1));
        assert_eq!(DmaMapLedger::find(&slots, 0x1000, 1, 0xd1), 0xa1);
        assert_eq!(DmaMapLedger::find(&slots, 0x1000, 2, 0xd2), 0xa2);

        // Hot-unplug of device 0xd1 drains both allocations' maps for 0xd1 without touching 0xd2.
        assert_eq!(DmaMapLedger::pop_for_dev(&mut slots, 0xd1), 0xa1);
        assert_eq!(DmaMapLedger::pop_for_dev(&mut slots, 0xd1), 0xb1);
        assert_eq!(DmaMapLedger::pop_for_dev(&mut slots, 0xd1), 0);
        assert_eq!(DmaMapLedger::find(&slots, 0x1000, 1, 0xd1), 0);
        assert_eq!(DmaMapLedger::find(&slots, 0x1000, 2, 0xd2), 0xa2);

        // Allocation destroy drains remaining map for 0x1000 (0xd2).
        assert_eq!(DmaMapLedger::pop_for_alloc(&mut slots, 0x1000), 0xa2);
        assert_eq!(DmaMapLedger::pop_for_alloc(&mut slots, 0x1000), 0);
    }

    #[test]
    fn file_mapping_ledger_enforces_one_shot_publish_and_clean_release() {
        let mut slots = [None; 4];
        assert!(FileMappingLedger::insert_alloc(&mut slots, 0x10, 0xaa00, 3, 1, 0).is_ok());
        // Second publish on same file owner is rejected as already-in-use (Err(true)).
        assert_eq!(
            FileMappingLedger::insert_io(&mut slots, 0x10, 0xf000, 0x1000, 3, 2),
            Err(true)
        );
        let rec = FileMappingLedger::get(&slots, 0x10).unwrap();
        assert!(!rec.is_io);
        assert_eq!(rec.alloc_ptr, 0xaa00);
        assert_eq!(rec.page_index, 3);

        // IO mapping on a different file owner succeeds.
        assert!(FileMappingLedger::insert_io(&mut slots, 0x20, 0xe000_0000, 0x2000, 2, 6).is_ok());
        let io = FileMappingLedger::get(&slots, 0x20).unwrap();
        assert!(io.is_io);
        assert_eq!(io.io_phys, 0xe000_0000);
        assert_eq!(io.io_bytes, 0x2000);

        // Remove returns the record once and clears the slot.
        assert_eq!(FileMappingLedger::remove(&mut slots, 0x10), Some(rec));
        assert_eq!(FileMappingLedger::remove(&mut slots, 0x10), None);
        assert_eq!(FileMappingLedger::get(&slots, 0x10), None);
    }

    #[test]
    fn gpu_slot_ledger_tracks_generation_hot_unplug_bar_bounds_and_numa() {
        let mut ledger = GpuSlotLedger::new();
        let gen0 = ledger
            .activate(
                0,
                0x0000_b300,
                0xc000_0000,
                0x100_0000,
                0x20_0000_0000,
                0x4_0000_0000,
            )
            .unwrap();
        assert!(ledger.is_live_gen(0, gen0));
        assert!(!ledger.is_live_gen(0, gen0 + 1));
        assert_eq!(
            ledger.validate_bar0_map(0, gen0, 0x1000, 0x2000),
            Some(0xc000_1000)
        );
        assert_eq!(ledger.validate_bar0_map(0, gen0, 0x100_0000, 0x1000), None);
        assert_eq!(
            ledger.validate_bar1_map(0, gen0, 0x2000, 0x1000, 0x2200),
            Some((0x20_0000_2000, 0x20_0000_2200))
        );
        assert!(ledger.set_numa_status(0, 2));
        assert_eq!(ledger.numa_status(0), 2);

        // Deactivate bumps generation so stale files with gen0 cannot match after reuse.
        let gen1 = ledger.deactivate(0).unwrap();
        assert_eq!(gen1, gen0 + 1);
        assert!(!ledger.is_live_gen(0, gen0));
        assert_eq!(ledger.validate_bar0_map(0, gen0, 0x1000, 0x1000), None);
        let gen_reused = ledger
            .activate(0, 0x0000_b400, 0xd000_0000, 0x100_0000, 0, 0)
            .unwrap();
        assert_eq!(gen_reused, gen1);
        assert!(!ledger.is_live_gen(0, gen0));
        assert!(ledger.is_live_gen(0, gen_reused));
    }

    #[test]
    fn sysmem_page_pool_preserves_lifo_hot_pop_fifo_cold_trim_and_repack() {
        let mut pool = SysmemPagePool::new();
        let mut slots = [0usize; 4];

        // Reject null page pointer.
        assert_eq!(pool.push(&mut slots, 0), Err(false));
        assert_eq!(pool.len(), 0);

        // Push 4 pages: [10, 20, 30, 40].
        for p in [10, 20, 30, 40] {
            assert_eq!(pool.push(&mut slots, p), Ok(()));
        }
        assert_eq!(pool.len(), 4);
        // Full -> Err(true) signals caller to grow & repack.
        assert_eq!(pool.push(&mut slots, 50), Err(true));

        // Hot pop is LIFO (returns 40).
        assert_eq!(pool.pop_hot(&mut slots), Some(40));
        assert_eq!(pool.len(), 3);

        // Cold trim evicts oldest (10), advancing head -> wraparound on next pushes.
        assert_eq!(pool.pop_cold_for_trim(&mut slots, 2), Some(10));
        assert_eq!(pool.pop_cold_for_trim(&mut slots, 2), None);
        assert_eq!(pool.len(), 2); // logical order: [20, 30]

        // Push across wraparound boundary: logical order [20, 30, 50, 60].
        assert_eq!(pool.push(&mut slots, 50), Ok(()));
        assert_eq!(pool.push(&mut slots, 60), Ok(()));
        assert_eq!(pool.push(&mut slots, 70), Err(true));

        // Repack wrapped ring into larger slice preserving exact logical order.
        let mut grown = [0usize; 8];
        assert!(pool.repack(&slots, &mut grown));
        assert_eq!(pool.push(&mut grown, 70), Ok(()));
        assert_eq!(pool.len(), 5); // [20, 30, 50, 60, 70]

        // Hot pop returns 70; cold trim to 1 evicts 20, 30, 50, leaving [60].
        assert_eq!(pool.pop_hot(&mut grown), Some(70));
        assert_eq!(pool.pop_cold_for_trim(&mut grown, 1), Some(20));
        assert_eq!(pool.pop_cold_for_trim(&mut grown, 1), Some(30));
        assert_eq!(pool.pop_cold_for_trim(&mut grown, 1), Some(50));
        assert_eq!(pool.pop_cold_for_trim(&mut grown, 1), None);
        assert_eq!(pool.pop_cold_for_trim(&mut grown, 0), Some(60));
        assert_eq!(pool.pop_hot(&mut grown), None);
        assert_eq!(pool.len(), 0);
    }

    #[test]
    fn uvm_cpu_dma_ledger_handles_races_page_free_hot_unplug_and_drain() {
        extern crate alloc;
        use alloc::vec::Vec;
        let mut ledger = UvmCpuDmaLedger::new();
        let mut slots = Vec::new();
        let insert_rec = |ledger: &mut UvmCpuDmaLedger,
                          slots: &mut Vec<UvmCpuDmaSlot>,
                          rec: UvmCpuDmaRecord|
         -> Result<(), Option<u64>> {
            match ledger.insert_reusing(slots.as_mut_slice(), rec) {
                Ok(()) => Ok(()),
                Err(Some(existing)) => Err(Some(existing)),
                Err(None) => {
                    if rec.cpu_ptr == 0 || rec.page == 0 || rec.dev == 0 {
                        return Err(None);
                    }
                    let idx = slots.len();
                    slots.push(UvmCpuDmaSlot::new_pending(rec));
                    assert!(ledger.link_appended(slots.as_mut_slice(), idx));
                    Ok(())
                }
            }
        };

        let r1 = UvmCpuDmaRecord {
            cpu_ptr: 0x1000,
            page: 0xaa01,
            gpu_id: 1,
            dev: 0xd1,
            dma: 0x5000_0000,
        };
        let r2 = UvmCpuDmaRecord {
            cpu_ptr: 0x1000,
            page: 0xaa01,
            gpu_id: 2,
            dev: 0xd2,
            dma: 0x6000_0000,
        };
        let r3 = UvmCpuDmaRecord {
            cpu_ptr: 0x2000,
            page: 0xaa02,
            gpu_id: 1,
            dev: 0xd1,
            dma: 0x5000_1000,
        };

        // Invalid zero pointers rejected.
        assert_eq!(
            insert_rec(
                &mut ledger,
                &mut slots,
                UvmCpuDmaRecord { cpu_ptr: 0, ..r1 }
            ),
            Err(None)
        );
        assert_eq!(insert_rec(&mut ledger, &mut slots, r1), Ok(()));
        assert_eq!(insert_rec(&mut ledger, &mut slots, r2), Ok(()));
        assert_eq!(insert_rec(&mut ledger, &mut slots, r3), Ok(()));
        assert_eq!(ledger.live_count(), 3);
        assert_eq!(slots.len(), 3);

        // Duplicate (cpu_ptr, gpu_id) insert race returns existing DMA address.
        let r1_dup = UvmCpuDmaRecord {
            dma: 0x9999_0000,
            ..r1
        };
        assert_eq!(
            insert_rec(&mut ledger, &mut slots, r1_dup),
            Err(Some(0x5000_0000))
        );
        assert_eq!(ledger.find(&slots, 0x1000, 1), Some(0x5000_0000));
        assert_eq!(ledger.find(&slots, 0x1000, 2), Some(0x6000_0000));

        // Hot-unplug of device 0xd1 detaches both r1 and r3 in one single pass without touching 0xd2.
        let mut dead = ledger.detach_for_dev(&mut slots, 0xd1);
        let mut drained = Vec::new();
        while let Some(rec) = ledger.pop_detached(&mut slots, &mut dead) {
            drained.push(rec);
        }
        assert_eq!(dead, 0);
        assert_eq!(drained.len(), 2);
        assert!(drained.contains(&r1));
        assert!(drained.contains(&r3));
        assert_eq!(ledger.find(&slots, 0x1000, 1), None);
        assert_eq!(ledger.find(&slots, 0x1000, 2), Some(0x6000_0000));

        // Page-free drains remaining r2 on 0x1000.
        assert_eq!(ledger.pop_for_cpu(&mut slots, 0x1000), Some(r2));
        assert_eq!(ledger.pop_for_cpu(&mut slots, 0x1000), None);
        assert_eq!(ledger.live_count(), 0);

        // O(1) free-slot reuse: re-inserting 3 records grows `slots` by 0.
        let cap_before = slots.len();
        assert_eq!(insert_rec(&mut ledger, &mut slots, r1), Ok(()));
        assert_eq!(insert_rec(&mut ledger, &mut slots, r2), Ok(()));
        assert_eq!(insert_rec(&mut ledger, &mut slots, r3), Ok(()));
        assert_eq!(slots.len(), cap_before);

        // Scale test: 16,384 distinct pages insert/lookup/free without quadratic blowup.
        ledger.reset();
        slots.clear();
        for i in 1usize..=16_384 {
            let rec = UvmCpuDmaRecord {
                cpu_ptr: i * 0x1000,
                page: 0x1000_0000 + i,
                gpu_id: 1,
                dev: 0xd1,
                dma: (i as u64) << 12,
            };
            assert_eq!(insert_rec(&mut ledger, &mut slots, rec), Ok(()));
        }
        assert_eq!(ledger.live_count(), 16_384);
        assert_eq!(
            ledger.find(&slots, 16_384 * 0x1000, 1),
            Some(16_384u64 << 12)
        );
        assert_eq!(ledger.find(&slots, 0x1000, 1), Some(1u64 << 12));
        for i in 1usize..=16_384 {
            let popped = ledger.pop_for_cpu(&mut slots, i * 0x1000);
            assert!(popped.is_some());
            assert_eq!(popped.unwrap().dma, (i as u64) << 12);
        }
        assert_eq!(ledger.live_count(), 0);
        assert_eq!(ledger.pop_any(&mut slots), None);

        // Module-exit drain (`pop_any`) across multiple buckets including both same-page
        // multi-GPU and distinct-address hash-bucket collisions.
        ledger.reset();
        slots.clear();
        let target_bkt = UvmCpuDmaLedger::bucket_index(0x1000);
        let colliding_ptr = (2usize..100_000)
            .map(|i| i * 0x1000)
            .find(|&p| UvmCpuDmaLedger::bucket_index(p) == target_bkt)
            .expect("must find hash collision in 1024-bucket table");
        let other_ptr_a = (2usize..100_000)
            .map(|i| i * 0x1000)
            .find(|&p| UvmCpuDmaLedger::bucket_index(p) != target_bkt)
            .unwrap();
        let other_bkt_a = UvmCpuDmaLedger::bucket_index(other_ptr_a);
        let other_ptr_b = (2usize..100_000)
            .map(|i| i * 0x1000)
            .find(|&p| {
                let b = UvmCpuDmaLedger::bucket_index(p);
                b != target_bkt && b != other_bkt_a
            })
            .unwrap();
        let exit_recs = [
            UvmCpuDmaRecord {
                cpu_ptr: 0x1000,
                page: 0xbb01,
                gpu_id: 1,
                dev: 0xd1,
                dma: 0x7000_0000,
            },
            UvmCpuDmaRecord {
                cpu_ptr: 0x1000,
                page: 0xbb01,
                gpu_id: 2,
                dev: 0xd2,
                dma: 0x7000_1000,
            },
            UvmCpuDmaRecord {
                cpu_ptr: colliding_ptr,
                page: 0xbb02,
                gpu_id: 1,
                dev: 0xd1,
                dma: 0x7000_2000,
            },
            UvmCpuDmaRecord {
                cpu_ptr: other_ptr_a,
                page: 0xbb03,
                gpu_id: 1,
                dev: 0xd1,
                dma: 0x7000_3000,
            },
            UvmCpuDmaRecord {
                cpu_ptr: other_ptr_b,
                page: 0xbb04,
                gpu_id: 3,
                dev: 0xd3,
                dma: 0x7000_4000,
            },
        ];
        for rec in exit_recs {
            assert_eq!(insert_rec(&mut ledger, &mut slots, rec), Ok(()));
        }
        assert_eq!(ledger.live_count(), exit_recs.len());
        let mut exit_drained = Vec::new();
        while let Some(rec) = ledger.pop_any(&mut slots) {
            exit_drained.push(rec);
        }
        assert_eq!(ledger.live_count(), 0);
        assert_eq!(ledger.pop_any(&mut slots), None);
        assert_eq!(exit_drained.len(), exit_recs.len());
        for rec in exit_recs {
            assert_eq!(exit_drained.iter().filter(|&&r| r == rec).count(), 1);
            assert_eq!(ledger.find(&slots, rec.cpu_ptr, rec.gpu_id), None);
        }
    }

    #[test]
    fn bar_validation_and_ledgers_reject_oob_overflow_and_duplicates() {
        let mut ledger = GpuSlotLedger::new();
        let gen0 = ledger
            .activate(
                0,
                0x0000_b300,
                u64::MAX - 0xfff,
                0x2000,
                0x20_0000_0000,
                0x1_0000,
            )
            .unwrap();
        // BAR0 physical address overflow and zero-length are rejected.
        assert_eq!(ledger.validate_bar0_map(0, gen0, 0, 0), None);
        assert_eq!(ledger.validate_bar0_map(0, gen0, 0x1000, 0x1000), None);

        // BAR1 raw_off must lie within [aligned_off, aligned_off + aligned_len).
        assert_eq!(
            ledger.validate_bar1_map(0, gen0, 0x2000, 0x1000, 0x1fff),
            None
        );
        assert_eq!(
            ledger.validate_bar1_map(0, gen0, 0x2000, 0x1000, 0x3000),
            None
        );
        assert_eq!(ledger.validate_bar1_map(0, gen0, 0x2000, 0, 0x2000), None);

        // FileMappingLedger rejects physical address overflow.
        let mut fm = [None; 2];
        assert_eq!(
            FileMappingLedger::insert_io(&mut fm, 0x10, u64::MAX - 0x10, 0x100, 1, 6),
            Err(false)
        );

        // DmaMapLedger rejects duplicate (alloc_ptr, gpu_id, dev_ptr).
        let mut dm = [None; 4];
        assert!(DmaMapLedger::insert(&mut dm, 0x1000, 1, 0xd1, 0xa1));
        assert!(!DmaMapLedger::insert(&mut dm, 0x1000, 1, 0xd1, 0xa2));

        // AllocLedger skips live tokens on u64 wrap and never returns 0.
        let mut alloc = AllocLedger::new();
        let mut slots = [None; 4];
        let t1 = alloc.insert(&mut slots, 0x1000, 1, false).unwrap();
        assert_eq!(t1, 1);
        alloc.next_token = u64::MAX;
        let t2 = alloc.insert(&mut slots, 0x2000, 1, false).unwrap();
        assert_eq!(t2, 2);
    }
}

/// One-shot per-file mmap context record owned by [`FileMappingLedger`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileMappingRecord {
    pub owner: u64,
    pub alloc_ptr: usize,
    pub page_index: u64,
    pub io_phys: u64,
    pub io_bytes: u64,
    pub protection: u32,
    pub caching: u32,
    pub is_io: bool,
}

/// Pure `#![no_std]` one-shot per-file mapping context ledger replacing
/// `struct nv_rs_rmapi_mapping` inside `struct nv_rs_rmapi_file` in `rmapi_node.c`.
pub struct FileMappingLedger;

impl FileMappingLedger {
    /// Attaches a system-memory allocation mapping context to `owner`.
    /// Returns `Err(true)` if `owner` already has a mapping context (`STATE_IN_USE`),
    /// or `Err(false)` if `slots` is full and must be grown.
    pub fn insert_alloc(
        slots: &mut [Option<FileMappingRecord>],
        owner: u64,
        alloc_ptr: usize,
        page_index: u64,
        protection: u32,
        caching: u32,
    ) -> Result<(), bool> {
        if owner == 0 || alloc_ptr == 0 {
            return Err(false);
        }
        if slots.iter().flatten().any(|r| r.owner == owner) {
            return Err(true);
        }
        let slot = slots.iter_mut().find(|s| s.is_none()).ok_or(false)?;
        *slot = Some(FileMappingRecord {
            owner,
            alloc_ptr,
            page_index,
            io_phys: 0,
            io_bytes: 0,
            protection,
            caching,
            is_io: false,
        });
        Ok(())
    }

    /// Attaches a BAR0/BAR1 IO mapping context to `owner`.
    /// Returns `Err(true)` if `owner` already has a mapping context (`STATE_IN_USE`),
    /// or `Err(false)` if `slots` is full and must be grown.
    pub fn insert_io(
        slots: &mut [Option<FileMappingRecord>],
        owner: u64,
        io_phys: u64,
        io_bytes: u64,
        protection: u32,
        caching: u32,
    ) -> Result<(), bool> {
        if owner == 0 || io_bytes == 0 || io_phys.checked_add(io_bytes).is_none() {
            return Err(false);
        }
        if slots.iter().flatten().any(|r| r.owner == owner) {
            return Err(true);
        }
        let slot = slots.iter_mut().find(|s| s.is_none()).ok_or(false)?;
        *slot = Some(FileMappingRecord {
            owner,
            alloc_ptr: 0,
            page_index: 0,
            io_phys,
            io_bytes,
            protection,
            caching,
            is_io: true,
        });
        Ok(())
    }

    pub fn get(slots: &[Option<FileMappingRecord>], owner: u64) -> Option<FileMappingRecord> {
        slots.iter().flatten().find(|r| r.owner == owner).copied()
    }

    pub fn remove(
        slots: &mut [Option<FileMappingRecord>],
        owner: u64,
    ) -> Option<FileMappingRecord> {
        for slot in slots.iter_mut() {
            if let Some(rec) = *slot {
                if rec.owner == owner {
                    *slot = None;
                    return Some(rec);
                }
            }
        }
        None
    }
}

/// Maximum RMAPI GPU minor slots (matching `NV_RS_RMAPI_MAX_GPUS`).
pub const MAX_GPU_SLOTS: usize = 32;

/// Pure `#![no_std]` per-minor GPU slot lifecycle, generation, BAR bounds, and NUMA state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuSlotState {
    pub live: bool,
    pub generation: u32,
    pub gpu_id: u32,
    pub bar0: u64,
    pub bar0_size: u64,
    pub bar1: u64,
    pub bar1_size: u64,
    pub numa_status: i32,
}

pub struct GpuSlotLedger {
    slots: [GpuSlotState; MAX_GPU_SLOTS],
}

impl Default for GpuSlotLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuSlotLedger {
    pub const fn new() -> Self {
        const EMPTY: GpuSlotState = GpuSlotState {
            live: false,
            generation: 0,
            gpu_id: 0,
            bar0: 0,
            bar0_size: 0,
            bar1: 0,
            bar1_size: 0,
            numa_status: 0,
        };
        Self {
            slots: [EMPTY; MAX_GPU_SLOTS],
        }
    }

    pub fn activate(
        &mut self,
        minor: usize,
        gpu_id: u32,
        bar0: u64,
        bar0_size: u64,
        bar1: u64,
        bar1_size: u64,
    ) -> Option<u32> {
        let s = self.slots.get_mut(minor)?;
        s.gpu_id = gpu_id;
        s.bar0 = bar0;
        s.bar0_size = bar0_size;
        s.bar1 = bar1;
        s.bar1_size = bar1_size;
        s.numa_status = 0;
        s.live = true;
        Some(s.generation)
    }

    pub fn deactivate(&mut self, minor: usize) -> Option<u32> {
        let s = self.slots.get_mut(minor)?;
        if !s.live {
            return None;
        }
        s.live = false;
        s.generation = s.generation.wrapping_add(1);
        Some(s.generation)
    }

    #[inline]
    pub fn is_live_gen(&self, minor: usize, generation: u32) -> bool {
        self.slots
            .get(minor)
            .is_some_and(|s| s.live && s.generation == generation)
    }

    #[inline]
    pub fn generation(&self, minor: usize) -> u32 {
        self.slots.get(minor).map_or(0, |s| s.generation)
    }

    pub fn set_numa_status(&mut self, minor: usize, status: i32) -> bool {
        let Some(s) = self.slots.get_mut(minor) else {
            return false;
        };
        if !s.live {
            return false;
        }
        s.numa_status = status;
        true
    }

    pub fn numa_status(&self, minor: usize) -> i32 {
        self.slots
            .get(minor)
            .filter(|s| s.live)
            .map_or(0, |s| s.numa_status)
    }

    pub fn validate_bar0_map(
        &self,
        minor: usize,
        generation: u32,
        offset: u64,
        length: u64,
    ) -> Option<u64> {
        let s = self.slots.get(minor)?;
        if !s.live
            || s.generation != generation
            || s.bar0 == 0
            || length == 0
            || offset > s.bar0_size
            || length > s.bar0_size - offset
        {
            return None;
        }
        let start = s.bar0.checked_add(offset)?;
        start.checked_add(length)?;
        Some(start)
    }

    pub fn validate_bar1_map(
        &self,
        minor: usize,
        generation: u32,
        aligned_off: u64,
        aligned_len: u64,
        raw_off: u64,
    ) -> Option<(u64, u64)> {
        let s = self.slots.get(minor)?;
        if !s.live
            || s.generation != generation
            || s.bar1 == 0
            || aligned_len == 0
            || aligned_off > s.bar1_size
            || aligned_len > s.bar1_size - aligned_off
            || raw_off < aligned_off
            || raw_off - aligned_off >= aligned_len
        {
            return None;
        }
        let aligned_phys = s.bar1.checked_add(aligned_off)?;
        aligned_phys.checked_add(aligned_len)?;
        let raw_phys = s.bar1.checked_add(raw_off)?;
        Some((aligned_phys, raw_phys))
    }
}

/// Pure `#![no_std]` ring-deque page-pool ledger replacing `LIST_HEAD(nv_rs_sysmem_pool)`,
/// `nv_rs_sysmem_pool_pages`, and `LIST_HEAD(reclaim)` in `kernel-open/nvidia/rmapi_node.c` (#142).
///
/// Preserves O(1) LIFO hot-cache pops (`pop_hot`) and O(1) FIFO oldest-page trims
/// (`pop_cold_for_trim`) without any Linux `struct list_head` manipulation in C.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SysmemPagePool {
    head: usize,
    count: usize,
}

impl SysmemPagePool {
    pub const fn new() -> Self {
        Self { head: 0, count: 0 }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn reset(&mut self) {
        self.head = 0;
        self.count = 0;
    }

    /// Pushes `page` to the hot (tail) end of the pool.
    /// Returns `Err(false)` if `page == 0`, or `Err(true)` if `slots` is full and must grow.
    pub fn push(&mut self, slots: &mut [usize], page: usize) -> Result<(), bool> {
        if page == 0 {
            return Err(false);
        }
        let cap = slots.len();
        if cap == 0 || self.count >= cap {
            return Err(true);
        }
        let idx = (self.head + self.count) % cap;
        slots[idx] = page;
        self.count += 1;
        Ok(())
    }

    /// Linearizes active ring entries from `old` into `new[0..count]` and resets `head = 0`.
    pub fn repack(&mut self, old: &[usize], new: &mut [usize]) -> bool {
        if new.len() < self.count {
            return false;
        }
        let old_cap = old.len();
        if self.count > 0 && old_cap == 0 {
            return false;
        }
        for (dst_idx, dst) in new.iter_mut().take(self.count).enumerate() {
            let src_idx = (self.head + dst_idx) % old_cap;
            *dst = core::hint::black_box(old[src_idx]);
        }
        self.head = 0;
        true
    }

    /// Pops the most recently pushed (hot-cache) page from the tail.
    pub fn pop_hot(&mut self, slots: &mut [usize]) -> Option<usize> {
        let cap = slots.len();
        if self.count == 0 || cap == 0 {
            return None;
        }
        self.count -= 1;
        let idx = (self.head + self.count) % cap;
        let page = slots[idx];
        slots[idx] = 0;
        if self.count == 0 {
            self.head = 0;
        }
        Some(page)
    }

    /// Evicts one oldest (cold) page from the head while `self.count > retain`.
    pub fn pop_cold_for_trim(&mut self, slots: &mut [usize], retain: usize) -> Option<usize> {
        let cap = slots.len();
        if self.count <= retain || cap == 0 {
            return None;
        }
        let page = slots[self.head];
        slots[self.head] = 0;
        self.head = (self.head + 1) % cap;
        self.count -= 1;
        if self.count == 0 {
            self.head = 0;
        }
        Some(page)
    }
}

/// The two attribute changes `rmapi_node.c` makes to the kernel mapping of one allocation's pages
/// (`set_pages_array_uc` / `set_pages_array_wb` on x86). Each returns `false` when it failed.
pub trait SysmemPageAttrs {
    fn set_uncached(&mut self) -> bool;
    fn set_write_back(&mut self) -> bool;
}

/// What became of the kernel mapping of a new allocation RM does not want cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysmemUncached {
    /// The kernel mapping is uncached; user and kernel mappings carry the allocation's cache type.
    Uncached,
    /// The change failed and was undone: the allocation stays cached everywhere.
    Cached,
    /// The change failed and could not be undone, so part of the pages may still be uncached:
    /// they are never mapped cached, pooled or freed.
    Leak,
}

/// `nv_set_memory_type(at, NV_MEMORY_UNCACHED)`, which the original's `nv_alloc_system_pages`
/// applies to every allocation that is not `NV_MEMORY_CACHED` (580.178.04 nv-vm.c:583-584,
/// nv-vm.c:106-128). The original ignores the result. Here a failure is undone, because
/// `set_pages_array_uc` can fail after it changed the attribute of some pages (it releases only
/// the memtype reservations), and a cached user mapping must not alias an uncached page.
pub fn sysmem_make_uncached(attrs: &mut impl SysmemPageAttrs) -> SysmemUncached {
    if attrs.set_uncached() {
        SysmemUncached::Uncached
    } else if attrs.set_write_back() {
        SysmemUncached::Cached
    } else {
        SysmemUncached::Leak
    }
}

/// `nv_set_memory_type(at, NV_MEMORY_WRITEBACK)` before the original frees the pages of an
/// allocation that is not cached (580.178.04 nv-vm.c:619-620). `true`: the pages may go back to
/// the page pool or the page allocator. `false`: their attribute could not be restored and they
/// are leaked.
pub fn sysmem_may_release(kernel_uc: bool, attrs: &mut impl SysmemPageAttrs) -> bool {
    !kernel_uc || attrs.set_write_back()
}

/// The memory type of the kernel and user mappings of a range of user memory pinned for class 0x71
/// (`nv_rs_rmapi_os_lock_user_pages`), from the user mappings of this driver's system memory the range lies in.
///
/// The original pins the range (os_lock_user_pages, 580.178.04 os-mlock.c:216-309) without looking at what maps it,
/// and gives every pinned range `NV_MEMORY_UNCACHED` (nv_register_user_pages, nv.c:3390), so its kernel mapping is
/// `PAGE_KERNEL_NOCACHE` (nv_alloc_kernel_mapping, nv.c:3762-3763) even over write-back pages. Here a range gets the
/// memory type of the user mappings it was pinned through, and a range whose pages are not all mapped with one type
/// is refused.
///
/// The pages' attribute in the kernel's linear mapping stays their allocation's: uncached (UC-) for an allocation of
/// the uncached or the write-combined type, as the original's `nv_set_memory_type(at, NV_MEMORY_UNCACHED)` makes it
/// for every type but `NV_MEMORY_CACHED` (580.178.04 nv-vm.c:583-584; 620.73.04 nv-vm.c:1056-1058). The pinned record
/// changes only its own mappings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinnedRangeCache {
    /// No byte lies in a user mapping of an allocation whose kernel mapping was made uncached: cached mappings.
    Cached,
    /// Every byte lies in uncached (UC-) user mappings: uncached kernel and user mappings.
    Uncached,
    /// Every byte lies in write-combined user mappings: write-combined kernel and user mappings, the type of the user
    /// mappings the range was pinned through.
    WriteCombined,
    /// Any other mix of write-back, uncached and write-combined memory: one mapping type for the range would alias
    /// some of its pages with a second type. The import is refused with NV_ERR_INVALID_ADDRESS, the status of a range
    /// os_lock_user_pages cannot pin (os-mlock.c:298-304).
    Mixed,
}

impl PinnedRangeCache {
    /// From the length of the pinned range and the bytes of it inside uncached (`uncached_bytes`) and write-combined
    /// (`write_combined_bytes`) user mappings of this driver's allocations ([`pinned_area_bytes`] summed over the
    /// areas of the range, which do not overlap).
    pub const fn of(range_bytes: u64, uncached_bytes: u64, write_combined_bytes: u64) -> Self {
        match (uncached_bytes, write_combined_bytes) {
            (0, 0) => Self::Cached,
            (uncached, 0) if uncached == range_bytes => Self::Uncached,
            (0, write_combined) if write_combined == range_bytes => Self::WriteCombined,
            _ => Self::Mixed,
        }
    }

    /// The `NV_MEMORY_*` cache type the pinned record keeps (`os/nv_memory_type.h:30-32`: `CACHED` 0, `UNCACHED` 1,
    /// `WRITECOMBINED` 2); `None` for a refused range.
    pub const fn memory_type(self) -> Option<u32> {
        match self {
            Self::Cached => Some(0),
            Self::Uncached => Some(1),
            Self::WriteCombined => Some(2),
            Self::Mixed => None,
        }
    }
}

/// The bytes of the pinned range `[start, end)` inside the user area `[vm_start, vm_end)`.
pub const fn pinned_area_bytes(start: u64, end: u64, vm_start: u64, vm_end: u64) -> u64 {
    let low = if start > vm_start { start } else { vm_start };
    let high = if end < vm_end { end } else { vm_end };
    high.saturating_sub(low)
}

/// The allocations of this driver a range of user memory pinned for class 0x71 holds (`nv_rs_rmapi_os_lock_user_pages`),
/// gathered from the user areas of the range that map one (`nv_rs_rmapi_pin_scan`). The record takes one use of each
/// and drops it when it is destroyed.
///
/// The original keeps no such list: its record holds only the page references (os_lock_user_pages, 580.178.04
/// os-mlock.c:216-309; 620.73.04 os-mlock.c:231-322). Here the record holds the allocations it was pinned through, so
/// none restores write-back, pools or frees its pages while the record maps them, and it holds each of them once:
///
/// - an allocation whose user mapping is split into several areas (`mprotect` of part of it, a second `mmap` of it
///   next to it) counts once, however many of its areas the range covers;
/// - a user mapping of pinned user pages counts for the allocations that record holds, never for the record itself, so
///   a record never holds another record and teardown never recurses. An allocation reached through several such
///   mappings, or through one of them and a mapping of its own, counts once.
///
/// Counting every area of every mapping instead held an allocation once per area: a range across two areas of one
/// mapping held it twice, and a record pinned through two areas of a mapping of that record held it four times, the
/// list doubling with every level while the pinned pages stayed few.
///
/// Both sets are sorted and live in the caller's storage, whose length is the bound: a range that lies in user mappings
/// of more allocations than that, or would hold more than that, is refused ([`PinnedSourcesFull`]). The list a record
/// keeps, the uses it takes and the work to gather them stay bounded by it.
pub struct PinnedSources<'a> {
    /// The allocations whose user mappings the range lies in, pinned records included: an allocation seen again is
    /// not looked at twice.
    owners: &'a mut [usize],
    owner_count: usize,
    /// What the record holds: allocations, never pinned records.
    sources: &'a mut [usize],
    source_count: usize,
}

/// A pinned range would lie in user mappings of more allocations, or hold more, than [`PinnedSources`] has room for.
/// `nv_rs_rmapi_os_lock_user_pages` refuses it with NV_ERR_INSUFFICIENT_RESOURCES (0x1a, "Ran out of a critical
/// resource, other than memory", nvstatuscodes.h:55 in 580.178.04 and 620.73.04).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinnedSourcesFull;

impl<'a> PinnedSources<'a> {
    /// The sets `owners[..owner_count]` and `sources[..source_count]` as earlier calls left them (both empty at
    /// first). `None` if a count exceeds its storage.
    pub fn new(
        owners: &'a mut [usize],
        owner_count: usize,
        sources: &'a mut [usize],
        source_count: usize,
    ) -> Option<Self> {
        if owner_count > owners.len() || source_count > sources.len() {
            return None;
        }
        Some(Self {
            owners,
            owner_count,
            sources,
            source_count,
        })
    }

    /// One user area of the range, which maps the allocation `owner`. `held`: what a record pinned through the area
    /// holds for it, `[owner]` for an allocation, or the allocations a pinned record holds for a mapping of that
    /// record. An owner already seen adds nothing.
    pub fn add_area(&mut self, owner: usize, held: &[usize]) -> Result<(), PinnedSourcesFull> {
        if !sorted_insert(self.owners, &mut self.owner_count, owner)? {
            return Ok(());
        }
        for &source in held {
            sorted_insert(self.sources, &mut self.source_count, source)?;
        }
        Ok(())
    }

    /// How many allocations the range lies in user mappings of.
    pub fn owner_count(&self) -> usize {
        self.owner_count
    }

    /// What the record holds, each allocation once.
    pub fn sources(&self) -> &[usize] {
        &self.sources[..self.source_count]
    }
}

/// Inserts `value` into the sorted set `set[..*len]`: `Ok(true)` if it was added, `Ok(false)` if it was there already.
fn sorted_insert(
    set: &mut [usize],
    len: &mut usize,
    value: usize,
) -> Result<bool, PinnedSourcesFull> {
    let position = match set[..*len].binary_search(&value) {
        Ok(_) => return Ok(false),
        Err(position) => position,
    };
    if *len == set.len() {
        return Err(PinnedSourcesFull);
    }
    let mut index = *len;
    while index > position {
        // `black_box` keeps LLVM from turning the shift into a `memmove` call (tools/check_kernel_module.py).
        set[index] = core::hint::black_box(set[index - 1]);
        index -= 1;
    }
    set[position] = value;
    *len += 1;
    Ok(true)
}

#[cfg(test)]
mod pinned_range_tests {
    use super::*;

    const PAGE: u64 = 4096;

    /// What a user area of the range maps: memory that is no user mapping of an allocation of this node with an
    /// uncached kernel mapping (anonymous memory, a cached allocation), or an uncached or write-combined user mapping
    /// of one.
    #[derive(Clone, Copy, Debug)]
    enum Area {
        WriteBack,
        Uncached,
        WriteCombined,
    }
    use Area::{Uncached as Uc, WriteBack as Wb, WriteCombined as Wc};

    /// The decision for the range of `pages` from `start`, over `areas` laid end to end from `start`, each
    /// (pages, what it maps), summed per type as `nv_rs_rmapi_pin_scan` sums them.
    fn decide(start: u64, pages: u64, areas: &[(u64, Area)]) -> PinnedRangeCache {
        let end = start + pages * PAGE;
        let (mut vm_start, mut uncached, mut write_combined) = (start, 0, 0);
        for &(area_pages, area) in areas {
            let vm_end = vm_start + area_pages * PAGE;
            let bytes = pinned_area_bytes(start, end, vm_start, vm_end);
            match area {
                Wb => {}
                Uc => uncached += bytes,
                Wc => write_combined += bytes,
            }
            vm_start = vm_end;
        }
        PinnedRangeCache::of(pages * PAGE, uncached, write_combined)
    }

    #[test]
    fn range_inside_one_uncached_mapping_is_mapped_uncached() {
        assert_eq!(
            decide(0x10_0000, 16, &[(16, Uc)]),
            PinnedRangeCache::Uncached
        );
        // a range inside a larger mapping counts only its own pages
        assert_eq!(
            pinned_area_bytes(
                0x10_0000 + PAGE,
                0x10_0000 + 3 * PAGE,
                0x10_0000,
                0x10_0000 + 16 * PAGE
            ),
            2 * PAGE
        );
        // two uncached allocations side by side
        assert_eq!(
            decide(0x10_0000, 32, &[(16, Uc), (16, Uc)]),
            PinnedRangeCache::Uncached
        );
    }

    /// CodeRabbit on #388: a range pinned through write-combined user mappings gets write-combined mappings, the type
    /// of those source mappings, not uncached ones.
    #[test]
    fn range_inside_write_combined_mappings_is_mapped_write_combined() {
        assert_eq!(
            decide(0x10_0000, 16, &[(16, Wc)]),
            PinnedRangeCache::WriteCombined
        );
        assert_eq!(
            decide(0x10_0000, 1, &[(1, Wc)]),
            PinnedRangeCache::WriteCombined
        );
        // two write-combined allocations side by side
        assert_eq!(
            decide(0x10_0000, 32, &[(16, Wc), (16, Wc)]),
            PinnedRangeCache::WriteCombined
        );
    }

    #[test]
    fn range_of_write_back_memory_stays_cached() {
        assert_eq!(
            decide(0x10_0000, 16, &[(8, Wb), (8, Wb)]),
            PinnedRangeCache::Cached
        );
    }

    /// CodeRabbit on #388: a range across an uncached mapping and ordinary write-back memory must not get one
    /// mapping type for the whole range. Either order, one page of overlap or many.
    #[test]
    fn range_across_uncached_and_write_back_memory_is_refused() {
        for areas in [
            &[(16, Wb), (16, Uc)][..],
            &[(16, Uc), (16, Wb)][..],
            &[(31, Wb), (1, Uc)][..],
            &[(1, Uc), (30, Wb), (1, Uc)][..],
        ] {
            assert_eq!(
                decide(0x10_0000, 32, areas),
                PinnedRangeCache::Mixed,
                "{areas:?}"
            );
        }
    }

    /// CodeRabbit on #388: write-combined memory shares a pinned range with neither write-back nor uncached memory.
    /// Either order, one page of overlap or many, and all three types in one range.
    #[test]
    fn range_across_write_combined_and_other_memory_is_refused() {
        for areas in [
            &[(16, Wb), (16, Wc)][..],
            &[(16, Wc), (16, Wb)][..],
            &[(31, Wb), (1, Wc)][..],
            &[(16, Uc), (16, Wc)][..],
            &[(16, Wc), (16, Uc)][..],
            &[(31, Wc), (1, Uc)][..],
            &[(1, Uc), (30, Wc), (1, Uc)][..],
            &[(10, Wb), (11, Uc), (11, Wc)][..],
        ] {
            assert_eq!(
                decide(0x10_0000, 32, areas),
                PinnedRangeCache::Mixed,
                "{areas:?}"
            );
        }
    }

    #[test]
    fn areas_outside_the_range_do_not_count() {
        let (start, end) = (0x10_0000, 0x10_0000 + 4 * PAGE);
        assert_eq!(pinned_area_bytes(start, end, 0, start), 0);
        assert_eq!(pinned_area_bytes(start, end, end, end + PAGE), 0);
        assert_eq!(
            pinned_area_bytes(start, end, start - PAGE, start + PAGE),
            PAGE
        );
        assert_eq!(pinned_area_bytes(start, end, end - PAGE, u64::MAX), PAGE);
        // an area of the other type just past the range does not make it mixed
        assert_eq!(
            decide(start, 4, &[(4, Uc), (4, Wc)]),
            PinnedRangeCache::Uncached
        );
        assert_eq!(
            decide(start, 4, &[(4, Wc), (4, Uc)]),
            PinnedRangeCache::WriteCombined
        );
        // more bytes of one type than the range has cannot be mapped consistently either
        assert_eq!(
            PinnedRangeCache::of(4 * PAGE, 5 * PAGE, 0),
            PinnedRangeCache::Mixed
        );
        assert_eq!(
            PinnedRangeCache::of(4 * PAGE, 0, 5 * PAGE),
            PinnedRangeCache::Mixed
        );
    }

    /// The cache type the record keeps and `nv_rs_rmapi_os_lock_user_pages` maps with: the `NV_MEMORY_*` values.
    #[test]
    fn memory_types_are_the_nv_memory_values() {
        assert_eq!(PinnedRangeCache::Cached.memory_type(), Some(0));
        assert_eq!(PinnedRangeCache::Uncached.memory_type(), Some(1));
        assert_eq!(PinnedRangeCache::WriteCombined.memory_type(), Some(2));
        assert_eq!(PinnedRangeCache::Mixed.memory_type(), None);
    }
}

#[cfg(test)]
mod pinned_sources_tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    /// What `nv_rs_rmapi_pin_scan` gathers for a range over `areas`, each (the allocation the area maps, what a record
    /// pinned through it holds), with one `nv_rs_pinned_sources_add` call per area as the C side makes them: a new
    /// [`PinnedSources`] over the same storage each time. Room for `ROOM` allocations in each set. Returns the sources
    /// storage, how many it holds and how many allocations the range lies in mappings of.
    fn gather<const ROOM: usize>(
        areas: &[(usize, &[usize])],
    ) -> Result<([usize; ROOM], usize, usize), PinnedSourcesFull> {
        let (mut owners, mut sources) = ([0usize; ROOM], [0usize; ROOM]);
        let (mut owner_count, mut source_count) = (0, 0);
        for &(owner, held) in areas {
            let mut set =
                PinnedSources::new(&mut owners, owner_count, &mut sources, source_count).unwrap();
            set.add_area(owner, held)?;
            owner_count = set.owner_count();
            source_count = set.sources().len();
        }
        Ok((sources, source_count, owner_count))
    }

    /// CodeRabbit on #388: an allocation whose user mapping was split in two areas (mprotect of half of it), pinned
    /// across both, is held once; a user mapping of that record split the same way and pinned across both areas again
    /// holds it once, at any depth. Counting every area held it 2, 4, ... 2^depth times.
    #[test]
    fn split_mapping_pinned_twice_holds_each_allocation_once() {
        const A: usize = 0xffff_8880_0001_0000;
        let (sources, count, owners) = gather::<4>(&[(A, &[A]), (A, &[A])]).unwrap();
        assert_eq!((&sources[..count], owners), (&[A][..], 1));
        // each level: a record pinned through two areas of a mapping of the record before it
        let mut held = [A];
        for depth in 1..=40usize {
            let record = 0xffff_8880_1000_0000 + depth * 0x1000;
            let (sources, count, owners) =
                gather::<4>(&[(record, &held[..]), (record, &held[..])]).unwrap();
            assert_eq!((&sources[..count], owners), (&[A][..], 1), "depth {depth}");
            held = [sources[0]];
        }
    }

    /// Two records holding the same allocation, mapped side by side, and the allocation's own mapping between their
    /// areas: each allocation once, whatever the order of the areas.
    #[test]
    fn allocation_reached_through_several_mappings_is_held_once() {
        const A: usize = 0x1000;
        const B: usize = 0x2000;
        const C: usize = 0x3000;
        const R1: usize = 0x10_0000;
        const R2: usize = 0x20_0000;
        let (sources, count, owners) = gather::<8>(&[
            (R1, &[A, C]),
            (B, &[B]),
            (R2, &[C, A, B]),
            (A, &[A]),
            (R1, &[A, C]),
            (B, &[B]),
        ])
        .unwrap();
        // sorted, each once; four allocations mapped (A, B, R1, R2)
        assert_eq!((&sources[..count], owners), (&[A, B, C][..], 4));
    }

    /// A record pinned through anonymous memory holds nothing; a range pinned through a mapping of it holds nothing
    /// either, as before.
    #[test]
    fn mapping_of_record_holding_nothing_adds_nothing() {
        let (_, count, owners) = gather::<4>(&[(0x10_0000, &[]), (0x10_0000, &[])]).unwrap();
        assert_eq!((count, owners), (0, 1));
    }

    /// The bound: a range that would hold more allocations than there is room for, or lies in mappings of more
    /// allocations than that, is refused; one that fills the room exactly is not, and an allocation already held
    /// still fits a full set.
    #[test]
    fn range_past_the_bound_is_refused() {
        let four: [(usize, &[usize]); 4] = [
            (0x1000, &[0x1000]),
            (0x2000, &[0x2000]),
            (0x3000, &[0x3000]),
            (0x4000, &[0x4000]),
        ];
        let (sources, count, _) = gather::<4>(&four).unwrap();
        assert_eq!(&sources[..count], &[0x1000, 0x2000, 0x3000, 0x4000]);
        let mut again: Vec<(usize, &[usize])> = four.to_vec();
        again.push((0x2000, &[0x2000]));
        assert!(gather::<4>(&again).is_ok());
        again.push((0x5000, &[0x5000]));
        assert_eq!(gather::<4>(&again), Err(PinnedSourcesFull));
        // one record holding more than the room
        assert_eq!(
            gather::<4>(&[(0x10_0000, &[1, 2, 3, 4, 5])]),
            Err(PinnedSourcesFull)
        );
        // mappings of more records than the room, all holding the same allocation
        let records: [(usize, &[usize]); 5] = [
            (0x10_0000, &[0x1000]),
            (0x20_0000, &[0x1000]),
            (0x30_0000, &[0x1000]),
            (0x40_0000, &[0x1000]),
            (0x50_0000, &[0x1000]),
        ];
        assert!(gather::<4>(&records[..4]).is_ok());
        assert_eq!(gather::<4>(&records), Err(PinnedSourcesFull));
    }

    #[test]
    fn counts_past_the_storage_are_rejected() {
        let (mut owners, mut sources) = ([0usize; 2], [0usize; 2]);
        assert!(PinnedSources::new(&mut owners, 3, &mut sources, 0).is_none());
        assert!(PinnedSources::new(&mut owners, 0, &mut sources, 3).is_none());
        assert!(PinnedSources::new(&mut owners, 2, &mut sources, 2).is_some());
    }
}

#[cfg(test)]
mod sysmem_memtype_tests {
    use super::*;

    /// Page attributes as the x86 calls leave them: `set_uncached` may fail after it changed
    /// some pages, which then stay uncached until a successful `set_write_back`.
    struct Pages {
        uncached: [bool; 4],
        uc_fails_after: Option<usize>,
        wb_fails: bool,
        uc_calls: u32,
        wb_calls: u32,
    }

    impl Pages {
        fn new(uc_fails_after: Option<usize>, wb_fails: bool) -> Self {
            Self {
                uncached: [false; 4],
                uc_fails_after,
                wb_fails,
                uc_calls: 0,
                wb_calls: 0,
            }
        }
        fn any_uncached(&self) -> bool {
            self.uncached.iter().any(|&page| page)
        }
    }

    impl SysmemPageAttrs for Pages {
        fn set_uncached(&mut self) -> bool {
            self.uc_calls += 1;
            let changed = self.uc_fails_after.unwrap_or(self.uncached.len());
            for page in self.uncached.iter_mut().take(changed) {
                *page = true;
            }
            self.uc_fails_after.is_none()
        }
        fn set_write_back(&mut self) -> bool {
            self.wb_calls += 1;
            if self.wb_fails {
                return false;
            }
            self.uncached = [false; 4];
            true
        }
    }

    #[test]
    fn conversion_that_succeeds_is_kept() {
        let mut pages = Pages::new(None, false);
        assert_eq!(sysmem_make_uncached(&mut pages), SysmemUncached::Uncached);
        assert_eq!((pages.uc_calls, pages.wb_calls), (1, 0));
        assert!(pages.uncached.iter().all(|&page| page));
        // free: write-back first, then the pages may be released
        assert!(sysmem_may_release(true, &mut pages));
        assert_eq!(pages.wb_calls, 1);
        assert!(!pages.any_uncached());
    }

    #[test]
    fn failed_conversion_is_undone_before_the_cached_fallback() {
        // two of four pages changed before the failure
        let mut pages = Pages::new(Some(2), false);
        assert_eq!(sysmem_make_uncached(&mut pages), SysmemUncached::Cached);
        assert_eq!((pages.uc_calls, pages.wb_calls), (1, 1));
        assert!(!pages.any_uncached());
        // a cached allocation is released without another attribute change
        assert!(sysmem_may_release(false, &mut pages));
        assert_eq!(pages.wb_calls, 1);
    }

    #[test]
    fn failed_conversion_that_cannot_be_undone_leaks_the_pages() {
        let mut pages = Pages::new(Some(2), true);
        assert_eq!(sysmem_make_uncached(&mut pages), SysmemUncached::Leak);
        assert!(pages.any_uncached());
    }

    #[test]
    fn pages_whose_write_back_fails_on_free_are_leaked() {
        let mut pages = Pages::new(None, true);
        assert_eq!(sysmem_make_uncached(&mut pages), SysmemUncached::Uncached);
        assert!(!sysmem_may_release(true, &mut pages));
        assert!(pages.any_uncached());
    }
}

/// Number of hash buckets in [`UvmCpuDmaLedger`], matching the 10-bit hash table
/// (`DEFINE_HASHTABLE(nv_rs_uvm_cpu_dma_ht, 10)`) previously maintained in C.
pub const UVM_DMA_BUCKETS: usize = 1024;

/// One UVM CPU-page-to-GPU-DMA mapping record owned by [`UvmCpuDmaLedger`] (#142).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UvmCpuDmaRecord {
    pub cpu_ptr: usize,
    pub page: usize,
    pub gpu_id: u32,
    pub dev: usize,
    pub dma: u64,
}

/// Slot backing [`UvmCpuDmaLedger`], storing an intrusive 1-based next link for either
/// the active hash-bucket chain (when `occupied`) or the free-slot stack (when `!occupied`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UvmCpuDmaSlot {
    rec: UvmCpuDmaRecord,
    next: u32,
    occupied: bool,
}

impl UvmCpuDmaSlot {
    /// Builds a slot ready to be appended and linked via [`UvmCpuDmaLedger::link_appended`].
    pub const fn new_pending(rec: UvmCpuDmaRecord) -> Self {
        Self {
            rec,
            next: 0,
            occupied: false,
        }
    }
}

/// Pure `#![no_std]` O(1) hashed UVM CPU-to-DMA mapping registry replacing
/// `DEFINE_HASHTABLE(nv_rs_uvm_cpu_dma_ht, 10)` and `HLIST_HEAD(dead)` lists in
/// `kernel-open/nvidia/uvm_node.c` (#142).
///
/// Bucket heads and free-slot links use 1-based indices (`0` = empty) so an all-zero
/// instance in `.bss` is immediately valid with zero `.data` or stack footprint.
pub struct UvmCpuDmaLedger {
    buckets: [u32; UVM_DMA_BUCKETS],
    free_head: u32,
    live_count: usize,
}

impl Default for UvmCpuDmaLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl UvmCpuDmaLedger {
    pub const fn new() -> Self {
        Self {
            buckets: [0; UVM_DMA_BUCKETS],
            free_head: 0,
            live_count: 0,
        }
    }

    pub const fn live_count(&self) -> usize {
        self.live_count
    }

    #[inline]
    fn bucket_index(cpu_ptr: usize) -> usize {
        let raw = cpu_ptr as u64;
        let mixed = (raw >> 12) ^ raw;
        (mixed.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as usize
    }

    /// Looks up an existing DMA address for `(cpu_ptr, gpu_id)` in O(1) average time.
    pub fn find(&self, slots: &[UvmCpuDmaSlot], cpu_ptr: usize, gpu_id: u32) -> Option<u64> {
        if cpu_ptr == 0 {
            return None;
        }
        let mut cur = self.buckets[Self::bucket_index(cpu_ptr)];
        while cur != 0 {
            let idx = (cur - 1) as usize;
            let Some(slot) = slots.get(idx) else {
                break;
            };
            if slot.occupied && slot.rec.cpu_ptr == cpu_ptr && slot.rec.gpu_id == gpu_id {
                return Some(slot.rec.dma);
            }
            cur = slot.next;
        }
        None
    }

    /// Inserts `rec` into a recycled free slot in O(1) average time unless `(cpu_ptr, gpu_id)`
    /// is already mapped.
    ///
    /// Returns:
    /// - `Ok(())` when inserted into an existing free slot
    /// - `Err(Some(existing_dma))` if `(cpu_ptr, gpu_id)` is already mapped
    /// - `Err(None)` if `rec` has null pointers or no free slot is available (caller should
    ///   append `UvmCpuDmaSlot::new_pending(rec)` to its slab and call [`Self::link_appended`]).
    pub fn insert_reusing(
        &mut self,
        slots: &mut [UvmCpuDmaSlot],
        rec: UvmCpuDmaRecord,
    ) -> Result<(), Option<u64>> {
        if rec.cpu_ptr == 0 || rec.page == 0 || rec.dev == 0 {
            return Err(None);
        }
        if let Some(existing) = self.find(slots, rec.cpu_ptr, rec.gpu_id) {
            return Err(Some(existing));
        }
        if self.free_head == 0 {
            return Err(None);
        }
        let idx = (self.free_head - 1) as usize;
        if idx >= slots.len() {
            self.free_head = 0;
            return Err(None);
        }
        self.free_head = slots[idx].next;
        let bucket = Self::bucket_index(rec.cpu_ptr);
        slots[idx] = UvmCpuDmaSlot {
            rec,
            next: self.buckets[bucket],
            occupied: true,
        };
        self.buckets[bucket] = (idx as u32) + 1;
        self.live_count += 1;
        Ok(())
    }

    /// Links a freshly appended slot at `idx` into its hash bucket in O(1) time.
    /// Caller must have already verified via [`Self::insert_reusing`] that no duplicate exists
    /// and that `idx < u32::MAX as usize`.
    pub fn link_appended(&mut self, slots: &mut [UvmCpuDmaSlot], idx: usize) -> bool {
        if idx >= slots.len() || idx >= (u32::MAX as usize) {
            return false;
        }
        let cpu_ptr = slots[idx].rec.cpu_ptr;
        if cpu_ptr == 0 {
            return false;
        }
        let bucket = Self::bucket_index(cpu_ptr);
        slots[idx].next = self.buckets[bucket];
        slots[idx].occupied = true;
        self.buckets[bucket] = (idx as u32) + 1;
        self.live_count += 1;
        true
    }

    fn push_free(&mut self, slots: &mut [UvmCpuDmaSlot], idx: usize) {
        slots[idx].occupied = false;
        slots[idx].next = self.free_head;
        self.free_head = (idx as u32) + 1;
        self.live_count = self.live_count.saturating_sub(1);
    }

    /// Pops one mapping belonging to `cpu_ptr` in O(1) average time (called on page free).
    pub fn pop_for_cpu(
        &mut self,
        slots: &mut [UvmCpuDmaSlot],
        cpu_ptr: usize,
    ) -> Option<UvmCpuDmaRecord> {
        if cpu_ptr == 0 || self.live_count == 0 {
            return None;
        }
        let bucket = Self::bucket_index(cpu_ptr);
        let mut prev: u32 = 0;
        let mut cur = self.buckets[bucket];
        while cur != 0 {
            let idx = (cur - 1) as usize;
            let Some(slot) = slots.get(idx).copied() else {
                break;
            };
            if slot.occupied && slot.rec.cpu_ptr == cpu_ptr {
                if prev == 0 {
                    self.buckets[bucket] = slot.next;
                } else {
                    slots[(prev - 1) as usize].next = slot.next;
                }
                self.push_free(slots, idx);
                return Some(slot.rec);
            }
            prev = cur;
            cur = slot.next;
        }
        None
    }

    /// Detaches all mappings belonging to `dev` in a single O(UVM_DMA_BUCKETS + N) pass,
    /// returning the 1-based head of a caller-owned intrusive chain to drain via
    /// [`Self::pop_detached`] in O(1) per record without rescanning retained entries for
    /// other devices.
    pub fn detach_for_dev(&mut self, slots: &mut [UvmCpuDmaSlot], dev: usize) -> u32 {
        if dev == 0 || self.live_count == 0 {
            return 0;
        }
        let mut dead_head: u32 = 0;
        for bucket in 0..UVM_DMA_BUCKETS {
            let mut prev: u32 = 0;
            let mut cur = self.buckets[bucket];
            while cur != 0 {
                let idx = (cur - 1) as usize;
                let Some(slot) = slots.get(idx).copied() else {
                    break;
                };
                let next = slot.next;
                if slot.occupied && slot.rec.dev == dev {
                    if prev == 0 {
                        self.buckets[bucket] = next;
                    } else {
                        slots[(prev - 1) as usize].next = next;
                    }
                    slots[idx].occupied = false;
                    slots[idx].next = dead_head;
                    dead_head = cur;
                    self.live_count = self.live_count.saturating_sub(1);
                } else {
                    prev = cur;
                }
                cur = next;
            }
        }
        dead_head
    }

    /// Pops one record from a detached chain returned by [`Self::detach_for_dev`] in O(1)
    /// time and recycles its slot onto the free list.
    pub fn pop_detached(
        &mut self,
        slots: &mut [UvmCpuDmaSlot],
        dead_head: &mut u32,
    ) -> Option<UvmCpuDmaRecord> {
        let cur = *dead_head;
        if cur == 0 {
            return None;
        }
        let idx = (cur - 1) as usize;
        let Some(slot) = slots.get(idx).copied() else {
            *dead_head = 0;
            return None;
        };
        *dead_head = slot.next;
        slots[idx].occupied = false;
        slots[idx].next = self.free_head;
        self.free_head = cur;
        Some(slot.rec)
    }

    /// Pops any remaining mapping (called in a loop on UVM node exit).
    pub fn pop_any(&mut self, slots: &mut [UvmCpuDmaSlot]) -> Option<UvmCpuDmaRecord> {
        if self.live_count == 0 {
            return None;
        }
        for bucket in 0..UVM_DMA_BUCKETS {
            let head = self.buckets[bucket];
            if head != 0 {
                let idx = (head - 1) as usize;
                let Some(slot) = slots.get(idx).copied() else {
                    self.buckets[bucket] = 0;
                    continue;
                };
                self.buckets[bucket] = slot.next;
                self.push_free(slots, idx);
                if slot.occupied {
                    return Some(slot.rec);
                }
            }
        }
        None
    }

    /// Resets the hash index and free list when the backing slot slab is freed.
    #[inline(never)]
    pub fn reset(&mut self) {
        for b in self.buckets.iter_mut() {
            *b = core::hint::black_box(0);
        }
        self.free_head = 0;
        self.live_count = 0;
    }
}
