//! An in-process network link that impairs packets on purpose: seeded loss,
//! delay with jitter, a rate cap with a finite buffer, and blackout windows.
//!
//! Both endpoints run in this process on a custom transport; no packet
//! reaches a socket.  QUIC's loss recovery and congestion control see a real
//! datagram transport, so what a test observes is what the protocol does
//! under the profile, not a simulation of its behaviour.
//!
//! Only in builds with the `testutil` feature; the product never links a
//! custom transport.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, VecDeque},
    io,
    sync::{Arc, Mutex, MutexGuard},
    task::Poll,
    time::{Duration, Instant},
};

use bytes::Bytes;
use iroh::{
    EndpointId,
    endpoint::{
        Builder,
        presets::Preset,
        transports::{CustomEndpoint, CustomSender, CustomTransport, RecvInfo, Transmit},
    },
};
use iroh_base::CustomAddr;
use n0_watcher::{Direct, Watchable};
use tokio::sync::mpsc;

/// The transport id of this link in iroh's custom addresses (`YQ`).
pub const IMPAIR_TRANSPORT_ID: u64 = 0x5951;

/// How long one target of the walking jitter lasts.
const JITTER_STEP: Duration = Duration::from_millis(20);

/// The jitter target of step `k`.
fn shift_at(k: i128, span: Duration, seed: u64) -> i128 {
    Rng::new(seed.rotate_left(32) ^ (k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .signed_nanos(span)
}

/// How many packets an endpoint's inbox holds; a burst that overflows it is
/// dropped, as a real receive queue would.
const INBOX_CAPACITY: usize = 4096;

/// Bound the wait before checking for a new earlier head. On Windows
/// thread::sleep uses a high resolution timer, whereas timed parks can
/// round even a sub-millisecond wait up to an entire system tick.
const SLICE: Duration = Duration::from_micros(900);

/// The last stretch before a release time is spun, not slept: a plain
/// sleep lands a few tenths of a millisecond late, with spikes.
const SPIN_AHEAD: Duration = Duration::from_micros(500);

/// What the link does to packets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Profile {
    /// The fraction of packets dropped at random, each on its own.
    pub loss: f64,
    /// The one-way delay every packet gets before jitter is applied.
    pub delay: Duration,
    /// Every packet's delay moves by a uniform amount in `-jitter..=jitter`
    /// (never below zero).
    pub jitter: Duration,
    /// The link's rate in bits per second; `None` is unlimited.
    pub rate_bps: Option<u64>,
    /// The link's buffer in bytes with a rate cap: a packet that arrives at a
    /// full buffer is dropped.  `usize::MAX` without one.
    pub buffer_bytes: usize,
    /// The seed of the loss and jitter decisions.
    pub seed: u64,
    /// Whether the jitter is a shift that moves with time, so that packets
    /// close together get nearly the same delay, as they do behind one
    /// queue.  `false`: every packet draws its own shift.
    pub correlated_jitter: bool,
}

impl Profile {
    /// A clean link: nothing is impaired.
    pub const CLEAN: Profile = Profile {
        loss: 0.0,
        delay: Duration::ZERO,
        jitter: Duration::ZERO,
        rate_bps: None,
        buffer_bytes: usize::MAX,
        seed: 0,
        correlated_jitter: false,
    };

    /// M4's network: 2 % loss, a 30 ms round trip, ± 30 ms of jitter.
    pub const fn m4(seed: u64) -> Profile {
        Profile {
            loss: 0.02,
            delay: Duration::from_millis(15),
            jitter: Duration::from_millis(30),
            rate_bps: None,
            buffer_bytes: usize::MAX,
            seed,
            correlated_jitter: false,
        }
    }

    /// M4's network with a jitter that moves with time instead of per packet.
    pub const fn m4_correlated(seed: u64) -> Profile {
        Profile {
            correlated_jitter: true,
            ..Self::m4(seed)
        }
    }

    /// A link capped at `mbps` megabits per second, nothing else impaired,
    /// with a buffer of 100 ms of the link.
    pub const fn capped(mbps: u64, seed: u64) -> Profile {
        Self::capped_bps(mbps * 1_000_000, seed)
    }

    /// A link capped at `rate_bps` bits per second, nothing else impaired,
    /// with a buffer of 100 ms of the link.
    pub const fn capped_bps(rate_bps: u64, seed: u64) -> Profile {
        Profile {
            loss: 0.0,
            delay: Duration::ZERO,
            jitter: Duration::ZERO,
            rate_bps: Some(rate_bps),
            // 100 ms of the link, in whole packets.
            buffer_bytes: (rate_bps / 10 / 8 / 1200 + 1) as usize * 1200,
            seed,
            correlated_jitter: false,
        }
    }
}

/// Why the link dropped a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The random loss of the profile.
    Loss,
    /// The link's buffer was full (only with a rate cap).
    BufferFull,
    /// A blackout window was on.
    Blackout,
}

