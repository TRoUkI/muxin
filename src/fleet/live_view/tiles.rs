//! What each tile of the live view has on screen and for how long, and where
//! the tiles go.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::Shown;

/// Steps in a tile's last row.
pub const TRAIL: usize = 12;
/// With more waiting than this, it jumps to the newest.
const WAITING: usize = 3;

/// One tile's screen: a step stays for a while, newer ones wait.
pub struct Screen {
    /// The last file step. It stays on screen under a command.
    pub file: Option<Shown>,
    pub command: Option<Shown>,
    /// The steps shown or skipped, newest last.
    pub trail: VecDeque<Shown>,
    pub hold: Duration,
    waiting: VecDeque<Shown>,
    since: Option<Instant>,
}

impl Default for Screen {
    fn default() -> Self {
        Screen { file: None, command: None, trail: VecDeque::new(), hold: Duration::from_secs(4), waiting: VecDeque::new(), since: None }
    }
}

/// A tile's place. A `wide` one has its row to itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub row: usize,
    pub column: usize,
    pub wide: bool,
}

impl Screen {
    pub fn holding(hold: Duration) -> Screen {
        Screen { hold, ..Default::default() }
    }

    /// Whether what's on screen changed.
    pub fn push(&mut self, step: Shown, now: Instant) -> bool {
        self.waiting.push_back(step);
        if self.waiting.len() > WAITING {
            while let Some(step) = self.waiting.pop_front() {
                self.show(step, now);
            }
            return true;
        }
        self.tick(now)
    }

    /// The next step, if the one on screen has had its time.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.since.is_some_and(|since| now < since + self.hold) {
            return false;
        }
        let Some(step) = self.waiting.pop_front() else { return false };
        self.show(step, now);
        true
    }

    /// When `tick` has something to do.
    pub fn due(&self) -> Option<Instant> {
        self.since.filter(|_| !self.waiting.is_empty()).map(|since| since + self.hold)
    }

    /// Back to a step of the trail, for as long as a new one.
    pub fn pick(&mut self, index: usize, now: Instant) {
        if let Some(step) = self.trail.get(index).cloned() {
            self.put(step, now);
        }
    }

    fn show(&mut self, step: Shown, now: Instant) {
        self.trail.push_back(step.clone());
        if self.trail.len() > TRAIL {
            self.trail.pop_front();
        }
        self.put(step, now);
    }

    fn put(&mut self, step: Shown, now: Instant) {
        if step.step.path().is_none() {
            self.command = Some(step);
        } else {
            (self.file, self.command) = (Some(step), None);
        }
        self.since = Some(now);
    }
}

/// Two in a row, the odd last one across; all of them across in a narrow window.
pub fn places(count: usize, narrow: bool) -> Vec<Place> {
    let place = |i: usize| match narrow {
        true => Place { row: i, column: 0, wide: true },
        false => Place { row: i / 2, column: i % 2, wide: i % 2 == 0 && i + 1 == count },
    };
    (0..count).map(place).collect()
}

/// The rows that fill the window; the others are a scroll away.
pub fn rows_shown(count: usize, narrow: bool) -> usize {
    let rows = if narrow { count } else { count.div_ceil(2) };
    rows.clamp(1, 2)
}

