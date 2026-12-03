//! Exact selected GV100 _nv031156 access validator; GPU+0x2c8 binds
//! _nv031157 (return0), proven by the original HAL binder at chip index0x23 / PF monolithic RMindex2 (reaffirmed from prior RM0).
use super::LoadIo;
use nv_rs_abi::NvStatus;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciAddress {
    pub domain: u32,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
}
pub struct AccessInputs {
    pub gpu_908: u32,
    pub gpu_90c: bool,
    pub gpu_915: bool,
    pub gpu_917: bool,
    pub gpu_918: u16,
    pub gpu_926: bool,
    pub gpu_949: bool,
    pub gpu_963: bool,
    pub gpu_69e4: u32,
    pub peer_2430_100: bool,
    pub pci: PciAddress,
}
impl AccessInputs {
    /// Decode bounded original-layout snapshots; a non-null original peer slot
    /// requires its provided snapshot, never a fabricated false property.
    pub fn decode_original_layout(gpu: &[u8], peer_2430: Option<&[u8]>) -> Result<Self, NvStatus> {
        fn byte(b: &[u8], o: usize) -> Result<u8, NvStatus> {
            b.get(o).copied().ok_or(NvStatus::INVALID_ARGUMENT)
        }
        fn bytes<const N: usize>(b: &[u8], o: usize) -> Result<[u8; N], NvStatus> {
            b.get(o..o + N)
                .ok_or(NvStatus::INVALID_ARGUMENT)?
                .try_into()
                .map_err(|source| {
                    crate::note::mapped(
                        "src/nvidia/src/gpu/gv100_access.rs:36",
                        NvStatus::INVALID_ARGUMENT,
                        source,
                    )
                })
        }
        let address = u64::from_le_bytes(bytes(gpu, 0xd70)?);
        let peer = u64::from_le_bytes(bytes(gpu, 0x2430)?);
        Ok(Self {
            gpu_908: u32::from_le_bytes(bytes(gpu, 0x908)?),
            gpu_90c: byte(gpu, 0x90c)? != 0,
            gpu_915: byte(gpu, 0x915)? != 0,
            gpu_917: byte(gpu, 0x917)? != 0,
            gpu_918: u16::from_le_bytes(bytes(gpu, 0x918)?),
            gpu_926: byte(gpu, 0x926)? != 0,
            gpu_949: byte(gpu, 0x949)? != 0,
            gpu_963: byte(gpu, 0x963)? != 0,
            gpu_69e4: u32::from_le_bytes(bytes(gpu, 0x69e4)?),
            peer_2430_100: if peer == 0 {
                false
            } else {
                byte(peer_2430.ok_or(NvStatus::INVALID_ARGUMENT)?, 0x100)? != 0
            },
            pci: PciAddress {
                domain: (address >> 32) as u32,
                bus: (address >> 8) as u8,
                slot: address as u8,
                function: 0,
            },
        })
    }
}
/// Software validation does not establish PCI ownership, map registers, or
/// override checked RegisterIo policy. Original status f/10/11 remains distinct
/// from an unavailable OS PCI lookup returned as outer Err.
pub fn validate<B: LoadIo>(io: &mut B, p: &AccessInputs) -> Result<NvStatus, NvStatus> {
    if p.gpu_917 || p.gpu_918 != 0 || p.gpu_926 {
        return Ok(NvStatus(0x10));
    }
    if !p.gpu_915 {
        return Ok(NvStatus(0xf));
    }
    // Selected GV100 hook _nv031157 returns0: no register check is omitted.
    if p.gpu_908 & 0xffff00 == 0 || p.gpu_69e4 == 1 {
        return Ok(NvStatus::OK);
    }
    if p.gpu_69e4 == 3 && io.pci_function_present(p.pci)? {
        return Ok(NvStatus::OK);
    }
    Ok(if p.gpu_963 || p.peer_2430_100 || p.gpu_949 || p.gpu_90c {
        NvStatus::OK
    } else {
        NvStatus(0x11)
    })
}
