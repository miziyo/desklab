//! The goal loop's keep rule: is a candidate really better than the best so far, given that
//! the evaluation's result moves from run to run?
//!
//! Sources: `reports/평가 반복 횟수와 잡음 기준.md` (2026-11-22). The rule the user confirmed:
//! - At most 5% chance of keeping a change that is not better over 20 rounds, so each round
//!   may falsely keep with `ALPHA_ROUND = 1 - 0.95^(1/20)` ≈ 0.256%. A 50-round goal then has
//!   about a 12% chance of one false keep (said in the notes).
//! - A candidate is measured in looks (after 3, 5 and 10 runs). Each look may keep it, so each
//!   look gets `ALPHA_ROUND / 3` (Bonferroni): repeated looks do not raise the rate.
//! - The comparison is a one-sided t test of the candidate mean against the best's mean, with
//!   noise pooled from every group of runs measured so far (more data, a firmer σ).
//! - The best's runs are always fresh runs of the kept state, never the runs that won.
//!
//! Everything here is pure, so the simulation test proves the rate with the same code the loop
//! runs.

/// Per-round chance of keeping a change that is not better (5% over 20 rounds).
pub(crate) const ALPHA_ROUND: f64 = 0.002_561_378_776_530_288;
/// Number of runs at which a candidate is judged.
pub(crate) const LOOKS: [usize; 3] = [3, 5, 10];
/// Fresh runs of a newly kept state.
pub(crate) const REMEASURE: usize = 3;
/// Calibration: runs first, and how many when they differ.
pub(crate) const CALIBRATE_FIRST: usize = 3;
pub(crate) const CALIBRATE_NOISY: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    /// Clearly better: keep it.
    Keep,
    /// Not better than the best (the mean is not above it): stop early.
    NoGain,
    /// Not decided yet: measure more.
    More,
    /// All looks used and still not clear: do not keep.
    Unsure,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Stats {
    /// Candidate mean and the best's mean.
    pub cand: f64,
    pub best: f64,
    /// cand − best, signed so that positive is better.
    pub gain: f64,
    /// Pooled noise (standard deviation of one run) and its degrees of freedom.
    pub sigma: f64,
    pub df: u64,
    /// 95% interval of the gain (two-sided t); equal to `gain` when σ = 0.
    pub lo: f64,
    pub hi: f64,
}

pub(crate) fn mean(xs: &[f64]) -> f64 {
    xs.iter().sum::<f64>() / xs.len().max(1) as f64
}

/// Sum of squared deviations from the mean.
pub(crate) fn sum_sq(xs: &[f64]) -> f64 {
    let m = mean(xs);
    xs.iter().map(|x| (x - m) * (x - m)).sum()
}

/// True when all runs gave the same number (up to float noise).
pub(crate) fn all_same(xs: &[f64]) -> bool {
    let Some(first) = xs.first() else { return true };
    let tol = 1e-12 * first.abs().max(1.0);
    xs.iter().all(|x| (x - first).abs() <= tol)
}

/// Judge a candidate. `other_ss`/`other_df`: noise from groups measured earlier (not these
/// two). `look` is the index into `LOOKS` the candidate has reached; the last look ends in
/// Keep, NoGain or Unsure. `min_diff` is the smallest gain that matters (in the metric's unit).
pub(crate) fn judge(maximize: bool, min_diff: f64, cand: &[f64], best: &[f64], other_ss: f64, other_df: u64, last: bool) -> (Step, Stats) {
    let sign = if maximize { 1.0 } else { -1.0 };
    let (mc, mb) = (mean(cand), mean(best));
    let gain = sign * (mc - mb);
    let ss = other_ss + sum_sq(cand) + sum_sq(best);
    let df = other_df + (cand.len().saturating_sub(1) + best.len().saturating_sub(1)) as u64;
    let sigma = if df > 0 { (ss / df as f64).sqrt() } else { 0.0 };
    let mut st = Stats { cand: mc, best: mb, gain, sigma, df, lo: gain, hi: gain };
    if sigma <= 0.0 || df == 0 {
        // No noise seen: the numbers decide directly.
        let step = if gain > min_diff { Step::Keep } else { Step::NoGain };
        return (step, st);
    }
    let se = sigma * (1.0 / cand.len() as f64 + 1.0 / best.len() as f64).sqrt();
    let half = t_upper(0.025, df) * se;
    st.lo = gain - half;
    st.hi = gain + half;
    let t = (gain - min_diff) / se;
    if t > t_upper(ALPHA_ROUND / LOOKS.len() as f64, df) {
        return (Step::Keep, st);
    }
    if gain <= min_diff.max(0.0) {
        return (Step::NoGain, st);
    }
    (if last { Step::Unsure } else { Step::More }, st)
}