/// What the link did, for a test or a report to assert on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkStats {
    /// Packets handed to the link.
    pub sent: u64,
    /// Packets dropped by the random loss of the profile.
    pub dropped_loss: u64,
    /// Packets dropped at a full buffer.
    pub dropped_buffer: u64,
    /// Packets dropped in a blackout window.
    pub dropped_blackout: u64,
    /// Packets that found the receiving endpoint's inbox full or the
    /// endpoint gone.
    pub dropped_inbox: u64,
    /// Packets that reached an endpoint's inbox.
    pub delivered: u64,
    /// Bytes handed to the link, and bytes that reached an inbox.
    pub sent_bytes: u64,
    pub delivered_bytes: u64,
    /// The longest a packet waited for the rate cap.
    pub longest_wait: Duration,
    /// The most bytes waiting for the rate cap at once.
    pub peak_buffer_bytes: usize,
}

/// SplitMix64: tiny, public domain, and the same on every platform.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0x0BF5_8476_D1CE_4E5B);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0.0..1.0`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `-span..=span`, in whole nanoseconds.
    fn signed_nanos(&mut self, span: Duration) -> i128 {
        ((self.next_f64() * 2.0 - 1.0) * span.as_nanos() as f64).round() as i128
    }
}

/// What the link decided about one packet.
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// Drop it, for this reason.
    Drop(DropReason),
    /// Deliver it at this time.
    At(Instant),
}

