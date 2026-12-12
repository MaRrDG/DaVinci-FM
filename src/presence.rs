//! When the bot's status changes: the house lines rotate every 5 minutes, and a user's
//! dedication (public form only) takes over as soon as it may, for 2 minutes.
//!
//! Rules, in order:
//! * a dedication waiting for the status is shown as soon as the previous dedication has
//!   had its 2 minutes and the status has not changed within the last minute;
//! * after its 2 minutes the status goes back to the house lines, and the 5-minute
//!   rotation starts over from there;
//! * a dedication pulled by its server's admins (dedications turned off, Live message
//!   deleted) leaves the status at once;
//! * otherwise a new house line every 5 minutes.
//!
//! Which dedication goes next (fair across guilds, stale ones dropped, struck guilds
//! skipped) is the board's business (`dedication::Board::take_for_presence`).

use std::time::{Duration, Instant};

/// A dedication stays in the status this long.
pub const HOLD: Duration = Duration::from_secs(120);
/// At most one status change per this interval, whatever happens (gateway limits).
pub const MIN_GAP: Duration = Duration::from_secs(60);
/// House lines change this often.
pub const ROTATE_EVERY: Duration = Duration::from_secs(300);

/// What the status loop should do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Take the next dedication from the board and show it.
    Dedication,
    /// Show a house line.
    House,
    /// Nothing to change before this instant (or until the board signals news).
    WaitUntil(Instant),
}

/// The status timing, without any I/O.
#[derive(Clone, Debug)]
pub struct Clock {
    last_change: Instant,
    /// When the dedication now in the status went up; `None` when a house line is up.
    dedication_since: Option<Instant>,
    /// When the last dedication went up (it may be gone already).
    last_dedication: Option<Instant>,
    next_rotation: Instant,
}

impl Clock {
    /// The client has just set the first house line.
    pub fn new(now: Instant) -> Self {
        Self {
            last_change: now,
            dedication_since: None,
            last_dedication: None,
            next_rotation: now + ROTATE_EVERY,
        }
    }

    /// `pending`: a dedication waits for the status. `pulled`: the dedication now shown
    /// was withdrawn by its server.
    pub fn next(&self, now: Instant, pending: bool, pulled: bool) -> Next {
        if self.dedication_since.is_some() && pulled {
            return Next::House;
        }
        let change_ok = self.last_change + MIN_GAP;
        if pending {
            let slot = self
                .last_dedication
                .map_or(change_ok, |at| (at + HOLD).max(change_ok));
            return if now >= slot {
                Next::Dedication
            } else {
                Next::WaitUntil(slot)
            };
        }
        if let Some(since) = self.dedication_since {
            let over = since + HOLD;
            return if now >= over {
                Next::House
            } else {
                Next::WaitUntil(over)
            };
        }
        let due = self.next_rotation.max(change_ok);
        if now >= due {
            Next::House
        } else {
            Next::WaitUntil(due)
        }
    }

    pub fn shown_dedication(&mut self, now: Instant) {
        self.last_change = now;
        self.dedication_since = Some(now);
        self.last_dedication = Some(now);
    }

    pub fn shown_house(&mut self, now: Instant) {
        self.last_change = now;
        self.dedication_since = None;
        self.next_rotation = now + ROTATE_EVERY;
    }

