//! The frozen 12-byte shard header and the per-frame sharding plan.
//!
//! A frame protected by redundancy travels cut into `k` data shards with `m`
//! Reed-Solomon parity shards computed behind them (GF(2^8)). Reed-Solomon
//! reconstructs from any `k` shards; it never detects corruption — so the
//! header's layout, the rotation over the actual stripes and the last
//! shard's length are pinned here, and every bound is checked before any
//! shard buffer is allocated.

use super::frame::FrameHeader;

/// The frozen shard header's length on the wire.
pub const SHARD_HEADER_LEN: usize = 12;
/// The order of GF(2^8): `k + m` never passes it (reconstruction inverts a
/// k×k matrix once, so a small `k` is a hard constraint).
pub const MAX_TOTAL_SHARDS: usize = 256;
/// The data-shard cap for one frame (the cutting rule for `k`).
pub const MAX_DATA_SHARDS: usize = 64;
/// The shard target for small frames; big frames grow the shard so `k`
/// stays under [`MAX_DATA_SHARDS`].
pub const SHARD_TARGET_BYTES: usize = 1024;
/// The common denominator of the ratio ladder (0, 1, 2, 4, 8 / 32).
pub const FEC_RATIO_DEN: u32 = 32;

/// The frozen little-endian wire layout:
/// `stripe:u8 | stripes:u8 | k:u16 | m:u16 | shard_bytes:u16 | last_bytes:u32`.
///
/// `last_bytes` is the payload bytes of the last data shard
/// (1..=shard_bytes); every other shard is `shard_bytes` long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShardHeader {
    /// This stream's index within the frame, `< stripes`.
    pub stripe: u8,
    /// How many streams actually carry the frame (≤ the sender's configured n).
    pub stripes: u8,
    /// The data shard count.
    pub k: u16,
    /// The parity shard count.
    pub m: u16,
    /// The common shard length.
    pub shard_bytes: u16,
    /// The payload bytes of the last data shard.
    pub last_bytes: u32,
}

impl ShardHeader {
    /// Encodes to exactly [`SHARD_HEADER_LEN`] bytes. The layout is frozen;
    /// changing it is a protocol change.
    pub fn encode(&self) -> [u8; SHARD_HEADER_LEN] {
        let mut out = [0u8; SHARD_HEADER_LEN];
        out[0] = self.stripe;
        out[1] = self.stripes;
        out[2..4].copy_from_slice(&self.k.to_le_bytes());
        out[4..6].copy_from_slice(&self.m.to_le_bytes());
        out[6..8].copy_from_slice(&self.shard_bytes.to_le_bytes());
        out[8..12].copy_from_slice(&self.last_bytes.to_le_bytes());
        out
    }

    /// Fixed-length parse: it never fails and never decides semantics;
    /// the semantics live in [`is_valid`](Self::is_valid) and
    /// [`matches_frame`](Self::matches_frame).
    pub fn decode(bytes: &[u8; SHARD_HEADER_LEN]) -> ShardHeader {
        ShardHeader {
            stripe: bytes[0],
            stripes: bytes[1],
            k: u16::from_le_bytes([bytes[2], bytes[3]]),
            m: u16::from_le_bytes([bytes[4], bytes[5]]),
            shard_bytes: u16::from_le_bytes([bytes[6], bytes[7]]),
            last_bytes: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        }
    }

    /// Structurally lawful: `1 ≤ stripe < stripes`, `k ≥ 1`, `m ≥ 1`,
    /// `k + m ≤ MAX_TOTAL_SHARDS`, `shard_bytes ≥ 1` and
    /// `1 ≤ last_bytes ≤ shard_bytes`.
    pub fn is_valid(&self) -> bool {
        self.stripes >= 1
            && self.stripe < self.stripes
            && self.k >= 1
            && self.m >= 1
            && self.k as usize + self.m as usize <= MAX_TOTAL_SHARDS
            && self.shard_bytes >= 1
            && self.last_bytes >= 1
            && self.last_bytes <= self.shard_bytes as u32
    }

    /// Consistent with the frame header:
    /// `(k−1)·shard_bytes + last_bytes == payload_len`. A mismatch means one
    /// of the two headers is lying; Reed-Solomon would reconstruct garbage
    /// and report success, so this is checked before any shard is used.
    pub fn matches_frame(&self, frame: &FrameHeader) -> bool {
        if self.k == 0 {
            // No data shards: there is no last shard, no identity holds.
            return false;
        }
        (self.k as u64 - 1) * self.shard_bytes as u64 + self.last_bytes as u64
            == frame.payload_len as u64
    }

