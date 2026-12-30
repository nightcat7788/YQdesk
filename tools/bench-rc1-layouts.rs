//! Copy to crates/yq-core/examples/layouts.rs in an isolated checkout.
//! cargo run --locked --release -p yq-core --features testutil --example layouts
//! Measures live Rust allocation sizes, excluding allocator overhead and RSS.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use yq_core::media::fec::FecCodec;
use yq_core::protocol::{FramePlan, MAX_DATA_SHARDS, SHARD_TARGET_BYTES};

static BYTES: AtomicUsize = AtomicUsize::new(0);
struct Counting;
#[global_allocator]
static ALLOCATOR: Counting = Counting;

// SAFETY: forward identical layouts and pointers to the System allocator.
// Bookkeeping performs no allocations and never dereferences a pointer.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            BYTES.fetch_add(layout.size(), Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        BYTES.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn exercise(codec: &FecCodec, k: usize, ratio: u8) {
    let plan = FramePlan::for_payload((k * SHARD_TARGET_BYTES) as u32, ratio, 8).unwrap();
    assert_eq!(usize::from(plan.k), k);
    let m = usize::from(plan.m);
    let mut shards: Vec<Vec<u8>> = (0..k + m)
        .map(|i| vec![i as u8 + 1; usize::from(plan.shard_bytes)])
        .collect();
    codec.encode(k, m, &mut shards).unwrap();
    let mut received: Vec<_> = shards.into_iter().map(Some).collect();
    let expected = received[0].take();
    codec.reconstruct_data(k, m, &mut received).unwrap();
    assert_eq!(received[0], expected);
}

fn main() {
    exercise(&FecCodec::new(), 1, 1);
    let before = BYTES.load(Relaxed);
    let codec = FecCodec::new();
    let mut results = [0; 4];
    for (index, ratio) in [1, 2, 4, 8].into_iter().enumerate() {
        for k in 1..=MAX_DATA_SHARDS {
            exercise(&codec, k, ratio);
        }
        results[index] = BYTES.load(Relaxed) - before;
    }
    drop(codec);
    let residual = BYTES.load(Relaxed) as isize - before as isize;
    println!("live_bytes {results:?} residual {residual}");
}
