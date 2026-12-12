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

pub const MIN_VOLUME: u16 = 1;
pub const MAX_VOLUME: u16 = 150;

/// A `/volume` level in percent, if it is within bounds.
pub fn parse_volume(level: i64) -> Option<u16> {
    u16::try_from(level)
        .ok()
        .filter(|v| (MIN_VOLUME..=MAX_VOLUME).contains(v))
}

/// Songbird track volume for a percent level (out-of-range values are clamped).
pub fn volume_factor(level: u16) -> f32 {
    f32::from(level.clamp(MIN_VOLUME, MAX_VOLUME)) / 100.0
}

/// Whether to rejoin a voice channel the bot was playing in before a restart.
#[derive(Debug, PartialEq, Eq)]
pub enum Resume {
    Rejoin,
    /// Do not rejoin; forget the session. The reason is for the log.
    Forget(&'static str),
}

/// `humans` is the cached count of non-bot members in the channel (`None`: unknown).
pub fn resume_decision(channel_is_voice: bool, can_join: bool, humans: Option<usize>) -> Resume {
    if !channel_is_voice {
        Resume::Forget("the voice channel is gone")
    } else if !can_join {
        Resume::Forget("missing Connect/Speak permission")
    } else {
        match humans {
            Some(n) if n > 0 => Resume::Rejoin,
            Some(_) => Resume::Forget("nobody is listening"),
            None => Resume::Forget("voice states unknown"),
        }
    }
}

/// What to do with the "server-muted, leave soon" timer after the bot's voice state changed.
#[derive(Debug, PartialEq, Eq)]
pub enum MuteTimer {
    Start,
    Cancel,
    Nothing,
}

/// `server_muted` is the bot's own `mute` flag (muted by a moderator, not self-mute).
/// A channel move while muted changes nothing: the timer keeps running.
pub fn mute_timer_action(server_muted: bool, timer_running: bool) -> MuteTimer {
    match (server_muted, timer_running) {
        (true, false) => MuteTimer::Start,
        (false, true) => MuteTimer::Cancel,
        _ => MuteTimer::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_bounds() {
        assert_eq!(parse_volume(1), Some(1));
        assert_eq!(parse_volume(100), Some(100));
        assert_eq!(parse_volume(150), Some(150));
        for bad in [0, -1, 151, 1000, i64::MAX, i64::MIN] {
            assert_eq!(parse_volume(bad), None, "{bad}");
        }
        assert!((volume_factor(100) - 1.0).abs() < f32::EPSILON);
        assert!((volume_factor(1) - 0.01).abs() < 1e-6);
        assert!((volume_factor(150) - 1.5).abs() < 1e-6);
        assert!((volume_factor(9999) - 1.5).abs() < 1e-6);
        assert!((volume_factor(0) - 0.01).abs() < 1e-6);
    }

    #[test]
    fn rejoin_only_when_someone_is_listening() {
        assert_eq!(resume_decision(true, true, Some(1)), Resume::Rejoin);
        assert_eq!(resume_decision(true, true, Some(12)), Resume::Rejoin);
        assert!(matches!(
            resume_decision(true, true, Some(0)),
            Resume::Forget(_)
        ));
        assert!(matches!(
            resume_decision(true, true, None),
            Resume::Forget(_)
        ));
        assert!(matches!(
            resume_decision(false, true, Some(3)),
            Resume::Forget(_)
        ));
        assert!(matches!(
            resume_decision(true, false, Some(3)),
            Resume::Forget(_)
        ));
    }

    #[test]
    fn mute_timer_decisions() {
        // Muted by a moderator: the two-minute timer starts once.
        assert_eq!(mute_timer_action(true, false), MuteTimer::Start);
        assert_eq!(mute_timer_action(true, true), MuteTimer::Nothing);
        // Unmuted before the deadline: cancelled.
        assert_eq!(mute_timer_action(false, true), MuteTimer::Cancel);
        assert_eq!(mute_timer_action(false, false), MuteTimer::Nothing);
        // Mute, move to another channel still muted, then unmute.
        let mut running = false;
        let mut log = Vec::new();
        for muted in [true, true, true, false] {
            let action = mute_timer_action(muted, running);
            running = match action {
                MuteTimer::Start => true,
                MuteTimer::Cancel => false,
                MuteTimer::Nothing => running,
            };
            log.push(action);
        }
        assert_eq!(
            log,
            [
                MuteTimer::Start,
                MuteTimer::Nothing,
                MuteTimer::Nothing,
                MuteTimer::Cancel
            ]
        );
    }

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