    /// The shard count the codec sees: `k + m`.
    pub fn total_shards(&self) -> usize {
        self.k as usize + self.m as usize
    }

    /// The length of the shard at `index`: `shard_bytes`, except
    /// `index == k−1` carries `last_bytes` of payload.
    pub fn shard_len(&self, index: usize) -> usize {
        if self.k != 0 && index == self.k as usize - 1 {
            self.last_bytes as usize
        } else {
            self.shard_bytes as usize
        }
    }
}

/// One frame's sharding plan — derived, never read off the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramePlan {
    pub k: u16,
    pub m: u16,
    pub n: u8,
    pub shard_bytes: u16,
}

impl FramePlan {
    /// Cuts a payload of `payload_len` bytes into shards with parity
    /// `ratio_num / FEC_RATIO_DEN` on at most `max_stripes` streams.
    ///
    /// `None` — the frame travels as a plain single-stream frame instead —
    /// when `payload_len == 0`, `ratio_num == 0` (no parity, no shard
    /// frame), `max_stripes == 0`, or the shard length would pass
    /// `u16::MAX` (a frame beyond 64 × 65535 bytes).
    ///
    /// `k = min(MAX_DATA_SHARDS, ceil(payload / SHARD_TARGET_BYTES))`;
    /// `shard_bytes = ceil(payload / k)`; `m = ceil(k·ratio_num / FEC_RATIO_DEN)`,
    /// clamped inside `MAX_TOTAL_SHARDS − k`.
    pub fn for_payload(payload_len: u32, ratio_num: u8, max_stripes: u8) -> Option<FramePlan> {
        if payload_len == 0 || ratio_num == 0 || max_stripes == 0 {
            return None;
        }
        let payload = payload_len as usize;
        let k = payload.div_ceil(SHARD_TARGET_BYTES).min(MAX_DATA_SHARDS);
        let shard_bytes = payload.div_ceil(k);
        if shard_bytes > u16::MAX as usize {
            return None;
        }
        let m = ((k as u32 * ratio_num as u32).div_ceil(FEC_RATIO_DEN) as usize)
            .min(MAX_TOTAL_SHARDS - k);
        Some(FramePlan {
            k: k as u16,
            m: m as u16,
            n: max_stripes,
            shard_bytes: shard_bytes as u16,
        })
    }

    /// The shard count the codec sees: `k + m`.
    pub fn total_shards(&self) -> usize {
        self.k as usize + self.m as usize
    }

    /// The streams the frame actually rides on: `min(n, k + m)` — shards
    /// fewer than streams must not open empty streams.
    pub fn stripe_count(&self) -> u8 {
        (self.n as usize).min(self.total_shards()) as u8
    }

    /// The parity bytes the frame adds: `m · shard_bytes`.
    pub fn parity_bytes(&self) -> u64 {
        self.m as u64 * self.shard_bytes as u64
    }

    /// The shard header this frame carries on stream `stripe` of `stripes`.
    ///
    /// `last_bytes` follows from the payload:
    /// `payload_len − (k−1)·shard_bytes`, which is within `1..=shard_bytes`
    /// for every payload [`for_payload`](Self::for_payload) built the plan
    /// from. A different payload produces a header that
    /// [`ShardHeader::is_valid`](ShardHeader::is_valid) refuses rather than
    /// one that lies silently. The same holds for a hand-built `k = 0`
    /// plan: no `(k−1)` term underflows, and the header it produces is
    /// refused by the gate.
    pub fn header(&self, stripe: u8, stripes: u8, payload_len: u32) -> ShardHeader {
        let last_bytes = (payload_len as u64)
            .saturating_sub((self.k as u64).saturating_sub(1) * self.shard_bytes as u64);
        ShardHeader {
            stripe,
            stripes,
            k: self.k,
            m: self.m,
            shard_bytes: self.shard_bytes,
            last_bytes: last_bytes as u32,
        }
    }
}

/// Which stream carries the shard at `shard`: `shard % stripes`.
///
/// Assumes a header that passed
/// [`ShardHeader::is_valid`](ShardHeader::is_valid): `stripes ≥ 1` —
/// `stripes == 0` panics on the modulo.
pub fn stripe_of_shard(shard: usize, stripes: u8) -> u8 {
    (shard % stripes as usize) as u8
}