/// Does a re-measured state agree with the best's runs? Identical runs must match exactly;
/// otherwise within 4 noise widths of a new single run.
pub(crate) fn consistent(v: f64, best: &[f64], sigma: f64) -> bool {
    let m = mean(best);
    if sigma <= 0.0 {
        return (v - m).abs() <= 1e-9 * m.abs().max(1.0);
    }
    (v - m).abs() <= 4.0 * sigma * (1.0 + 1.0 / best.len().max(1) as f64).sqrt()
}

// --- Student t quantile (no statistics crate): regularized incomplete beta, then bisection.

fn ln_gamma(x: f64) -> f64 {
    // Lanczos approximation (g = 7, n = 9).
    const C: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    if x < 0.5 {
        return (std::f64::consts::PI / (std::f64::consts::PI * x).sin()).ln() - ln_gamma(1.0 - x);
    }
    let x = x - 1.0;
    let mut a = C[0];
    let t = x + 7.5;
    for (i, c) in C.iter().enumerate().skip(1) {
        a += c / (x + i as f64);
    }
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + a.ln()
}

fn beta_cf(a: f64, b: f64, x: f64) -> f64 {
    let (qab, qap, qam) = (a + b, a + 1.0, a - 1.0);
    let tiny = 1e-300;
    let mut c = 1.0;
    let mut d = 1.0 - qab * x / qap;
    if d.abs() < tiny {
        d = tiny;
    }
    d = 1.0 / d;
    let mut h = d;
    for m in 1..300 {
        let m = m as f64;
        let m2 = 2.0 * m;
        let aa = m * (b - m) * x / ((qam + m2) * (a + m2));
        d = 1.0 + aa * d;
        if d.abs() < tiny {
            d = tiny;
        }
        c = 1.0 + aa / c;
        if c.abs() < tiny {
            c = tiny;
        }
        d = 1.0 / d;
        h *= d * c;
        let aa = -(a + m) * (qab + m) * x / ((a + m2) * (qap + m2));
        d = 1.0 + aa * d;
        if d.abs() < tiny {
            d = tiny;
        }
        c = 1.0 + aa / c;
        if c.abs() < tiny {
            c = tiny;
        }
        d = 1.0 / d;
        let del = d * c;
        h *= del;
        if (del - 1.0).abs() < 1e-15 {
            break;
        }
    }
    h
}

/// Regularized incomplete beta I_x(a, b).
fn beta_inc(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let ln_front = ln_gamma(a + b) - ln_gamma(a) - ln_gamma(b) + a * x.ln() + b * (1.0 - x).ln();
    if x < (a + 1.0) / (a + b + 2.0) {
        ln_front.exp() * beta_cf(a, b, x) / a
    } else {
        1.0 - ln_front.exp() * beta_cf(b, a, 1.0 - x) / b
    }
}

/// P(T > t) for Student t with `df` degrees of freedom, t ≥ 0.
fn t_tail(t: f64, df: u64) -> f64 {
    let v = df as f64;
    0.5 * beta_inc(v / 2.0, 0.5, v / (v + t * t))
}

/// The t value with upper tail probability `p` (cached: the loop asks for few distinct values).
pub(crate) fn t_upper(p: f64, df: u64) -> f64 {
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<(u64, u64), f64>> = Default::default();
    }
    let key = (p.to_bits(), df);
    if let Some(v) = CACHE.with(|c| c.borrow().get(&key).copied()) {
        return v;
    }
    let v = t_upper_uncached(p, df);
    CACHE.with(|c| c.borrow_mut().insert(key, v));
    v
}

