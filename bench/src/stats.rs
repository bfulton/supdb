//! The statistics a row is read with. Rows store raw samples; everything
//! here is computed from them at read time.

/// An ordered set of measurements of one quantity, one per repetition.
#[derive(Clone, Debug, Default)]
pub struct Samples {
    pub values: Vec<f64>,
}

impl Samples {
    pub fn new(values: Vec<f64>) -> Samples {
        Samples { values }
    }

    pub fn push(&mut self, v: f64) {
        self.values.push(v);
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn sorted(&self) -> Vec<f64> {
        let mut v = self.values.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v
    }

    /// Linear interpolation between order statistics.
    pub fn quantile(&self, q: f64) -> f64 {
        let v = self.sorted();
        if v.is_empty() {
            return f64::NAN;
        }
        let pos = q.clamp(0.0, 1.0) * (v.len() - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = pos.ceil() as usize;
        v[lo] + (v[hi] - v[lo]) * (pos - lo as f64)
    }

    pub fn median(&self) -> f64 {
        self.quantile(0.5)
    }

    pub fn min(&self) -> f64 {
        self.sorted().first().copied().unwrap_or(f64::NAN)
    }

    pub fn max(&self) -> f64 {
        self.sorted().last().copied().unwrap_or(f64::NAN)
    }

    /// Interquartile range, as a fraction of the median: the one-number
    /// answer to "how noisy was this".
    pub fn rel_iqr(&self) -> f64 {
        let m = self.median();
        if m == 0.0 {
            f64::NAN
        } else {
            (self.quantile(0.75) - self.quantile(0.25)) / m
        }
    }

    /// The order statistics' interval of the median: the k-th smallest
    /// and the k-th largest sample, k the largest whose coverage,
    /// `1 - 2 P(Bin(n, 1/2) < k)`, is at least `conf` (`order_k`). Where
    /// no k reaches it, under six samples at 95%, it is the range, k one,
    /// whose coverage is less and which `coverage` says: three quarters at
    /// three samples, fifteen sixteenths at five. Exact for any
    /// distribution, and a function of the samples alone, so a row read
    /// twice gives the same interval. It was a bootstrap of the median,
    /// which over three to seven samples is the range by another name.
    pub fn median_ci(&self, conf: f64) -> (f64, f64) {
        let v = self.sorted();
        let n = v.len();
        if n < 2 {
            let m = self.median();
            return (m, m);
        }
        let k = order_k(n, conf).unwrap_or(1);
        (v[k - 1], v[n - k])
    }
}

/// The largest k whose order statistics (k, n+1-k) cover the median of n
/// samples with probability at least `conf`, or none where even the range
/// does not.
pub fn order_k(n: usize, conf: f64) -> Option<usize> {
    let tail = (1.0 - conf) / 2.0;
    let (mut k, mut cdf) = (0usize, 0.0f64);
    for j in 0..=n {
        let p = binomial_half(n, j);
        if cdf + p > tail + 1e-12 {
            break;
        }
        cdf += p;
        k = j + 1;
    }
    (k >= 1 && k <= n.div_ceil(2)).then_some(k)
}

/// The coverage of the interval `median_ci` gives over n samples:
/// `1 - 2 P(Bin(n, 1/2) < k)`.
pub fn coverage(n: usize, conf: f64) -> f64 {
    if n < 2 {
        return 0.0;
    }
    let k = order_k(n, conf).unwrap_or(1);
    1.0 - 2.0 * (0..k).map(|j| binomial_half(n, j)).sum::<f64>()
}

/// P(Bin(n, 1/2) = j).
fn binomial_half(n: usize, j: usize) -> f64 {
    let mut c = 1.0f64;
    for i in 0..j {
        c = c * (n - i) as f64 / (i + 1) as f64;
    }
    c / 2f64.powi(n as i32)
}

/// The confidence every reader asks of an interval. One place.
pub const CI_CONF: f64 = 0.95;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_of_odd_and_even() {
        assert_eq!(Samples::new(vec![3.0, 1.0, 2.0]).median(), 2.0);
        assert_eq!(Samples::new(vec![4.0, 1.0, 3.0, 2.0]).median(), 2.5);
    }

    /// The interval is the order statistics': the range, and less than
    /// the asked coverage, under six samples; the range at six to eight
    /// with at least it; one sample in from each end at nine; and at
    /// twenty the sixth from each end. The coverage is the binomial's.
    #[test]
    fn the_interval_is_the_order_statistics_and_says_its_coverage() {
        let s = Samples::new(vec![10.0, 12.0, 11.0, 13.0, 9.0]);
        assert_eq!(s.median_ci(CI_CONF), (9.0, 13.0));
        assert!((coverage(5, CI_CONF) - 15.0 / 16.0).abs() < 1e-12);
        assert!((coverage(3, CI_CONF) - 0.75).abs() < 1e-12);
        assert_eq!(order_k(5, CI_CONF), None);
        assert_eq!(order_k(6, CI_CONF), Some(1));
        assert!(coverage(6, CI_CONF) >= CI_CONF);
        let nine = Samples::new((1..=9).map(f64::from).collect());
        assert_eq!(nine.median_ci(CI_CONF), (2.0, 8.0));
        let twenty = Samples::new((1..=20).rev().map(f64::from).collect());
        assert_eq!(twenty.median_ci(CI_CONF), (6.0, 15.0));
        assert!(coverage(20, CI_CONF) >= CI_CONF && coverage(20, CI_CONF) < 0.99);
        assert_eq!(Samples::new(vec![4.0]).median_ci(CI_CONF), (4.0, 4.0));
    }
}