/// A packet the link holds until its release time.
#[derive(Debug)]
pub struct Pending {
    release_at: Instant,
    seq: u64,
    data: Bytes,
    from: EndpointId,
    to: EndpointId,
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        self.release_at == other.release_at && self.seq == other.seq
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Pending {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // The earliest release comes out first; the sequence keeps two
        // packets with the same time in the order they arrived.
        self.release_at
            .cmp(&other.release_at)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

/// The link's decisions, apart from any runtime: every rule is a function of
/// this and the clock, so the rules have plain unit tests.
#[derive(Debug)]
pub struct Link {
    profile: Profile,
    rng: Rng,
    /// Both directions share a jitter timeline, local to this trial.
    jitter_origin: Option<Instant>,
    /// In order of transmission: when each packet waiting for the rate cap
    /// is on the wire, and how big it is.
    waiting: VecDeque<(Instant, usize)>,
    queue: BinaryHeap<Reverse<Pending>>,
    blackout_until: Option<Instant>,
    seq: u64,
    pub stats: LinkStats,
}

impl Link {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            rng: Rng::new(profile.seed),
            jitter_origin: None,
            waiting: VecDeque::new(),
            queue: BinaryHeap::new(),
            blackout_until: None,
            seq: 0,
            stats: LinkStats::default(),
        }
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Black out the link from `now` until `now + for_time`: nothing is
    /// delivered in the window, not even what was already queued.
    pub fn blackout(&mut self, now: Instant, for_time: Duration) {
        self.blackout_until = Some(now + for_time);
    }

    /// Whether a blackout is on at `now`.
    pub fn is_blacked_out(&self, now: Instant) -> bool {
        self.blackout_until.is_some_and(|until| now < until)
    }

    /// The next time the link has something to deliver, if anything.
    pub fn next_release(&self) -> Option<Instant> {
        self.queue.peek().map(|Reverse(pending)| pending.release_at)
    }

    /// The shift at `now` when the jitter moves with time: a new target
    /// every `JITTER_STEP`, reached by a straight line, so the delay moves
    /// by at most `2 * span` per step.
    fn walking_shift(&self, now: Instant, span: Duration) -> i128 {
        let step = JITTER_STEP.as_nanos() as i128;
        let at = now
            .saturating_duration_since(self.jitter_origin.unwrap_or(now))
            .as_nanos() as i128;
        let (k, part) = (at / step, (at % step) as f64 / step as f64);
        let (from, to) = (
            shift_at(k, span, self.profile.seed),
            shift_at(k + 1, span, self.profile.seed),
        );
        from + ((to - from) as f64 * part).round() as i128
    }

    /// Take the next packet to deliver at or before `now`.  A packet whose
    /// release falls in a blackout is dropped there.
    pub fn release_due(&mut self, now: Instant) -> Option<Pending> {
        loop {
            let due = match self.queue.peek() {
                Some(Reverse(pending)) => pending.release_at <= now,
                None => false,
            };
            if !due {
                return None;
            }
            let Reverse(pending) = self.queue.pop().expect("peeked");
            if self.is_blacked_out(now) {
                self.stats.dropped_blackout += 1;
                continue;
            }
            return Some(pending);
        }
    }

    /// Decide what happens to a packet of `len` bytes that arrives at `now`.
    pub fn admit(&mut self, now: Instant, len: usize) -> Admission {
        // A lost first packet still starts the clock. Using a process-wide
        // origin would give sequential same-seed trials different jitter.
        if self.profile.correlated_jitter {
            self.jitter_origin.get_or_insert(now);
        }
        self.stats.sent += 1;
        self.stats.sent_bytes += len as u64;
        if self.is_blacked_out(now) {
            self.stats.dropped_blackout += 1;
            return Admission::Drop(DropReason::Blackout);
        }
        if self.profile.loss > 0.0 && self.rng.next_f64() < self.profile.loss {
            self.stats.dropped_loss += 1;
            return Admission::Drop(DropReason::Loss);
        }
        // The rate cap: the packet goes on the wire once the wire is free,
        // and arrives when its last bit has left it.
        let (mut on_wire, mut arrival) = (now, now);
        if let Some(rate) = self.profile.rate_bps {
            self.expire_finished(now);
            let queued: usize = self.waiting.iter().map(|(_, bytes)| bytes).sum();
            if queued + len > self.profile.buffer_bytes {
                self.stats.dropped_buffer += 1;
                return Admission::Drop(DropReason::BufferFull);
            }
            if let Some(&(finish, _)) = self.waiting.back() {
                on_wire = on_wire.max(finish);
            }
            let finish = on_wire + Duration::from_secs_f64(len as f64 * 8.0 / rate as f64);
            arrival = finish;
            self.waiting.push_back((finish, len));
            let wait = on_wire.duration_since(now);
            self.stats.longest_wait = self.stats.longest_wait.max(wait);
            self.stats.peak_buffer_bytes = self.stats.peak_buffer_bytes.max(queued + len);
        }
        Admission::At(arrival + self.jittered_delay(now))
    }

    /// Put an admitted packet in the queue.
    pub fn hold(&mut self, pending: Pending) {
        self.seq += 1;
        let mut pending = pending;
        pending.seq = self.seq;
        self.queue.push(Reverse(pending));
    }

    fn expire_finished(&mut self, now: Instant) {
        while self
            .waiting
            .front()
            .is_some_and(|&(finish, _)| finish <= now)
        {
            self.waiting.pop_front();
        }
    }

    /// The profile's delay moved by its jitter, never below zero.
    fn jittered_delay(&mut self, now: Instant) -> Duration {
        let span = self.profile.jitter;
        let shift = if self.profile.correlated_jitter {
            self.walking_shift(now, span)
        } else {
            self.rng.signed_nanos(span)
        };
        if shift >= 0 {
            self.profile.delay + Duration::from_nanos(shift.min(u64::MAX as i128) as u64)
        } else {
            self.profile
                .delay
                .saturating_sub(Duration::from_nanos((-shift).min(u64::MAX as i128) as u64))
        }
    }
}

/// A packet on its way to an endpoint's inbox.
struct Packet {
    data: Bytes,
    from: EndpointId,
}

#[derive(Debug)]
struct NetworkInner {
    senders: BTreeMap<EndpointId, mpsc::Sender<Packet>>,
    /// Each endpoint's inbox until its transport binds.
    receivers: BTreeMap<EndpointId, mpsc::Receiver<Packet>>,
    link: Link,
    worker: Option<std::thread::Thread>,
    #[cfg(test)]
    delivery_trace: Option<Vec<(Instant, Instant)>>,
}

impl NetworkInner {
    fn enqueue(&mut self, pending: Pending) {
        let idle = self.link.next_release().is_none();
        self.link.hold(pending);
        if idle && let Some(worker) = &self.worker {
            // A park token survives the gap between observing an empty
            // queue and actually parking. Only the empty->busy edge needs it.
            worker.unpark();
        }
    }
}

/// The impaired link between the endpoints of this process that join it.
#[derive(Debug)]
pub struct ImpairNetwork {
    inner: Mutex<NetworkInner>,
}

impl Drop for ImpairNetwork {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|p| p.into_inner());
        if let Some(worker) = &inner.worker {
            worker.unpark();
        }
    }
}

