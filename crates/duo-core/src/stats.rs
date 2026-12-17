//! Percentiles for measurements (loopback test, CLI tables) and a bounded rolling history for the UI charts.
use std::collections::VecDeque;

#[derive(Default, Clone, Debug)]
pub struct Series(pub Vec<f64>);

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Summary {
    pub n: usize,
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Series {
    pub fn push(&mut self, v: f64) {
        if v.is_finite() {
            self.0.push(v);
        }
    }

    pub fn summary(&self) -> Summary {
        if self.0.is_empty() {
            return Summary::default();
        }
        let mut v = self.0.clone();
        v.sort_by(|a, b| a.total_cmp(b));
        let q = |p: f64| v[((v.len() as f64 - 1.0) * p).round() as usize];
        Summary {
            n: v.len(),
            mean: v.iter().sum::<f64>() / v.len() as f64,
            p50: q(0.5),
            p95: q(0.95),
            p99: q(0.99),
            max: v[v.len() - 1],
        }
    }
}

impl Summary {
    /// `| name | mean | p50 | p95 | p99 | max |`
    pub fn row(&self, name: &str) -> String {
        format!("| {name} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} |", self.mean, self.p50, self.p95, self.p99, self.max)
    }

    pub fn json(&self) -> String {
        format!(
            "{{\"n\":{},\"mean\":{:.3},\"p50\":{:.3},\"p95\":{:.3},\"p99\":{:.3},\"max\":{:.3}}}",
            self.n, self.mean, self.p50, self.p95, self.p99, self.max
        )
    }
}

pub const TABLE_HEAD: &str = "| ölçüm (ms) | ort | p50 | p95 | p99 | en çok |\n|---|---|---|---|---|---|";

/// The last `cap` values, newest last.
#[derive(Debug, Clone)]
pub struct Rolling {
    cap: usize,
    v: VecDeque<f64>,
}

impl Rolling {
    pub fn new(cap: usize) -> Self {
        Rolling { cap: cap.max(1), v: VecDeque::with_capacity(cap) }
    }
    pub fn push(&mut self, x: f64) {
        if self.v.len() == self.cap {
            self.v.pop_front();
        }
        self.v.push_back(if x.is_finite() { x } else { 0.0 });
    }
    pub fn to_vec(&self) -> Vec<f64> {
        self.v.iter().copied().collect()
    }
    pub fn clear(&mut self) {
        self.v.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let mut s = Series::default();
        for i in 1..=100 {
            s.push(i as f64);
        }
        s.push(f64::NAN);
        let m = s.summary();
        assert_eq!(m.n, 100);
        assert_eq!(m.p50, 51.0);
        assert_eq!(m.p99, 99.0);
        assert_eq!(m.max, 100.0);
        assert!((m.mean - 50.5).abs() < 1e-9);
        assert_eq!(Series::default().summary(), Summary::default());
        assert!(m.row("x").starts_with("| x | 50.50"));
        assert!(m.json().contains("\"n\":100"));
    }

    #[test]
    fn rolling_keeps_the_newest() {
        let mut r = Rolling::new(3);
        for i in 0..5 {
            r.push(i as f64);
        }
        r.push(f64::INFINITY);
        assert_eq!(r.to_vec(), vec![3.0, 4.0, 0.0]);
        r.clear();
        assert!(r.to_vec().is_empty());
    }
}
