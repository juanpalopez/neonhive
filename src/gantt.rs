//! Model of the Gantt view: which rows it has, in what order, when each
//! agent ran, and how time maps to chart columns. Pure functions of `World`
//! and the events applied so far, on the world clock (`World::now_ts`), so a
//! replay or a `--demo --snapshot` gives the same chart every run. Drawing is
//! in `ui::gantt`; `App` keeps the view state ([`GanttView`]) and uses
//! [`step`] to move the selection by row.
//!
//! Long quiet stretches are cut out of the axis, the way a replay skips dead
//! time between events: see [`Axis`].

use crate::event::{Event, ROOT};
use crate::state::{Agent, World, IDLE_MS};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

/// A stretch with no events is cut only when it is at least this long: the
/// time after which a silent agent counts as idle. An agent waiting two
/// minutes for a test run is work, not dead time, and stays on the axis at
/// full width.
pub const GAP_MIN_MS: i64 = IDLE_MS;
/// ... and at least one part in this many of the time left on the axis.
/// A shorter one is easy to read at full width, and cutting it would hide
/// more than it saves.
const GAP_SHARE: i64 = 4;
/// At most one cut per this many chart columns; the longest are kept.
const GAP_PER_COLS: usize = 6;

/// View state of the Gantt view.
#[derive(Default)]
pub struct GanttView {
    /// The graph panel shows the Gantt view instead of the graph.
    pub on: bool,
    /// First row shown; the renderer moves it to keep the selection in view.
    pub scroll: usize,
}

/// One row of the chart.
pub struct Row<'a> {
    pub agent: &'a Agent,
    /// 0 for the main agent, 1 for its subagents, and so on.
    pub depth: usize,
}

/// Agents in row order: every agent directly followed by its subagents, in
/// spawn order. An agent whose parent is unknown sits under the main agent.
pub fn rows(world: &World) -> Vec<Row<'_>> {
    let mut kids: HashMap<&str, Vec<&Agent>> = HashMap::new();
    for id in &world.order {
        let Some(a) = world.agents.get(id) else {
            continue;
        };
        if a.id == ROOT {
            continue;
        }
        let parent = a
            .parent
            .as_deref()
            .filter(|p| *p != a.id && world.agents.contains_key(*p))
            .unwrap_or(ROOT);
        kids.entry(parent).or_default().push(a);
    }
    let mut out = Vec::with_capacity(world.order.len());
    let mut seen: HashSet<&str> = HashSet::new();
    // The main agent first; then anything it does not lead to (agents whose
    // parents form a cycle), so no agent is ever missing from the chart.
    let starts = std::iter::once(ROOT).chain(world.order.iter().map(String::as_str));
    for id in starts {
        let Some(a) = world.agents.get(id) else {
            continue;
        };
        let mut stack = vec![(a, usize::from(id != ROOT))];
        while let Some((a, depth)) = stack.pop() {
            if !seen.insert(a.id.as_str()) {
                continue;
            }
            out.push(Row { agent: a, depth });
            for kid in kids.get(a.id.as_str()).into_iter().flatten().rev() {
                stack.push((kid, depth + 1));
            }
        }
    }
    out
}

/// The selection (an index into `World::order`) `delta` rows away in row
/// order, which differs from spawn order when subagents are nested.
pub fn step(world: &World, selected: usize, delta: i32) -> usize {
    let rows = rows(world);
    let Some(last) = rows.len().checked_sub(1) else {
        return selected;
    };
    let at = rows
        .iter()
        .position(|r| r.agent.order == selected)
        .unwrap_or(0);
    let to = (at as i64 + i64::from(delta)).clamp(0, last as i64) as usize;
    rows[to].agent.order
}

/// First row to show so that row `sel` is among the `shown` rows on screen,
/// moving as little as possible from `scroll`.
pub fn scroll_for(scroll: usize, sel: usize, total: usize, shown: usize) -> usize {
    let shown = shown.max(1);
    let scroll = scroll.min(total.saturating_sub(shown));
    if sel < scroll {
        sel
    } else if sel >= scroll + shown {
        (sel + 1).saturating_sub(shown)
    } else {
        scroll
    }
}

