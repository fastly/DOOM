const MAX_CATCH_UP_TICKS: u64 = 4;

pub fn due_ticks(now: u64, next_tick: u64, interval: u64) -> (u32, u64) {
    if next_tick == 0 {
        return (1, now.saturating_add(interval));
    }
    if now < next_tick {
        return (0, next_tick);
    }

    let due = (now - next_tick) / interval + 1;
    if due > MAX_CATCH_UP_TICKS {
        (MAX_CATCH_UP_TICKS as u32, now.saturating_add(interval))
    } else {
        (due as u32, next_tick.saturating_add(due * interval))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_up_after_slow_polls_without_drifting() {
        let interval = 1_000_000_000 / 35;
        let mut next = 0;
        let mut total = 0;
        for poll in 0..=25 {
            let (ticks, deadline) = due_ticks(poll * 40_000_000, next, interval);
            total += ticks;
            next = deadline;
        }
        assert_eq!(total, 36);
        assert!(next > 1_000_000_000);
    }

    #[test]
    fn bounds_catch_up_after_a_long_pause() {
        assert_eq!(due_ticks(10_000, 100, 10), (4, 10_010));
        assert_eq!(due_ticks(10_009, 10_010, 10), (0, 10_010));
    }

    #[test]
    fn retains_deadline_when_polled_early() {
        assert_eq!(due_ticks(50, 100, 10), (0, 100));
        assert_eq!(due_ticks(100, 100, 10), (1, 110));
    }
}