/// The shard indices stream `stripe` carries, in order:
/// `stripe, stripe + stripes, stripe + 2·stripes, …` — data first, parity
/// last is the natural consequence of the index order.
///
/// Assumes a header that passed
/// [`ShardHeader::is_valid`](ShardHeader::is_valid): `stripes ≥ 1` —
/// `stripes == 0` panics in `step_by`.
pub fn shards_on_stripe(total_shards: usize, stripes: u8, stripe: u8) -> Vec<usize> {
    (stripe as usize..total_shards)
        .step_by(stripes as usize)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::fec::FecCodec;

    fn honest() -> ShardHeader {
        ShardHeader {
            stripe: 3,
            stripes: 8,
            k: 16,
            m: 4,
            shard_bytes: 1024,
            last_bytes: 700,
        }
    }

    fn frame(payload_len: u32) -> FrameHeader {
        FrameHeader {
            seq: 1,
            capture_ns: 2,
            codec: 0,
            flags: 0,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len,
        }
    }

    #[test]
    fn shard_header_round_trips_byte_for_byte() {
        let cases = [
            // Boundary values: stripe 0, stripes 1, k 1, m 1.
            ShardHeader {
                stripe: 0,
                stripes: 1,
                k: 1,
                m: 1,
                shard_bytes: 1,
                last_bytes: 1,
            },
            honest(),
            ShardHeader {
                stripe: 255,
                stripes: 255,
                k: u16::MAX,
                m: u16::MAX,
                shard_bytes: u16::MAX,
                last_bytes: u32::MAX,
            },
        ];
        for h in &cases {
            assert_eq!(ShardHeader::decode(&h.encode()), *h, "{h:?}");
        }
    }

    #[test]
    fn the_layout_matches_the_frozen_bytes() {
        let h = honest();
        assert_eq!(
            h.encode(),
            [3, 8, 16, 0, 4, 0, 0, 4, 188, 2, 0, 0],
            "the wire layout is frozen: stripe | stripes | k | m | shard_bytes | last_bytes"
        );
    }

    #[test]
    fn is_valid_refuses_the_malformed_shapes() {
        let base = honest();
        assert!(base.is_valid(), "the honest header is lawful");
        let malformed = [
            ShardHeader {
                stripe: 8,
                ..base.clone()
            }, // stripe == stripes
            ShardHeader {
                stripe: 9,
                ..base.clone()
            }, // stripe > stripes
            ShardHeader {
                stripes: 0,
                ..base.clone()
            },
            ShardHeader {
                k: 0,
                ..base.clone()
            },
            ShardHeader {
                m: 0,
                ..base.clone()
            },
            ShardHeader {
                k: 200,
                m: 200,
                ..base.clone()
            }, // k + m > 256
            ShardHeader {
                shard_bytes: 0,
                ..base.clone()
            },
            ShardHeader {
                last_bytes: 0,
                ..base.clone()
            },
            ShardHeader {
                last_bytes: base.shard_bytes as u32 + 1,
                ..base.clone()
            }, // last_bytes > shard_bytes
        ];
        for h in &malformed {
            assert!(!h.is_valid(), "must refuse {h:?}");
        }
    }

    #[test]
    fn matches_frame_rejects_every_inconsistency() {
        let base = honest();
        let payload_len =
            ((base.k as u64 - 1) * base.shard_bytes as u64 + base.last_bytes as u64) as u32;
        assert_eq!(payload_len, 16060);
        assert!(base.matches_frame(&frame(payload_len)));
        let inconsistent = [
            ShardHeader {
                k: base.k - 1,
                ..base.clone()
            },
            ShardHeader {
                k: base.k + 1,
                ..base.clone()
            },
            ShardHeader {
                shard_bytes: base.shard_bytes - 1,
                ..base.clone()
            },
            ShardHeader {
                shard_bytes: base.shard_bytes + 1,
                ..base.clone()
            },
            ShardHeader {
                last_bytes: base.last_bytes - 1,
                ..base.clone()
            },
            ShardHeader {
                last_bytes: base.last_bytes + 1,
                ..base.clone()
            },
        ];
        for h in &inconsistent {
            assert!(!h.matches_frame(&frame(payload_len)), "must refuse {h:?}");
        }
        assert!(!base.matches_frame(&frame(payload_len - 1)));
        assert!(!base.matches_frame(&frame(payload_len + 1)));
        // k = 0 has no last shard: no identity holds.
        assert!(
            !ShardHeader {
                k: 0,
                ..base.clone()
            }
            .matches_frame(&frame(payload_len))
        );
    }

    #[test]
    fn the_plan_cuts_k_never_past_64() {
        // 1024 B at ratio 1/32: one shard, one parity shard.
        let plan = FramePlan::for_payload(1024, 1, 8).expect("a plan for 1 KiB");
        assert_eq!(
            plan,
            FramePlan {
                k: 1,
                m: 1,
                n: 8,
                shard_bytes: 1024
            }
        );
        assert_eq!(plan.header(0, 1, 1024).last_bytes, 1024);

        // 64 KiB at ratio 8/32: 64 data shards, 16 parity shards.
        let plan = FramePlan::for_payload(64 * 1024, 8, 8).expect("a plan for 64 KiB");
        assert_eq!(plan.k, 64);
        assert_eq!(plan.m, 16);
        assert_eq!(plan.shard_bytes, 1024);
        assert_eq!(plan.header(0, 8, 64 * 1024).last_bytes, 1024);

        // 400 000 B at ratio 8/32: shard_bytes grows to keep k at 64.
        let plan = FramePlan::for_payload(400_000, 8, 8).expect("a plan for 400 KB");
        assert_eq!(plan.k, 64);
        assert_eq!(plan.m, 16);
        assert_eq!(plan.shard_bytes, 6250);
        assert_eq!(plan.header(0, 8, 400_000).last_bytes, 6250);
        let header = plan.header(3, 8, 400_000);
        assert!(header.is_valid());
        assert!(header.matches_frame(&frame(400_000)));
    }

    #[test]
    fn zero_ratio_and_oversized_frames_have_no_plan() {
        // Ratio 0: no parity is no shard frame — the plain path carries it.
        assert_eq!(FramePlan::for_payload(4096, 0, 8), None);
        // 5 MiB needs shard_bytes beyond u16::MAX: no plan.
        assert_eq!(FramePlan::for_payload(5 * 1024 * 1024, 8, 8), None);
        // No streams configured: no shard frame.
        assert_eq!(FramePlan::for_payload(4096, 8, 0), None);
    }

    /// The plan's own rotation assigns every shard to exactly one stripe.
    fn rotation_partitions_the_shards(plan: &FramePlan) {
        let total = plan.total_shards();
        let stripes = plan.stripe_count();
        let mut seen = vec![false; total];
        for stripe in 0..stripes {
            for shard in shards_on_stripe(total, stripes, stripe) {
                assert!(!seen[shard], "shard {shard} rides on two stripes");
                seen[shard] = true;
                assert_eq!(stripe_of_shard(shard, stripes), stripe, "rotation");
            }
        }
        assert!(seen.iter().all(|&s| s), "some shard belongs to no stripe");
    }

    #[test]
    fn a_hand_built_k_zero_plan_yields_a_header_the_gate_refuses() {
        // `FramePlan` is derived, never read off the wire — but its fields
        // are pub, and a hand-built k = 0 plan must not underflow the
        // header's (k−1)·shard_bytes term. The header that comes back must
        // be one the shape gate refuses, never a panic.
        let plan = FramePlan {
            k: 0,
            m: 1,
            n: 8,
            shard_bytes: 1024,
        };
        let header = plan.header(0, 1, 4096);
        assert_eq!(header.k, 0);
        assert_eq!(
            header.last_bytes, 4096,
            "no (k−1) term remains: last_bytes is the whole payload"
        );
        assert!(!header.is_valid(), "the shape gate refuses k = 0");
    }

    #[test]
    fn any_k_of_k_plus_m_shards_reconstruct_the_frame_exactly() {
        let codec = FecCodec::new();
        for (payload_len, ratio) in [(4096u32, 2u8), (100_000, 4), (409_345, 8)] {
            let payload: Vec<u8> = (0..payload_len as usize)
                .map(|i| (i * 7 + 13) as u8)
                .collect();
            let plan =
                FramePlan::for_payload(payload_len, ratio, 8).expect("these sizes have a plan");
            let k = plan.k as usize;
            let m = plan.m as usize;
            let total = plan.total_shards();
            let shard_bytes = plan.shard_bytes as usize;
            let last_bytes = (payload_len as u64 - (k as u64 - 1) * shard_bytes as u64) as usize;
            rotation_partitions_the_shards(&plan);

            // The sender's shape: every shard shard_bytes long, the last data
            // shard holding its real bytes first and zeros behind.
            let mut shards: Vec<Vec<u8>> = (0..k)
                .map(|i| {
                    let start = i * shard_bytes;
                    let end = (start + shard_bytes).min(payload.len());
                    let mut shard = payload[start..end].to_vec();
                    shard.resize(shard_bytes, 0);
                    shard
                })
                .collect();
            shards.extend((0..m).map(|_| vec![0u8; shard_bytes]));
            codec
                .encode(k, m, &mut shards)
                .expect("the codec takes the plan's shape");
            assert!(
                shards[k..].iter().any(|s| s.iter().any(|&b| b != 0)),
                "encode computed non-trivial parity"
            );

            // The removal sets. For the small shape: every "keep exactly k"
            // set there is. For the big ones: every single removal, the
            // patterned holes a broken link produces (a stream's tail dies
            // whole-shard), and seeded random keep-exactly-k sets.
            let mut removal_sets: Vec<Vec<usize>> = Vec::new();
            if total <= 8 {
                for mask in 0..(1usize << total) {
                    if mask.count_ones() as usize == k {
                        removal_sets.push((0..total).filter(|i| mask & (1 << i) == 0).collect());
                    }
                }
            } else {
                for i in 0..total {
                    removal_sets.push(vec![i]);
                }
                removal_sets.push((k..total).collect()); // all parity gone
                removal_sets.push((0..m).collect()); // the first m data shards
                removal_sets.push((k - m..k).collect()); // the last m data shards
                removal_sets.push((0..m).map(|j| j * k / m).collect()); // m spread over the data
                let stripes = plan.stripe_count();
                for stripe in 0..stripes {
                    let on_stripe = shards_on_stripe(total, stripes, stripe);
                    let take = on_stripe.len().saturating_sub(1).min(m);
                    if take > 0 {
                        removal_sets.push(on_stripe[on_stripe.len() - take..].to_vec());
                    }
                }
                // SplitMix64, the fixed-seed generator the fuzz file uses:
                // the same keep-exactly-k samples on every run and platform.
                let mut seed = 0x0595_1FEC_u64 ^ payload_len as u64;
                let mut next = || {
                    seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let mut z = seed;
                    z = (z ^ (z >> 30)).wrapping_mul(0x0BF5_8476_D1CE_4E5B);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    z ^ (z >> 31)
                };
                for _ in 0..128 {
                    let mut order: Vec<usize> = (0..total).collect();
                    let mut removed = Vec::with_capacity(m);
                    for j in 0..m {
                        let pick = (next() as usize) % (total - j);
                        order.swap(j, j + pick);
                        removed.push(order[j]);
                    }
                    removed.sort_unstable();
                    removal_sets.push(removed);
                }
            }

            for removed in &removal_sets {
                let mut present: Vec<Option<Vec<u8>>> = shards.iter().cloned().map(Some).collect();
                for &i in removed {
                    present[i] = None;
                }
                codec
                    .reconstruct_data(k, m, &mut present)
                    .unwrap_or_else(|e| panic!("{payload_len} B: shards {removed:?} lost: {e}"));
                for (i, shard) in present[..k].iter().enumerate() {
                    let shard = shard.as_ref().expect("the data shard came back");
                    let start = i * shard_bytes;
                    if i == k - 1 {
                        assert_eq!(
                            &shard[..last_bytes],
                            &payload[start..],
                            "{payload_len} B: last data shard wrong after {removed:?} lost"
                        );
                    } else {
                        assert_eq!(
                            shard,
                            &payload[start..start + shard_bytes],
                            "{payload_len} B: data shard {i} wrong after {removed:?} lost"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_forged_header_never_drives_an_allocation() {
        // The two gates stand before any shard buffer is allocated; every
        // forged sample here must be caught by both.
        let misfit = frame(65_536);
        let honest = honest();
        assert!(honest.is_valid());
        assert!(
            honest.matches_frame(&frame(16_060)),
            "the honest pair agrees"
        );

        let forged = [
            ShardHeader {
                stripe: 8,
                ..honest.clone()
            },
            ShardHeader {
                stripe: 255,
                ..honest.clone()
            },
            ShardHeader {
                stripes: 0,
                ..honest.clone()
            },
            ShardHeader {
                k: 0,
                ..honest.clone()
            },
            ShardHeader {
                m: 0,
                ..honest.clone()
            },
            ShardHeader {
                k: 200,
                m: 200,
                ..honest.clone()
            },
            ShardHeader {
                stripe: 255,
                stripes: 255,
                k: u16::MAX,
                m: u16::MAX,
                shard_bytes: u16::MAX,
                last_bytes: u32::MAX,
            },
            ShardHeader {
                shard_bytes: 0,
                ..honest.clone()
            },
            ShardHeader {
                last_bytes: 0,
                ..honest.clone()
            },
            ShardHeader {
                last_bytes: honest.shard_bytes as u32 + 1,
                ..honest.clone()
            },
        ];
        for h in &forged {
            assert!(!h.is_valid(), "the shape gate must refuse {h:?}");
            assert!(
                !h.matches_frame(&misfit),
                "the frame-identity gate must refuse {h:?}"
            );
        }
    }
}
