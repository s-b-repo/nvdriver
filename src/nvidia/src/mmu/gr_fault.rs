//! Original selected GR unicast-context MMU fault metadata, not GR reset.
use super::fault_decode::Parsed;
use crate::gpu::timeout::GpuId;
use nv_rs_abi::NvStatus;
/// _nv040797rm, the selected KernelGmmu+0x428 packet-to-fault-info projection.
/// Replayable-enable bit is not copied; replayable bit7 is copied separately.
pub fn fault_info(p: &Parsed) -> u32 {
    (p.fault_type & 31)
        | ((p.client & 127) << 8)
        | ((p.access_type & 15) << 16)
        | ((p.client_type & 1) << 20)
        | ((p.gpc & 31) << 24)
        | (((u32::from(p.flags) >> 2) & 1) << 7)
        | (((u32::from(p.flags) >> 1) & 1) << 29)
        | (u32::from(p.flags) << 31)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub address: u64,
    pub fault_type: u32,
    pub access_type: u32,
}
/// Original unicast fields+0x598..0x5e8: latest valid/info, four16-byte slots,
/// head and tail. One slot distinguishes full/empty, so three records are live.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct History {
    valid: bool,
    info: u32,
    entries: [Entry; 4],
    head: u8,
    tail: u8,
}
impl History {
    pub fn from_bytes(bytes: &[u8; 80]) -> Result<Self, NvStatus> {
        let head = crate::le::u32(bytes, 72);
        let tail = crate::le::u32(bytes, 76);
        if head >= 4 || tail >= 4 || bytes[0] > 1 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut entries = [Entry::default(); 4];
        for (i, e) in entries.iter_mut().enumerate() {
            let at = 8 + i * 16;
            e.address = crate::le::u64(bytes, at);
            e.fault_type = crate::le::u32(bytes, at + 8);
            e.access_type = crate::le::u32(bytes, at + 12);
        }
        Ok(Self {
            valid: bytes[0] != 0,
            info: crate::le::u32(bytes, 4),
            entries,
            head: head as u8,
            tail: tail as u8,
        })
    }
    pub fn to_bytes(&self) -> [u8; 80] {
        let mut out = [0; 80];
        out[0] = u8::from(self.valid);
        out[4..8].copy_from_slice(&self.info.to_le_bytes());
        for (i, e) in self.entries.iter().enumerate() {
            let at = 8 + i * 16;
            out[at..at + 8].copy_from_slice(&e.address.to_le_bytes());
            out[at + 8..at + 12].copy_from_slice(&e.fault_type.to_le_bytes());
            out[at + 12..at + 16].copy_from_slice(&e.access_type.to_le_bytes());
        }
        out[72..76].copy_from_slice(&u32::from(self.head).to_le_bytes());
        out[76..80].copy_from_slice(&u32::from(self.tail).to_le_bytes());
        out
    }
    /// Exact _nv041138 mutation, after actual unicast lookup succeeds. Safe state
    /// always has valid indices; malformed imported snapshots are rejected first.
    pub fn record(&mut self, p: &Parsed) {
        self.valid = true;
        self.info = fault_info(p);
        self.entries[self.head as usize] = Entry {
            address: p.address,
            fault_type: p.fault_type,
            access_type: p.access_type,
        };
        self.head = (self.head + 1) & 3;
        if self.head == self.tail {
            self.tail = (self.tail + 1) & 3;
        }
    }
    pub fn latest_info(&self) -> Option<u32> {
        self.valid.then_some(self.info)
    }
    pub fn len(&self) -> usize {
        ((self.head + 4 - self.tail) & 3) as usize
    }
    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }
    pub fn entry(&self, index: usize) -> Option<&Entry> {
        if index < self.len() {
            Some(&self.entries[(usize::from(self.tail) + index) & 3])
        } else {
            None
        }
    }
}
/// Owns the actual per-GPU unicast-context resource G and its Rust fault fields.
/// Integration must bind G from the real channel user/context handles and GPU
/// index (original041110/041124), with original selection and locks held.
/// Creating this software object does not allocate/bind an executable GR context.
pub struct Context<G> {
    gpu: GpuId,
    resources: G,
    history: History,
}
impl<G> Context<G> {
    pub fn new(gpu: GpuId, resources: G, history: History) -> Self {
        Self {
            gpu,
            resources,
            history,
        }
    }
    pub fn gpu(&self) -> GpuId {
        self.gpu
    }
    pub fn history(&self) -> &History {
        &self.history
    }
    pub fn resources(&mut self) -> &mut G {
        &mut self.resources
    }
    pub(super) fn record(&mut self, p: &Parsed) {
        self.history.record(p);
    }
}
/// Resource object registered in the real per-channel instance registry. An
/// absent context stays absent; no default context or recovery success is made.
pub struct Runtime<R, G> {
    pub channel: R,
    pub gr: Option<Context<G>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    NonGraphics,
    NonGpc,
    Recorded,
}
#[cfg(test)]
#[path = "gr_fault_tests.rs"]
mod tests;