/// When an agent ran, as `(from, to)` in time order, clamped to `start` and
/// `now`: from its spawn (the axis start for an agent with no start of its
/// own) to its finish, or to `now` while it runs, less the stretches in
/// which it had finished and was later resumed (`Agent::pauses`). Never
/// empty.
pub fn runs(a: &Agent, start: i64, now: i64) -> Vec<(i64, i64)> {
    let now = now.max(start);
    let at = |t: i64| t.clamp(start, now);
    let mut from = at(if a.spawned_ts > 0 {
        a.spawned_ts
    } else {
        start
    });
    let mut out = Vec::with_capacity(a.pauses.len() + 1);
    for &(stop, resume) in &a.pauses {
        let (stop, resume) = (at(stop), at(resume));
        // A pause that ends before a later spawn of the same id is not
        // part of it; one the spawn falls inside delays the start to the
        // resume.
        if stop < from {
            from = from.max(resume);
            continue;
        }
        out.push((from, stop));
        from = resume.max(stop);
    }
    out.push((from, at(a.finished_ts.unwrap_or(now)).max(from)));
    out
}

/// [`runs`], but an idle agent counts only up to its last activity: what
/// the peak and the time an agent ran are made of. The bar itself still
/// runs to `now`, so the idle stretch stays visible.
pub fn active_runs(world: &World, a: &Agent, start: i64, now: i64) -> Vec<(i64, i64)> {
    let mut out = runs(a, start, now);
    if world.is_idle(a) {
        if let Some(last) = out.last_mut() {
            last.1 = a.last_ts.clamp(last.0, last.1);
        }
    }
    out
}

/// How long an agent ran, in milliseconds: the sum of its [`active_runs`].
pub fn ran(world: &World, a: &Agent, start: i64, now: i64) -> i64 {
    active_runs(world, a, start, now)
        .iter()
        .fold(0i64, |n, r| n.saturating_add(r.1 - r.0))
}

/// The time the chart covers: from the first event or spawn to the world
/// clock. Both are 0 for a session with nothing in it.
pub fn span(events: &[Event], world: &World) -> (i64, i64) {
    let starts = world.agents.values().map(|a| a.spawned_ts);
    let first = events
        .iter()
        .map(|e| e.ts)
        .chain(starts)
        .filter(|t| *t > 0)
        .min();
    let start = first.unwrap_or(world.now_ts).max(0);
    (start, world.now_ts.max(start))
}

/// Stretches of at least [`GAP_MIN_MS`] between `start` and `end` in which
/// nothing happened: no event, or (for a world built without events) no
/// agent started, acted, stopped or finished. Events need not be in time
/// order: adapters sort only within one poll.
pub fn quiet(events: &[Event], world: &World, start: i64, end: i64) -> Vec<(i64, i64)> {
    let mut points: Vec<i64> = if events.is_empty() {
        world
            .agents
            .values()
            .flat_map(|a| {
                let pauses = a.pauses.iter().flat_map(|p| [p.0, p.1]);
                [a.spawned_ts, a.last_ts]
                    .into_iter()
                    .chain(a.finished_ts)
                    .chain(pauses)
            })
            .collect()
    } else {
        events.iter().map(|e| e.ts).collect()
    };
    let end = end.max(start);
    points.push(end);
    points.sort_unstable();
    let mut out = Vec::new();
    let mut prev = start;
    for ts in points {
        let ts = ts.clamp(start, end);
        if ts.saturating_sub(prev) >= GAP_MIN_MS {
            out.push((prev, ts));
        }
        prev = prev.max(ts);
    }
    out
}

/// Most subagents active at the same moment, up to `now`: running, with an
/// idle one counted only up to its last activity and a resumed one not
/// counted while it was stopped ([`active_runs`]).
pub fn peak_parallel(world: &World, start: i64, now: i64) -> usize {
    let mut edges: Vec<(i64, i32)> = Vec::new();
    for a in world.agents.values().filter(|a| a.id != ROOT) {
        for (from, to) in active_runs(world, a, start, now) {
            edges.push((from, 1));
            edges.push((to, -1));
        }
    }
    // An end sorts before a start at the same instant: two agents that only
    // touch did not overlap.
    edges.sort_unstable();
    let (mut live, mut peak) = (0i32, 0i32);
    for (_, d) in edges {
        live += d;
        peak = peak.max(live);
    }
    peak.max(0) as usize
}

/// A piece of the axis: `cols` columns starting at column `c0`, covering
/// the time from `t0` to `t1`. A `gap` is quiet time cut down to one column.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seg {
    pub c0: usize,
    pub cols: usize,
    pub t0: i64,
    pub t1: i64,
    pub gap: bool,
}

/// Cells `c0..c1` of a row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub c0: usize,
    pub c1: usize,
    /// The agent ran for less than one column of time; the bar is still one
    /// cell, drawn with a thin glyph.
    pub brief: bool,
}