/// The agents there are now, in the order they had; new ones last.
pub fn arrange(order: &mut Vec<String>, live: &[String]) {
    order.retain(|id| live.contains(id));
    for id in live {
        if !order.contains(id) {
            order.push(id.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::steps::Step;
    use super::*;

    fn read(p: &str) -> Shown {
        Shown::from(Step::Read { path: p.into(), from: None })
    }

    fn run(c: &str) -> Shown {
        Shown::from(Step::Command { what: c.into(), command: c.into(), files: vec![] })
    }

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_step_stays_for_its_time() {
        let (t, mut s) = (Instant::now(), Screen::default());
        assert!(s.push(read("a"), t));
        assert_eq!(s.file, Some(read("a")));
        assert!(!s.push(read("b"), at(t, 1000)));
        assert!(!s.tick(at(t, 3999)));
        assert_eq!(s.file, Some(read("a")));
        assert!(s.tick(at(t, 4000)));
        assert_eq!(s.file, Some(read("b")));
        // Nothing newer: it stays, and the next one shows at once.
        assert!(!s.tick(at(t, 60_000)));
        assert!(s.push(read("c"), at(t, 60_001)));
        assert_eq!(s.file, Some(read("c")));
    }

    #[test]
    fn the_file_stays_under_a_command() {
        let (t, mut s) = (Instant::now(), Screen::default());
        s.push(read("a"), t);
        s.push(run("ls"), at(t, 5000));
        assert_eq!((s.file.clone(), s.command.clone()), (Some(read("a")), Some(run("ls"))));
        s.push(read("b"), at(t, 10_000));
        assert_eq!((s.file, s.command), (Some(read("b")), None));
    }

    #[test]
    fn too_many_waiting_jumps_to_the_newest() {
        let (t, mut s) = (Instant::now(), Screen::default());
        s.push(read("a"), t);
        for c in ["1", "2"] {
            assert!(!s.push(run(c), t));
        }
        assert!(!s.push(read("b"), t));
        assert!(s.push(run("4"), t));
        // What was skipped still counts: the file is the last one touched.
        assert_eq!((s.file.clone(), s.command.clone()), (Some(read("b")), Some(run("4"))));
        assert_eq!(s.trail.len(), 5);
        assert!(!s.tick(at(t, 4000)));
    }

    #[test]
    fn the_hold_can_change() {
        let (t, mut s) = (Instant::now(), Screen::default());
        s.push(read("a"), t);
        s.push(read("b"), t);
        s.hold = Duration::from_secs(2);
        assert_eq!(s.due(), Some(at(t, 2000)));
        assert!(s.tick(at(t, 2000)));
        assert_eq!(s.due(), None);
    }

    #[test]
    fn a_step_from_the_trail() {
        let (t, mut s) = (Instant::now(), Screen::default());
        s.push(read("a"), t);
        s.push(read("b"), at(t, 5000));
        s.pick(0, at(t, 6000));
        assert_eq!(s.file, Some(read("a")));
        assert_eq!(s.trail.len(), 2);
        // Newer ones wait their turn after it.
        assert!(!s.push(read("c"), at(t, 7000)));
        assert!(s.tick(at(t, 10_000)));
        assert_eq!(s.file, Some(read("c")));
        s.pick(99, t);
        assert_eq!(s.file, Some(read("c")));
    }

    #[test]
    fn the_trail_is_short() {
        let (t, mut s) = (Instant::now(), Screen::default());
        for i in 0..100 {
            s.push(read(&i.to_string()), at(t, i * 5000));
        }
        assert_eq!(s.trail.len(), TRAIL);
        assert_eq!(s.trail.back(), Some(&read("99")));
    }

    #[test]
    fn where_the_tiles_go() {
        let p = |row, column, wide| Place { row, column, wide };
        assert_eq!(places(0, false), []);
        assert_eq!(places(1, false), [p(0, 0, true)]);
        assert_eq!(places(2, false), [p(0, 0, false), p(0, 1, false)]);
        assert_eq!(places(3, false), [p(0, 0, false), p(0, 1, false), p(1, 0, true)]);
        assert_eq!(places(4, false), [p(0, 0, false), p(0, 1, false), p(1, 0, false), p(1, 1, false)]);
        assert_eq!(places(5, false)[4], p(2, 0, true));
        assert_eq!(places(3, true), [p(0, 0, true), p(1, 0, true), p(2, 0, true)]);
        // How many rows fill the window: the rest scrolls.
        assert_eq!([1, 2, 3, 4, 9].map(|n| rows_shown(n, false)), [1, 1, 2, 2, 2]);
        assert_eq!([1, 2, 9].map(|n| rows_shown(n, true)), [1, 2, 2]);
    }

    #[test]
    fn tiles_keep_their_order() {
        let ids = |s: &str| s.split(' ').map(str::to_string).collect::<Vec<_>>();
        let mut order = ids("a b c");
        arrange(&mut order, &ids("d c a"));
        assert_eq!(order, ids("a c d"));
    }
}
