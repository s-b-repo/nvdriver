//! GV100 BAR0 bootstrap access for the legacy PMU's protected-aware DMEM port.
use super::{
    pmu_command_memory::CommandMemory,
    pmu_init::{DmemInitIo, Error, Init, Receiver, MAX_FRAME},
    registers::RegisterIo,
};
use nv_rs_abi::NvStatus;

pub(super) const MESSAGE_HEAD: u32 = 0x10a4c8;
pub(super) const MESSAGE_TAIL: u32 = 0x10a4cc;
const DMEM_BOUNDARY: u32 = 0x10a268;
const DMEM_CONTROL: u32 = 0x10a1c0;
const DMEM_DATA: u32 = 0x10a1c4;
const AUTO_WRITE: u32 = 1 << 24;
const AUTO_READ: u32 = 1 << 25;
const PROTECTED: u32 = 1 << 28;
const PORT_ERROR: u32 = 0xe000_0000;
const INVALID_ARGUMENT: NvStatus = NvStatus(0x1f);
const TRANSFER_ERROR: NvStatus = NvStatus(0x3f);

fn open_port(
    registers: &mut impl RegisterIo,
    offset: u32,
    length: usize,
    increment: u32,
) -> Result<bool, NvStatus> {
    let length = u32::try_from(length).map_err(|source| {
        crate::note::translated(
            "src/nvidia/src/gpu/pmu_dmem.rs:27",
            INVALID_ARGUMENT,
            source,
        )
    })?;
    let end = offset.checked_add(length).ok_or(INVALID_ARGUMENT)?;
    if offset & 3 != 0 || length == 0 || end > 0x10000 {
        return Err(INVALID_ARGUMENT);
    }
    let boundary = registers.read32(DMEM_BOUNDARY)? << 8;
    if offset < boundary && boundary < end {
        return Err(INVALID_ARGUMENT);
    }
    let protected = offset >= boundary;
    let mode = if protected { PROTECTED } else { 0 };
    registers.write32(DMEM_CONTROL, offset | increment | mode)?;
    Ok(protected)
}

fn check_port(registers: &mut impl RegisterIo, protected: bool) -> Result<(), NvStatus> {
    if protected && registers.read32(DMEM_CONTROL)? & PORT_ERROR != 0 {
        return Err(TRANSFER_ERROR);
    }
    Ok(())
}

/// Stage a command in its retained DMEM allocation. This does not publish a
/// queue cursor. The caller owns the transport lock and retains the reservation
/// until the queue transaction is resolved, even after a partial write.
pub fn write_command(
    registers: &mut impl RegisterIo,
    memory: &CommandMemory,
    offset: u32,
    bytes: &[u8],
) -> Result<(), NvStatus> {
    if !memory.contains_command(offset, bytes.len()) {
        return Err(INVALID_ARGUMENT);
    }
    write_dmem(registers, offset, bytes)
}

pub(super) fn write_dmem(
    registers: &mut impl RegisterIo,
    offset: u32,
    bytes: &[u8],
) -> Result<(), NvStatus> {
    let protected = open_port(registers, offset, bytes.len(), AUTO_WRITE)?;
    let (words, tail) = bytes.as_chunks::<4>();
    for word in words {
        registers.write32(DMEM_DATA, u32::from_le_bytes(*word))?;
        check_port(registers, protected)?;
    }
    if !tail.is_empty() {
        // The data read in auto-write mode leaves the address positioned at
        // this same word. Preserve the unrelated upper bytes of that word.
        let mut word = registers.read32(DMEM_DATA)?.to_le_bytes();
        check_port(registers, protected)?;
        // Bytewise: a kernel build cannot call the compiler's copy routine.
        for (byte, value) in word.iter_mut().zip(tail) {
            *byte = core::hint::black_box(*value);
        }
        registers.write32(DMEM_DATA, u32::from_le_bytes(word))?;
        check_port(registers, protected)?;
    }
    Ok(())
}

struct BootstrapPort<'a, R>(&'a mut R);

pub(super) fn read_dmem(
    registers: &mut impl RegisterIo,
    offset: u32,
    bytes: &mut [u8],
) -> Result<(), NvStatus> {
    let protected = open_port(registers, offset, bytes.len(), AUTO_READ)?;
    for chunk in bytes.chunks_mut(4) {
        let word = registers.read32(DMEM_DATA)?.to_le_bytes();
        match <&mut [u8; 4]>::try_from(&mut *chunk) {
            Ok(full_word) => *full_word = word,
            // The short tail is written byte-wise below; a failed conversion is
            // the tail case, not a malformed transfer.
            Err(source) => crate::note::dropped("src/nvidia/src/gpu/pmu_dmem.rs:106", source),
        }
        check_port(registers, protected)?;
        if chunk.len() != 4 {
            for (byte, value) in chunk.iter_mut().zip(word) {
                *byte = value;
            }
        }
    }
    Ok(())
}

pub(super) fn read_command(
    registers: &mut impl RegisterIo,
    memory: &CommandMemory,
    offset: u32,
    bytes: &mut [u8],
) -> Result<(), NvStatus> {
    if !memory.contains_command(offset, bytes.len()) {
        return Err(INVALID_ARGUMENT);
    }
    read_dmem(registers, offset, bytes)
}

impl<R: RegisterIo> DmemInitIo for BootstrapPort<'_, R> {
    fn read_tail(&mut self) -> Result<u32, NvStatus> {
        self.0.read32(MESSAGE_TAIL)
    }

    fn read_dmem(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), NvStatus> {
        read_dmem(self.0, offset, bytes)
    }

    fn publish_tail(&mut self, tail: u32) -> Result<(), NvStatus> {
        self.0.write32(MESSAGE_TAIL, tail)
    }
}

/// Call with the admitted direct GV100 host-RM DMEM route, port zero,
/// exclusive port access, and an actual pending bootstrap message. The owner
/// establishes the Falcon's extended DMEM mode and live BAR0/D0 prerequisite.
pub fn receive_init(
    receiver: &mut Receiver,
    registers: &mut impl RegisterIo,
    dmem_bytes: u32,
    scratch: &mut [u8; MAX_FRAME],
) -> Result<Init, Error> {
    receiver.receive(&mut BootstrapPort(registers), dmem_bytes, scratch)
}

/// Snapshot the DMEM message queue after closing the active read transaction.
pub fn messages_queued(registers: &mut impl RegisterIo) -> Result<bool, NvStatus> {
    let head = registers.read32(MESSAGE_HEAD)?;
    let tail = registers.read32(MESSAGE_TAIL)?;
    Ok(head != tail)
}

#[cfg(test)]
#[path = "pmu_dmem_tests.rs"]
mod tests;
