//! How many groups to read in one tick. Reading happens on the simulation's own
//! thread, so every millisecond spent here is taken from the frame.

/// The most groups touched (pushed or removed) in one tick. Every touched group
/// can become one broadcast event and the server aborts a subscriber that falls
/// 256 events behind, so this leaves a slow one several ticks to catch up.
pub const MAX_PER_TICK: usize = 64;

/// How many ticks a sweep over all groups is spread across if the time budget
/// allows: with a tick every 100 ms, about a second.
const TICKS_PER_SWEEP: usize = 10;

/// Time to spend on reading groups per tick, in seconds.
const TARGET: f64 = 0.002;

/// Assumed cost of one group until some were measured, in seconds. Only decides
/// the size of the very first slices.
const INITIAL_COST: f64 = 0.000_1;

/// Weight of the newest measurement. Low, because the clock Lua reads may only
/// tick once per millisecond: a single slice then measures as 0 or 1 ms, and
/// only the average over many slices means anything.
const SMOOTHING: f64 = 0.1;

#[derive(Debug, Clone)]
pub struct Budget {
    groups: usize,
    /// Moving average of the seconds one group costs.
    cost: f64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            groups: 0,
            cost: INITIAL_COST,
        }
    }
}

impl Budget {
    /// Tells the budget how many groups the coming sweep has to cover.
    pub fn set_groups(&mut self, groups: usize) {
        self.groups = groups;
    }

    /// Feeds back what `groups` groups cost together.
    pub fn record(&mut self, groups: usize, seconds: f64) {
        // `os.clock` can wrap around or jump back; such a sample says nothing.
        if groups == 0 || !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        let sample = seconds / groups as f64;
        self.cost += SMOOTHING * (sample - self.cost);
    }

    /// How many groups to read in the next tick: enough to finish the sweep in
    /// time, but no more than fit the time budget, and always at least one so
    /// that a sweep ends however slow the engine is.
    pub fn slice(&self) -> usize {
        let needed = self.groups.div_ceil(TICKS_PER_SWEEP);
        // Saturates, so a cost of 0 means "as many as you like".
        let affordable = (TARGET / self.cost) as usize;
        needed.min(affordable).clamp(1, MAX_PER_TICK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(groups: usize, cost: f64) -> Budget {
        let mut budget = Budget::default();
        budget.set_groups(groups);
        for _ in 0..200 {
            budget.record(10, 10.0 * cost);
        }
        budget
    }

    #[test]
    fn spreads_a_cheap_sweep_over_ten_ticks() {
        assert_eq!(settled(95, 1e-6).slice(), 10);
        assert_eq!(settled(3, 1e-6).slice(), 1);
        assert_eq!(settled(0, 1e-6).slice(), 1);
    }

    #[test]
    fn slows_down_rather_than_exceed_the_time_budget() {
        // 200 µs per group: 10 of them take the 2 ms.
        let slice = settled(500, 200e-6).slice();
        assert!((9..=10).contains(&slice), "{slice}");
        // Slower than the whole budget still makes progress.
        assert_eq!(settled(500, 0.05).slice(), 1);
    }

    #[test]
    fn never_exceeds_the_burst_limit() {
        assert_eq!(settled(5_000, 0.0).slice(), MAX_PER_TICK);
    }

    #[test]
    fn starts_carefully() {
        let mut budget = Budget::default();
        budget.set_groups(5_000);
        assert!((19..=20).contains(&budget.slice()));
    }

    #[test]
    fn a_millisecond_clock_averages_out() {
        // 10 groups of 50 µs each read as 0 ms or 1 ms, half the time each.
        let mut budget = Budget::default();
        budget.set_groups(5_000);
        for i in 0..1_000 {
            budget.record(10, f64::from(i % 2) * 0.001);
        }
        let slice = budget.slice();
        assert!((35..=45).contains(&slice), "{slice}");
    }

    #[test]
    fn ignores_meaningless_measurements() {
        let mut budget = settled(500, 100e-6);
        let before = budget.slice();
        budget.record(0, 1.0);
        budget.record(10, -5.0);
        budget.record(10, f64::NAN);
        assert_eq!(budget.slice(), before);
    }
}
