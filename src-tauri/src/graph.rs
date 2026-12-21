//! Lane layout for a sequence of commits (children before parents).
//!
//! Independent of git: an ID can be anything `Copy + Eq` (the tests use integers).
//! One row = one commit. Each row holds the segments between itself and the next row, so the
//! view only needs one extra row before and after the visible range to draw unbroken lines.

use serde::Serialize;

/// A segment between row r and row r+1. `from` is the lane in row r, `to` the lane in row r+1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Segment {
    pub from: u16,
    pub to: u16,
    pub color: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Layout {
    pub lane: u16,
    pub color: u16,
    pub segments: Vec<Segment>,
}

pub struct LayoutBuilder<T> {
    /// The commit each lane will receive next, and its color. None is a free lane.
    active: Vec<Option<(T, u16)>>,
    rows: Vec<Layout>,
    next_color: u16,
    max_lanes: usize,
}

impl<T: Copy + Eq> Default for LayoutBuilder<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Eq> LayoutBuilder<T> {
    pub fn new() -> Self {
        Self {
            active: Vec::new(),
            rows: Vec::new(),
            next_color: 0,
            max_lanes: 0,
        }
    }

    /// Adds one commit. Pass children before their parents (topological order).
    pub fn push(&mut self, id: T, parents: &[T]) {
        let matches: Vec<usize> = self
            .active
            .iter()
            .enumerate()
            .filter(|(_, slot)| matches!(slot, Some((expected, _)) if *expected == id))
            .map(|(i, _)| i)
            .collect();

        let (lane, color) = match matches.first() {
            Some(&first) => (first, self.active[first].unwrap().1),
            None => {
                let lane = self.alloc_lane();
                let color = self.take_color();
                self.active[lane] = Some((id, color));
                (lane, color)
            }
        };

        // Other lanes that wait for this commit merge into it: bend the ends of their segments in
        // the previous row to this commit's lane
        if let Some(prev) = self.rows.last_mut() {
            for seg in prev.segments.iter_mut() {
                let to = seg.to as usize;
                if to != lane && matches.contains(&to) {
                    seg.to = lane as u16;
                }
            }
        }
        for &m in &matches {
            if m != lane {
                self.active[m] = None;
            }
        }

        let mut segments = Vec::new();
        // Lanes created in this row start with a fork line, so they get no vertical (pass-through)
        // line
        let mut created = Vec::new();
        match parents.first() {
            // The first parent keeps this lane (the line continues straight)
            Some(&first_parent) => self.active[lane] = Some((first_parent, color)),
            None => self.active[lane] = None,
        }
        for &parent in parents.iter().skip(1) {
            let existing = self
                .active
                .iter()
                .position(|slot| matches!(slot, Some((expected, _)) if *expected == parent));
            match existing {
                Some(target) if target == lane => {}
                Some(target) => segments.push(Segment {
                    from: lane as u16,
                    to: target as u16,
                    color: self.active[target].unwrap().1,
                }),
                None => {
                    let target = self.alloc_lane();
                    let color = self.take_color();
                    self.active[target] = Some((parent, color));
                    created.push(target);
                    segments.push(Segment {
                        from: lane as u16,
                        to: target as u16,
                        color,
                    });
                }
            }
        }
        for (i, slot) in self.active.iter().enumerate() {
            if created.contains(&i) {
                continue;
            }
            if let Some((_, color)) = slot {
                segments.push(Segment {
                    from: i as u16,
                    to: i as u16,
                    color: *color,
                });
            }
        }
        while matches!(self.active.last(), Some(None)) {
            self.active.pop();
        }
        self.max_lanes = self.max_lanes.max(lane + 1).max(self.active.len());
        self.rows.push(Layout {
            lane: lane as u16,
            color,
            segments,
        });
    }

    /// (layout of each row, largest number of lanes used)
    pub fn finish(self) -> (Vec<Layout>, usize) {
        (self.rows, self.max_lanes)
    }

    /// Returns the leftmost free lane, or adds one on the right (to keep the graph narrow).
    fn alloc_lane(&mut self) -> usize {
        if let Some(i) = self.active.iter().position(|slot| slot.is_none()) {
            return i;
        }
        self.active.push(None);
        self.active.len() - 1
    }

