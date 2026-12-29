// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! The horse in the paddock. It shows what the selected instance does: it
//! grazes, gallops while requests go through, looks up when one was denied
//! and sleeps when the instance is stopped.

use std::time::Duration;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::proxy::Access;

/// Size in pixels. A character cell holds two of them, one above the other.
const W: usize = 32;
const H: usize = 14;
/// Size in character cells.
pub const WIDTH: u16 = W as u16;
pub const HEIGHT: u16 = H as u16 / 2;

/// Seconds it gallops after a request, and looks up after a denied one.
const GALLOP: u64 = 3;
const ALERT: u64 = 10;

/// Position and pixels of a part; '.' is transparent.
type Part = (usize, usize, &'static [&'static str]);

const BODY: Part = (6, 6, &[".BBBBBBBBBBB", "BBBBBBBBBBBB", "BBBBBBBBBBBB", ".SBBBBBBBBS."]);
const EARS: Part = (15, 0, &["..D.D....", ".DDBBB..."]);
const EARS_UP: Part = (15, 0, &["..D..D...", ".DDBBB..."]);
const HEAD: Part = (15, 2, &["DDBBEBBB.", "DDBBBBBBM", "DBBBBBBMM", "DBBBB....", "BBBB....."]);
const EYELID: Part = (19, 2, &["D"]);
#[rustfmt::skip]
const HEAD_DOWN: Part = (15, 5, &[
    "DDB......",
    "BDDBB....",
    "BBDDBB...",
    ".BBDBBBD.",
    "...BBEBB.",
    "....BBBBM",
]);
const MOUTH: Part = (20, 11, &["BBMM"]);
const MOUTH_CHEWS: Part = (20, 11, &["BBM"]);
const TAIL: Part = (3, 6, &["..DD", ".DD.", ".DD.", ".D.."]);
const TAIL_SWISH: Part = (3, 6, &["..DD", ".DD.", "DD..", "D..."]);
const TAIL_FLIES: Part = (1, 5, &["DDD...", ".DDDDD"]);
const LEGS: Part = (7, 10, &["BS.....SB", "BS.....SB", "DD.....DD"]);
const LEGS_APART: Part = (4, 10, &["..BB......BBB..", ".BB.........BB.", "DD...........DD"]);
const LEGS_TOGETHER: Part = (4, 10, &["....BBS.SBB....", ".....BB.BB.....", ".....DD.DD....."]);
const LYING: Part = (6, 9, &["BBBBBBBBBBBB", "BBBBBBBBBBBB", "SBBBBBBBBBBS", ".SSDD..SSDD."]);
const LYING_TAIL: Part = (3, 9, &["..DD", ".DD.", "DD..", "D..."]);
#[rustfmt::skip]
const LYING_HEAD: Part = (15, 5, &[
    "..D.D....",
    ".DDBBB...",
    "DDBBBBBB.",
    "DDBDDBBBM",
    "DBBBBBBMM",
    "BBBB.....",
]);
const GRASS: Part = (20, 12, &["G.G..G"]);
const BANG: Part = (26, 0, &["RR", "RR", "RR", "..", "RR"]);
// Drawn as letters.
const Z1: Part = (25, 4, &["z"]);
const Z2: Part = (27, 2, &["z"]);
const Z3: Part = (29, 0, &["z"]);

