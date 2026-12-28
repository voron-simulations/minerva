//! How much to read in one tick. Reading happens on the simulation's own thread,
//! so every millisecond spent here is taken from the frame.

/// The most groups published or removed per tick. Every one can become a
/// broadcast event, and the server aborts a subscriber that falls 256 events
/// behind, so this leaves a slow one several ticks to catch up.
pub const MAX_PER_TICK: usize = 64;

/// The limit above also holds for this many seconds of real time, because the
/// simulation can run faster than that and subscribers do not. Shorter than a
/// tick at normal speed, so that it makes no difference there.
const WINDOW: f64 = 0.05;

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
    /// Groups and airbases to read in this sweep.
    items: usize,
    /// Moving average of the seconds one item costs.
    cost: f64,
    /// When the current [`WINDOW`] began, and the groups published or removed in it.
    window_start: f64,
    touched: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            items: 0,
            cost: INITIAL_COST,
            window_start: f64::NEG_INFINITY,
            touched: 0,
        }
    }
}

impl Budget {
    /// Tells the budget how much the coming sweep has to read.
    pub fn set_items(&mut self, items: usize) {
        self.items = items;
    }

    /// Notes the time at the start of a tick, in seconds of a real-time clock.
    pub fn start_tick(&mut self, clock: f64) {
        // Not `clock - start >= WINDOW` alone: the clock can wrap around.
        if !(0.0..WINDOW).contains(&(clock - self.window_start)) {
            self.window_start = clock;
            self.touched = 0;
        }
    }

    /// How many more groups may be published or removed now.
    pub fn room(&self) -> usize {
        MAX_PER_TICK.saturating_sub(self.touched)
    }

    /// Takes note of groups that were published or removed.
    pub fn touch(&mut self, groups: usize) {
        self.touched += groups;
    }

    /// Feeds back what reading `items` cost together.
    pub fn record(&mut self, items: usize, seconds: f64) {
        // The clock can wrap around or jump back; such a sample says nothing.
        if items == 0 || !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        let sample = seconds / items as f64;
        self.cost += SMOOTHING * (sample - self.cost);
    }

    /// How much to read in this tick: enough to finish the sweep in time, but no
    /// more than fits the time budget. At least one, so that a sweep ends however
    /// slow the engine is, unless there is no room to publish it.
    pub fn slice(&self) -> usize {
        let needed = self.items.div_ceil(TICKS_PER_SWEEP);
        // Saturates, so a cost of 0 means "as many as you like".
        let affordable = (TARGET / self.cost) as usize;
        needed.min(affordable).max(1).min(self.room())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(groups: usize, cost: f64) -> Budget {
        let mut budget = Budget::default();
        budget.set_items(groups);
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
        budget.set_items(5_000);
        assert!((19..=20).contains(&budget.slice()));
    }

    #[test]
    fn a_millisecond_clock_averages_out() {
        // 10 groups of 50 µs each read as 0 ms or 1 ms, half the time each.
        let mut budget = Budget::default();
        budget.set_items(5_000);
        for i in 0..1_000 {
            budget.record(10, f64::from(i % 2) * 0.001);
        }
        let slice = budget.slice();
        assert!((35..=45).contains(&slice), "{slice}");
    }

    #[test]
    fn the_burst_limit_holds_in_real_time() {
        let mut budget = settled(5_000, 0.0);
        budget.start_tick(10.0);
        budget.touch(60);
        assert_eq!(budget.slice(), 4);
        budget.touch(4);
        // Ticks that follow at once share the window; the next ordinary one
        // does not, nor does one after the clock wrapped around.
        budget.start_tick(10.01);
        assert_eq!(budget.slice(), 0);
        budget.start_tick(10.1);
        assert_eq!(budget.slice(), MAX_PER_TICK);
        budget.touch(MAX_PER_TICK);
        budget.start_tick(-3.0);
        assert_eq!(budget.slice(), MAX_PER_TICK);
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
