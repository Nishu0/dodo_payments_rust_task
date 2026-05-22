//! retry schedule. 7 attempts spread over ~33 hours. see design.md §4.
//!
//! attempt 1 fires immediately. attempts 2..=7 wait progressively longer
//! before the next try. after attempt 7 fails, the delivery is exhausted.

use std::time::Duration;

pub const MAX_ATTEMPTS: i32 = 7;

const SCHEDULE: &[Duration] = &[
    Duration::from_secs(0),         // attempt 1 (no wait)
    Duration::from_secs(30),        // attempt 2
    Duration::from_secs(5 * 60),    // attempt 3
    Duration::from_secs(30 * 60),   // attempt 4
    Duration::from_secs(2 * 3600),  // attempt 5
    Duration::from_secs(6 * 3600),  // attempt 6
    Duration::from_secs(24 * 3600), // attempt 7
];

/// delay before the *next* attempt, given how many attempts have already
/// completed. returns `none` once the budget is exhausted.
pub fn delay_before_next(attempts_completed: i32) -> Option<Duration> {
    if attempts_completed < 0 {
        return None;
    }
    let next_attempt_index = attempts_completed as usize;
    if next_attempt_index >= SCHEDULE.len() {
        return None;
    }
    Some(SCHEDULE[next_attempt_index])
}

pub fn is_exhausted(attempts_completed: i32) -> bool {
    attempts_completed >= MAX_ATTEMPTS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_starts_immediate() {
        assert_eq!(delay_before_next(0), Some(Duration::from_secs(0)));
    }

    #[test]
    fn schedule_grows_then_caps() {
        assert_eq!(delay_before_next(1), Some(Duration::from_secs(30)));
        assert_eq!(delay_before_next(6), Some(Duration::from_secs(24 * 3600)));
        assert_eq!(delay_before_next(7), None);
        assert_eq!(delay_before_next(8), None);
    }

    #[test]
    fn exhausted_at_seven() {
        assert!(!is_exhausted(6));
        assert!(is_exhausted(7));
        assert!(is_exhausted(99));
    }
}