/// Milliseconds a frame is shown, and what is drawn on the fence.
type Frame = (u128, &'static [Part]);

const STANDS: &[Part] = &[TAIL, LEGS, BODY, EARS, HEAD];
const GRAZES: Frame = (350, &[GRASS, TAIL, LEGS, BODY, HEAD_DOWN, MOUTH]);
const CHEWS: Frame = (350, &[GRASS, TAIL_SWISH, LEGS, BODY, HEAD_DOWN, MOUTH_CHEWS]);
const LEAPS: Frame = (100, &[TAIL_FLIES, LEGS_APART, BODY, EARS, HEAD]);
const LANDS: Frame = (100, &[TAIL_FLIES, LEGS_TOGETHER, BODY, EARS, HEAD]);

const IDLE_FRAMES: &[Frame] = &[
    (900, STANDS),
    (300, &[TAIL_SWISH, LEGS, BODY, EARS, HEAD]),
    (600, STANDS),
    (150, &[TAIL, LEGS, BODY, EARS, HEAD, EYELID]),
    (600, STANDS),
    GRAZES,
    CHEWS,
    GRAZES,
    CHEWS,
    GRAZES,
    CHEWS,
    GRAZES,
    CHEWS,
];
/// As many as it takes until legs and fence are both back where they began.
#[rustfmt::skip]
const GALLOP_FRAMES: &[Frame] = &[
    LEAPS, LEAPS, LANDS, LANDS, LEAPS, LEAPS, LANDS, LANDS, LEAPS, LEAPS,
    LANDS, LANDS, LEAPS, LEAPS, LANDS, LANDS, LEAPS, LEAPS, LANDS, LANDS,
];
const ALERT_FRAMES: &[Frame] =
    &[(500, &[TAIL, LEGS, BODY, EARS_UP, HEAD, BANG]), (300, &[TAIL, LEGS, BODY, EARS_UP, HEAD])];
const SLEEP_FRAMES: &[Frame] = &[
    (700, &[LYING_TAIL, LYING, LYING_HEAD]),
    (700, &[LYING_TAIL, LYING, LYING_HEAD, Z1]),
    (900, &[LYING_TAIL, LYING, LYING_HEAD, Z1, Z2, Z3]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mood {
    Idle,
    Gallop,
    Alert,
    Sleep,
}

/// What is on screen: a frame of a mood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pose {
    mood: Mood,
    frame: usize,
}

impl Mood {
    fn frames(self) -> &'static [Frame] {
        match self {
            Mood::Idle => IDLE_FRAMES,
            Mood::Gallop => GALLOP_FRAMES,
            Mood::Alert => ALERT_FRAMES,
            Mood::Sleep => SLEEP_FRAMES,
        }
    }
}

pub struct Mascot {
    /// Colors of the terminal: any, or only the 256 of the xterm palette.
    pub truecolor: bool,
    /// When the last request was allowed and denied, in seconds since the
    /// epoch. Not when it was read: opening a log replays old requests.
    allowed: u64,
    denied: u64,
}

impl Mascot {
    pub fn new(truecolor: bool) -> Self {
        Mascot { truecolor, allowed: 0, denied: 0 }
    }

    /// Forgets the requests, for another instance.
    pub fn reset(&mut self) {
        (self.allowed, self.denied) = (0, 0);
    }

    pub fn request(&mut self, a: &Access) {
        let last = if a.denied { &mut self.denied } else { &mut self.allowed };
        *last = epoch(&a.time).unwrap_or(0).max(*last);
    }

    /// The pose at `now`, the time since the epoch.
    pub fn pose(&self, stopped: bool, now: Duration) -> Pose {
        let recent = |t: u64, secs| now.as_secs().saturating_sub(t) < secs;
        let mood = if stopped {
            Mood::Sleep
        } else if recent(self.denied, ALERT) {
            Mood::Alert
        } else if recent(self.allowed, GALLOP) {
            Mood::Gallop
        } else {
            Mood::Idle
        };
        let frames = mood.frames();
        let mut t = now.as_millis() % frames.iter().map(|f| f.0).sum::<u128>();
        let frame = frames.iter().position(|f| {
            let current = t < f.0;
            t = t.saturating_sub(f.0);
            current
        });
        Pose { mood, frame: frame.unwrap_or(0) }
    }

    pub fn lines(&self, pose: Pose) -> Vec<Line<'static>> {
        let color = |c| color(c, self.truecolor);
        let cell = |(&top, &bottom): (&u8, &u8)| match (top, bottom) {
            (b'z', _) => Span::styled("z", Style::new().fg(color(b'z'))),
            (b'.', b'.') => Span::raw(" "),
            (_, b'.') => Span::styled("▀", Style::new().fg(color(top))),
            (b'.', _) => Span::styled("▄", Style::new().fg(color(bottom))),
            _ => Span::styled("▀", Style::new().fg(color(top)).bg(color(bottom))),
        };
        pixels(pose)
            .chunks(2)
            .map(|rows| rows[0].iter().zip(&rows[1]).map(cell).collect::<Vec<_>>().into())
            .collect()
    }
}