/// Maps time to chart columns, with long quiet stretches cut to one column.
///
/// A replay never waits longer than a fixed time for the next event. The
/// axis does the same in space: a stretch with no events is cut when it is
/// at least [`GAP_MIN_MS`] long and at least 1/[`GAP_SHARE`] of the time
/// that stays on the axis, and never when nothing else would stay. The
/// pieces between cuts share the columns left in proportion to their
/// lengths, but each is at least one column wide, so each piece has its
/// own scale: within a piece equal widths are equal times, across a cut
/// they need not be (a five-second piece that gets one column shows five
/// seconds per column, beside a piece at a minute per column). The ticks
/// on the axis give elapsed time in every piece where they fit.
pub struct Axis {
    pub start: i64,
    pub end: i64,
    pub segs: Vec<Seg>,
    pub cols: usize,
}

impl Axis {
    /// An axis from `start` to `end`, `cols` columns wide. `quiet` lists the
    /// stretches that may be cut, in time order and not overlapping.
    pub fn new(start: i64, end: i64, quiet: &[(i64, i64)], cols: usize) -> Self {
        let end = end.max(start);
        let len = |g: &(i64, i64)| g.1.saturating_sub(g.0);
        let mut gaps: Vec<(i64, i64)> = quiet
            .iter()
            .map(|&(a, b)| (a.clamp(start, end), b.clamp(start, end)))
            .filter(|g| len(g) >= GAP_MIN_MS)
            .collect();
        gaps.sort_by_key(|g| Reverse(len(g)));
        gaps.truncate(cols / GAP_PER_COLS);
        // Keeping a gap on the axis adds to the time left, which can make
        // another gap too short to cut: repeat until nothing changes.
        loop {
            let cut = gaps.iter().fold(0i64, |n, g| n.saturating_add(len(g)));
            let left = end.saturating_sub(start).saturating_sub(cut);
            if left <= 0 {
                // Nothing would stay on the axis: all of it is one instant
                // and a quiet stretch. Show it at full width instead.
                gaps.clear();
                break;
            }
            let before = gaps.len();
            gaps.retain(|g| len(g) >= left / GAP_SHARE);
            if gaps.len() == before {
                break;
            }
        }
        gaps.sort_unstable();

        let mut spans: Vec<(i64, i64, bool)> = Vec::new();
        let mut prev = start;
        for &(a, b) in &gaps {
            spans.push((prev.min(a), a, false));
            spans.push((a, b, true));
            prev = b;
        }
        spans.push((prev.min(end), end, false));
        // One column per gap and at least one per piece between gaps; the
        // rest is shared out by duration.
        let extra = cols.saturating_sub(2 * gaps.len() + 1);
        let total: f64 = spans
            .iter()
            .filter(|s| !s.2)
            .map(|s| (s.1 - s.0) as f64)
            .sum();
        let last = spans.len() - 1;
        let (mut segs, mut c, mut cum, mut given) = (Vec::new(), 0, 0.0, 0usize);
        for (i, &(t0, t1, gap)) in spans.iter().enumerate() {
            let width = if gap {
                1
            } else {
                cum += (t1 - t0) as f64;
                let upto = if i == last {
                    extra
                } else if total > 0.0 {
                    ((cum / total * extra as f64).round() as usize).clamp(given, extra)
                } else {
                    given
                };
                let w = 1 + upto - given;
                given = upto;
                w
            };
            segs.push(Seg {
                c0: c,
                cols: width,
                t0,
                t1,
                gap,
            });
            c += width;
        }
        Self {
            start,
            end,
            segs,
            cols: c,
        }
    }

    /// Column position of time `t`, from 0 to `cols`. A piece of no
    /// duration has two answers: `end` gives its right edge, else its left.
    pub fn col(&self, t: i64, end: bool) -> f64 {
        let t = t.clamp(self.start, self.end);
        let seg = if end {
            self.segs.iter().rev().find(|s| t >= s.t0)
        } else {
            self.segs.iter().find(|s| t <= s.t1)
        };
        let Some(s) = seg else {
            return if end { self.cols as f64 } else { 0.0 };
        };
        let d = (s.t1 - s.t0) as f64;
        let f = if d > 0.0 {
            (t - s.t0) as f64 / d
        } else {
            f64::from(u8::from(end))
        };
        s.c0 as f64 + f.clamp(0.0, 1.0) * s.cols as f64
    }

    /// The time at the left edge of column `col`.
    pub fn time_at(&self, col: usize) -> i64 {
        for s in &self.segs {
            if col < s.c0 + s.cols {
                let f = col.saturating_sub(s.c0) as f64 / s.cols.max(1) as f64;
                return s.t0 + ((s.t1 - s.t0) as f64 * f) as i64;
            }
        }
        self.end
    }

