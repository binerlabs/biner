use super::*;
use std::ops::Range;

const BITS: &[u8] = b"010011010110001";

struct Trail {
    head: usize,
    rows: Range<usize>,
    seed: usize,
}

impl Trail {
    fn at(lane: usize, tick: u64, height: usize) -> Self {
        let length = 4 + lane % 3;
        let period = (height - 2 + length) as u64;
        let step = (tick >> (lane % 2)).wrapping_add((lane * 7) as u64);
        let head = 1 + (step % period) as usize;
        let end = (head + 1).min(height - 1);
        let start = (head + 1).saturating_sub(length).clamp(1, end);
        Self {
            head,
            rows: start..end,
            seed: lane + ((step / period) % BITS.len() as u64) as usize,
        }
    }

    fn cell(&self, y: usize) -> Option<(char, usize)> {
        self.rows.contains(&y).then(|| {
            let digit = BITS[(self.seed + y) % BITS.len()] as char;
            let shade = (self.head - y).min(2);
            (digit, shade)
        })
    }
}

struct Lane {
    x: usize,
    trail: Trail,
    previous: Option<Trail>,
}

pub(super) struct Rain {
    lanes: [Lane; 6],
    shades: [Color; 3],
}

impl Rain {
    pub(super) fn new(
        theme: Theme,
        size: (u16, u16),
        height: usize,
        previous: Option<u64>,
        tick: u64,
    ) -> Self {
        let (rail, left, cells) = layout::home_geometry(size).unwrap();
        let w = usize::from(size.0);
        let gutter = left - rail - 1;
        let columns = [1, w - 2, rail + 3, w - 7, left - 4, left + cells + 3];
        let count = match gutter {
            15.. => 6,
            9.. => 4,
            _ => 2,
        };
        let lanes = [0, 2, 4, 5, 3, 1].map(|i| Lane {
            x: if i < count { columns[i] } else { usize::MAX },
            trail: Trail::at(i, tick, height),
            previous: previous.map(|t| Trail::at(i, t, height)),
        });
        Self {
            lanes,
            shades: [
                theme.color(0x477d73, 66, Color::DarkGreen),
                theme.color(0x34554f, 240, Color::DarkGreen),
                theme.color(0x263d3c, 237, Color::DarkGreen),
            ],
        }
    }

    pub(super) fn changed(&self, y: usize) -> bool {
        self.lanes.iter().any(|lane| {
            lane.x != usize::MAX
                && lane
                    .previous
                    .as_ref()
                    .is_none_or(|old| old.cell(y) != lane.trail.cell(y))
        })
    }

    pub(super) fn digits(&self, y: usize) -> impl Iterator<Item = (usize, char, Color)> + '_ {
        self.lanes.iter().filter_map(move |lane| {
            let (digit, shade) = lane.trail.cell(y)?;
            (lane.x != usize::MAX).then_some((lane.x, digit, self.shades[shade]))
        })
    }
}