fn color(pixel: u8, truecolor: bool) -> Color {
    let (r, g, b, indexed) = match pixel {
        b'B' => (176, 112, 62, 130),  // coat
        b'S' => (142, 86, 46, 94),    // its shadow
        b'D' => (74, 44, 30, 52),     // mane, tail, hooves
        b'M' => (206, 150, 102, 173), // mouth
        b'E' => (20, 16, 14, 232),    // eye
        b'R' => (225, 70, 60, 167),   // exclamation mark
        b'G' => (92, 160, 84, 71),    // grass
        b'z' => (130, 160, 210, 110),
        _ => (120, 120, 120, 243), // fence
    };
    if truecolor { Color::Rgb(r, g, b) } else { Color::Indexed(indexed) }
}

fn pixels(pose: Pose) -> [[u8; W]; H] {
    let mut p = [[b'.'; W]; H];
    // The fence passes by in a gallop.
    let offset = if pose.mood == Mood::Gallop { 2 * pose.frame } else { 0 };
    for (y, row) in p.iter_mut().enumerate() {
        for (x, c) in row.iter_mut().enumerate() {
            let post = (x + offset) % 10 < 2 && (3..H - 1).contains(&y);
            if post || y == 5 || y == 9 {
                *c = b'F';
            }
        }
    }
    for &(x0, y0, rows) in pose.mood.frames()[pose.frame].1 {
        for (y, row) in rows.iter().enumerate() {
            for (x, c) in row.bytes().enumerate().filter(|(_, c)| *c != b'.') {
                p[y0 + y][x0 + x] = c;
            }
        }
    }
    p
}

/// Seconds since the epoch of a time like 2026-01-31T10:00:00+0100.
pub fn epoch(time: &str) -> Option<u64> {
    let n = |from: usize, to: usize| time.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    // Days of the years and months before, with years that begin in March.
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day - 1 - 719_468;
    let secs = days * 86400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    let offset = n(20, 22)? * 3600 + n(22, 24)? * 60;
    let secs = if time.as_bytes()[19] == b'-' { secs + offset } else { secs - offset };
    secs.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epochs() {
        assert_eq!(epoch("1970-01-01T00:00:00+0000"), Some(0));
        assert_eq!(epoch("2000-02-28T23:59:59+0000"), Some(951_782_399));
        assert_eq!(epoch("2000-02-29T01:00:00+0100"), Some(951_782_400));
        assert_eq!(epoch("2026-12-30T18:29:59-0530"), Some(1_798_675_199));
        for bad in ["", "-", "2026-12-30", "2026-12-30T18:29:59", "ü026-12-30T18:29:59+0000"] {
            assert_eq!(epoch(bad), None, "{bad}");
        }
    }

    #[test]
    fn moods() {
        let request = |m: &mut Mascot, code: &str| {
            let l =
                format!("paddock-access 2000-02-29T00:00:00+0000 1.2.3.4 GET a.org 80 {code} 1");
            m.request(&Access::parse(l.as_bytes()).unwrap());
        };
        let mut m = Mascot::new(true);
        let mood =
            |m: &Mascot, after: u64| m.pose(false, Duration::from_secs(951_782_400 + after)).mood;
        assert_eq!(mood(&m, 0), Mood::Idle);
        request(&mut m, "TCP_TUNNEL");
        assert_eq!((mood(&m, 1), mood(&m, 5)), (Mood::Gallop, Mood::Idle));
        request(&mut m, "TCP_DENIED");
        assert_eq!(
            (mood(&m, 1), mood(&m, 5), mood(&m, 60)),
            (Mood::Alert, Mood::Alert, Mood::Idle)
        );
        assert_eq!(m.pose(true, Duration::from_secs(951_782_400)).mood, Mood::Sleep);
        m.reset();
        assert_eq!(mood(&m, 1), Mood::Idle);
    }

    #[test]
    fn every_frame_is_shown_and_fits() {
        let m = Mascot::new(false);
        for mood in [Mood::Idle, Mood::Gallop, Mood::Alert, Mood::Sleep] {
            for frame in 0..mood.frames().len() {
                let lines = m.lines(Pose { mood, frame });
                assert_eq!(lines.len(), usize::from(HEIGHT));
                assert!(lines.iter().all(|l| l.width() == W));
            }
        }
        let mut seen: Vec<usize> =
            (0..100).map(|i| m.pose(true, Duration::from_millis(i * 100)).frame).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen, [0, 1, 2]);
    }
}
