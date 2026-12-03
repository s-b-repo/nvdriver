//! Physical source3 metadata probe: original054392/059939/060125, GV100 PF.
//! Reads retain original alignment/order; bounded failures publish no list.
use super::{
    registers::RegisterIo,
    rom::{PromSelection, PROM_BASE},
    rom_descriptors::{Descriptor, Descriptors},
    rom_validate::SafetyError,
};
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Io(NvStatus),
    Unsupported(NvStatus),
    Bounds,
    NonProgressing,
    Capacity,
    InvalidData(u8),
}
impl From<SafetyError> for Error {
    fn from(value: SafetyError) -> Self {
        match value {
            SafetyError::Bounds => Self::Bounds,
            SafetyError::NonProgressing => Self::NonProgressing,
        }
    }
}
/// The actual selected GPIO+198 must exist; its GV100 callback057325 is true.
/// No reader is constructible without an admitted physical PROM selection.
pub struct Reader<'a, I> {
    selection: PromSelection,
    io: &'a mut I,
}
impl<'a, I: RegisterIo> Reader<'a, I> {
    pub fn new(selection: PromSelection, io: &'a mut I) -> Self {
        Self { selection, io }
    }
    /// Exact little-endian formatted accessor, with one/two aligned32 reads.
    pub fn read(&mut self, offset: u32, width: u32) -> Result<u32, Error> {
        if ![1, 2, 4].contains(&width) {
            return Err(Error::Bounds);
        }
        let aligned = offset & !3;
        let extent = (offset & 3) + width;
        let size = if extent > 4 { 8 } else { 4 };
        if (aligned as usize)
            .checked_add(size)
            .is_none_or(|n| n > self.selection.max_bytes())
        {
            return Err(Error::Bounds);
        }
        let low = self.io.read32(PROM_BASE + aligned).map_err(Error::Io)? as u64;
        let high = if extent > 4 {
            self.io.read32(PROM_BASE + aligned + 4).map_err(Error::Io)? as u64
        } else {
            0
        };
        let value = (low | (high << 32)) >> ((offset & 3) * 8);
        Ok((value
            & if width == 4 {
                u32::MAX as u64
            } else {
                (1u64 << (width * 8)) - 1
            }) as u32)
    }
    fn signature(&mut self, offset: u32) -> Result<bool, Error> {
        Ok([0xaa55, 0x4e56, 0xbb77].contains(&self.read(offset, 2)?))
    }
    /// Actual059939 always reads0,4,8, including non-NVGI images.
    /// Returned NVstatus is separate from OS/MMIO/safety errors.
    pub fn lookup_base(&mut self) -> Result<Result<u32, NvStatus>, Error> {
        let magic = self.read(0, 4)?;
        let header = self.read(4, 4)?;
        let pointer = self.read(8, 4)?;
        let mut base = 0;
        if magic == 0x4947564e {
            match (header >> 8) as u8 {
                1 | 2 => base = self.read(((header >> 16) & 0x7fff) + 4, 4)?,
                3 => {
                    let pointer = self.read(pointer & 0xfffff, 4)?;
                    if self.read(add(pointer, 0x1000)?, 4)? != 0x44524652 {
                        return Ok(Err(NvStatus(0x25)));
                    }
                    base = self.read(add(pointer, 0x1008)?, 4)?;
                }
                _ => return Ok(Err(NvStatus::NOT_SUPPORTED)),
            }
            if base & 3 != 0 {
                return Ok(Err(NvStatus(0x1e)));
            }
        }
        Ok(Ok(base))
    }
    /// Original constructor's separate header check after the size probe.
    pub fn copy_base(&mut self) -> Result<Option<u32>, Error> {
        if self.signature(0)? {
            return Ok(Some(0));
        }
        let base = match self.lookup_base()? {
            Ok(n) => n,
            Err(source) => {
                crate::note::dropped("src/nvidia/src/gpu/rom_prom.rs:100", source);
                return Ok(None);
            }
        };
        Ok(self.signature(base)?.then_some(base))
    }
    fn npde(&mut self, header: u32, blocks: u32, mut last: u8) -> Result<(u32, u8, u8), Error> {
        let relative = self.read(add(header, 0xa)?, 2)?;
        let extension = add(add(header, relative)?, 0xf)? & !0xf;
        if self.read(extension, 4)? != 0x4544504e
            || ![0x100, 0x101].contains(&self.read(add(extension, 4)?, 2)?)
        {
            return Ok((blocks, last, 0));
        }
        let length = self.read(add(extension, 6)?, 2)?;
        let next = self.read(add(extension, 8)?, 2)?;
        let mut flags = 0;
        if length < 0xb {
            if next < blocks {
                last = 0
            }
        } else {
            last = (self.read(add(extension, 0xa)?, 1)? >> 7) as u8;
            if length != 0xb {
                flags = self.read(add(extension, 0xb)?, 1)? as u8
            }
        }
        Ok((next, last, flags))
    }
    /// Fresh list only. Caller must implement existing-list/GPU921 bypass
    /// before calling. Selected VBIOS168=060195 is false on this binding.
    pub fn descriptors<const N: usize>(&mut self) -> Result<Descriptors<N>, Error> {
        let mut base = 0;
        if !self.signature(0)? {
            let valid = match self.lookup_base()? {
                Ok(value) => {
                    base = value;
                    self.signature(base)?
                }
                Err(source) => {
                    crate::note::dropped("src/nvidia/src/gpu/rom_prom.rs:138", source);
                    false
                }
            };
            if !valid {
                // Original error path still performs these metadata reads.
                let relative = self.read(add(base, 0x18)?, 2)?;
                let header = add(base, relative)?;
                self.read(header, 4)?;
                self.read(add(header, 0x10)?, 2)?;
                return Err(Error::InvalidData(0x24));
            }
        }
        let mut result = Descriptors {
            image_base: base,
            entries: [Descriptor::default(); N],
            count: 0,
        };
        let mut offset = base;
        let mut checksummed_end = 0;
        let mut relative = self.read(add(offset, 0x18)?, 2)?;
        let mut header = add(offset, relative)?;
        if ![0x52494350, 0x5344504e, 0x53494752].contains(&self.read(header, 4)?) {
            self.read(add(header, 0x10)?, 2)?;
            return Err(Error::InvalidData(0x26));
        }
        self.read(add(header, 0x10)?, 2)?; // initial image size, even though168=false
        loop {
            let blocks = self.read(add(header, 0x10)?, 2)?;
            let last = (self.read(add(header, 0x15)?, 1)? >> 7) as u8;
            let (next_blocks, last, npde_flags) = self.npde(header, blocks, last)?;
            let code_type = self.read(add(header, 0x14)?, 1)? as u8;
            if code_type != 3 && npde_flags & 4 == 0 && checksummed_end <= offset {
                let end = add(offset, blocks * 512)?;
                let mut at = offset;
                let mut sum = 0u8;
                while at < end {
                    let word = self.read(at, 4)?;
                    for b in word.to_le_bytes() {
                        sum = sum.wrapping_add(b)
                    }
                    at = add(at, 4)?;
                }
                if sum != 0 {
                    return Err(Error::InvalidData(0x27));
                }
                checksummed_end = end;
            }
            if result.count == N {
                return Err(Error::Capacity);
            }
            let mut extension = add(relative, self.read(add(header, 0xa)?, 2)?)?;
            if self.read(add(header, 0x14)?, 1)? == 0x70 {
                let fallback = self.read(add(offset, 0x16)?, 2)?;
                if self.read(add(offset, extension)?, 4)? != 0x4e425349 {
                    extension = fallback;
                    if self.read(add(offset, extension)?, 4)? != 0x4e425349 {
                        return Err(Error::InvalidData(0x28));
                    }
                }
            }
            result.entries[result.count] = Descriptor {
                relative_offset: offset - base,
                bytes: next_blocks * 512,
                extension_offset: extension,
                code_type,
            };
            result.count += 1;
            if last != 0 {
                return Ok(result);
            }
            let next = add(offset, next_blocks * 512)?;
            if next <= offset {
                return Err(Error::NonProgressing);
            }
            offset = next;
            relative = self.read(add(offset, 0x18)?, 2)?;
            header = add(offset, relative)?;
            if ![0x52494350, 0x5344504e, 0x53494752].contains(&self.read(header, 4)?) {
                return Err(Error::InvalidData(0x26));
            }
        }
    }
}
fn add(a: u32, b: u32) -> Result<u32, Error> {
    a.checked_add(b).ok_or(Error::Bounds)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;
    struct Io {
        reads: Vec<u32>,
    }
    impl RegisterIo for Io {
        fn read32(&mut self, offset: u32) -> Result<u32, NvStatus> {
            self.reads.push(offset);
            Ok(if offset == PROM_BASE {
                0x44332211
            } else {
                0x88776655
            })
        }
        fn write32(&mut self, _: u32, _: u32) -> Result<(), NvStatus> {
            panic!("no writes")
        }
    }
    #[test]
    fn formatted_access_crossing_and_bounds_do_not_invent_narrow_mmio() {
        let selection =
            PromSelection::select(0x14, 0, crate::gpu::RuntimeVariant::PfMonolithic).unwrap();
        for width in [1, 2, 4] {
            for offset in 0..4 {
                let mut io = Io { reads: Vec::new() };
                let result = Reader::new(selection, &mut io).read(offset, width).unwrap();
                let bytes = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
                let expected = bytes[offset as usize..(offset + width) as usize]
                    .iter()
                    .enumerate()
                    .fold(0u32, |sum, (i, b)| sum | (*b as u32) << (8 * i));
                assert_eq!(result, expected);
                assert_eq!(
                    io.reads,
                    if offset + width > 4 {
                        std::vec![PROM_BASE, PROM_BASE + 4]
                    } else {
                        std::vec![PROM_BASE]
                    }
                );
            }
        }
        let mut io = Io { reads: Vec::new() };
        for (offset, width) in [(u32::MAX, 4), (0x7ffff, 2), (0, 3)] {
            assert_eq!(
                Reader::new(selection, &mut io).read(offset, width),
                Err(Error::Bounds)
            );
        }
        assert!(io.reads.is_empty());
    }
}