fn t_upper_uncached(p: f64, df: u64) -> f64 {
    if df == 0 {
        return f64::INFINITY;
    }
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    while t_tail(hi, df) > p {
        hi *= 2.0;
        if hi > 1e12 {
            return hi;
        }
    }
    for _ in 0..100 {
        let mid = 0.5 * (lo + hi);
        if t_tail(mid, df) > p { lo = mid } else { hi = mid }
    }
    0.5 * (lo + hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t_quantiles_match_tables() {
        // Standard table values.
        for (p, df, want) in [(0.025, 2, 4.303), (0.025, 4, 2.776), (0.025, 10, 2.228), (0.005, 10, 3.169), (0.05, 1, 6.314), (0.025, 1000, 1.962)] {
            let got = t_upper(p, df);
            assert!((got - want).abs() < 2e-3, "t({p}, {df}) = {got}, want {want}");
        }
        assert!((ALPHA_ROUND - (1.0 - 0.95_f64.powf(1.0 / 20.0))).abs() < 1e-7);
    }

    #[test]
    fn judge_basics() {
        // Identical runs: numbers decide.
        assert_eq!(judge(true, 0.0, &[5.0], &[1.0, 1.0, 1.0], 0.0, 0, false).0, Step::Keep);
        assert_eq!(judge(true, 0.0, &[1.0], &[1.0, 1.0, 1.0], 0.0, 0, false).0, Step::NoGain);
        assert_eq!(judge(false, 0.0, &[0.5], &[1.0], 0.0, 0, false).0, Step::Keep);
        assert_eq!(judge(true, 5.0, &[5.0], &[1.0], 0.0, 0, false).0, Step::NoGain, "below the minimum difference");
        // Noisy, clearly better.
        let best = [10.0, 10.4, 9.6, 10.1, 9.9];
        let (s, st) = judge(true, 0.0, &[20.0, 20.3, 19.8], &best, 0.0, 0, false);
        assert_eq!(s, Step::Keep);
        assert!(st.lo > 0.0 && st.sigma > 0.0);
        // Noisy, worse: stop early.
        assert_eq!(judge(true, 0.0, &[9.0, 9.5, 9.2], &best, 0.0, 0, false).0, Step::NoGain);
        // Noisy, slightly better: more runs, then unsure at the last look.
        assert_eq!(judge(true, 0.0, &[10.3, 10.1, 10.2], &best, 0.0, 0, false).0, Step::More);
        assert_eq!(judge(true, 0.0, &[10.3, 10.1, 10.2], &best, 0.0, 0, true).0, Step::Unsure);
        assert!(consistent(10.0, &best, 0.3) && !consistent(14.0, &best, 0.3));
        assert!(consistent(2.0, &[2.0, 2.0], 0.0) && !consistent(2.0001, &[2.0, 2.0], 0.0));
    }

    /// A small deterministic normal generator (xorshift + Box-Muller).
    struct Rng(u64);
    impl Rng {
        fn u(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn n(&mut self) -> f64 {
            (-2.0 * self.u().ln()).sqrt() * (2.0 * std::f64::consts::PI * self.u()).cos()
        }
    }

    /// The loop as the goal driver runs it: calibrate, then rounds of looks; a kept state is
    /// re-measured with fresh runs; every closed group adds to the pooled noise. `gain` is the
    /// true improvement of every candidate (in σ). Returns (P(any keep in 20 rounds), mean runs
    /// per round, P(keep in round 1)).
    fn run_loop(gain: f64, trials: usize, seed: u64) -> (f64, f64, f64) {
        let mut rng = Rng(seed);
        let (mut any, mut first, mut runs_total) = (0usize, 0usize, 0usize);
        for _ in 0..trials {
            let mut truth = 0.0;
            let mut best: Vec<f64> = (0..CALIBRATE_FIRST).map(|_| truth + rng.n()).collect();
            if !all_same(&best) {
                while best.len() < CALIBRATE_NOISY {
                    best.push(truth + rng.n());
                }
            }
            let (mut ss, mut df) = (0.0, 0u64);
            let mut kept = false;
            for round in 0..20 {
                let cand_truth = truth + gain;
                let mut cand: Vec<f64> = Vec::new();
                let mut step = Step::More;
                for (i, &look) in LOOKS.iter().enumerate() {
                    while cand.len() < look {
                        cand.push(cand_truth + rng.n());
                    }
                    step = judge(true, 0.0, &cand, &best, ss, df, i + 1 == LOOKS.len()).0;
                    if step != Step::More {
                        break;
                    }
                }
                runs_total += cand.len();
                ss += sum_sq(&cand);
                df += cand.len() as u64 - 1;
                if step == Step::Keep {
                    kept = true;
                    if round == 0 {
                        first += 1;
                    }
                    truth = cand_truth;
                    ss += sum_sq(&best);
                    df += best.len() as u64 - 1;
                    best = (0..REMEASURE).map(|_| truth + rng.n()).collect();
                    runs_total += REMEASURE;
                } else {
                    // The revert check adds one fresh run of the best state.
                    best.push(truth + rng.n());
                    runs_total += 1;
                }
            }
            if kept {
                any += 1;
            }
        }
        (any as f64 / trials as f64, runs_total as f64 / (trials * 20) as f64, first as f64 / trials as f64)
    }

    #[test]
    fn false_keep_rate_is_at_most_5_percent_over_20_rounds() {
        let (p, runs, _) = run_loop(0.0, 20_000, 0x9E37_79B9_7F4A_7C15);
        eprintln!("zero gain: P(at least one false keep in 20 rounds) = {p:.4}, runs per round {runs:.2}");
        assert!(p <= 0.05, "false keep rate {p}");
    }

    #[test]
    fn power_by_effect_size() {
        // Recorded in the notes: the chance a real gain is kept in round 1.
        for gain in [1.0, 2.0, 3.0, 4.0] {
            let (_, runs, first) = run_loop(gain, 4_000, 0xD1B5_4A32_D192_ED03);
            eprintln!("gain {gain} sigma: P(kept in round 1) = {first:.3}, runs per round {runs:.2}");
        }
        let (_, _, first) = run_loop(4.0, 4_000, 7);
        assert!(first > 0.8, "a 4-sigma gain should be kept most of the time: {first}");
    }
}
