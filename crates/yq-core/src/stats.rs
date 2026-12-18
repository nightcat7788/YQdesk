//! Sample statistics shared by the Phase 0 measurement spikes.

/// A growing set of `f64` samples, kept in ascending order so percentiles
/// are cheap to compute for any stage that gets summarized repeatedly.
#[derive(Debug, Clone)]
pub struct Samples {
    values: Vec<f64>,
}

impl Samples {
    pub fn new() -> Self {
        Self { values: Vec::new() }
    }

    /// Records one sample. Insertion keeps the vector sorted.
    pub fn push(&mut self, value: f64) {
        let idx = self.values.partition_point(|&v| v <= value);
        self.values.insert(idx, value);
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Percentile with linear interpolation, `p` in 0..=100.
    /// Returns `None` on empty samples or an out-of-range `p`.
    pub fn percentile(&self, p: f64) -> Option<f64> {
        if !(0.0..=100.0).contains(&p) || self.values.is_empty() {
            return None;
        }
        let n = self.values.len();
        let rank = p / 100.0 * (n - 1) as f64;
        let lower = rank.floor() as usize;
        let upper = (lower + 1).min(n - 1);
        let frac = rank - lower as f64;
        Some(self.values[lower] + frac * (self.values[upper] - self.values[lower]))
    }

    pub fn mean(&self) -> Option<f64> {
        if self.values.is_empty() {
            return None;
        }
        Some(self.values.iter().sum::<f64>() / self.values.len() as f64)
    }

    /// Largest sample; `None` when empty.
    pub fn max(&self) -> Option<f64> {
        self.values.last().copied()
    }
}

impl Default for Samples {
    fn default() -> Self {
        Self::new()
    }
}

/// Summary of one measured stage, ready for JSON serialization.
#[derive(serde::Serialize)]
pub struct StageStat {
    pub name: String,
    pub unit: String,
    pub count: usize,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    pub mean: Option<f64>,
    pub max: Option<f64>,
}

impl StageStat {
    pub fn new(name: &str, unit: &str, samples: &Samples) -> Self {
        Self {
            name: name.to_string(),
            unit: unit.to_string(),
            count: samples.len(),
            p50: samples.percentile(50.0),
            p95: samples.percentile(95.0),
            p99: samples.percentile(99.0),
            mean: samples.mean(),
            max: samples.max(),
        }
    }
}

#[test]
fn percentile_interpolates_linearly() {
    let mut s = Samples::new();
    for v in 1..=10 {
        s.push(v as f64);
    }
    assert_eq!(s.percentile(0.0), Some(1.0));
    assert_eq!(s.percentile(50.0), Some(5.5));
    assert!((s.percentile(95.0).unwrap() - 9.55).abs() < 1e-9);
    assert_eq!(s.max(), Some(10.0));
}

#[test]
fn empty_samples_have_no_statistics() {
    let s = Samples::new();
    assert_eq!(s.len(), 0);
    assert_eq!(s.percentile(50.0), None);
    assert_eq!(s.mean(), None);
}

#[test]
fn stage_stat_fills_fields_from_samples() {
    let mut s = Samples::new();
    for v in [1.0, 2.0, 3.0, 4.0] {
        s.push(v);
    }
    let stat = StageStat::new("capture", "ms", &s);
    assert_eq!(stat.name, "capture");
    assert_eq!(stat.unit, "ms");
    assert_eq!(stat.count, 4);
    assert_eq!(stat.p50, Some(2.5));
    assert_eq!(stat.mean, Some(2.5));
    assert_eq!(stat.max, Some(4.0));
    assert!((stat.p95.unwrap() - 3.85).abs() < 1e-9);
    assert!((stat.p99.unwrap() - 3.97).abs() < 1e-9);
}
