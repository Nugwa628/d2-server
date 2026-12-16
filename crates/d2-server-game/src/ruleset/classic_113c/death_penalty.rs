//! Classic 1.13c death penalty: the difficulty's `DeathExpPenalty` percent of the current level's span, never
//! below the level's start. The percent comes from the data (0 / 1 / 1 on Normal / Nightmare / Hell here).

/// Experience lost on death and the experience left, or `None` when nothing is lost. `prev..next` is the
/// level's span; a loss that would reach `prev` leaves `prev + 1` and reports only what was above `prev`.
pub(crate) fn lose_experience(percent: i32, prev: u32, next: u32, experience: u32) -> Option<(u32, u32)> {
    let mut penalty = (percent as u32).wrapping_mul(next.wrapping_sub(prev)) / 100;
    if penalty == 0 {
        return None;
    }
    let mut left = experience.wrapping_sub(penalty);
    if left <= prev {
        penalty = (penalty as i32).wrapping_add((left as i32).wrapping_sub(prev as i32)).max(0) as u32;
        left = prev + 1;
    }
    Some((penalty, left))
}

#[cfg(test)]
mod tests {
    use super::lose_experience;

    /// `DeathExpPenalty` per difficulty.
    const PERCENT: [i32; 3] = [0, 1, 1];
    const SPAN: (u32, u32) = (407_000, 436_000);

    #[test]
    fn level_30_loses_one_percent_of_the_span_on_nightmare_and_hell_only() {
        let lose = |difficulty: usize| lose_experience(PERCENT[difficulty], SPAN.0, SPAN.1, 421_500);
        assert_eq!(lose(0), None);
        assert_eq!(lose(1), Some((290, 421_210)));
        assert_eq!(lose(2), Some((290, 421_210)));
    }

    #[test]
    fn the_loss_scales_with_the_percent_and_truncates() {
        assert_eq!(lose_experience(5, SPAN.0, SPAN.1, 421_500), Some((1450, 420_050)));
        assert_eq!(lose_experience(10, SPAN.0, SPAN.1, 421_500), Some((2900, 418_600)));
        // 1% of a 99-experience span is 0.99, truncated to nothing.
        assert_eq!(lose_experience(1, 1000, 1099, 1050), None);
    }

    #[test]
    fn the_loss_stops_one_above_the_level_start() {
        // 100 above the start: only 100 counts as lost, and the level start plus one remains.
        assert_eq!(lose_experience(1, SPAN.0, SPAN.1, SPAN.0 + 100), Some((100, SPAN.0 + 1)));
        // Exactly the penalty above the start still ends at start plus one.
        assert_eq!(lose_experience(1, SPAN.0, SPAN.1, SPAN.0 + 290), Some((290, SPAN.0 + 1)));
        // At the start nothing is lost, but experience rises to start plus one (the original's order of checks).
        assert_eq!(lose_experience(1, SPAN.0, SPAN.1, SPAN.0), Some((0, SPAN.0 + 1)));
        // Below the start (a stale save) the reported loss never goes negative.
        assert_eq!(lose_experience(1, SPAN.0, SPAN.1, SPAN.0 - 500), Some((0, SPAN.0 + 1)));
    }
}