    #[cfg(test)]
    pub fn showing_dedication(&self) -> bool {
        self.dedication_since.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dedication::{Board, Message, PublicDedication, PublicLine, Switches};

    const S: fn(u64) -> Duration = Duration::from_secs;

    fn public(from: &str) -> PublicDedication {
        // Template only: these tests are about timing, not the message.
        PublicDedication::new(from, "Hochland", PublicLine::Personal)
    }

    /// Drives the clock and the board like the status loop does, at `now`; returns the
    /// status text if it changed.
    fn step(clock: &mut Clock, board: &Board, now: Instant) -> Option<String> {
        match clock.next(now, board.has_pending(now), board.take_pulled()) {
            Next::Dedication => {
                let d = board.take_for_presence(now)?;
                clock.shown_dedication(now);
                Some(d.presence_text())
            }
            Next::House => {
                clock.shown_house(now);
                board.off_air();
                Some("house".to_owned())
            }
            Next::WaitUntil(_) => None,
        }
    }

    #[test]
    fn a_dedication_shows_at_once_and_holds_two_minutes() {
        let t0 = Instant::now();
        let board = Board::new(Switches::default());
        let mut clock = Clock::new(t0);
        // Long after the last change: no wait.
        let t = t0 + S(200);
        board.accept(1, 10, &public("Mario"), t, 0);
        assert_eq!(
            step(&mut clock, &board, t).as_deref(),
            Some("Dedicație pentru Hochland de la Mario")
        );
        // Held for two minutes, rotation or not.
        for after in [1, 60, 119] {
            assert_eq!(step(&mut clock, &board, t + S(after)), None, "+{after}s");
        }
        assert_eq!(
            clock.next(t + S(30), false, false),
            Next::WaitUntil(t + HOLD)
        );
        // Then back to the house lines, and the 5-minute rotation starts over.
        assert_eq!(step(&mut clock, &board, t + HOLD).as_deref(), Some("house"));
        assert!(!clock.showing_dedication());
        assert_eq!(
            clock.next(t + HOLD + S(1), false, false),
            Next::WaitUntil(t + HOLD + ROTATE_EVERY)
        );
        assert_eq!(
            step(&mut clock, &board, t + HOLD + ROTATE_EVERY).as_deref(),
            Some("house")
        );
    }

    #[test]
    fn at_most_one_change_a_minute() {
        let t0 = Instant::now();
        let board = Board::new(Switches::default());
        let mut clock = Clock::new(t0);
        // The first house line went up just now: a dedication waits for the minute.
        board.accept(1, 10, &public("Mario"), t0 + S(10), 0);
        assert_eq!(
            clock.next(t0 + S(10), true, false),
            Next::WaitUntil(t0 + MIN_GAP)
        );
        assert_eq!(step(&mut clock, &board, t0 + S(59)), None);
        assert!(step(&mut clock, &board, t0 + MIN_GAP).is_some());
        // Its hold ends and the house line comes back; a dedication right after that
        // waits for the minute again.
        let back = t0 + MIN_GAP + HOLD;
        assert_eq!(step(&mut clock, &board, back).as_deref(), Some("house"));
        board.accept(2, 20, &public("Ion"), back + S(5), 0);
        assert_eq!(step(&mut clock, &board, back + S(5)), None);
        assert_eq!(
            clock.next(back + S(5), true, false),
            Next::WaitUntil(back + MIN_GAP)
        );
        assert!(step(&mut clock, &board, back + MIN_GAP).is_some());
    }

    #[test]
    fn queued_dedications_follow_every_two_minutes_fairly() {
        let t0 = Instant::now() + S(600);
        let board = Board::new(Switches::default());
        let mut clock = Clock::new(t0 - S(600));
        // Guild 1 sends two (the newer replaces the older), guild 2 and 3 one each.
        board.accept(1, 10, &public("Unu"), t0, 0);
        board.accept(2, 20, &public("Doi"), t0 + S(1), 0);
        board.accept(1, 11, &public("Trei"), t0 + S(2), 0);
        board.accept(3, 30, &public("Patru"), t0 + S(3), 0);
        let mut shown = Vec::new();
        let mut changes = Vec::new();
        let mut now = t0 + S(3);
        while now < t0 + S(900) {
            if let Some(text) = step(&mut clock, &board, now) {
                changes.push(now);
                shown.push(text);
            }
            now += S(1);
        }
        assert_eq!(
            shown,
            [
                "Dedicație pentru Hochland de la Doi",
                "Dedicație pentru Hochland de la Trei",
                "Dedicație pentru Hochland de la Patru",
                "house",
                "house",
            ]
        );
        // Back to back, two minutes each, then the house line and its rotation.
        let gaps: Vec<u64> = changes
            .windows(2)
            .map(|w| (w[1] - w[0]).as_secs())
            .collect();
        assert_eq!(gaps, [120, 120, 120, 300]);
        assert!(gaps.iter().all(|g| *g >= MIN_GAP.as_secs()));
    }

    #[test]
    fn a_pulled_dedication_leaves_the_status_and_switches_are_respected() {
        let t0 = Instant::now() + S(600);
        let board = Board::new(Switches::default());
        let mut clock = Clock::new(t0 - S(600));
        board.accept(5, 50, &public("Mario"), t0, 0);
        assert!(step(&mut clock, &board, t0).is_some());
        // The server's admins turn dedications off: the status moves on.
        board.hide_guild(5);
        assert_eq!(
            step(&mut clock, &board, t0 + S(5)).as_deref(),
            Some("house")
        );
        // Another guild going quiet does not pull anything.
        board.accept(6, 60, &public("Ion"), t0 + S(200), 0);
        assert!(step(&mut clock, &board, t0 + S(200)).is_some());
        board.hide_guild(7);
        assert_eq!(step(&mut clock, &board, t0 + S(210)), None);

        // DEDICATIONS_IN_PRESENCE=0: nothing ever reaches the status.
        let off = Board::new(Switches {
            presence: false,
            ..Switches::default()
        });
        let mut clock = Clock::new(t0 - S(600));
        off.accept(1, 10, &public("Mario"), t0, 0);
        assert_eq!(step(&mut clock, &off, t0).as_deref(), Some("house"));
        assert!(!clock.showing_dedication());

        // Approved own text goes into the status when it fits.
        let d = crate::dedication::Dedication::new(
            "Mario",
            "Hochland",
            Message::classify("ne vedem diseara la masa").unwrap(),
        );
        let board = Board::new(Switches::default());
        let mut clock = Clock::new(t0 - S(600));
        board.accept(1, 10, &d.public, t0, 0);
        assert_eq!(
            step(&mut clock, &board, t0).as_deref(),
            Some("Dedicație pentru Hochland de la Mario: ne vedem diseara la masa")
        );
    }
}
