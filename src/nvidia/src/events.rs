//! Bounded OS-event lifetime model recovered from RM 580.178.04.
//!
//! The owner must serialize table operations (a kernel adapter uses its event
//! spinlock). `begin_post` returns a pin; release the lock before delivery, then
//! reacquire it before `finish_post`. A pin is consumed exactly once and is not
//! Clone/Copy. Handles and pins belong to their originating table only.
//! A failed finish returns its pin for retry on the correct table.
//! This model does not enqueue Linux event payloads or wake waiters.

use core::sync::atomic::{AtomicU64, Ordering};
static NEXT_NAMESPACE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventHandle {
    owner: u64,
    slot: usize,
    generation: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileHandle {
    owner: u64,
    slot: usize,
    generation: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventError {
    Capacity,
    Duplicate,
    Stale,
    Inactive,
    Busy,
    Overflow,
    Underflow,
}
#[must_use = "finish_post must release both event and file pins"]
#[derive(Debug)]
pub struct PostPin {
    event: EventHandle,
    file: FileHandle,
}
#[derive(Debug)]
pub struct PostFailure {
    pub error: EventError,
    pub pin: PostPin,
}
impl PostPin {
    pub fn event(&self) -> EventHandle {
        self.event
    }
    pub fn file(&self) -> FileHandle {
        self.file
    }
}
#[derive(Clone, Copy)]
struct Event {
    generation: u64,
    used: bool,
    active: bool,
    client: u32,
    fd: u32,
    file: FileHandle,
    refs: u32,
    associated: u32,
}
impl Event {
    const EMPTY: Self = Self {
        generation: 0,
        used: false,
        active: false,
        client: 0,
        fd: 0,
        file: FileHandle {
            owner: 0,
            slot: 0,
            generation: 0,
        },
        refs: 0,
        associated: 0,
    };
}
#[derive(Clone, Copy)]
struct File {
    generation: u64,
    used: bool,
    closing: bool,
    posting: u32,
}
impl File {
    const EMPTY: Self = Self {
        generation: 0,
        used: false,
        closing: false,
        posting: 0,
    };
}
pub struct EventTable<const E: usize, const F: usize> {
    owner: u64,
    events: [Event; E],
    files: [File; F],
}
impl<const E: usize, const F: usize> Default for EventTable<E, F> {
    fn default() -> Self {
        Self::new()
    }
}
impl<const E: usize, const F: usize> EventTable<E, F> {
    pub const fn new() -> Self {
        Self {
            owner: 0,
            events: [Event::EMPTY; E],
            files: [File::EMPTY; F],
        }
    }
    fn event_index(&self, h: EventHandle) -> Result<usize, EventError> {
        self.events
            .get(h.slot)
            .filter(|e| {
                self.owner != 0 && h.owner == self.owner && e.used && e.generation == h.generation
            })
            .map(|_| h.slot)
            .ok_or(EventError::Stale)
    }
    fn file_index(&self, h: FileHandle) -> Result<usize, EventError> {
        self.files
            .get(h.slot)
            .filter(|f| {
                self.owner != 0 && h.owner == self.owner && f.used && f.generation == h.generation
            })
            .map(|_| h.slot)
            .ok_or(EventError::Stale)
    }
    pub fn open_file(&mut self) -> Result<FileHandle, EventError> {
        if self.owner == 0 {
            self.owner = NEXT_NAMESPACE
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
                .map_err(|source| {
                    crate::note::translated(
                        "src/nvidia/src/events.rs:136",
                        EventError::Capacity,
                        source,
                    )
                })?;
        }
        let i = self
            .files
            .iter()
            .position(|f| !f.used && f.generation < u64::MAX)
            .ok_or(EventError::Capacity)?;
        let generation = self.files[i].generation + 1;
        self.files[i] = File {
            generation,
            used: true,
            closing: false,
            posting: 0,
        };
        Ok(FileHandle {
            owner: self.owner,
            slot: i,
            generation,
        })
    }
    pub fn allocate(
        &mut self,
        file: FileHandle,
        client: u32,
        fd: u32,
    ) -> Result<EventHandle, EventError> {
        let f = self.file_index(file)?;
        if self.files[f].closing {
            return Err(EventError::Inactive);
        }
        if self
            .events
            .iter()
            .any(|e| e.used && e.active && e.client == client && e.fd == fd)
        {
            return Err(EventError::Duplicate);
        }
        let i = self
            .events
            .iter()
            .position(|e| !e.used && e.generation < u64::MAX)
            .ok_or(EventError::Capacity)?;
        let generation = self.events[i].generation + 1;
        self.events[i] = Event {
            generation,
            used: true,
            active: true,
            client,
            fd,
            file,
            refs: 0,
            associated: 0,
        };
        Ok(EventHandle {
            owner: self.owner,
            slot: i,
            generation,
        })
    }
    /// Acquires an associated RM reference by the globally unique (client,fd).
    pub fn acquire(&mut self, client: u32, fd: u32) -> Result<EventHandle, EventError> {
        let i = self
            .events
            .iter()
            .position(|e| e.used && e.active && e.client == client && e.fd == fd)
            .ok_or(EventError::Stale)?;
        let refs = self.events[i]
            .refs
            .checked_add(1)
            .ok_or(EventError::Overflow)?;
        let associated = self.events[i]
            .associated
            .checked_add(1)
            .ok_or(EventError::Overflow)?;
        self.events[i].refs = refs;
        self.events[i].associated = associated;
        Ok(EventHandle {
            owner: self.owner,
            slot: i,
            generation: self.events[i].generation,
        })
    }
    pub fn release(&mut self, h: EventHandle) -> Result<(), EventError> {
        let i = self.event_index(h)?;
        let associated = self.events[i]
            .associated
            .checked_sub(1)
            .ok_or(EventError::Underflow)?;
        self.events[i].refs = self.events[i]
            .refs
            .checked_sub(1)
            .ok_or(EventError::Underflow)?;
        self.events[i].associated = associated;
        self.reap(i);
        Ok(())
    }
    fn reap(&mut self, i: usize) {
        if !self.events[i].active && self.events[i].refs == 0 {
            self.events[i].used = false
        }
    }
    pub fn deactivate(&mut self, h: EventHandle) -> Result<(), EventError> {
        let i = self.event_index(h)?;
        if !self.events[i].active {
            return Err(EventError::Inactive);
        }
        self.events[i].active = false;
        self.reap(i);
        Ok(())
    }
    pub fn free(&mut self, client: u32, fd: u32) -> Result<(), EventError> {
        let i = self
            .events
            .iter()
            .position(|e| e.used && e.active && e.client == client && e.fd == fd)
            .ok_or(EventError::Stale)?;
        self.deactivate(EventHandle {
            owner: self.owner,
            slot: i,
            generation: self.events[i].generation,
        })
    }
    pub fn purge_client(&mut self, client: u32) {
        for i in 0..E {
            if self.events[i].used && self.events[i].client == client {
                self.events[i].active = false;
                self.reap(i)
            }
        }
    }
    /// Marks the file closing, retires its active events, and waits for posts.
    /// A Busy result leaves closing set; retry after every outstanding pin ends.
    pub fn close_file(&mut self, file: FileHandle) -> Result<(), EventError> {
        let f = self.file_index(file)?;
        self.files[f].closing = true;
        for i in 0..E {
            if self.events[i].used && self.events[i].file == file {
                self.events[i].active = false;
                self.reap(i)
            }
        }
        if self.files[f].posting != 0 {
            return Err(EventError::Busy);
        }
        self.files[f].used = false;
        Ok(())
    }
    pub fn begin_post(&mut self, event: EventHandle) -> Result<PostPin, EventError> {
        let i = self.event_index(event)?;
        if !self.events[i].active {
            return Err(EventError::Inactive);
        }
        let file = self.events[i].file;
        let f = self.file_index(file)?;
        if self.files[f].closing {
            return Err(EventError::Inactive);
        }
        let refs = self.events[i]
            .refs
            .checked_add(1)
            .ok_or(EventError::Overflow)?;
        let posting = self.files[f]
            .posting
            .checked_add(1)
            .ok_or(EventError::Overflow)?;
        self.events[i].refs = refs;
        self.files[f].posting = posting;
        Ok(PostPin { event, file })
    }
    /// Always call after delivery, including payload allocation failure.
    pub fn finish_post(&mut self, pin: PostPin) -> Result<(), PostFailure> {
        let result = (|| {
            let i = self.event_index(pin.event)?;
            let f = self.file_index(pin.file)?;
            let refs = self.events[i]
                .refs
                .checked_sub(1)
                .ok_or(EventError::Underflow)?;
            let posting = self.files[f]
                .posting
                .checked_sub(1)
                .ok_or(EventError::Underflow)?;
            self.events[i].refs = refs;
            self.reap(i);
            self.files[f].posting = posting;
            Ok(())
        })();
        result.map_err(|error| PostFailure { error, pin })
    }
    pub fn event_state(&self, h: EventHandle) -> Result<(bool, u32), EventError> {
        let i = self.event_index(h)?;
        Ok((self.events[i].active, self.events[i].refs))
    }
    pub fn posting_count(&self, h: FileHandle) -> Result<u32, EventError> {
        Ok(self.files[self.file_index(h)?].posting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_free_and_generation_prevent_stale_reuse() {
        let mut t = EventTable::<1, 1>::new();
        let f = t.open_file().unwrap();
        let a = t.allocate(f, 7, 9).unwrap();
        let reference = t.acquire(7, 9).unwrap();
        t.free(7, 9).unwrap();
        assert_eq!(t.event_state(a), Ok((false, 1)));
        assert!(matches!(t.begin_post(a), Err(EventError::Inactive)));
        assert_eq!(t.allocate(f, 7, 9), Err(EventError::Capacity));
        t.release(reference).unwrap();
        let next = t.allocate(f, 7, 9).unwrap();
        assert_ne!(a, next);
        assert_eq!(t.release(a), Err(EventError::Stale));
    }
    #[test]
    fn callback_can_race_free_and_close_without_destroying_pins() {
        let mut t = EventTable::<2, 1>::new();
        let f = t.open_file().unwrap();
        let e = t.allocate(f, 1, 2).unwrap();
        let pin = t.begin_post(e).unwrap();
        // Represents delivery outside the lock: teardown progresses meanwhile.
        assert_eq!(t.close_file(f), Err(EventError::Busy));
        assert_eq!(t.event_state(e), Ok((false, 1)));
        assert_eq!(t.posting_count(f), Ok(1));
        t.finish_post(pin).unwrap();
        assert_eq!(t.event_state(e), Err(EventError::Stale));
        t.close_file(f).unwrap();
        let newf = t.open_file().unwrap();
        assert_ne!(f, newf);
        assert_eq!(t.posting_count(f), Err(EventError::Stale));
    }
    #[test]
    fn references_and_two_posts_drain_independently() {
        let mut t = EventTable::<2, 1>::new();
        let f = t.open_file().unwrap();
        let e = t.allocate(f, 1, 2).unwrap();
        let r = t.acquire(1, 2).unwrap();
        let a = t.begin_post(e).unwrap();
        let b = t.begin_post(e).unwrap();
        t.purge_client(1);
        t.finish_post(a).unwrap();
        assert_eq!(t.event_state(e), Ok((false, 2)));
        t.release(r).unwrap();
        assert_eq!(t.event_state(e), Ok((false, 1)));
        t.finish_post(b).unwrap();
        assert_eq!(t.event_state(e), Err(EventError::Stale));
    }
    #[test]
    fn duplicate_key_crosses_files_and_underflow_does_not_mutate() {
        let mut t = EventTable::<2, 2>::new();
        let f = t.open_file().unwrap();
        let g = t.open_file().unwrap();
        let e = t.allocate(f, 1, 2).unwrap();
        assert_eq!(t.allocate(g, 1, 2), Err(EventError::Duplicate));
        assert_eq!(t.release(e), Err(EventError::Underflow));
        assert_eq!(t.event_state(e), Ok((true, 0)));
    }
    #[test]
    fn overflow_is_transactional_and_exhausted_generations_retire() {
        let mut t = EventTable::<1, 1>::new();
        let f = t.open_file().unwrap();
        let e = t.allocate(f, 1, 2).unwrap();
        t.files[f.slot].posting = u32::MAX;
        assert!(matches!(t.begin_post(e), Err(EventError::Overflow)));
        assert_eq!(t.event_state(e), Ok((true, 0)));
        t.files[f.slot].posting = 0;
        t.events[e.slot].refs = u32::MAX;
        assert_eq!(t.acquire(1, 2), Err(EventError::Overflow));
        assert_eq!(t.posting_count(f), Ok(0));
        t.events[e.slot].refs = 0;
        t.deactivate(e).unwrap();
        t.events[e.slot].generation = u64::MAX;
        assert_eq!(t.allocate(f, 1, 2), Err(EventError::Capacity));
    }
    #[test]
    fn cross_instance_handles_and_pin_cannot_alias() {
        let mut a = EventTable::<1, 1>::new();
        let mut b = EventTable::<1, 1>::new();
        let fa = a.open_file().unwrap();
        let fb = b.open_file().unwrap();
        let ea = a.allocate(fa, 1, 2).unwrap();
        let eb = b.allocate(fb, 1, 2).unwrap();
        assert_eq!(b.event_state(ea), Err(EventError::Stale));
        assert_eq!(b.close_file(fa), Err(EventError::Stale));
        assert_eq!(b.allocate(fa, 3, 4), Err(EventError::Stale));
        let pin = a.begin_post(ea).unwrap();
        let other = b.begin_post(eb).unwrap();
        let failure = b.finish_post(pin).unwrap_err();
        assert_eq!(failure.error, EventError::Stale);
        assert_eq!(b.posting_count(fb), Ok(1));
        assert_eq!(a.posting_count(fa), Ok(1));
        a.finish_post(failure.pin).unwrap();
        b.finish_post(other).unwrap();
        assert_eq!(a.posting_count(fa), Ok(0));
        assert_eq!(b.posting_count(fb), Ok(0));
    }
    #[test]
    fn ordinary_release_cannot_consume_posting_pin() {
        let mut t = EventTable::<1, 1>::new();
        let f = t.open_file().unwrap();
        let e = t.allocate(f, 1, 2).unwrap();
        let pin = t.begin_post(e).unwrap();
        assert_eq!(t.release(e), Err(EventError::Underflow));
        assert_eq!(t.event_state(e), Ok((true, 1)));
        t.finish_post(pin).unwrap();
    }
}