    /// Whether column `col` stands for cut time.
    pub fn is_gap(&self, col: usize) -> bool {
        self.segs.iter().any(|s| s.gap && s.c0 == col)
    }

    /// The cuts: column and length in milliseconds.
    pub fn gaps(&self) -> impl Iterator<Item = (usize, i64)> + '_ {
        self.segs
            .iter()
            .filter(|s| s.gap)
            .map(|s| (s.c0, s.t1 - s.t0))
    }

    /// The cells of a bar from `from` to `to`: every column whose middle
    /// the time covers, so of two bars that do not overlap in time no
    /// column belongs to both. A bar that covers no column's middle ran
    /// for under one column of time; it gets the one cell it falls in, and
    /// never the gap column when it sits at the edge of a cut.
    pub fn bar(&self, from: i64, to: i64) -> Bar {
        let (x0, x1) = (self.col(from, false), self.col(to.max(from), true));
        let c0 = (x0.round() as usize).min(self.cols);
        let c1 = (x1.round() as usize).min(self.cols);
        // A run of no duration is always thin, even where it fills a piece
        // of the axis that is itself one instant.
        if c1 > c0 && to > from {
            return Bar {
                c0,
                c1,
                brief: x1 - x0 < 1.0 && c1 - c0 == 1,
            };
        }
        let last = self.cols.saturating_sub(1);
        let mut c = (((x0 + x1) / 2.0).floor() as usize).min(last);
        if self.is_gap(c) {
            if c > 0 && !self.is_gap(c - 1) {
                c -= 1;
            } else if c < last {
                c += 1;
            }
        }
        Bar {
            c0: c,
            c1: c + 1,
            brief: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Audit, Kind};

    #[test]
    fn the_model_and_the_app_depend_on_no_drawing_code() {
        // Pipeline: World -> App -> ui. The model reads World only, and
        // App reads the model, never the view.
        for (name, src) in [
            ("gantt.rs", include_str!("gantt.rs")),
            ("app.rs", include_str!("app.rs")),
        ] {
            for line in src.lines().filter(|l| l.starts_with("use ")) {
                let bad = ["crate::ui", "crate::app", "ratatui"]
                    .iter()
                    .any(|m| line.contains(m));
                assert!(!bad, "{name}: {line}");
            }
        }
    }

    #[test]
    fn runs_skip_the_stopped_stretches_and_stay_within_the_span() {
        let finish = || Kind::Finish {
            id: "a".into(),
            ok: true,
            tokens: None,
        };
        let tool = || Kind::Tool {
            agent: "a".into(),
            tool: "Read".into(),
            detail: String::new(),
            key: 1,
            audit: Audit::default(),
        };
        let spawn = Kind::Spawn {
            id: "a".into(),
            parent: ROOT.into(),
            agent_type: "x".into(),
            label: String::new(),
        };
        let mut w = World::new("t");
        for (ts, kind) in [
            (10, spawn),
            (20, finish()),
            (40, tool()),
            (50, finish()),
            (70, tool()),
        ] {
            w.apply(&Event { ts, kind }, false);
        }
        let a = &w.agents["a"];
        assert_eq!(runs(a, 0, 80), [(10, 20), (40, 50), (70, 80)]);
        // Before the replay reaches the end: nothing past `now`.
        assert_eq!(runs(a, 0, 45), [(10, 20), (40, 45), (45, 45)]);
        assert_eq!(ran(&w, a, 0, 80), 30);
    }

    #[test]
    fn a_spawn_dated_inside_an_earlier_pause_starts_at_the_resume() {
        let mut w = World::new("t");
        let tool = || Kind::Tool {
            agent: "a".into(),
            tool: "Read".into(),
            detail: String::new(),
            key: 1,
            audit: Audit::default(),
        };
        let finish = Kind::Finish {
            id: "a".into(),
            ok: true,
            tokens: None,
        };
        let spawn = Kind::Spawn {
            id: "a".into(),
            parent: ROOT.into(),
            agent_type: "x".into(),
            label: String::new(),
        };
        for (ts, kind) in [(5, tool()), (100, finish), (200, tool()), (150, spawn)] {
            w.apply(&Event { ts, kind }, false);
        }
        let a = &w.agents["a"];
        assert_eq!((a.spawned_ts, a.pauses.clone()), (150, vec![(100, 200)]));
        assert_eq!(runs(a, 0, 300), [(200, 300)]);
        // A pause wholly before the spawn is still skipped.
        assert_eq!(runs(a, 0, 300).len(), 1);
    }
}
