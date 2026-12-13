//! Hybrid logical clock readings (Kulkarni, Demirbas et al., *Logical Physical Clocks and Consistent
//! Snapshots in Globally Distributed Databases*, 2014): wall-clock milliseconds since the Unix epoch, and a
//! counter that orders readings taken within the same millisecond, or while the wall clock stands still or
//! goes back. A reading taken after another one, here or after hearing of it from another library, is
//! always greater, whatever the wall clocks say.
//!
//! The wall clock is read by the caller (a timestamp, not calendar arithmetic) and handed in as
//! milliseconds, so this module has no clock of its own and tests can drive it.

use serde::{Deserialize, Serialize};

/// One reading: `(milliseconds, counter)`, ordered by milliseconds, then counter. Written as
/// `[ms, counter]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Hlc(pub u64, pub u32);

/// How far ahead of this computer's wall clock a reading heard from elsewhere may move the clock. A
/// library whose computer runs ahead (a clock set years forward) would otherwise drag every later
/// reading here along with it. Its own readings are kept as they are: the merge has to give the same
/// answer on every computer, whatever each one's clock says.
pub const MAX_AHEAD_MS: u64 = 5 * 60 * 1000;

/// The clock of one library: the last reading it handed out or heard of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    last: Hlc,
}

impl Clock {
    pub fn new(last: Hlc) -> Clock {
        Clock { last }
    }

    /// The last reading handed out or heard of.
    pub fn last(&self) -> Hlc {
        self.last
    }

    /// A reading for a change made here at `now_ms`: greater than every reading before it.
    pub fn tick(&mut self, now_ms: u64) -> Hlc {
        let next = if now_ms > self.last.0 {
            Hlc(now_ms, 0)
        } else {
            match self.last.1.checked_add(1) {
                Some(n) => Hlc(self.last.0, n),
                // (four billion changes in one millisecond: borrow the next one)
                None => Hlc(self.last.0.saturating_add(1), 0),
            }
        };
        self.last = next;
        next
    }

    /// Take in a reading heard of from another library at `now_ms`: readings handed out here after it
    /// are greater. Returns whether the reading is more than [`MAX_AHEAD_MS`] ahead of this computer's
    /// clock; the clock then moves only that far.
    pub fn observe(&mut self, remote: Hlc, now_ms: u64) -> bool {
        let cap = now_ms.saturating_add(MAX_AHEAD_MS);
        let ahead = remote.0 > cap;
        let heard = if ahead { Hlc(cap, 0) } else { remote };
        if heard > self.last {
            self.last = heard;
        }
        ahead
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_keep_rising_when_the_wall_clock_goes_back() {
        let mut c = Clock::default();
        let walls = [1_000, 1_000, 999, 2_000, 1_500, 1_500, 2_000];
        let mut last = Hlc::default();
        for now in walls {
            let r = c.tick(now);
            assert!(r > last, "{r:?} after {last:?} at wall clock {now}");
            last = r;
        }
    }

    #[test]
    fn a_reading_heard_of_comes_before_the_next_one_here() {
        let mut c = Clock::default();
        c.tick(1_000);
        let remote = Hlc(5_000, 7);
        assert!(!c.observe(remote, 1_000 + 1));
        assert!(c.tick(1_002) > remote, "a change made after hearing of another one is newer");
    }

    #[test]
    fn a_reading_far_ahead_moves_the_clock_only_so_far() {
        let mut c = Clock::default();
        let now = 1_000_000;
        let ten_years = 10 * 365 * 24 * 3_600 * 1_000;
        assert!(c.observe(Hlc(now + ten_years, 0), now), "said to be ahead");
        assert!(c.last().0 <= now + MAX_AHEAD_MS, "the clock stays near this computer's time");
    }
}