impl ImpairNetwork {
    pub fn new(profile: Profile) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(NetworkInner {
                senders: BTreeMap::new(),
                receivers: BTreeMap::new(),
                link: Link::new(profile),
                worker: None,
                #[cfg(test)]
                delivery_trace: None,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, NetworkInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Registers `id` on the link and returns the transport to give that
    /// endpoint's builder.  Fails if the id is already on the link.
    pub fn create_transport(self: &Arc<Self>, id: EndpointId) -> io::Result<Arc<ImpairTransport>> {
        let mut inner = self.lock();
        if inner.senders.contains_key(&id) {
            return Err(io::Error::other("endpoint id already on the link"));
        }
        let (sender, receiver) = mpsc::channel(INBOX_CAPACITY);
        inner.senders.insert(id, sender);
        inner.receivers.insert(id, receiver);
        drop(inner);
        Ok(Arc::new(ImpairTransport {
            id,
            network: Arc::clone(self),
            local: Watchable::new(vec![addr_of(id)]),
        }))
    }

    /// Starts the thread that moves held packets to their inboxes when
    /// their time comes. A clean or idle link parks indefinitely. Neither
    /// parking nor waiting for a far-off deadline keeps the network alive.
    pub fn start(self: &Arc<Self>) {
        drop(self.spawn_worker());
    }

    fn spawn_worker(self: &Arc<Self>) -> Option<std::thread::JoinHandle<()>> {
        // Publish the wake handle under the same lock as the queue so the
        // first enqueue cannot race the worker's initial check.
        let mut inner = self.lock();
        if inner.worker.is_some() {
            return None;
        }
        let network = Arc::downgrade(self);
        // Don't start a trace with an unstarted worker. Under CPU pressure
        // Windows can defer a new thread for an entire scheduling quantum.
        let (started, ready) = std::sync::mpsc::sync_channel(0);
        let worker = std::thread::Builder::new()
            .name("yq-impair-link".into())
            .spawn(move || {
                #[cfg(windows)]
                let _priority = crate::thread_priority::PriorityGuard::link_clock();
                if started.send(()).is_err() {
                    return;
                }
                let next_release = || loop {
                    let link = network.upgrade()?;
                    let next = link.lock().link.next_release();
                    if next.is_some() {
                        return next;
                    }
                    drop(link);
                    std::thread::park();
                };
                while wait_until(next_release) {
                    let Some(link) = network.upgrade() else { break };
                    link.deliver_due();
                }
            })
            .expect("the link's thread starts");
        inner.worker = Some(worker.thread().clone());
        drop(inner);
        ready.recv().expect("the link worker is ready");
        Some(worker)
    }

    fn deliver_due(&self) {
        loop {
            let mut inner = self.lock();
            let Some(pending) = inner.link.release_due(Instant::now()) else {
                return;
            };
            deliver(&mut inner, pending);
        }
    }

    /// Hands one packet to the link.  A packet that is due at once on an
    /// empty queue or ahead of a later release goes straight to its inbox.
    /// Never bypass a queued packet with an equal or earlier release.
    fn send(&self, from: EndpointId, to: EndpointId, slice: &[u8]) {
        let now = Instant::now();
        let mut inner = self.lock();
        let Admission::At(release_at) = inner.link.admit(now, slice.len()) else {
            return;
        };
        let pending = Pending {
            release_at,
            seq: 0,
            data: Bytes::copy_from_slice(slice),
            from,
            to,
        };
        if release_at <= now
            && inner
                .link
                .next_release()
                .is_none_or(|head| head > release_at)
        {
            deliver(&mut inner, pending);
        } else {
            inner.enqueue(pending);
        }
    }

    /// Black out the link now, for `for_time`.
    pub fn blackout(&self, for_time: Duration) {
        self.lock().link.blackout(Instant::now(), for_time);
    }

    pub fn stats(&self) -> LinkStats {
        self.lock().link.stats
    }
}

/// Puts one released packet in its endpoint's inbox, or counts why not.
fn deliver(inner: &mut NetworkInner, pending: Pending) {
    let bytes = pending.data.len();
    let delivered = match inner.senders.get(&pending.to) {
        Some(inbox) => inbox
            .try_send(Packet {
                data: pending.data,
                from: pending.from,
            })
            .is_ok(),
        None => false,
    };
    if delivered {
        #[cfg(test)]
        if let Some(trace) = &mut inner.delivery_trace {
            trace.push((pending.release_at, Instant::now()));
        }
        inner.link.stats.delivered += 1;
        inner.link.stats.delivered_bytes += bytes as u64;
    } else {
        inner.link.stats.dropped_inbox += 1;
    }
}

/// Sleeps until the queue's earliest release is at hand, then spins: in
/// slices, with the earliest release re-read on every slice, because a
/// packet may join the queue with an earlier release time meanwhile and
/// must not wait for the target the wait started with.
fn wait_until(mut next_release: impl FnMut() -> Option<Instant>) -> bool {
    while let Some(at) = next_release() {
        let left = at.saturating_duration_since(Instant::now());
        if left <= SPIN_AHEAD {
            while Instant::now() < at {
                std::hint::spin_loop();
            }
            return true;
        }
        // Wake before the target. Sleeping for the whole remainder used
        // to put every timer overshoot on the delivery critical path.
        std::thread::sleep((left - SPIN_AHEAD).min(SLICE));
    }
    false
}

/// The address a ticket carries for an endpoint that sits on a link: its
/// id and the link's address.  `Endpoint::addr` lists no custom addresses.
pub fn link_address(endpoint: &iroh::Endpoint) -> iroh::EndpointAddr {
    let id = endpoint.addr().id;
    iroh::EndpointAddr {
        id,
        addrs: [iroh::TransportAddr::Custom(addr_of(id))]
            .into_iter()
            .collect(),
    }
}

/// The transport one endpoint registers: it names the endpoint on the link.
#[derive(Debug)]
pub struct ImpairTransport {
    id: EndpointId,
    network: Arc<ImpairNetwork>,
    local: Watchable<Vec<CustomAddr>>,
}

/// The endpoint's address on the link: its id under this transport's id.
pub fn addr_of(id: EndpointId) -> CustomAddr {
    CustomAddr::from_parts(IMPAIR_TRANSPORT_ID, id.as_bytes())
}

fn id_of(addr: &CustomAddr) -> Option<EndpointId> {
    if addr.id() != IMPAIR_TRANSPORT_ID {
        return None;
    }
    let bytes: [u8; 32] = addr.data().try_into().ok()?;
    EndpointId::from_bytes(&bytes).ok()
}

/// What the endpoint's builder gets: the transport, and nothing to look
/// addresses up with (a ticket carries the custom address itself).
/// A new type, because a foreign trait cannot be implemented for
/// `Arc` of a local type.
#[derive(Debug)]
pub struct ImpairPreset(pub Arc<ImpairTransport>);

impl Preset for ImpairPreset {
    fn apply(self, builder: Builder) -> Builder {
        builder.add_custom_transport(self.0.clone())
    }
}

#[derive(Debug)]
struct ImpairEndpoint {
    id: EndpointId,
    network: Arc<ImpairNetwork>,
    receiver: mpsc::Receiver<Packet>,
    local: Watchable<Vec<CustomAddr>>,
}

#[derive(Debug)]
struct ImpairSender {
    id: EndpointId,
    network: Arc<ImpairNetwork>,
}

impl CustomTransport for ImpairTransport {
    fn bind(&self) -> io::Result<Box<dyn CustomEndpoint>> {
        let receiver = self
            .network
            .lock()
            .receivers
            .remove(&self.id)
            .ok_or_else(|| io::Error::other("endpoint not on the link, or bound twice"))?;
        Ok(Box::new(ImpairEndpoint {
            id: self.id,
            network: Arc::clone(&self.network),
            receiver,
            local: self.local.clone(),
        }))
    }
}

impl CustomEndpoint for ImpairEndpoint {
    fn watch_local_addrs(&self) -> Direct<Vec<CustomAddr>> {
        self.local.watch()
    }

    fn create_sender(&self) -> Arc<dyn CustomSender> {
        Arc::new(ImpairSender {
            id: self.id,
            network: Arc::clone(&self.network),
        })
    }

    fn poll_recv(
        &mut self,
        cx: &mut std::task::Context<'_>,
        bufs: &mut [io::IoSliceMut<'_>],
        metas: &mut [noq_udp::RecvMeta],
        recv_infos: &mut [RecvInfo],
    ) -> Poll<io::Result<usize>> {
        assert_eq!(bufs.len(), metas.len(), "non matching bufs & metas");
        assert_eq!(
            bufs.len(),
            recv_infos.len(),
            "non matching bufs & recv_infos"
        );
        let n = bufs.len();
        if n == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut packets = Vec::with_capacity(n);
        match self.receiver.poll_recv_many(cx, &mut packets, n) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(0) => return Poll::Ready(Err(io::Error::other("link closed"))),
            Poll::Ready(count) => count,
        };
        let mut filled = 0;
        for (i, packet) in packets.into_iter().enumerate() {
            let Some(buf) = bufs.get_mut(i) else { break };
            if buf.len() < packet.data.len() {
                break;
            }
            buf[..packet.data.len()].copy_from_slice(&packet.data);
            recv_infos[i] = RecvInfo::new(addr_of(packet.from), Some(addr_of(self.id)));
            metas[i].len = packet.data.len();
            metas[i].stride = packet.data.len();
            filled += 1;
        }
        if filled > 0 {
            Poll::Ready(Ok(filled))
        } else {
            Poll::Pending
        }
    }
}

impl CustomSender for ImpairSender {
    fn is_valid_send_addr(&self, addr: &CustomAddr) -> bool {
        addr.id() == IMPAIR_TRANSPORT_ID
    }

    fn poll_send(
        &self,
        _cx: &mut std::task::Context<'_>,
        dst: &CustomAddr,
        _src: Option<&CustomAddr>,
        transmit: &Transmit<'_>,
    ) -> Poll<io::Result<()>> {
        let Some(to) = id_of(dst) else {
            return Poll::Ready(Err(io::Error::other("not an address on this link")));
        };
        // One transmit is one packet: the endpoint does not batch (the
        // default `max_transmit_segments` is 1), but GSO slices are honoured.
        let segment = transmit.segment_size.unwrap_or(transmit.contents.len());
        for slice in transmit.contents.chunks(segment.max(1)) {
            self.network.send(self.id, to, slice);
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(byte: u8) -> EndpointId {
        // An endpoint id is a public key: any 32 bytes are not one.
        iroh::SecretKey::from([byte; 32]).public()
    }

    #[test]
    fn the_same_seed_makes_the_same_decisions() {
        let now = Instant::now();
        let run = |seed: u64| {
            let mut link = Link::new(Profile::m4(seed));
            (0..2000)
                .map(|i| link.admit(now, 1200 + (i % 3) * 37))
                .collect::<Vec<_>>()
        };
        assert_eq!(run(42), run(42));
        assert_ne!(run(42), run(43));
    }

    #[test]
    fn correlated_jitter_replays_at_the_same_offsets_on_separate_links() {
        let run = |start: Instant, seed| {
            let mut link = Link::new(Profile {
                loss: 0.0,
                delay: Duration::from_millis(50),
                ..Profile::m4_correlated(seed)
            });
            [0, 0, 5, 10, 20, 21, 41, 500, 4400].map(|ms| {
                let now = start + Duration::from_millis(ms);
                let Admission::At(at) = link.admit(now, 1200) else {
                    panic!("unexpected drop");
                };
                at - now
            })
        };
        let now = Instant::now();
        let delays = run(now, 42);
        assert_eq!(delays, run(now + Duration::from_millis(4407), 42));
        assert_ne!(delays, run(now, 43));
        assert_eq!(delays[0], delays[1]);
        // Interpolation at 10 ms splits one 20 ms step, rounded to a ns.
        let mid = (delays[0] + delays[4]) / 2;
        assert!(mid.abs_diff(delays[3]) <= Duration::from_nanos(1));
    }

    #[test]
    fn correlated_jitter_starts_even_if_the_first_packet_is_lost() {
        let now = Instant::now();
        let mut link = Link::new(Profile {
            loss: 0.0,
            delay: Duration::from_millis(50),
            ..Profile::m4_correlated(42)
        });
        link.blackout(now, JITTER_STEP);
        assert_eq!(link.admit(now, 1200), Admission::Drop(DropReason::Blackout));
        let expected = 50_000_000 + shift_at(1, link.profile.jitter, 42);
        assert_eq!(
            link.admit(now + JITTER_STEP, 1200),
            Admission::At(now + JITTER_STEP + Duration::from_nanos(expected as u64))
        );
    }

    #[test]
    fn two_percent_loss_is_two_percent_over_many_packets() {
        let mut link = Link::new(Profile::m4(1));
        let now = Instant::now();
        for _ in 0..100_000 {
            link.admit(now, 1200);
        }
        let loss = link.stats.dropped_loss as f64 / link.stats.sent as f64;
        assert!((0.018..=0.022).contains(&loss), "{loss:.4}");
    }

    #[test]
    fn jitter_stays_in_its_span_and_never_below_zero() {
        let mut link = Link::new(Profile::m4(5));
        let now = Instant::now();
        let (mut seen_low, mut seen_high) = (false, false);
        for _ in 0..4000 {
            match link.admit(now, 1200) {
                Admission::At(at) => {
                    // 15 ms minus up to 30 (so zero) up to 15 plus 30.
                    let delay = at - now;
                    assert!(delay <= Duration::from_millis(45), "{delay:?}");
                    seen_low |= delay < Duration::from_millis(5);
                    seen_high |= delay > Duration::from_millis(40);
                }
                Admission::Drop(DropReason::Loss) => {}
                other => panic!("{other:?}"),
            }
        }
        assert!(seen_low && seen_high, "the jitter never reached both ends");
    }

    #[test]
    fn a_rate_cap_queues_packets_and_a_full_buffer_drops() {
        // 1 Mbit/s: a 1200-byte packet is 9.6 ms on the wire; the buffer is
        // 100 ms of the link, which is eleven such packets.
        let mut link = Link::new(Profile::capped(1, 0));
        let now = Instant::now();
        assert_eq!(
            link.admit(now, 1200),
            Admission::At(now + Duration::from_micros(9600))
        );
        assert_eq!(
            link.admit(now, 1200),
            Admission::At(now + Duration::from_micros(19200))
        );
        for _ in 0..9 {
            assert!(matches!(link.admit(now, 1200), Admission::At(_)));
        }
        assert_eq!(
            link.admit(now, 1200),
            Admission::Drop(DropReason::BufferFull)
        );
        assert_eq!(link.stats.dropped_buffer, 1);
        assert_eq!(link.stats.peak_buffer_bytes, 13200);
        assert_eq!(link.stats.longest_wait, Duration::from_millis(96));
        // Once the wire is free again there is room.
        assert!(matches!(
            link.admit(now + Duration::from_millis(200), 1200),
            Admission::At(_)
        ));
    }

    #[test]
    fn a_blackout_drops_arrivals_and_releases_falling_inside_it() {
        let mut link = Link::new(Profile {
            delay: Duration::from_millis(50),
            ..Profile::CLEAN
        });
        let now = Instant::now();
        let Admission::At(release) = link.admit(now, 1200) else {
            panic!("a clean link drops nothing");
        };
        link.hold(Pending {
            release_at: release,
            seq: 0,
            data: Bytes::from_static(&[1]),
            from: id(1),
            to: id(2),
        });
        link.blackout(now + Duration::from_millis(10), Duration::from_millis(100));
        // Arriving in the window: dropped on the spot.
        assert_eq!(
            link.admit(now + Duration::from_millis(20), 1200),
            Admission::Drop(DropReason::Blackout)
        );
        // Queued before the window but due inside it: dropped when due.
        assert!(link.release_due(now + Duration::from_millis(60)).is_none());
        assert_eq!(link.stats.dropped_blackout, 2);
        assert!(!link.is_blacked_out(now + Duration::from_millis(111)));
    }

    #[test]
    fn same_time_releases_come_out_in_arrival_order() {
        let mut link = Link::new(Profile {
            delay: Duration::from_millis(10),
            ..Profile::CLEAN
        });
        let now = Instant::now();
        let mut release = None;
        for byte in 1u8..=3 {
            let Admission::At(at) = link.admit(now, 1200) else {
                panic!("a clean link drops nothing");
            };
            // One `now` for all and no jitter: the packets share a release
            // time, and the heap must keep their arrival order.
            match release {
                Some(seen) => assert_eq!(at, seen),
                None => release = Some(at),
            }
            link.hold(Pending {
                release_at: at,
                seq: 0,
                data: Bytes::from(vec![byte]),
                from: id(1),
                to: id(2),
            });
        }
        let at = release.expect("the first packet got a release time");
        for byte in 1u8..=3 {
            let pending = link.release_due(at).expect("the packet is due");
            assert_eq!(&pending.data[..], &[byte]);
        }
        assert!(link.release_due(at).is_none());
    }

    #[test]
    fn worker_wakes_for_arrivals_and_stops_on_drop_even_with_a_distant_deadline() {
        for distant in [false, true] {
            let network = ImpairNetwork::new(Profile {
                delay: Duration::from_millis(2),
                ..Profile::CLEAN
            });
            let (from, to) = (id(1), id(2));
            let receiver = network.create_transport(to).unwrap();
            let worker = network.spawn_worker().unwrap();
            assert!(network.spawn_worker().is_none());
            let mut inbox = network.lock().receivers.remove(&to).unwrap();
            // The first send can precede the initial park. The others
            // follow a drain and exercise the transition back to idle.
            for packet in 0..3u8 {
                network.send(from, to, &[packet]);
                let deadline = Instant::now() + Duration::from_secs(1);
                loop {
                    if let Ok(arrived) = inbox.try_recv() {
                        assert_eq!(arrived.data.as_ref(), &[packet]);
                        break;
                    }
                    assert!(Instant::now() < deadline, "missed wake for {packet}");
                    std::thread::sleep(SLICE);
                }
            }
            if distant {
                network.lock().enqueue(Pending {
                    release_at: Instant::now() + Duration::from_secs(60),
                    seq: 0,
                    data: Bytes::new(),
                    from,
                    to,
                });
            }
            drop(receiver);
            drop(network);
            let deadline = Instant::now() + Duration::from_secs(1);
            while !worker.is_finished() {
                assert!(Instant::now() < deadline, "worker outlived network");
                std::thread::sleep(SLICE);
            }
            worker.join().unwrap();
        }
    }

    #[test]
    fn instant_packets_bypass_only_future_releases() {
        let network = ImpairNetwork::new(Profile::CLEAN);
        let (from, to) = (id(1), id(2));
        let _transport = network.create_transport(to).unwrap();
        let mut inbox = network.lock().receivers.remove(&to).unwrap();
        let queue = |release_at, byte| {
            network.lock().enqueue(Pending {
                release_at,
                seq: 0,
                data: Bytes::from(vec![byte]),
                from,
                to,
            });
        };
        // No worker. The immediately eligible packet should arrive
        // synchronously, but never jump an already due packet.
        queue(Instant::now() + Duration::from_secs(60), 4u8);
        network.send(from, to, &[1]);
        assert_eq!(inbox.try_recv().unwrap().data.as_ref(), &[1]);
        queue(Instant::now(), 2);
        network.send(from, to, &[3]);
        assert!(inbox.try_recv().is_err());
        network.deliver_due();
        assert_eq!(inbox.try_recv().unwrap().data.as_ref(), &[2]);
        assert_eq!(inbox.try_recv().unwrap().data.as_ref(), &[3]);
        assert_eq!(network.stats().delivered_bytes, 3);
    }

    #[test]
    fn the_wait_re_targets_when_an_earlier_release_joins() {
        // The queue's head sits 600 ms out; 100 ms in, a packet joins with a
        // 200 ms release.  The wait must come back at the earlier time, not
        // hold the packet to the target it started with.  The times are the
        // original 60/20/10 ms scaled tenfold: the mechanism under test is
        // identical, and the loaded machine's scheduling noise (thread
        // wake-ups, the timer slices, the send landing late) stays an order
        // of magnitude under the margins, where at the original scale it
        // could exceed the 45 ms ceiling by itself.
        let (tx, rx) = std::sync::mpsc::channel::<Instant>();
        let started = Instant::now();
        let late = started + Duration::from_millis(600);
        let early = started + Duration::from_millis(200);
        let waiter = std::thread::spawn(move || {
            let mut head = late;
            assert!(wait_until(|| {
                if let Ok(joined) = rx.try_recv() {
                    head = head.min(joined);
                }
                Some(head)
            }));
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(100));
        tx.send(early).expect("the waiter is still there");
        let waited = waiter.join().expect("the waiter did not panic");
        assert!(waited >= Duration::from_millis(180), "{waited:?}");
        // Held to the head would be >= 600 ms: any return below 550 proves
        // the wait took the joiner's earlier release.
        assert!(waited < Duration::from_millis(550), "{waited:?}");
    }

    #[test]
    fn a_packet_joined_behind_a_later_head_is_not_held_to_the_head() {
        // Seed 3 draws the opening this test needs (SplitMix64 is fixed):
        // more than ten of the packets after the first draw a release at
        // least 15 ms before the first packet's - a wait that stays on its
        // first target holds them back to the head's release instead of
        // theirs.  The sends go back to back, without pacing: the draws are
        // what the seed fixes, and the original 1 ms spacing stretched under
        // machine load until every later release sat past the head's and the
        // opening was gone - a premise only the machine's speed decided.
        let profile = Profile {
            delay: Duration::from_millis(15),
            jitter: Duration::from_millis(30),
            seed: 3,
            ..Profile::CLEAN
        };
        let network = ImpairNetwork::new(profile);
        network.start();
        let (from, to) = (id(1), id(2));
        // The receiver must be on the link for its inbox to exist; nothing
        // reads it, the channel buffer holds the packets for this test.
        let _receiver = network
            .create_transport(to)
            .expect("the receiver joins the link");
        let packets = 60usize;

        // Timestamp each successful inbox insertion on the delivery thread.
        // A sampler polling stats can wake late and attribute its entire
        // scheduling delay to a burst of packets that arrived on time.
        network.lock().delivery_trace = Some(Vec::with_capacity(packets));
        let deadline = Instant::now() + Duration::from_secs(5);

        // Send back to back and record each packet's own release time as the
        // link decides it.  The delivery thread is under test here, so the
        // sends go through the same lock it uses.  admit and hold share one
        // lock hold, so a release is never older than its packet's arrival
        // and the delivery lateness checked below stays the delivery
        // thread's own, however much the send loop itself is delayed.
        let mut releases = Vec::new();
        for i in 0..packets {
            let now = Instant::now();
            let release = {
                let mut inner = network.lock();
                let Admission::At(release) = inner.link.admit(now, 200) else {
                    panic!("a loss-free link drops nothing");
                };
                inner.enqueue(Pending {
                    release_at: release,
                    seq: 0,
                    data: Bytes::from(vec![i as u8]),
                    from,
                    to,
                });
                release
            };
            releases.push(release);
        }
        let head = releases[0];
        let joiners = releases[1..]
            .iter()
            .filter(|r| **r <= head - Duration::from_millis(15))
            .count();
        assert!(
            joiners >= 10,
            "the seed did not draw the head-heavy opening this test needs: \
             only {joiners} of the {} packets after the first join at least 15 ms early",
            releases.len() - 1
        );

        let stats = loop {
            let stats = network.stats();
            let seen = stats.delivered;
            assert!(
                Instant::now() < deadline,
                "only {seen} of {packets} packets delivered in 5s: {stats:?}"
            );
            if seen == packets as u64 {
                break stats;
            }
            std::thread::sleep(Duration::from_micros(200));
        };
        assert_eq!(stats.delivered, packets as u64, "{stats:?}");
        assert_eq!(stats.dropped_inbox, 0, "{stats:?}");
        let trace = network.lock().delivery_trace.take().unwrap();
        assert_eq!(trace.len(), packets);
        releases.sort_unstable();
        let mut lateness = Vec::with_capacity(packets);
        for ((scheduled, out), release) in trace.into_iter().zip(releases) {
            assert_eq!(scheduled, release, "release order changed");
            assert!(out >= release, "packet arrived before its deadline");
            let late = out.duration_since(release);
            lateness.push(late);
        }
        lateness.sort_unstable();
        println!(
            "impair inbox: {packets} delivered, {joiners} early joiners, lateness us p95 {} max {}",
            lateness[(packets * 95).div_ceil(100) - 1].as_micros(),
            lateness[packets - 1].as_micros()
        );
        #[cfg(not(debug_assertions))]
        for late in lateness.into_iter().rev() {
            assert!(
                late <= Duration::from_millis(5),
                "a packet landed {late:?} after its own release"
            );
        }
    }
}
