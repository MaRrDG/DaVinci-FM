//! Pure voice-related decisions (auto-leave, channel capacity, cooldowns).

use std::time::{Duration, Instant};

/// Minimal view of a voice state for counting listeners.
#[derive(Clone, Copy, Debug)]
pub struct Occupant {
    pub user_id: u64,
    pub channel_id: Option<u64>,
    /// `None` when the cache does not know whether the user is a bot.
    pub is_bot: Option<bool>,
}

/// Number of non-bot users in `channel`, excluding the bot itself.
/// Unknown users count as humans so the bot never leaves a listener by mistake.
pub fn humans_in_channel(occupants: &[Occupant], channel: u64, bot_id: u64) -> usize {
    occupants
        .iter()
        .filter(|o| o.channel_id == Some(channel) && o.user_id != bot_id)
        .filter(|o| o.is_bot != Some(true))
        .count()
}

/// What to do with the auto-leave timer after a voice change.
#[derive(Debug, PartialEq, Eq)]
pub enum AutoLeave {
    StartTimer,
    CancelTimer,
    Nothing,
}

pub fn auto_leave_action(humans: usize, timer_running: bool) -> AutoLeave {
    match (humans, timer_running) {
        (0, false) => AutoLeave::StartTimer,
        (n, true) if n > 0 => AutoLeave::CancelTimer,
        _ => AutoLeave::Nothing,
    }
}

/// True when a voice channel with `user_limit` is full for the bot.
/// `occupied` counts everyone in the channel other than the bot.
pub fn channel_full(user_limit: Option<u32>, occupied: usize, can_bypass: bool) -> bool {
    match user_limit {
        Some(limit) if limit > 0 && !can_bypass => occupied >= limit as usize,
        _ => false,
    }
}

/// Remaining cooldown, if the last command was less than `cooldown` ago.
pub fn cooldown_remaining(
    last: Option<Instant>,
    now: Instant,
    cooldown: Duration,
) -> Option<Duration> {
    let elapsed = now.saturating_duration_since(last?);
    (elapsed < cooldown).then(|| cooldown - elapsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(user_id: u64, channel_id: Option<u64>, is_bot: Option<bool>) -> Occupant {
        Occupant {
            user_id,
            channel_id,
            is_bot,
        }
    }

    #[test]
    fn counts_only_humans_in_channel() {
        let bot = 1;
        let states = [
            o(1, Some(10), Some(true)),  // the bot itself
            o(2, Some(10), Some(false)), // human
            o(3, Some(10), Some(true)),  // other bot
            o(4, Some(11), Some(false)), // other channel
            o(5, None, Some(false)),     // not in voice
            o(6, Some(10), None),        // unknown -> human
        ];
        assert_eq!(humans_in_channel(&states, 10, bot), 2);
        assert_eq!(humans_in_channel(&states, 11, bot), 1);
        assert_eq!(humans_in_channel(&states, 12, bot), 0);
    }

    #[test]
    fn auto_leave_decisions() {
        assert_eq!(auto_leave_action(0, false), AutoLeave::StartTimer);
        assert_eq!(auto_leave_action(0, true), AutoLeave::Nothing);
        assert_eq!(auto_leave_action(2, true), AutoLeave::CancelTimer);
        assert_eq!(auto_leave_action(1, false), AutoLeave::Nothing);
    }

    #[test]
    fn channel_capacity() {
        assert!(!channel_full(None, 99, false));
        assert!(!channel_full(Some(0), 99, false));
        assert!(channel_full(Some(2), 2, false));
        assert!(!channel_full(Some(2), 1, false));
        assert!(!channel_full(Some(2), 5, true));
    }

    #[test]
    fn cooldown() {
        let now = Instant::now();
        let cd = Duration::from_secs(3);
        assert_eq!(cooldown_remaining(None, now, cd), None);
        let last = now - Duration::from_secs(1);
        assert_eq!(
            cooldown_remaining(Some(last), now, cd),
            Some(Duration::from_secs(2))
        );
        let old = now - Duration::from_secs(5);
        assert_eq!(cooldown_remaining(Some(old), now, cd), None);
    }
}
