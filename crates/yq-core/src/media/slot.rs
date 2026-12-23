//! "Latest item wins" slot: drops stale items instead of queueing them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bounded slot that keeps the newest items and counts everything dropped.
///
/// `put` on a full slot evicts and returns the oldest item; `take` removes the
/// newest item and drops every older item still in the slot. Both kinds of
/// drops are counted in [`LatestSlot::evicted`]. A `capacity` of 0 behaves
/// as 1.
pub struct LatestSlot<T> {
    queue: Mutex<VecDeque<T>>,
    available: Condvar,
    capacity: usize,
    evicted: AtomicU64,
}

impl<T> LatestSlot<T> {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            queue: Mutex::new(VecDeque::with_capacity(capacity)),
            available: Condvar::new(),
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
        evicted
    }

    /// Remove the newest item, waiting up to `timeout` for one to arrive; drop
    /// and count every older item still in the slot. `None` on timeout.
    pub fn take(&self, timeout: Duration) -> Option<T> {
        let deadline = Instant::now() + timeout;
        let mut queue = self.lock_queue();
        loop {
            if let Some(item) = queue.pop_back() {
                let dropped = queue.drain(..).count();
                if dropped > 0 {
                    self.evicted.fetch_add(dropped as u64, Ordering::Relaxed);
                }
                return Some(item);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (guard, _) = self
                .available
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue = guard;
        }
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
