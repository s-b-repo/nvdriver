//! Exclusive native one-channel/TSG pair reservations. Channel capacity2048 is
//! selected GV100027830; distinct group capacity is a mandatory runtime fact.
use core::sync::atomic::{AtomicU64, Ordering};
static NEXT_NAMESPACE: AtomicU64 = AtomicU64::new(1);
pub const CHANNELS: usize = 2048;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Argument,
    State,
    Capacity,
    Foreign,
    Stale,
}
/// All fields are integers: an all-zero representation is a valid inert owner.
/// Kernel allocation may initialize in place without a large stack temporary.
#[repr(C)]
pub struct Registry {
    namespace: u64,
    next_serial: u64,
    groups: u16,
    group_used: [u64; 64],
    channel_serial: [u64; CHANNELS],
    channel_group: [u16; CHANNELS],
}
#[must_use = "retain IDs through all GPU references; release only after quiescence"]
pub struct Reservation {
    namespace: u64,
    serial: u64,
    channel: u16,
    group: u16,
}
impl Reservation {
    pub fn channel(&self) -> u16 {
        self.channel
    }
    pub fn group(&self) -> u16 {
        self.group
    }
}
impl Registry {
    pub const EMPTY: Self = Self {
        namespace: 0,
        next_serial: 0,
        groups: 0,
        group_used: [0; 64],
        channel_serial: [0; CHANNELS],
        channel_group: [0; CHANNELS],
    };
    pub fn initialize(&mut self, groups: u16) -> Result<(), Error> {
        if self.namespace != 0 {
            return Err(Error::State);
        }
        if groups == 0 || groups > 4096 {
            return Err(Error::Argument);
        }
        let namespace = NEXT_NAMESPACE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|source| {
                crate::note::translated("src/nvidia/src/fifo/ids.rs:58", Error::Capacity, source)
            })?;
        self.namespace = namespace;
        self.next_serial = 1;
        self.groups = groups;
        Ok(())
    }
    pub fn live_count(&self) -> usize {
        self.channel_serial.iter().filter(|n| **n != 0).count()
    }
    pub fn reserve_pair(&mut self) -> Result<Reservation, Error> {
        if self.namespace == 0 {
            return Err(Error::State);
        }
        let channel = self
            .channel_serial
            .iter()
            .position(|n| *n == 0)
            .ok_or(Error::Capacity)?;
        let group = (0..self.groups)
            .find(|i| self.group_used[usize::from(*i) / 64] & (1u64 << (*i % 64)) == 0)
            .ok_or(Error::Capacity)?;
        let serial = self.next_serial;
        let next = serial.checked_add(1).ok_or(Error::Capacity)?;
        self.channel_serial[channel] = serial;
        self.channel_group[channel] = group;
        self.group_used[usize::from(group) / 64] |= 1u64 << (group % 64);
        self.next_serial = next;
        Ok(Reservation {
            namespace: self.namespace,
            serial,
            channel: channel as u16,
            group,
        })
    }
    pub fn release_pair(&mut self, token: Reservation) -> Result<(), (Error, Reservation)> {
        if token.namespace != self.namespace {
            return Err((Error::Foreign, token));
        }
        let index = usize::from(token.channel);
        if index >= CHANNELS
            || token.group >= self.groups
            || self.channel_serial[index] != token.serial
            || self.channel_group[index] != token.group
        {
            return Err((Error::Stale, token));
        }
        self.channel_serial[index] = 0;
        self.group_used[usize::from(token.group) / 64] &= !(1u64 << (token.group % 64));
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_namespace_epochs_lowest_free_atomic_exhaustion_and_reuse() {
        let mut a = Registry::EMPTY;
        let mut b = Registry::EMPTY;
        a.initialize(2).unwrap();
        b.initialize(2).unwrap();
        let first = a.reserve_pair().unwrap();
        assert_eq!((first.channel(), first.group()), (0, 0));
        let copy = Reservation {
            namespace: first.namespace,
            serial: first.serial,
            channel: first.channel,
            group: first.group,
        };
        let second = a.reserve_pair().unwrap();
        assert_eq!((second.channel(), second.group()), (1, 1));
        assert!(matches!(a.reserve_pair(), Err(Error::Capacity)));
        assert_eq!(a.live_count(), 2);
        let (error, first) = b.release_pair(first).err().unwrap();
        assert_eq!(error, Error::Foreign);
        assert_eq!(a.live_count(), 2);
        a.release_pair(first).unwrap_or_else(|_| panic!("release"));
        let new = a.reserve_pair().unwrap();
        assert_eq!((new.channel(), new.group()), (0, 0));
        assert!(matches!(a.release_pair(copy), Err((Error::Stale, _))));
        assert_eq!(a.live_count(), 2);
        a.release_pair(new).unwrap_or_else(|_| panic!("release"));
        a.release_pair(second).unwrap_or_else(|_| panic!("release"));
        assert_eq!(a.live_count(), 0);
        assert_eq!(a.initialize(1), Err(Error::State));
    }
}
