const MAX_CATCH_UP_TICKS: u64 = 4;
const ROOM_IDLE_TIMEOUT_NS: u64 = 60_000_000_000;

pub fn room_is_idle(now: u64, last_activity: u64) -> bool {
    now.saturating_sub(last_activity) >= ROOM_IDLE_TIMEOUT_NS
}

pub fn relay_keys(value: &str) -> Option<[u32; 4]> {
    let mut values = value.split(',');
    let mut keys = [0; 4];
    for key in &mut keys {
        *key = values.next()?.parse().ok().filter(|value| *value < 512)?;
    }
    values.next().is_none().then_some(keys)
}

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
    fn room_expires_only_after_a_full_idle_lease() {
        let last_activity = 10_000_000_000;
        assert!(!room_is_idle(last_activity, last_activity));
        assert!(!room_is_idle(
            last_activity + ROOM_IDLE_TIMEOUT_NS - 1,
            last_activity
        ));
        assert!(room_is_idle(
            last_activity + ROOM_IDLE_TIMEOUT_NS,
            last_activity
        ));
        assert!(!room_is_idle(0, last_activity));
    }

    #[test]
    fn relay_requires_exactly_four_valid_inputs() {
        assert_eq!(relay_keys("1,64,0,511"), Some([1, 64, 0, 511]));
        for value in ["1,2,3", "1,2,3,4,5", "512,0,0,0", "-1,0,0,0", "x,0,0,0"] {
            assert_eq!(relay_keys(value), None);
        }
    }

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
