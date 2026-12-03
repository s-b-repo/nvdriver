//! Lazy Device VA sharing recovered from _nv022272rm/_nv022268rm.
//! GPU facts and authenticated client identities must come from the OS/HAL.
//! Saving a share does not allocate or imply a working GPU address space.
use crate::device_resources::DeviceParams;
use nv_rs_abi::NvStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinuxToken {
    pub euid: u32,
    pub pid: u32,
}
/// Exact Linux osValidateClientTokens rule: either matching EUID or matching
/// PID is sufficient. These values must be captured by the OS, never user data.
pub fn validate_linux_tokens(owner: Option<LinuxToken>, current: Option<LinuxToken>) -> NvStatus {
    match (owner, current) {
        (Some(owner), Some(current)) if owner.euid == current.euid || owner.pid == current.pid => {
            NvStatus::OK
        }
        (Some(_), Some(_)) => NvStatus(0x23),
        _ => NvStatus(0x3d),
    }
}

#[derive(Clone, Copy)]
pub struct ClientIdentity {
    pub os_info: u64,
    pub token: u64,
}
#[derive(Clone, Copy)]
pub struct CallerSecurity {
    pub privilege: u32,
    pub os_info: u64,
    /// Effective authenticated process token, supplied token or OS lookup.
    pub token: Option<u64>,
}
pub trait TokenValidation {
    fn validate_tokens(&mut self, owner: u64, current: u64) -> NvStatus;
}
#[derive(Clone, Copy)]
pub struct ValidationContext {
    pub enabled: bool,
    pub strict: bool,
    pub caller: Option<CallerSecurity>,
}
pub trait ClientSecurityServices: TokenValidation {
    fn context(&mut self) -> Result<ValidationContext, NvStatus>;
    fn lookup_identity(&mut self, client: u32) -> Result<ClientIdentity, NvStatus>;
}
/// _deviceValidateClientShare with the policy kept in Rust. Root exemptions do
/// not authorize the enclosing allocation: its caller was already validated.
pub fn validate_share_client<S: ClientSecurityServices>(
    share: SavedShare,
    services: &mut S,
) -> Result<(), NvStatus> {
    if share.concrete_root() {
        return Ok(());
    }
    let owner = services.lookup_identity(share.params.client_share)?;
    let context = services.context()?;
    let status = validate_client(
        context.enabled,
        context.strict,
        owner,
        context.caller,
        services,
    );
    if status == NvStatus::OK {
        Ok(())
    } else {
        Err(status)
    }
}
/// rmclientValidate: strict file/client identity takes priority even for kernel
/// callers. Token comparison is OS policy (not equality of process IDs).
pub fn validate_client<T: TokenValidation>(
    enabled: bool,
    strict: bool,
    owner: ClientIdentity,
    caller: Option<CallerSecurity>,
    os: &mut T,
) -> NvStatus {
    if !enabled {
        return NvStatus::OK;
    }
    let Some(caller) = caller else {
        return NvStatus::OK;
    };
    if strict && caller.os_info != 0 {
        return if owner.os_info == caller.os_info {
            NvStatus::OK
        } else {
            NvStatus(0x23)
        };
    }
    if caller.privilege >= 2 {
        return NvStatus::OK;
    }
    match caller.token {
        Some(token) => os.validate_tokens(owner.token, token),
        None => NvStatus(0x23),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShareFacts {
    pub gpu_mask: u32,
    /// Recovered HAL chooses FERMI_VASPACE_A(0x90f1), IO_VASPACE_A(0xf2)
    /// for supported display/FPGA fallback, or no class (OBJECT_NOT_FOUND).
    pub vaspace_class: Option<u32>,
    pub split_vas: bool,
    pub virtualized: bool,
    pub sriov: bool,
    pub default_client_share: u32,
    pub pma_initialized: bool,
    pub pma_client_tables: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaspacePlan {
    pub class: u32,
    pub gpu_mask: u32,
    pub limit: u64,
    pub reserved_start: u64,
    pub reserved_limit: u64,
    pub flags: u32,
}
/// Narrow ownership primitives. global() borrows an existing VA; retain()
/// acquires one ref. create() owns exactly one ref on success and none on Err.
/// release() on Err must retain that ref for retry. All calls are serialized.
pub trait VaspaceServices {
    /// Resolve client under the same RM lock; absent => INVALID_CLIENT.
    fn lookup_client(&mut self, root: u32) -> Result<(), NvStatus>;
    fn global(&mut self, gpu_mask: u32) -> Result<u64, NvStatus>;
    fn retain(&mut self, token: u64) -> Result<(), NvStatus>;
    fn create(&mut self, plan: VaspacePlan) -> Result<u64, NvStatus>;
    fn release(&mut self, token: u64) -> Result<(), NvStatus>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedShare {
    pub root: u32,
    pub device: u32,
    pub params: DeviceParams,
    pub internal_flags: u32,
    pub facts: ShareFacts,
    pub vaspace: Option<u64>,
}
impl SavedShare {
    /// Call after _deviceValidateClientShare: zero/self and SRIOV default share
    /// are exempt; every other share client needs lookup+validate_client.
    pub fn new(
        root: u32,
        device: u32,
        mut params: DeviceParams,
        facts: ShareFacts,
    ) -> Result<Self, NvStatus> {
        if facts.sriov && facts.virtualized && facts.split_vas && params.client_share == 0 {
            params.client_share = facts.default_client_share;
        }
        if params.flags & 8 != 0 && params.va_size == 0 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        if params.flags & 0x800 == 0 {
            params.va_start = 0;
            params.va_limit = 0;
        }
        Ok(Self {
            root,
            device,
            params,
            internal_flags: 0,
            facts,
            vaspace: None,
        })
    }
    /// Security precedes SetClientShare's zero-size check in the constructor.
    pub fn prepare<S: ClientSecurityServices>(
        root: u32,
        device: u32,
        params: DeviceParams,
        facts: ShareFacts,
        services: &mut S,
    ) -> Result<Self, NvStatus> {
        let probe = Self {
            root,
            device,
            params,
            internal_flags: 0,
            facts,
            vaspace: None,
        };
        validate_share_client(probe, services)?;
        Self::new(root, device, params, facts)
    }
    pub fn concrete_root(&self) -> bool {
        self.params.client_share == 0
            || self.params.client_share == self.root
            || (self.facts.sriov
                && self.facts.split_vas
                && self.facts.virtualized
                && self.params.client_share == self.facts.default_client_share)
    }
    pub fn private_plan(&self) -> Result<VaspacePlan, NvStatus> {
        let p = self.params;
        if p.flags & 0x600 == 0x600 {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let mut flags = (1 << 26) | ((p.flags & 0x100) << 10);
        if p.flags & 2 != 0 {
            flags |= 1 << 4;
        }
        if p.flags & 4 != 0 {
            flags |= 1 << 5;
        }
        if p.flags & 0x800 != 0 {
            flags |= 1 << 3;
        }
        if p.flags & 0x40 != 0 || self.internal_flags & 1 != 0 {
            flags |= 1 << 17;
        }
        if !self.facts.split_vas || !self.facts.virtualized {
            flags |= 1 << 31;
        }
        if self.facts.pma_initialized && self.facts.pma_client_tables && p.flags & 0x1000 != 0 {
            flags |= 1 << 14;
        }
        if p.flags & 0x8000 != 0 {
            flags |= 1 << 6;
        }
        Ok(VaspacePlan {
            class: self
                .facts
                .vaspace_class
                .filter(|c| *c != 0)
                .ok_or(NvStatus(0x57))?,
            gpu_mask: self.facts.gpu_mask,
            limit: if p.flags & 8 != 0 {
                p.va_size.checked_sub(1).ok_or(NvStatus::INVALID_ARGUMENT)?
            } else {
                0
            },
            reserved_start: p.va_start,
            reserved_limit: p.va_limit,
            flags,
        })
    }
}

/// A registry across authenticated clients, never a per-process ID map. The
/// caller must hold the RM/API lock covering the participating clients. Fixed
/// capacity is an explicit limit; production needs an OS-allocated registry.
pub struct ShareTable<const N: usize> {
    entries: [Option<SavedShare>; N],
}
impl<const N: usize> Default for ShareTable<N> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const N: usize> ShareTable<N> {
    pub const fn new() -> Self {
        Self { entries: [None; N] }
    }
    pub fn get(&self, root: u32, device: u32) -> Option<SavedShare> {
        self.entries
            .iter()
            .flatten()
            .find(|s| s.root == root && s.device == device)
            .copied()
    }
    pub fn insert(&mut self, share: SavedShare) -> Result<(), NvStatus> {
        if share.vaspace.is_some() || self.get(share.root, share.device).is_some() {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let slot = self
            .entries
            .iter_mut()
            .find(|s| s.is_none())
            .ok_or(NvStatus::INSUFFICIENT_RESOURCES)?;
        *slot = Some(share);
        Ok(())
    }
    pub fn ensure<S: VaspaceServices>(
        &mut self,
        root: u32,
        device: u32,
        services: &mut S,
    ) -> Result<u64, NvStatus> {
        let slot = self
            .entries
            .iter()
            .position(|s| s.is_some_and(|s| s.root == root && s.device == device))
            .ok_or(NvStatus(0x57))?;
        self.ensure_slot(slot, services, 0)
    }
    fn ensure_slot<S: VaspaceServices>(
        &mut self,
        slot: usize,
        services: &mut S,
        depth: usize,
    ) -> Result<u64, NvStatus> {
        if depth >= N {
            return Err(NvStatus::INVALID_ARGUMENT);
        }
        let share = self.entries[slot].ok_or(NvStatus(0x57))?;
        if let Some(token) = share.vaspace {
            return Ok(token);
        }
        let token = if share.params.client_share == 0 {
            let token = services.global(share.facts.gpu_mask)?;
            services.retain(token)?;
            token
        } else if share.params.client_share == share.root {
            services.create(share.private_plan()?)?
        } else {
            // Original first resolves share client, then its first Device of
            // this instance. Only concrete roots may be lazily initialized.
            services.lookup_client(share.params.client_share)?;
            let target = self
                .entries
                .iter()
                .position(|s| {
                    s.is_some_and(|s| {
                        s.root == share.params.client_share
                            && s.params.instance == share.params.instance
                    })
                })
                .ok_or(NvStatus(0x57))?;
            let target_share = self.entries[target].ok_or(NvStatus(0x57))?;
            if target_share.vaspace.is_none() && !target_share.concrete_root() {
                return Err(NvStatus::INVALID_ARGUMENT);
            }
            let token = self.ensure_slot(target, services, depth + 1)?;
            services.retain(token)?;
            token
        };
        self.entries[slot].as_mut().ok_or(NvStatus(0x57))?.vaspace = Some(token);
        Ok(token)
    }
    pub fn remove<S: VaspaceServices>(
        &mut self,
        root: u32,
        device: u32,
        services: &mut S,
    ) -> Result<(), NvStatus> {
        let slot = self
            .entries
            .iter()
            .position(|s| s.is_some_and(|s| s.root == root && s.device == device))
            .ok_or(NvStatus(0x57))?;
        if let Some(token) = self.entries[slot].ok_or(NvStatus(0x57))?.vaspace {
            services.release(token)?;
        }
        self.entries[slot] = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn facts() -> ShareFacts {
        ShareFacts {
            gpu_mask: 2,
            vaspace_class: Some(0x90f1),
            split_vas: false,
            virtualized: false,
            sriov: false,
            default_client_share: 0,
            pma_initialized: true,
            pma_client_tables: true,
        }
    }
    fn share(root: u32, device: u32, target: u32) -> SavedShare {
        SavedShare::new(
            root,
            device,
            DeviceParams {
                client_share: target,
                ..DeviceParams::default()
            },
            facts(),
        )
        .unwrap()
    }
    #[derive(Default)]
    struct Services {
        refs: u32,
        creates: u32,
        retained: u32,
        fail_create: bool,
        fail_retain: bool,
        fail_release: bool,
        token_checks: u32,
    }
    impl TokenValidation for Services {
        fn validate_tokens(&mut self, owner: u64, current: u64) -> NvStatus {
            self.token_checks += 1;
            if owner == current {
                NvStatus::OK
            } else {
                NvStatus(0x1b)
            }
        }
    }
    impl ClientSecurityServices for Services {
        fn context(&mut self) -> Result<ValidationContext, NvStatus> {
            Ok(ValidationContext {
                enabled: true,
                strict: true,
                caller: Some(CallerSecurity {
                    privilege: 0,
                    os_info: 10,
                    token: None,
                }),
            })
        }
        fn lookup_identity(&mut self, client: u32) -> Result<ClientIdentity, NvStatus> {
            if client == 999 {
                return Err(NvStatus(0x23));
            }
            Ok(ClientIdentity {
                os_info: u64::from(client),
                token: 0,
            })
        }
    }
    impl VaspaceServices for Services {
        fn lookup_client(&mut self, root: u32) -> Result<(), NvStatus> {
            if root == 999 {
                Err(NvStatus(0x23))
            } else {
                Ok(())
            }
        }
        fn global(&mut self, _: u32) -> Result<u64, NvStatus> {
            Ok(100)
        }
        fn retain(&mut self, _: u64) -> Result<(), NvStatus> {
            if self.fail_retain {
                return Err(NvStatus(0x40));
            }
            self.refs += 1;
            self.retained += 1;
            Ok(())
        }
        fn create(&mut self, _: VaspacePlan) -> Result<u64, NvStatus> {
            if self.fail_create {
                return Err(NvStatus::INSUFFICIENT_RESOURCES);
            }
            self.creates += 1;
            self.refs += 1;
            Ok(200)
        }
        fn release(&mut self, _: u64) -> Result<(), NvStatus> {
            if self.fail_release {
                return Err(NvStatus(0x40));
            }
            self.refs -= 1;
            Ok(())
        }
    }
    #[test]
    fn strict_identity_outranks_kernel_bypass_and_os_token_status_survives() {
        let mut os = Services::default();
        let owner = ClientIdentity {
            os_info: 7,
            token: 9,
        };
        let mut caller = CallerSecurity {
            privilege: 2,
            os_info: 8,
            token: None,
        };
        assert_eq!(
            validate_client(true, true, owner, Some(caller), &mut os),
            NvStatus(0x23)
        );
        caller.os_info = 0;
        assert_eq!(
            validate_client(true, true, owner, Some(caller), &mut os),
            NvStatus::OK
        );
        caller.privilege = 0;
        assert_eq!(
            validate_client(true, true, owner, Some(caller), &mut os),
            NvStatus(0x23)
        );
        caller.token = Some(10);
        assert_eq!(
            validate_client(true, false, owner, Some(caller), &mut os),
            NvStatus(0x1b)
        );
        caller.os_info = 7;
        assert_eq!(
            validate_client(true, true, owner, Some(caller), &mut os),
            NvStatus::OK
        );
        assert_eq!(os.token_checks, 1);
        assert_eq!(
            validate_client(false, true, owner, Some(caller), &mut os),
            NvStatus::OK
        );
        assert_eq!(
            validate_client(true, true, owner, None, &mut os),
            NvStatus::OK
        );
    }
    #[test]
    fn linux_security_matches_euid_or_pid_and_rejects_absent_tokens() {
        let owner = Some(LinuxToken { euid: 3, pid: 4 });
        assert_eq!(
            validate_linux_tokens(owner, Some(LinuxToken { euid: 3, pid: 5 })),
            NvStatus::OK
        );
        assert_eq!(
            validate_linux_tokens(owner, Some(LinuxToken { euid: 5, pid: 4 })),
            NvStatus::OK
        );
        assert_eq!(
            validate_linux_tokens(owner, Some(LinuxToken { euid: 5, pid: 6 })),
            NvStatus(0x23)
        );
        assert_eq!(validate_linux_tokens(owner, None), NvStatus(0x3d));
        assert_eq!(validate_linux_tokens(None, owner), NvStatus(0x3d));
    }
    #[test]
    fn foreign_client_validation_applies_strict_identity_but_roots_are_exempt() {
        let mut services = Services::default();
        assert_eq!(
            validate_share_client(share(1, 11, 0), &mut services),
            Ok(())
        );
        assert_eq!(
            validate_share_client(share(1, 11, 1), &mut services),
            Ok(())
        );
        assert_eq!(
            validate_share_client(share(1, 11, 10), &mut services),
            Ok(())
        );
        assert_eq!(
            validate_share_client(share(1, 11, 9), &mut services),
            Err(NvStatus(0x23))
        );
        assert_eq!(
            validate_share_client(share(1, 11, 999), &mut services),
            Err(NvStatus(0x23))
        );
        assert_eq!(services.token_checks, 0);
    }
    #[test]
    fn lazy_private_plan_converts_flags_and_preserves_hardware_limits() {
        let mut s = share(1, 2, 1);
        s.params.flags = 2 | 4 | 8 | 0x40 | 0x100 | 0x200 | 0x800 | 0x1000 | 0x8000;
        s.params.va_size = 0x10000;
        s.params.va_start = 0x1000;
        s.params.va_limit = 0x4000;
        assert_eq!(
            s.private_plan(),
            Ok(VaspacePlan {
                class: 0x90f1,
                gpu_mask: 2,
                limit: 0xffff,
                reserved_start: 0x1000,
                reserved_limit: 0x4000,
                flags: 0x84064078
            })
        );
        s.params.flags |= 0x400;
        assert_eq!(s.private_plan(), Err(NvStatus::INVALID_ARGUMENT));
        s.params.flags = 0;
        s.internal_flags = 1;
        s.facts.split_vas = true;
        s.facts.virtualized = true;
        assert_eq!(s.private_plan().unwrap().flags, 0x04020000);
        s.facts.vaspace_class = None;
        assert_eq!(s.private_plan(), Err(NvStatus(0x57)));
    }
    #[test]
    fn saved_size_validation_does_not_eagerly_validate_big_page_flags() {
        let mut p = DeviceParams {
            flags: 8,
            ..DeviceParams::default()
        };
        assert_eq!(
            SavedShare::new(1, 2, p, facts()),
            Err(NvStatus::INVALID_ARGUMENT)
        );
        p.flags = 0x600;
        let saved = SavedShare::new(1, 2, p, facts()).unwrap();
        assert_eq!(saved.private_plan(), Err(NvStatus::INVALID_ARGUMENT));
        let f = ShareFacts {
            split_vas: true,
            sriov: true,
            virtualized: true,
            default_client_share: 19,
            ..facts()
        };
        let saved = SavedShare::new(1, 2, DeviceParams::default(), f).unwrap();
        assert_eq!(saved.params.client_share, 19);
        assert!(saved.concrete_root());
    }
    #[test]
    fn foreign_share_lazily_initializes_root_and_holds_independent_refs() {
        let mut table: ShareTable<4> = ShareTable::new();
        let mut services = Services::default();
        table.insert(share(1, 11, 1)).unwrap();
        table.insert(share(2, 22, 1)).unwrap();
        assert_eq!(services.refs, 0);
        assert_eq!(table.ensure(2, 22, &mut services), Ok(200));
        assert_eq!(
            (services.creates, services.retained, services.refs),
            (1, 1, 2)
        );
        assert_eq!(table.ensure(2, 22, &mut services), Ok(200));
        assert_eq!(services.refs, 2);
        table.remove(1, 11, &mut services).unwrap();
        assert_eq!(table.get(2, 22).unwrap().vaspace, Some(200));
        assert_eq!(services.refs, 1);
        table.remove(2, 22, &mut services).unwrap();
        assert_eq!(services.refs, 0);
    }
    #[test]
    fn uninitialized_share_chains_rejected_but_initialized_chains_allowed() {
        let mut table: ShareTable<4> = ShareTable::new();
        let mut services = Services::default();
        table.insert(share(1, 11, 1)).unwrap();
        table.insert(share(2, 22, 1)).unwrap();
        table.insert(share(3, 33, 2)).unwrap();
        assert_eq!(
            table.ensure(3, 33, &mut services),
            Err(NvStatus::INVALID_ARGUMENT)
        );
        table.ensure(2, 22, &mut services).unwrap();
        assert_eq!(table.ensure(3, 33, &mut services), Ok(200));
        assert_eq!(services.refs, 3);
    }
    #[test]
    fn failed_share_ref_keeps_root_and_failed_release_retains_owner() {
        let mut table: ShareTable<4> = ShareTable::new();
        let mut services = Services {
            fail_retain: true,
            ..Services::default()
        };
        table.insert(share(1, 11, 1)).unwrap();
        table.insert(share(2, 22, 1)).unwrap();
        assert_eq!(table.ensure(2, 22, &mut services), Err(NvStatus(0x40)));
        assert_eq!(table.get(1, 11).unwrap().vaspace, Some(200));
        assert_eq!(table.get(2, 22).unwrap().vaspace, None);
        assert_eq!(services.refs, 1);
        services.fail_retain = false;
        services.fail_release = true;
        assert_eq!(table.remove(1, 11, &mut services), Err(NvStatus(0x40)));
        assert_eq!(table.get(1, 11).unwrap().vaspace, Some(200));
        services.fail_release = false;
        table.remove(1, 11, &mut services).unwrap();
        assert_eq!(services.refs, 0);
    }
    #[test]
    fn absent_client_and_missing_device_are_distinct_and_global_va_is_retained() {
        let mut table: ShareTable<4> = ShareTable::new();
        let mut services = Services::default();
        table.insert(share(1, 11, 999)).unwrap();
        table.insert(share(2, 22, 998)).unwrap();
        table.insert(share(3, 33, 0)).unwrap();
        assert_eq!(table.ensure(1, 11, &mut services), Err(NvStatus(0x23)));
        assert_eq!(table.ensure(2, 22, &mut services), Err(NvStatus(0x57)));
        assert_eq!(table.ensure(3, 33, &mut services), Ok(100));
        assert_eq!(
            (services.refs, services.retained, services.creates),
            (1, 1, 0)
        );
    }
}
