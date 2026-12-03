//! GV100 host TLB method encoding and shared-management root-control wire shape.
//! Encoding does not install a root, submit a push or observe GPU completion.
//! Volta inherits Pascal's tlb_invalidate_all in exact580 UVM HAL dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unaligned,
    AddressWidth,
    Depth,
    BufferTooSmall,
    Overflow,
    InvalidEntries,
    InvalidFlags,
    InvalidLength,
    NotSupported,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdbAperture {
    Video,
    SystemCoherent,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Membar {
    None,
    Gpu,
    System,
}
const MEM_OP_HEADER: u32 = 0x2004_000a; // Increment4methods from0x28,hostsubchannel0.
fn membar_words(kind: Membar) -> [u32; 5] {
    [
        MEM_OP_HEADER,
        0,
        0,
        if kind == Membar::Gpu { 1 } else { 0 },
        5 << 27,
    ]
}
/// Encodes invalidate plus the exact post-invalidate membar sequence. The hshub
/// count is a GPU property, not a guessed constant. Caller must obtain it from
/// the selected HAL. Buffer capacity is validated before any output mutation.
pub fn encode_tlb_invalidate_all(
    pdb_dma: u64,
    aperture: PdbAperture,
    depth: u8,
    membar: Membar,
    hshub_gpu_membars: u32,
    out: &mut [u32],
) -> Result<usize, Error> {
    if pdb_dma & 4095 != 0 {
        return Err(Error::Unaligned);
    }
    if pdb_dma >> 59 != 0 {
        return Err(Error::AddressWidth);
    }
    if depth >= 5 {
        return Err(Error::Depth);
    }
    let barriers = if membar == Membar::None {
        0
    } else {
        usize::try_from(hshub_gpu_membars)
            .map_err(|source| {
                crate::note::translated("src/nvidia/src/mmu/gv100.rs:61", Error::Overflow, source)
            })?
            .checked_add(1)
            .ok_or(Error::Overflow)?
    };
    let words = barriers
        .checked_add(1)
        .and_then(|n| n.checked_mul(5))
        .ok_or(Error::Overflow)?;
    if out.len() < words {
        return Err(Error::BufferTooSmall);
    }
    let address = pdb_dma >> 12;
    let low = (address as u32) & 0x000f_ffff;
    let hi = (address >> 20) as u32;
    let c = (low << 12)
        | ((5 - u32::from(depth)) << 7)
        | if aperture == PdbAperture::SystemCoherent {
            2 << 10
        } else {
            0
        }
        | if membar != Membar::None { 1 << 5 } else { 0 };
    out[..5].copy_from_slice(&[MEM_OP_HEADER, 0, 0, c, (9 << 27) | hi]);
    if membar != Membar::None {
        for i in 0..hshub_gpu_membars as usize {
            out[(i + 1) * 5..(i + 2) * 5].copy_from_slice(&membar_words(Membar::Gpu));
        }
        out[words - 5..words].copy_from_slice(&membar_words(membar));
    }
    Ok(words)
}
/// Original0x80181332-byte control. `physical_address` is the original RM
/// physical-aperture input, not interchangeable with Linux's DMA/IOMMU address.
/// The standalone RM backend must perform its own descriptor/address ownership
/// conversion and update all affected channels while idle/unscheduled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetPageDirectory {
    pub physical_address: u64,
    pub entries: u32,
    pub flags: u32,
    pub va_space: u32,
    pub channel: u32,
    pub subdevice: u32,
    pub pasid: u32,
}
impl SetPageDirectory {
    pub const COMMAND: u32 = 0x0080_1813;
    pub fn encode(self, out: &mut [u8]) -> Result<(), Error> {
        if out.len() != 32 {
            return Err(Error::InvalidLength);
        }
        if self.entries == 0 {
            return Err(Error::InvalidEntries);
        }
        if self.flags & 3 == 3 || self.flags & !0x3f != 0 {
            return Err(Error::InvalidFlags);
        }
        if self.physical_address & 4095 != 0 {
            return Err(Error::Unaligned);
        }
        out[..8].copy_from_slice(&self.physical_address.to_le_bytes());
        for (i, value) in [
            self.entries,
            self.flags,
            self.va_space,
            self.channel,
            self.subdevice,
            self.pasid,
        ]
        .iter()
        .enumerate()
        {
            out[8 + i * 4..12 + i * 4].copy_from_slice(&value.to_le_bytes());
        }
        Ok(())
    }
    /// Exact nvGpuOpsSetPageDirectory wrapper: ALL_CHANNELS is set, channel0,
    /// subDeviceId is original zero-based subdevice index+1.
    pub fn for_all_channels(
        physical_address: u64,
        entries: u32,
        video: bool,
        va_space: u32,
        subdevice_index: u32,
        pasid: u32,
    ) -> Result<Self, Error> {
        let subdevice = subdevice_index.checked_add(1).ok_or(Error::Overflow)?;
        if entries == 0 {
            return Err(Error::InvalidEntries);
        }
        if physical_address & 4095 != 0 {
            return Err(Error::Unaligned);
        }
        Ok(Self {
            physical_address,
            entries,
            flags: 8 | u32::from(!video),
            va_space,
            channel: 0,
            subdevice,
            pasid,
        })
    }
}
/// A real installed address space/channel backend is mandatory. None of these
/// methods has a success default. A submitted push alone is not completion.
pub trait RootBackend {
    type Submission;
    fn quiesce_channels(&mut self, va_space: u32) -> Result<(), Error>;
    fn preserve_internal_root_entries(&mut self, request: &SetPageDirectory) -> Result<(), Error>;
    fn migrate_root_and_update_channel_instances(
        &mut self,
        request: &SetPageDirectory,
    ) -> Result<(), Error>;
    fn submit_tlb_methods(&mut self, words: &[u32]) -> Result<Self::Submission, Error>;
    fn wait_for_completion(&mut self, submission: &mut Self::Submission) -> Result<(), Error>;
}
/// Retains a submitted operation across a failed completion wait. Dropping this
/// value never constitutes completion and must not authorize freeing page tables.
#[must_use = "submission must be waited or retained; a method buffer is not completion"]
pub struct PendingTlb<B: RootBackend> {
    submission: B::Submission,
    completed: bool,
}
impl<B: RootBackend> PendingTlb<B> {
    /// Submits already encoded methods through a real channel backend. The
    /// backend owns validation of channel/device identity and GPU VA mappings.
    pub fn submit(backend: &mut B, words: &[u32]) -> Result<Self, Error> {
        Ok(Self {
            submission: backend.submit_tlb_methods(words)?,
            completed: false,
        })
    }
    pub fn wait(&mut self, backend: &mut B) -> Result<(), Error> {
        if !self.completed {
            backend.wait_for_completion(&mut self.submission)?;
            self.completed = true;
        }
        Ok(())
    }
    pub fn is_completed(&self) -> bool {
        self.completed
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    mod oracle {
        include!("tlb_oracle_vectors.rs");
    }
    #[test]
    fn exact_shipped_c_method_vectors() {
        for &(address, aperture, depth, membar, hshub, expected) in oracle::VECTORS {
            let aperture = if aperture == 0 {
                PdbAperture::Video
            } else {
                PdbAperture::SystemCoherent
            };
            let membar = match membar {
                0 => Membar::None,
                1 => Membar::Gpu,
                _ => Membar::System,
            };
            let mut actual = [0u32; 20];
            let count =
                encode_tlb_invalidate_all(address, aperture, depth, membar, hshub, &mut actual)
                    .unwrap();
            assert_eq!(
                &actual[..count],
                expected,
                "address={address:#x}, depth={depth}"
            );
        }
    }
    #[test]
    fn failed_completion_retains_submission_and_never_marks_complete() {
        struct Backend {
            waits: u32,
            submits: u32,
        }
        impl RootBackend for Backend {
            type Submission = u32;
            fn quiesce_channels(&mut self, _: u32) -> Result<(), Error> {
                Err(Error::NotSupported)
            }
            fn preserve_internal_root_entries(
                &mut self,
                _: &SetPageDirectory,
            ) -> Result<(), Error> {
                Err(Error::NotSupported)
            }
            fn migrate_root_and_update_channel_instances(
                &mut self,
                _: &SetPageDirectory,
            ) -> Result<(), Error> {
                Err(Error::NotSupported)
            }
            fn submit_tlb_methods(&mut self, _: &[u32]) -> Result<u32, Error> {
                self.submits += 1;
                Ok(7)
            }
            fn wait_for_completion(&mut self, token: &mut u32) -> Result<(), Error> {
                assert_eq!(*token, 7);
                self.waits += 1;
                if self.waits == 1 {
                    Err(Error::NotSupported)
                } else {
                    Ok(())
                }
            }
        }
        let mut backend = Backend {
            waits: 0,
            submits: 0,
        };
        let mut pending = PendingTlb::submit(&mut backend, &[0]).unwrap();
        assert!(!pending.is_completed());
        assert_eq!(pending.wait(&mut backend), Err(Error::NotSupported));
        assert!(!pending.is_completed());
        pending.wait(&mut backend).unwrap();
        assert!(pending.is_completed());
        pending.wait(&mut backend).unwrap();
        assert_eq!((backend.submits, backend.waits), (1, 2));
    }
    #[test]
    fn none_membar_has_no_false_completion_words() {
        let mut out = [0; 5];
        assert_eq!(
            encode_tlb_invalidate_all(
                0x12345000,
                PdbAperture::SystemCoherent,
                0,
                Membar::None,
                u32::MAX,
                &mut out
            ),
            Ok(5)
        );
        assert_eq!(out, [0x2004000a, 0, 0, 0x12345a80, 0x48000000]);
    }
    #[test]
    fn barriers_and_ack_change_with_gpu_property() {
        let mut out = [0; 20];
        assert_eq!(
            encode_tlb_invalidate_all(0, PdbAperture::Video, 4, Membar::System, 2, &mut out),
            Ok(20)
        );
        assert_eq!(out[3], 0xa0);
        assert_eq!(&out[5..10], &membar_words(Membar::Gpu));
        assert_eq!(&out[10..15], &membar_words(Membar::Gpu));
        assert_eq!(&out[15..20], &membar_words(Membar::System));
    }
    #[test]
    fn invalid_commands_do_not_mutate_output() {
        let mut out = [0xabababab; 5];
        let old = out;
        for (a, d) in [(1, 0), (1 << 59, 0), (0, 5)] {
            assert!(
                encode_tlb_invalidate_all(a, PdbAperture::Video, d, Membar::None, 0, &mut out)
                    .is_err()
            );
            assert_eq!(out, old);
        }
        assert_eq!(
            encode_tlb_invalidate_all(0, PdbAperture::Video, 0, Membar::Gpu, 0, &mut out),
            Err(Error::BufferTooSmall)
        );
        assert_eq!(out, old);
    }
    #[test]
    fn root_control_matches_explicit_wrapper_fields() {
        let r = SetPageDirectory::for_all_channels(0x12345000, 4, false, 7, 2, 19).unwrap();
        let mut bytes = [0; 32];
        r.encode(&mut bytes).unwrap();
        assert_eq!(crate::le::u32(&bytes, 12), 9);
        assert_eq!(&bytes[20..24], &0u32.to_le_bytes());
        assert_eq!(&bytes[24..28], &3u32.to_le_bytes());
        assert_eq!(&bytes[28..32], &19u32.to_le_bytes());
    }
}
