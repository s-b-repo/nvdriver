//! Safe dispatch over buffers already copied and authorized by the OS adapter.
//!
//! Raw userspace addresses are never dereferenced here. The adapter must enforce
//! device-node, file-owner and caller security rules before providing buffers.
//! Backend callbacks must enforce client/object ownership and command permissions.
use crate::resources;
use nv_rs_abi::{
    NvStatus, RmAlloc, RmControl, RmFree, Wire, WireError, RM_ALLOC_IOCTL, RM_CONTROL_IOCTL,
    RM_FREE_IOCTL,
};

pub const RM_ALLOC_LEGACY_IOCTL: u32 = 0xc020462b;
/// NVOS21 (32-byte wrapper) and NVOS64 (48-byte wrapper) are separate formats,
/// not a native/compat distinction. Both are used unchanged on i386/x86_64.
pub fn decode_alloc(top: &[u8]) -> Result<RmAlloc, TransportError> {
    if top.len() == 48 {
        return Ok(RmAlloc::decode(top)?);
    }
    if top.len() != 32 {
        return Err(TransportError::TopLength {
            expected: 48,
            actual: top.len(),
        });
    }
    let mut expanded = [0u8; 48];
    expanded[..24].copy_from_slice(&top[..24]);
    expanded[32..36].copy_from_slice(&top[24..28]);
    expanded[40..44].copy_from_slice(&top[28..32]);
    Ok(RmAlloc::decode(&expanded)?)
}
pub trait RmBackend {
    /// Read-only validation before the OS adapter follows nested user pointers.
    /// Some(status) completes the request; None requires copied parameters.
    fn control_preflight(&mut self, _: &RmControl) -> Option<NvStatus> {
        None
    }
    fn allocate(&mut self, request: &mut RmAlloc, params: &mut [u8]) -> NvStatus;
    fn free(&mut self, request: &mut RmFree) -> NvStatus;
    fn control(&mut self, request: &mut RmControl, params: &mut [u8]) -> NvStatus;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    UnsupportedRequest,
    TopLength { expected: usize, actual: usize },
    NestedLength { expected: usize, actual: usize },
    MissingNested,
    UnexpectedNested,
    PointerOverflow,
}
impl From<WireError> for TransportError {
    fn from(value: WireError) -> Self {
        match value {
            WireError::Length { expected, actual } => Self::TopLength { expected, actual },
        }
    }
}
fn top_length(top: &[u8], expected: usize) -> Result<(), TransportError> {
    if top.len() != expected {
        Err(TransportError::TopLength {
            expected,
            actual: top.len(),
        })
    } else {
        Ok(())
    }
}
fn parameters(
    pointer: u64,
    expected: usize,
    nested: Option<&mut [u8]>,
) -> Result<&mut [u8], TransportError> {
    let length = u64::try_from(expected).map_err(|source| {
        crate::note::translated(
            "src/nvidia/src/transport.rs:72",
            TransportError::PointerOverflow,
            source,
        )
    })?;
    if expected != 0 && pointer.checked_add(length).is_none() {
        return Err(TransportError::PointerOverflow);
    }
    match nested {
        Some(bytes) if bytes.len() != expected => Err(TransportError::NestedLength {
            expected,
            actual: bytes.len(),
        }),
        Some(bytes) if pointer == 0 && !bytes.is_empty() => Err(TransportError::UnexpectedNested),
        Some(bytes) => Ok(bytes),
        None if expected == 0 => Ok(&mut []),
        None => Err(TransportError::MissingNested),
    }
}
/// NULL commands bypass client/object/flags validation and parameter copying.
/// Exact580 control.c category13:8/index7:0; confirmed with original runtime.
pub const fn is_null_control(command: u32) -> bool {
    command & 0x3fff == 0
}
/// A known control's unsupported calling-context flags fail before lookup.
pub fn control_flags_status(command: u32, flags: u32) -> Option<NvStatus> {
    if flags == 0 || (matches!(command, 0xd01 | 0xd02) && flags & 3 == 0) {
        return None;
    }
    if matches!(command, 0xd01 | 0xd02) && flags & 3 != 0 {
        return Some(NvStatus::INVALID_ARGUMENT);
    }
    Some(NvStatus::NOT_SUPPORTED)
}
/// Top wrapper preflight for adapters which must reject invalid handles before
/// attempting user memory access. The backend is revalidated at dispatch.
pub fn preflight_control<B: RmBackend>(
    top: &mut [u8],
    backend: &mut B,
) -> Result<bool, TransportError> {
    top_length(top, RmControl::SIZE)?;
    let args = RmControl::decode(top)?;
    let status = if is_null_control(args.cmd) {
        Some(NvStatus::OK)
    } else {
        control_flags_status(args.cmd, args.flags).or_else(|| backend.control_preflight(&args))
    };
    if let Some(status) = status {
        top[28..32].copy_from_slice(&status.0.to_le_bytes());
        Ok(true)
    } else {
        Ok(false)
    }
}
/// `Err` is a transport/copy failure, not an NV_STATUS. `Ok(status)` writes the
/// RM status field even when status is nonzero; callers must preserve both channels.
/// Unsupported serialized, lock-bypass and requested-rights paths never reach backend.
pub fn dispatch<B: RmBackend>(
    request: u32,
    top: &mut [u8],
    nested: Option<&mut [u8]>,
    backend: &mut B,
) -> Result<NvStatus, TransportError> {
    match request {
        RM_CONTROL_IOCTL => {
            top_length(top, RmControl::SIZE)?;
            let mut args = RmControl::decode(top)?;
            let status = if is_null_control(args.cmd) {
                NvStatus::OK
            } else if let Some(status) = control_flags_status(args.cmd, args.flags) {
                status
            } else if let Some(status) = backend.control_preflight(&args) {
                status
            } else if args.params == 0 && args.params_size != 0 {
                NvStatus::INVALID_ARGUMENT
            } else {
                let params = parameters(args.params, args.params_size as usize, nested)?;
                backend.control(&mut args, params)
            };
            args.status = status.0;
            args.encode(top)?;
            Ok(status)
        }
        RM_ALLOC_IOCTL | RM_ALLOC_LEGACY_IOCTL => {
            let legacy = request == RM_ALLOC_LEGACY_IOCTL;
            top_length(top, if legacy { 32 } else { 48 })?;
            let mut args = decode_alloc(top)?;
            // Linux escape.c forces all userspace root classes to ROOT_CLIENT.
            if matches!(args.class, 0 | 1 | 0x41) {
                args.class = 0x41;
            }
            let status = if args.flags != 0 || args.rights != 0 {
                NvStatus::NOT_SUPPORTED
            } else {
                match resources::parameter_size(args.class, args.params != 0) {
                    Err(status) => status,
                    Ok(length) => {
                        let params = parameters(args.params, length as usize, nested)?;
                        backend.allocate(&mut args, params)
                    }
                }
            };
            args.status = status.0;
            // NVOS64 has four trailing padding bytes. Do not overwrite them.
            let mut encoded = [0u8; 48];
            args.encode(&mut encoded)?;
            if legacy {
                top[..24].copy_from_slice(&encoded[..24]);
                top[24..28].copy_from_slice(&encoded[32..36]);
                top[28..32].copy_from_slice(&encoded[40..44]);
            } else {
                top[..44].copy_from_slice(&encoded[..44]);
            }
            Ok(status)
        }
        RM_FREE_IOCTL => {
            top_length(top, RmFree::SIZE)?;
            if nested.is_some_and(|bytes| !bytes.is_empty()) {
                return Err(TransportError::UnexpectedNested);
            }
            let mut args = RmFree::decode(top)?;
            let status = backend.free(&mut args);
            args.status = status.0;
            args.encode(top)?;
            Ok(status)
        }
        _ => Err(TransportError::UnsupportedRequest),
    }
}
/// Backend for adapters that have no device implementation yet.
pub struct UnsupportedBackend;
impl RmBackend for UnsupportedBackend {
    fn allocate(&mut self, _: &mut RmAlloc, _: &mut [u8]) -> NvStatus {
        NvStatus::NOT_SUPPORTED
    }
    fn free(&mut self, _: &mut RmFree) -> NvStatus {
        NvStatus::NOT_SUPPORTED
    }
    fn control(&mut self, _: &mut RmControl, _: &mut [u8]) -> NvStatus {
        NvStatus::NOT_SUPPORTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Backend {
        calls: usize,
        status: NvStatus,
    }
    impl RmBackend for Backend {
        fn allocate(&mut self, args: &mut RmAlloc, params: &mut [u8]) -> NvStatus {
            self.calls += 1;
            args.h_new = 0x1234;
            if !params.is_empty() {
                params[0] = 7;
            }
            self.status
        }
        fn control(&mut self, _: &mut RmControl, params: &mut [u8]) -> NvStatus {
            self.calls += 1;
            if !params.is_empty() {
                params[0] = 9;
            }
            self.status
        }
        fn free(&mut self, _: &mut RmFree) -> NvStatus {
            self.calls += 1;
            self.status
        }
    }
    fn alloc(class: u32, pointer: u64) -> [u8; 48] {
        let mut b = [0u8; 48];
        b[12..16].copy_from_slice(&class.to_le_bytes());
        b[16..24].copy_from_slice(&pointer.to_le_bytes());
        b[44..].fill(0xa5);
        b
    }
    #[test]
    fn alloc_class_size_status_and_padding() {
        let mut top = alloc(0xc3b5, 0x1000);
        let mut nested = [0u8; 8];
        let mut backend = Backend {
            calls: 0,
            status: NvStatus(0xfeed),
        };
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, Some(&mut nested), &mut backend),
            Ok(NvStatus(0xfeed))
        );
        assert_eq!(RmAlloc::decode(&top).unwrap().status, 0xfeed);
        assert_eq!(&top[44..], &[0xa5; 4]);
        assert_eq!(nested[0], 7);
        assert_eq!(backend.calls, 1);
        let mut root = alloc(0, 0);
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut root, None, &mut backend),
            Ok(NvStatus(0xfeed))
        );
        assert_eq!(RmAlloc::decode(&root).unwrap().class, 0x41);
    }
    #[test]
    fn null_required_missing_copy_and_overflow() {
        let mut backend = Backend {
            calls: 0,
            status: NvStatus::OK,
        };
        let mut top = alloc(0xc36f, 0);
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, None, &mut backend),
            Ok(NvStatus::INVALID_ARGUMENT)
        );
        assert_eq!(backend.calls, 0);
        top = alloc(0xc3b5, 0x1000);
        let before = top;
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, None, &mut backend),
            Err(TransportError::MissingNested)
        );
        assert_eq!(top, before);
        top = alloc(0xc3b5, u64::MAX - 3);
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, None, &mut backend),
            Err(TransportError::PointerOverflow)
        );
        assert_eq!(backend.calls, 0);
    }
    #[test]
    fn unsupported_flags_rights_and_unknown_class_do_not_call_backend() {
        let mut backend = Backend {
            calls: 0,
            status: NvStatus::OK,
        };
        let mut top = alloc(0xc3b5, 0x1000);
        top[36] = 1;
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, None, &mut backend),
            Ok(NvStatus::NOT_SUPPORTED)
        );
        top[36] = 0;
        top[24] = 1;
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, None, &mut backend),
            Ok(NvStatus::NOT_SUPPORTED)
        );
        top = alloc(0xffffffff, 0);
        assert_eq!(
            dispatch(RM_ALLOC_IOCTL, &mut top, None, &mut backend),
            Ok(NvStatus::INVALID_CLASS)
        );
        assert_eq!(backend.calls, 0);
    }
    #[test]
    fn control_dual_status_and_malformed_buffers() {
        let mut backend = Backend {
            calls: 0,
            status: NvStatus::NOT_SUPPORTED,
        };
        let mut top = [0u8; 32];
        top[8..12].copy_from_slice(&0xdead0001u32.to_le_bytes());
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        top[24..28].copy_from_slice(&1u32.to_le_bytes());
        let mut params = [0];
        assert_eq!(
            dispatch(RM_CONTROL_IOCTL, &mut top, Some(&mut params), &mut backend),
            Ok(NvStatus::NOT_SUPPORTED)
        );
        assert_eq!(RmControl::decode(&top).unwrap().status, 0x56);
        assert_eq!(params, [9]);
        assert_eq!(
            dispatch(RM_CONTROL_IOCTL, &mut top, Some(&mut []), &mut backend),
            Err(TransportError::NestedLength {
                expected: 1,
                actual: 0
            })
        );
        let mut short = [0xa5; 31];
        assert_eq!(
            dispatch(RM_CONTROL_IOCTL, &mut short, None, &mut backend),
            Err(TransportError::TopLength {
                expected: 32,
                actual: 31
            })
        );
        assert_eq!(short, [0xa5; 31]);
        assert_eq!(
            dispatch(0xffffffff, &mut [], None, &mut backend),
            Err(TransportError::UnsupportedRequest)
        );
    }
    #[test]
    fn null_control_bypasses_backend_and_unreadable_parameters() {
        for cmd in [0u32, 0x20800000, 0x4000] {
            let mut backend = Backend {
                calls: 0,
                status: NvStatus::NOT_SUPPORTED,
            };
            let mut top = [0xffu8; 32];
            top[8..12].copy_from_slice(&cmd.to_le_bytes());
            let before = top;
            assert_eq!(
                dispatch(RM_CONTROL_IOCTL, &mut top, None, &mut backend),
                Ok(NvStatus::OK)
            );
            assert_eq!(&top[..28], &before[..28]);
            assert_eq!(&top[28..], &[0; 4]);
            assert_eq!(backend.calls, 0);
        }
        for cmd in [1, 0x100, 0x3fff, 0x20800001] {
            assert!(!is_null_control(cmd));
        }
    }
    #[test]
    fn legacy_allocation_maps_status_and_implicit_params_without_rights() {
        let mut top = [0u8; 32];
        top[12..16].copy_from_slice(&0xc3b5u32.to_le_bytes());
        top[16..24].copy_from_slice(&0x1000u64.to_le_bytes());
        top[24..28].copy_from_slice(&999u32.to_le_bytes());
        let mut params = [0u8; 8];
        let mut b = Backend {
            calls: 0,
            status: NvStatus(0x57),
        };
        assert_eq!(
            dispatch(RM_ALLOC_LEGACY_IOCTL, &mut top, Some(&mut params), &mut b),
            Ok(NvStatus(0x57))
        );
        assert_eq!(crate::le::u32(&top, 8), 0x1234);
        assert_eq!(crate::le::u32(&top, 28), 0x57);
        assert_eq!(params[0], 7);
        assert_eq!(b.calls, 1);
        assert_eq!(decode_alloc(&top).unwrap().rights, 0);
        assert_eq!(decode_alloc(&top).unwrap().flags, 0);
        assert!(dispatch(RM_ALLOC_IOCTL, &mut top, Some(&mut params), &mut b).is_err());
        let mut wrong = [0u8; 48];
        assert!(dispatch(RM_ALLOC_LEGACY_IOCTL, &mut wrong, None, &mut b).is_err());
    }
    #[test]
    fn free_preserves_backend_failure_and_rejects_nested() {
        let mut backend = Backend {
            calls: 0,
            status: NvStatus(0x57),
        };
        let mut top = [0u8; 16];
        assert_eq!(
            dispatch(RM_FREE_IOCTL, &mut top, Some(&mut [1]), &mut backend),
            Err(TransportError::UnexpectedNested)
        );
        assert_eq!(backend.calls, 0);
        assert_eq!(
            dispatch(RM_FREE_IOCTL, &mut top, None, &mut backend),
            Ok(NvStatus(0x57))
        );
        assert_eq!(RmFree::decode(&top).unwrap().status, 0x57);
    }
}
