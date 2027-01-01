//! "Latest item wins" slot: drops stale items instead of queueing them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

/// Bounded slot that keeps the newest items and counts everything dropped.
///
/// `put` on a full slot evicts and returns the oldest item; `take` removes the
/// newest item and drops every older item still in the slot. Both kinds of
/// drops are counted in [`LatestSlot::evicted`]. A `capacity` of 0 behaves
/// as 1.
pub struct LatestSlot<T> {
    queue: Mutex<VecDeque<T>>,
    available: Condvar,
    emptied: Condvar,
    async_notify: Notify,
    capacity: usize,
    evicted: AtomicU64,
}

impl<T> LatestSlot<T> {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            queue: Mutex::new(VecDeque::with_capacity(capacity)),
            available: Condvar::new(),
            emptied: Condvar::new(),
            async_notify: Notify::new(),
            capacity,
            evicted: AtomicU64::new(0),
        }
    }

    /// Push an item; when the slot is full the oldest item is removed and
    /// returned.
    pub fn put(&self, item: T) -> Option<T> {
        let evicted = {
            let mut queue = self.lock_queue();
            let evicted = if queue.len() >= self.capacity {
                queue.pop_front()
            } else {
                None
            };
            queue.push_back(item);
            evicted
        };
        if evicted.is_some() {
            self.evicted.fetch_add(1, Ordering::Relaxed);
        }
        self.available.notify_one();
        self.async_notify.notify_one();
        evicted
    }

    /// Non-blocking pop of the newest item, dropping and counting older ones.
    pub fn try_take(&self) -> Option<T> {
        let mut queue = self.lock_queue();
        let item = queue.pop_back()?;
        let dropped = queue.drain(..).count();
        if dropped > 0 {
            self.evicted.fetch_add(dropped as u64, Ordering::Relaxed);
        }
        self.emptied.notify_all();
        Some(item)
    }

    /// Async wait for the newest item without consuming a blocking-pool thread.
    pub async fn take_async(&self) -> T {
        loop {
            let notified = self.async_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(item) = self.try_take() {
                return item;
            }
            notified.await;
        }
    }

    /// Remove the newest item, waiting up to `timeout` for one to arrive; drop
    /// and count every older item still in the slot. `None` on timeout.
    pub fn take(&self, timeout: Duration) -> Option<T> {
        self.take_until(timeout, || false)
    }

    /// Wake a blocking consumer after changing its interrupt condition.
    /// Synchronizing with the queue lock closes the check-to-wait race.
    pub(super) fn wake_consumer(&self) {
        let _guard = self.lock_queue();
        self.available.notify_one();
    }

    /// An available item always wins over an interrupt. The predicate is
    /// called with the queue locked and must not re-enter the slot.
    pub(super) fn take_until(
        &self,
        timeout: Duration,
        interrupted: impl Fn() -> bool,
    ) -> Option<T> {
        let deadline = Instant::now() + timeout;
        let mut queue = self.lock_queue();
        loop {
            if let Some(item) = queue.pop_back() {
                let dropped = queue.drain(..).count();
                if dropped > 0 {
                    self.evicted.fetch_add(dropped as u64, Ordering::Relaxed);
                }
                self.emptied.notify_all();
                return Some(item);
            }
            let now = Instant::now();
            if now >= deadline || interrupted() {
                return None;
            }
            let (guard, _) = self
                .available
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = guard;
        }
    }

    /// Let a blocking producer defer its next item until the consumer takes
    /// the current one. A timeout leaves the item and eviction policy intact.
    pub(super) fn wait_until_empty(&self, timeout: Duration) -> bool {
        let (queue, _) = self
            .emptied
            .wait_timeout_while(self.lock_queue(), timeout, |q| !q.is_empty())
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queue.is_empty()
    }

    pub fn len(&self) -> usize {
        self.lock_queue().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock_queue().is_empty()
    }

    /// How many items have been evicted by `put` or dropped by `take`.
    pub fn evicted(&self) -> u64 {
        self.evicted.load(Ordering::Relaxed)
    }

    fn lock_queue(&self) -> MutexGuard<'_, VecDeque<T>> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Single-consumer handoff for the decoder. A blocked decoder already has
/// room for one frame. Reserve the first arrival for that specific wait,
/// even when the network completes the next frame before the OS wakes it.
/// While decoding, only the newest pending frame survives.
pub(crate) struct DecoderSlot<T> {
    state: Mutex<DecoderState<T>>,
    ready: Condvar,
    evicted: AtomicU64,
}

struct DecoderState<T> {
    waiting: bool,
    assigned: Option<T>,
    pending: Option<T>,
}

impl<T> DecoderSlot<T> {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(DecoderState {
                waiting: false,
                assigned: None,
                pending: None,
            }),
            ready: Condvar::new(),
            evicted: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, DecoderState<T>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(super) fn put(&self, item: T) -> Option<T> {
        let mut state = self.lock();
        if state.waiting {
            state.assigned = Some(item);
            state.waiting = false;
            drop(state);
            self.ready.notify_one();
            return None;
        }
        let replaced = state.pending.replace(item);
        if replaced.is_some() {
            self.evicted.fetch_add(1, Ordering::Relaxed);
        }
        replaced
    }

    pub(super) fn try_take(&self) -> Option<T> {
        self.lock().pending.take()
    }

    pub(super) fn take(&self, timeout: Duration) -> Option<T> {
        let mut state = self.lock();
        if let Some(item) = state.pending.take() {
            return Some(item);
        }
        state.waiting = true;
        let (mut state, _) = self
            .ready
            .wait_timeout_while(state, timeout, |s| s.waiting)
            .unwrap_or_else(|p| p.into_inner());
        state.waiting = false;
        state.assigned.take()
    }

    pub(super) fn evicted(&self) -> u64 {
        self.evicted.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_cannot_displace_the_frame_assigned_to_a_waiting_decoder() {
        let slot = DecoderSlot::new();
        // Model the interval between parking the decoder and scheduling it
        // again. All three completions arrive before it regains the lock.
        slot.lock().waiting = true;
        assert_eq!(slot.put(41), None);
        assert_eq!(slot.put(42), None);
        assert_eq!(slot.put(43), Some(42));
        assert_eq!(slot.lock().assigned.take(), Some(41));
        assert_eq!(slot.try_take(), Some(43));
        assert_eq!(slot.evicted(), 1);
        assert_eq!(slot.try_take(), None);
    }

    #[test]
    fn a_timed_out_decoder_wait_does_not_reserve_an_extra_frame() {
        let slot = DecoderSlot::new();
        assert_eq!(slot.take(Duration::ZERO), None);
        assert_eq!(slot.put(1), None);
        assert_eq!(slot.put(2), Some(1));
        assert_eq!(slot.take(Duration::ZERO), Some(2));
        assert_eq!(slot.evicted(), 1);
        assert_eq!(slot.try_take(), None);
    }

    #[tokio::test]
    async fn handoff_wakes_on_take_and_preserves_newest_wins_on_timeout() {
        let slot = std::sync::Arc::new(LatestSlot::new(1));
        slot.put(0);
        assert!(!slot.wait_until_empty(Duration::ZERO));
        assert_eq!(slot.put(1), Some(0));

        let producer = slot.clone();
        let next = std::thread::spawn(move || {
            assert!(producer.wait_until_empty(Duration::from_secs(2)));
            producer.put(2)
        });
        assert_eq!(slot.take_async().await, 1);
        assert_eq!(next.join().unwrap(), None);
        assert_eq!(slot.try_take(), Some(2));
        assert_eq!(slot.evicted(), 1);
    }
}