    fn take_color(&mut self) -> u16 {
        let c = self.next_color;
        self.next_color = self.next_color.wrapping_add(1);
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(from: u16, to: u16, color: u16) -> Segment {
        Segment { from, to, color }
    }

    fn sorted(mut segments: Vec<Segment>) -> Vec<Segment> {
        segments.sort_by_key(|s| (s.from, s.to, s.color));
        segments
    }

    #[test]
    fn linear_history_stays_in_lane_zero() {
        let mut b = LayoutBuilder::new();
        b.push(3, &[2]);
        b.push(2, &[1]);
        b.push(1, &[]);
        let (rows, max_lanes) = b.finish();
        assert_eq!(max_lanes, 1);
        assert_eq!(rows[0], Layout { lane: 0, color: 0, segments: vec![seg(0, 0, 0)] });
        assert_eq!(rows[1], Layout { lane: 0, color: 0, segments: vec![seg(0, 0, 0)] });
        assert_eq!(rows[2], Layout { lane: 0, color: 0, segments: vec![] });
    }

    #[test]
    fn merge_forks_into_second_lane_and_joins_back_at_common_parent() {
        // M -> (B, C), B -> A, C -> A
        let mut b = LayoutBuilder::new();
        b.push(10, &[2, 3]);
        b.push(2, &[1]);
        b.push(3, &[1]);
        b.push(1, &[]);
        let (rows, max_lanes) = b.finish();
        assert_eq!(max_lanes, 2);
        assert_eq!((rows[0].lane, rows[0].color), (0, 0));
        // The new lane 1 starts with the fork line (0→1); there is no vertical 1→1
        assert_eq!(sorted(rows[0].segments.clone()), vec![seg(0, 0, 0), seg(0, 1, 1)]);
        assert_eq!((rows[1].lane, rows[1].color), (0, 0));
        assert_eq!(sorted(rows[1].segments.clone()), vec![seg(0, 0, 0), seg(1, 1, 1)]);
        // C is in lane 1, and its parent A is also awaited by lane 0, so lane 1 merges into lane 0
        // at A's row
        assert_eq!((rows[2].lane, rows[2].color), (1, 1));
        assert_eq!(sorted(rows[2].segments.clone()), vec![seg(0, 0, 0), seg(1, 0, 1)]);
        assert_eq!((rows[3].lane, rows[3].color), (0, 0));
        assert!(rows[3].segments.is_empty());
    }

    #[test]
    fn second_parent_already_waited_by_another_lane_gets_a_direct_edge() {
        // Two heads: X -> A, M -> (B, A), B -> A
        let mut b = LayoutBuilder::new();
        b.push(20, &[1]);
        b.push(10, &[2, 1]);
        b.push(2, &[1]);
        b.push(1, &[]);
        let (rows, max_lanes) = b.finish();
        assert_eq!(max_lanes, 2);
        // M is in lane 1. Its second parent A is awaited by lane 0, so a line from lane 1 to lane 0
        // starts right away
        assert_eq!(rows[1].lane, 1);
        assert_eq!(sorted(rows[1].segments.clone()), vec![seg(0, 0, 0), seg(1, 0, 0), seg(1, 1, 1)]);
        // Lane 1 merges into lane 0 at A's row
        assert_eq!(sorted(rows[2].segments.clone()), vec![seg(0, 0, 0), seg(1, 0, 1)]);
        assert_eq!(rows[3].lane, 0);
    }

    #[test]
    fn freed_lane_is_reused_from_the_left() {
        // It spreads to 3 lanes; after the first and second close, a new head reuses lane 0
        let mut b = LayoutBuilder::new();
        b.push(30, &[1, 2, 3]);
        b.push(1, &[]);
        b.push(2, &[]);
        b.push(40, &[4]);
        b.push(3, &[]);
        b.push(4, &[]);
        let (rows, max_lanes) = b.finish();
        assert_eq!(max_lanes, 3);
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[1].lane, 0);
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[3].lane, 0);
        assert_eq!(rows[4].lane, 2);
        assert_eq!(rows[5].lane, 0);
    }

    #[test]
    fn new_lanes_for_an_octopus_merge_start_with_fork_edges_only() {
        let mut b = LayoutBuilder::new();
        b.push(30, &[1, 2, 3]);
        b.push(1, &[]);
        let (rows, _) = b.finish();
        assert_eq!(sorted(rows[0].segments.clone()), vec![seg(0, 0, 0), seg(0, 1, 1), seg(0, 2, 2)]);
        // In the next row, lanes 1 / 2 become ordinary pass-through lines
        assert_eq!(sorted(rows[1].segments.clone()), vec![seg(1, 1, 1), seg(2, 2, 2)]);
    }

    #[test]
    fn duplicate_parent_does_not_draw_an_extra_edge() {
        let mut b = LayoutBuilder::new();
        b.push(2, &[1, 1]);
        b.push(1, &[]);
        let (rows, _) = b.finish();
        assert_eq!(rows[0].segments, vec![seg(0, 0, 0)]);
    }
}
