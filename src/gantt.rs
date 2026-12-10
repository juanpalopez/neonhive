//! Gantt view: one row per agent and a bar from its start to its end on a
//! shared time axis. It shows which agents overlapped, which subagent a
//! parent waited for, and where the wall time went.
//!
//! Everything here is derived each frame from `World` and the events applied
//! so far, and uses the world clock (`World::now_ts`), so a replay or a
//! `--demo --snapshot` gives the same chart every run. The only state kept is
//! whether the view is on and how far the rows are scrolled ([`State`]).
//!
//! Long quiet stretches are cut out of the axis, the way a replay skips dead
//! time between events (`app::MAX_GAP_SECS`): see [`Axis`]. Every cut is
//! drawn as one `≈` column with the length cut beside it, so the axis never
//! passes compressed time off as real time.

use crate::app::{App, Panel};
use crate::event::{Event, ROOT};
use crate::fx;
use crate::state::{Agent, Status, World};
use crate::ui::{agent_color, bold, fg, pane_for, status_style, HEALTH_GLYPH};
use crate::util::{clean, fmt_dur};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::widgets::{Block, Widget};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

/// A stretch with no events is cut only when it is at least this long: the
/// time after which a silent agent counts as idle (`state::IDLE_MS`). An
/// agent waiting two minutes for a test run is work, not dead time, and
/// stays on the axis at full width.
const GAP_MIN_MS: i64 = 300_000;
/// ... and at least one part in this many of the time left on the axis.
/// A shorter one is easy to read at full width, and cutting it would hide
/// more than it saves.
const GAP_SHARE: i64 = 4;
/// At most one cut per this many chart columns; the longest are kept.
const GAP_PER_COLS: usize = 6;
/// Columns between elapsed-time ticks on the axis.
const TICK_COLS: usize = 12;
/// Marks a cut in the axis, and a bar that runs through one.
const GAP_GLYPH: char = '≈';

/// View state of the Gantt view.
#[derive(Default)]
pub struct State {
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

/// When an agent's bar starts and ends: from its spawn (the axis start for
/// an agent with no start of its own) to its finish, or to `now` while it
/// is still running.
fn bar_times(a: &Agent, start: i64, now: i64) -> (i64, i64) {
    let from = if a.spawned_ts > 0 {
        a.spawned_ts
    } else {
        start
    };
    let from = from.clamp(start, now.max(start));
    (from, a.finished_ts.unwrap_or(now).max(from))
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
/// agent started, acted or finished.
pub fn quiet(events: &[Event], world: &World, start: i64, end: i64) -> Vec<(i64, i64)> {
    let mut points: Vec<i64> = if events.is_empty() {
        let mut ts: Vec<i64> = world
            .agents
            .values()
            .flat_map(|a| [Some(a.spawned_ts), Some(a.last_ts), a.finished_ts])
            .flatten()
            .collect();
        ts.sort_unstable();
        ts
    } else {
        Vec::new()
    };
    points.push(end);
    let mut out = Vec::new();
    let mut prev = start;
    for ts in events.iter().map(|e| e.ts).chain(points) {
        let ts = ts.clamp(start, end.max(start));
        if ts.saturating_sub(prev) >= GAP_MIN_MS {
            out.push((prev, ts));
        }
        prev = prev.max(ts);
    }
    out
}

/// Most subagents running at the same moment, up to `now`.
pub fn peak_parallel(world: &World, start: i64, now: i64) -> usize {
    let mut edges: Vec<(i64, i32)> = Vec::new();
    for a in world.agents.values().filter(|a| a.id != ROOT) {
        let (from, to) = bar_times(a, start, now);
        edges.push((from, 1));
        edges.push((to, -1));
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
/// that stays on the axis. What is left is laid out in whole columns, in
/// proportion to its length, so within one piece equal widths are equal
/// times; pieces on either side of a cut can differ by a rounded column.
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
            let floor = end.saturating_sub(start).saturating_sub(cut) / GAP_SHARE;
            let before = gaps.len();
            gaps.retain(|g| len(g) >= floor);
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
    fn col(&self, t: i64, end: bool) -> f64 {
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

    /// The cells of a bar from `from` to `to`: every column the time
    /// touches, and at least one, so an agent that started and ended in the
    /// same instant still shows.
    pub fn bar(&self, from: i64, to: i64) -> Bar {
        let last = self.cols.saturating_sub(1);
        let (x0, x1) = (self.col(from, false), self.col(to.max(from), true));
        let mut c0 = (x0.floor() as usize).min(last);
        let mut c1 = (x1.ceil() as usize).min(self.cols);
        if c1 <= c0 {
            // No width: take the cell it falls in, and never the gap column
            // when it sits at the start of a cut.
            if c0 > 0 && self.is_gap(c0) {
                c0 -= 1;
            }
            c1 = c0 + 1;
        }
        Bar {
            c0,
            c1,
            brief: x1 - x0 < 1.0 && c1 - c0 == 1,
        }
    }
}

fn put(buf: &mut Buffer, x: usize, y: u16, ch: char, style: Style) {
    if let Some(cell) = u16::try_from(x).ok().and_then(|x| buf.cell_mut((x, y))) {
        cell.set_char(ch).set_style(style);
    }
}

/// The axis row: a rule with a `≈` at every cut and the length cut beside
/// it, and elapsed-time ticks wherever they fit between those.
fn axis_row(axis: &Axis) -> Vec<(char, Style)> {
    let cols = axis.cols;
    let mut row = vec![('─', fg(fx::DIM)); cols];
    let mut free = vec![true; cols];
    // Write `text` at `at` if it fits on free cells with one more free cell
    // after it, so two labels never run together.
    let write = |row: &mut Vec<(char, Style)>, free: &mut Vec<bool>, at: usize, text: &str| {
        let n = text.chars().count();
        let fits = at + n <= cols && (at..(at + n + 1).min(cols)).all(|c| free[c]);
        if fits {
            for (i, ch) in text.chars().enumerate() {
                row[at + i] = (ch, fg(fx::TEXT));
                free[at + i] = false;
            }
        }
        fits
    };
    for (c, _) in axis.gaps() {
        row[c] = (GAP_GLYPH, bold(fx::YELLOW));
        free[c] = false;
    }
    for (c, ms) in axis.gaps() {
        let text = format!("{} cut", fmt_dur(ms));
        let n = text.chars().count();
        // Right of the marker, else left of it, else only the marker (the
        // panel title still gives the total).
        if !write(&mut row, &mut free, c + 1, &text) && c > n {
            write(&mut row, &mut free, c - n - 1, &text);
        }
    }
    for c in (0..cols).step_by(TICK_COLS) {
        let text = format!("┬{}", fmt_dur(axis.time_at(c) - axis.start));
        write(&mut row, &mut free, c, &text);
    }
    row
}

/// The label of a row, exactly `width` cells: selection mark, status glyph,
/// indented name, and how long the agent ran when there is room for it.
fn label(world: &World, row: &Row, selected: bool, ran: i64, width: usize) -> Vec<(char, Style)> {
    let a = row.agent;
    let (glyph, _, status_color) = status_style(world, a);
    let (glyph, status_color) = if world.health(a).is_flagged() {
        (HEALTH_GLYPH.chars().next().unwrap_or('!'), fx::ORANGE)
    } else {
        (glyph, status_color)
    };
    let ran = fmt_dur(ran);
    let ran_w = if width >= 26 {
        ran.chars().count() + 1
    } else {
        0
    };
    let name_w = width.saturating_sub(4 + ran_w);
    let indent = match row.depth {
        0 => String::new(),
        d => format!("{}└ ", "  ".repeat((d - 1).min(3))),
    };
    let name = if a.id == ROOT {
        "MAIN".to_string()
    } else if a.label.is_empty() {
        a.agent_type.clone()
    } else {
        format!("{} · {}", a.agent_type, a.label)
    };
    let name = clean(&name, name_w.saturating_sub(indent.chars().count()));
    let name_style = if selected {
        bold(fx::WHITE)
    } else {
        fg(agent_color(a).scale(0.75))
    };
    let mut out: Vec<(char, Style)> = Vec::with_capacity(width);
    let mark = if selected { '▶' } else { ' ' };
    out.extend([(mark, bold(fx::CYAN)), (' ', fg(fx::DIM))]);
    out.extend([(glyph, fg(status_color)), (' ', fg(fx::DIM))]);
    out.extend(indent.chars().map(|c| (c, fg(fx::DIM))));
    out.extend(name.chars().map(|c| (c, name_style)));
    out.truncate(width.saturating_sub(ran_w));
    out.resize(width.saturating_sub(ran_w), (' ', fg(fx::DIM)));
    if ran_w > 0 {
        out.push((' ', fg(fx::DIM)));
        out.extend(ran.chars().map(|c| (c, fg(fx::TEXT.scale(0.8)))));
    }
    out.truncate(width);
    out
}

const LEGEND: &str =
    " █▶ running  ▓ done  ▒✖ failed  ░ idle  ▲ flagged  ≈ quiet time cut  ▎ under one column";

/// Draw the Gantt view into the graph panel's area.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App) {
    let world = &app.world;
    let rows = rows(world);
    let (start, now) = span(app.applied(), world);
    let inner = Block::bordered().inner(area);
    let width = inner.width as usize;
    let label_w = (width / 3).clamp(16, 36).min(width);
    let cols = width.saturating_sub(label_w + 1);
    let axis = Axis::new(start, now, &quiet(app.applied(), world, start, now), cols);

    let legend = inner.height >= 8;
    let shown = (inner.height as usize).saturating_sub(1 + usize::from(legend));
    let sel = rows
        .iter()
        .position(|r| r.agent.order == app.selected)
        .unwrap_or(0);
    let scroll = scroll_for(app.gantt.scroll, sel, rows.len(), shown.max(1));

    let mut right = vec![(1, Span::styled(" t graph ", fg(fx::DIM)))];
    let peak = peak_parallel(world, start, now);
    if peak > 0 {
        let text = format!(" peak {peak} at once ");
        right.push((3, Span::styled(text, fg(fx::TEXT))));
    }
    let cut: i64 = axis.gaps().map(|(_, ms)| ms).sum();
    if cut > 0 {
        let n = axis.gaps().count();
        let text = format!(" {GAP_GLYPH} {n} cut, {} hidden ", fmt_dur(cut));
        right.push((2, Span::styled(text, fg(fx::YELLOW))));
    }
    if rows.len() > shown {
        let to = (scroll + shown).min(rows.len());
        let text = format!(" rows {}-{to} of {} ", scroll + 1, rows.len());
        right.push((4, Span::styled(text, fg(fx::TEXT))));
    }
    pane_for(" AGENT GANTT ", app, Panel::Graph, area.width, right).render(area, buf);
    app.gantt.scroll = scroll;
    if cols < 6 || shown == 0 {
        return;
    }

    let x0 = inner.x as usize;
    let chart_x = x0 + label_w + 1;
    let head = format!("{:<w$}", "    AGENT", w = label_w.saturating_sub(4));
    let head = format!("{head}{:>4}", if label_w >= 26 { "RAN" } else { "" });
    buf.set_stringn(inner.x, inner.y, head, label_w, fg(fx::DIM));
    for (c, (ch, style)) in axis_row(&axis).into_iter().enumerate() {
        put(buf, chart_x + c, inner.y, ch, style);
    }

    for (i, row) in rows.iter().enumerate().skip(scroll).take(shown) {
        let y = inner.y + 1 + (i - scroll) as u16;
        let a = row.agent;
        let selected = i == sel;
        let (from, to) = bar_times(a, start, now);
        if selected {
            let line = Rect::new(inner.x, y, inner.width, 1);
            buf.set_style(line, Style::default().bg(fx::GRID.c()));
        }
        let cells = label(world, row, selected, to - from, label_w);
        for (c, (ch, style)) in cells.into_iter().enumerate() {
            put(buf, x0 + c, y, ch, style);
        }

        let idle = world.is_idle(a);
        let base = if world.health(a).is_flagged() {
            fx::ORANGE
        } else if a.status == Status::Failed {
            fx::RED
        } else {
            agent_color(a)
        };
        let color = match a.status {
            Status::Running if !idle => base,
            Status::Failed => base,
            _ => base.scale(0.55),
        };
        let color = if selected {
            color.mix(fx::WHITE, 0.35)
        } else {
            color
        };
        let (fill, cap) = match a.status {
            Status::Running if idle => ('█', None),
            Status::Running => ('█', Some('▶')),
            Status::Done => ('▓', None),
            Status::Failed => ('▒', Some('✖')),
        };
        let bar = axis.bar(from, to);
        // An idle agent's bar thins out after its last activity.
        let quiet_from = if idle {
            axis.bar(from, a.last_ts.clamp(from, to)).c1
        } else {
            bar.c1
        };
        for c in 0..axis.cols {
            let inside = c >= bar.c0 && c < bar.c1;
            let (ch, style) = match (inside, axis.is_gap(c)) {
                (true, true) => (GAP_GLYPH, fg(color)),
                (false, true) => ('┆', fg(fx::DIM)),
                (false, false) => continue,
                (true, false) if bar.brief => ('▎', fg(color)),
                (true, false) if c + 1 == bar.c1 && c > bar.c0 && cap.is_some() => {
                    (cap.unwrap_or(fill), bold(color))
                }
                (true, false) if c >= quiet_from => ('░', fg(color)),
                (true, false) => (fill, fg(color)),
            };
            put(buf, chart_x + c, y, ch, style);
        }
    }

    if rows.len() <= 1 && shown >= 3 {
        let msg = "NO SUBAGENTS YET // AWAITING SPAWN";
        buf.set_stringn(inner.x + 4, inner.y + 3, msg, width - 4, fg(fx::DIM));
    }
    if legend {
        buf.set_stringn(inner.x, inner.bottom() - 1, LEGEND, width, fg(fx::DIM));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Mode;
    use crate::event::{Kind, Source};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// Session start of the synthetic sessions, in Unix ms.
    const T0: i64 = 1_000_000;
    const MIN: i64 = 60_000;

    struct Script(Vec<Event>);

    impl Source for Script {
        fn poll(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.0)
        }
    }

    fn spawn(at: i64, id: &str, parent: &str) -> Event {
        let kind = Kind::Spawn {
            id: id.into(),
            parent: parent.into(),
            agent_type: format!("type-{id}"),
            label: format!("task {id}"),
        };
        Event { ts: T0 + at, kind }
    }

    fn tool(at: i64, agent: &str) -> Event {
        let kind = Kind::Tool {
            agent: agent.into(),
            tool: "Read".into(),
            detail: "a.rs".into(),
            key: at as u64,
        };
        Event { ts: T0 + at, kind }
    }

    fn finish(at: i64, id: &str, ok: bool) -> Event {
        let kind = Kind::Finish {
            id: id.into(),
            ok,
            tokens: None,
        };
        Event { ts: T0 + at, kind }
    }

    /// An app with every event applied and the clock at the last one. No
    /// tick runs, so the world clock never sees wall time.
    fn app(events: Vec<Event>) -> App {
        let mut app = App::new(Box::new(Script(events)), Mode::Live, "test", "test");
        app.gantt.on = true;
        app.follow = false;
        app
    }

    fn frame(app: &mut App, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| crate::ui::draw(f, app)).unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>() + "\n")
            .collect()
    }

    fn axis_of(app: &App, cols: usize) -> Axis {
        let (start, now) = span(app.applied(), &app.world);
        let quiet = quiet(app.applied(), &app.world, start, now);
        Axis::new(start, now, &quiet, cols)
    }

    fn bar_of(app: &App, axis: &Axis, id: &str) -> Bar {
        let (from, to) = bar_times(&app.world.agents[id], axis.start, axis.end);
        axis.bar(from, to)
    }

    /// The row of a frame that holds `needle`.
    fn line<'a>(frame: &'a str, needle: &str) -> &'a str {
        frame
            .lines()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no line with {needle:?} in\n{frame}"))
    }

    /// Two workers that overlap, one that follows them, a nested child, a
    /// failed agent, one that started and ended in the same instant, two
    /// hours of silence, then one more agent that is still running.
    fn session() -> Vec<Event> {
        let late = 130 * MIN;
        vec![
            tool(0, ROOT),
            spawn(1_000, "a", ROOT),
            spawn(2_000, "b", ROOT),
            spawn(3_000, "kid", "a"),
            tool(60_000, "a"),
            finish(100_000, "kid", true),
            finish(120_000, "a", true),
            finish(150_000, "b", false),
            spawn(160_000, "c", ROOT),
            spawn(170_000, "blip", ROOT),
            finish(170_000, "blip", true),
            finish(240_000, "c", true),
            tool(late, ROOT),
            spawn(late + 30_000, "d", ROOT),
            tool(late + 120_000, "d"),
        ]
    }

    #[test]
    fn rows_put_children_under_their_parent() {
        let app = app(vec![
            spawn(1, "a", ROOT),
            spawn(2, "b", ROOT),
            spawn(3, "a1", "a"),
            spawn(4, "b1", "b"),
            spawn(5, "a1x", "a1"),
            spawn(6, "a2", "a"),
        ]);
        let rows = rows(&app.world);
        let got: Vec<(&str, usize)> = rows
            .iter()
            .map(|r| (r.agent.id.as_str(), r.depth))
            .collect();
        let want = [
            (ROOT, 0),
            ("a", 1),
            ("a1", 2),
            ("a1x", 3),
            ("a2", 2),
            ("b", 1),
            ("b1", 2),
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn rows_keep_every_agent_when_parents_form_a_cycle() {
        let mut app = app(vec![spawn(1, "a", ROOT), spawn(2, "b", "a")]);
        app.world.agents.get_mut("a").unwrap().parent = Some("b".into());
        app.world.agents.get_mut(ROOT).unwrap().parent = Some(ROOT.into());
        let rows = rows(&app.world);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].agent.id, ROOT);
        frame(&mut app, 140, 40);
    }

    #[test]
    fn selection_keys_walk_the_rows_and_the_inspector_follows() {
        let mut app = app(vec![
            spawn(1, "a", ROOT),
            spawn(2, "b", ROOT),
            spawn(3, "a1", "a"),
        ]);
        app.selected = 0;
        let mut seen = Vec::new();
        for _ in 0..5 {
            app.select(1);
            seen.push(app.world.order[app.selected].clone());
        }
        // Row order, not spawn order (a, b, a1), and it stops at the end.
        assert_eq!(seen, ["a", "a1", "b", "b", "b"]);
        app.select(-1);
        let text = frame(&mut app, 140, 40);
        assert!(line(&text, "│▶ ").contains("type-a1"), "{text}");
        assert!(line(&text, "PARENT").contains("PARENT  a "), "{text}");
        // In the graph the same keys still go by spawn order.
        app.gantt.on = false;
        app.select(-1);
        assert_eq!(app.world.order[app.selected], "b");
    }

    #[test]
    fn overlapping_agents_share_columns_and_sequential_ones_do_not() {
        let app = app(session());
        let axis = axis_of(&app, 100);
        let (a, b, c) = (
            bar_of(&app, &axis, "a"),
            bar_of(&app, &axis, "b"),
            bar_of(&app, &axis, "c"),
        );
        assert!(a.c0 < b.c1 && b.c0 < a.c1, "a and b overlap: {a:?} {b:?}");
        assert!(c.c0 >= b.c1, "c starts after b ended: {b:?} {c:?}");
        // The child ran inside its parent.
        let kid = bar_of(&app, &axis, "kid");
        assert!(a.c0 <= kid.c0 && kid.c1 <= a.c1, "{a:?} {kid:?}");
        // a, b and kid at once; blip touched c only.
        assert_eq!(peak_parallel(&app.world, axis.start, axis.end), 3);
    }

    #[test]
    fn long_quiet_time_is_cut_to_one_marked_column() {
        let mut app = app(session());
        let axis = axis_of(&app, 100);
        let gaps: Vec<(usize, i64)> = axis.gaps().collect();
        assert_eq!(gaps.len(), 1, "{:?}", axis.segs);
        let (col, ms) = gaps[0];
        assert_eq!(ms, 126 * MIN);
        assert!(axis.is_gap(col) && !axis.is_gap(col + 1));
        // Four minutes before the cut and two after share the 99 columns
        // left, two to one.
        assert_eq!(axis.cols, 100);
        assert_eq!((axis.segs[0].cols, axis.segs[2].cols), (66, 33));
        // Finished before the cut: stays left of it. Started after: right.
        assert!(bar_of(&app, &axis, "c").c1 <= col);
        assert!(bar_of(&app, &axis, "d").c0 > col);
        // The main agent ran through it.
        let root = bar_of(&app, &axis, ROOT);
        assert!(root.c0 == 0 && root.c1 == 100);

        let text = frame(&mut app, 140, 40);
        assert!(text.contains("≈ 1 cut, 2:06:00 hidden"), "{text}");
        assert!(line(&text, "AGENT  ").contains("≈2:06:00 cut"), "{text}");
        assert!(line(&text, " MAIN").contains("█≈█"), "{text}");
        assert!(line(&text, "└ type-c").contains("▓┆ "), "{text}");
    }

    #[test]
    fn short_or_relatively_small_gaps_stay_on_the_axis() {
        // Four minutes of silence, most of the session: under the minimum.
        let brief = app(vec![tool(0, ROOT), tool(10_000, ROOT), tool(250_000, ROOT)]);
        assert_eq!(axis_of(&brief, 100).gaps().count(), 0);
        // Twenty minutes of silence in two hours of work: not worth a cut.
        let mut events: Vec<Event> = (0..120).map(|m| tool(m * 30_000, ROOT)).collect();
        events.extend((0..120).map(|m| tool(80 * MIN + m * 30_000, ROOT)));
        let small = app(events);
        assert_eq!(axis_of(&small, 100).gaps().count(), 0);
        // No room for a marker: nothing is cut either.
        let narrow = app(session());
        assert_eq!(axis_of(&narrow, 5).gaps().count(), 0);
    }

    #[test]
    fn only_the_longest_gaps_are_cut_when_columns_are_few() {
        let mut events = vec![tool(0, ROOT)];
        let mut at = 0;
        for k in 1..=8 {
            at += k * 10 * MIN;
            events.push(tool(at, ROOT));
            at += 5_000;
            events.push(tool(at, ROOT));
        }
        let app = app(events);
        assert_eq!(axis_of(&app, 200).gaps().count(), 8);
        let few = axis_of(&app, 18);
        let lens: Vec<i64> = few.gaps().map(|(_, ms)| ms / MIN).collect();
        assert_eq!(lens, [60, 70, 80]);
        assert_eq!(few.cols, 18);
    }

    #[test]
    fn zero_length_agent_gets_one_thin_cell() {
        let mut app = app(session());
        let axis = axis_of(&app, 100);
        let blip = bar_of(&app, &axis, "blip");
        assert_eq!(blip.c1 - blip.c0, 1);
        assert!(blip.brief);
        assert!(!axis.is_gap(blip.c0));
        let text = frame(&mut app, 140, 40);
        let row = line(&text, "└ type-blip");
        assert_eq!(row.matches('▎').count(), 1, "{text}");
        assert!(row.contains("00:00"), "{text}");
    }

    #[test]
    fn zero_length_agent_at_the_edge_of_a_cut_stays_off_the_marker() {
        // Spawned and finished in the last instant before two quiet hours.
        let app = app(vec![
            tool(0, ROOT),
            tool(30_000, ROOT),
            spawn(60_000, "x", ROOT),
            finish(60_000, "x", true),
            tool(121 * MIN, ROOT),
            tool(122 * MIN, ROOT),
        ]);
        let axis = axis_of(&app, 60);
        let (col, _) = axis.gaps().next().expect("one cut");
        let x = bar_of(&app, &axis, "x");
        assert_eq!((x.c0, x.c1), (col - 1, col));
    }

    #[test]
    fn running_agent_extends_to_the_replay_position() {
        let mut app = app(session());
        for cols in [10, 37, 100, 250] {
            let axis = axis_of(&app, cols);
            assert_eq!(bar_of(&app, &axis, "d").c1, cols, "running, {cols} cols");
            assert_eq!(bar_of(&app, &axis, ROOT).c1, cols);
            assert!(bar_of(&app, &axis, "c").c1 < cols, "finished, {cols} cols");
        }
        let text = frame(&mut app, 140, 40);
        assert!(line(&text, "└ type-d").contains("█▶│"), "{text}");
        assert!(line(&text, "└ type-b ").contains("▒✖"), "failed: {text}");
        assert!(line(&text, "└ type-b ").contains("✖ └"), "failed: {text}");
        assert!(line(&text, "└ type-a ").contains("✔ └"), "done: {text}");
        assert!(line(&text, "└ type-a ").contains('▓'), "done: {text}");
        // A replay that has not reached the end draws up to where it is.
        let mut replay = App::new(Box::new(Script(session())), Mode::Replay, "t", "t");
        replay.gantt.on = true;
        for _ in 0..5 {
            assert!(replay.step_forward());
        }
        let axis = axis_of(&replay, 80);
        assert_eq!(axis.end, T0 + 60_000);
        assert_eq!(bar_of(&replay, &axis, "a").c1, 80);
        assert_eq!(bar_of(&replay, &axis, "kid").c1, 80);
        assert!(!replay.world.agents.contains_key("c"));
        let text = frame(&mut replay, 140, 40);
        assert!(line(&text, "└ type-kid").contains("█▶│"), "{text}");
    }

    #[test]
    fn idle_agent_shows_where_its_activity_stopped() {
        // Running, last seen six minutes before the clock.
        let mut events = vec![tool(0, ROOT), spawn(1_000, "w", ROOT), tool(2 * MIN, "w")];
        events.extend((0..=16).map(|k| tool(4 * MIN + k * 15_000, ROOT)));
        let mut app = app(events);
        assert!(app.world.is_idle(&app.world.agents["w"]));
        let text = frame(&mut app, 140, 40);
        let row = line(&text, "└ type-w");
        assert!(row.contains('◌'), "{text}");
        assert!(row.contains("█░") && row.contains("░│"), "{text}");
    }

    #[test]
    fn flagged_agent_reads_without_colour() {
        let mut events = vec![spawn(0, "loop", ROOT)];
        events.extend((1..=5).map(|i| Event {
            ts: T0 + i * 1_000,
            kind: Kind::Tool {
                agent: "loop".into(),
                tool: "Bash".into(),
                detail: "ls".into(),
                key: 7,
            },
        }));
        let mut app = app(events);
        assert_eq!(app.world.flagged(), 1);
        let text = frame(&mut app, 140, 40);
        assert!(line(&text, "└ type-loop").contains("▲ └"), "{text}");
    }

    #[test]
    fn empty_session_draws() {
        let mut empty = app(Vec::new());
        assert_eq!(span(empty.applied(), &empty.world), (0, 0));
        let axis = axis_of(&empty, 40);
        assert_eq!(axis.cols, 40);
        assert_eq!(axis.gaps().count(), 0);
        for (w, h) in [(140, 40), (60, 16), (200, 60)] {
            let text = frame(&mut empty, w, h);
            assert!(text.contains("AGENT GANTT"), "{text}");
            assert!(text.contains("MAIN"), "{text}");
            assert!(text.contains("NO SUBAGENTS YET"), "{text}");
        }
        for (w, h) in [(1, 1), (60, 16), (61, 17), (104, 16), (30, 60), (219, 69)] {
            empty.panes.maximised = w % 2 == 1;
            frame(&mut empty, w, h);
        }
        // A single event: all of the time is one instant.
        let mut one = app(vec![tool(0, ROOT)]);
        let text = frame(&mut one, 140, 40);
        assert!(line(&text, "MAIN").contains('█'), "{text}");
    }

    #[test]
    fn more_agents_than_rows_scroll_with_the_selection() {
        assert_eq!(scroll_for(0, 0, 50, 10), 0);
        assert_eq!(scroll_for(0, 9, 50, 10), 0);
        assert_eq!(scroll_for(0, 10, 50, 10), 1);
        assert_eq!(scroll_for(20, 25, 50, 10), 20);
        assert_eq!(scroll_for(20, 3, 50, 10), 3);
        assert_eq!(scroll_for(99, 49, 50, 10), 40);
        assert_eq!(scroll_for(5, 0, 3, 10), 0);
        assert_eq!(scroll_for(0, 0, 0, 0), 0);

        let events: Vec<Event> = (0..60)
            .map(|i| spawn(i * 1_000, &format!("n{i:02}"), ROOT))
            .collect();
        let mut app = app(events);
        app.selected = 0;
        let text = frame(&mut app, 100, 30);
        assert!(text.contains("rows 1-"), "{text}");
        assert!(text.contains("of 61"), "{text}");
        assert!(line(&text, "│▶ ").contains("MAIN"), "{text}");
        // Walk down past the bottom and back up past the top: the selected
        // row is on screen in every frame.
        for delta in [1, -1] {
            for _ in 0..70 {
                app.select(delta);
                let id = app.world.order[app.selected].clone();
                let text = frame(&mut app, 100, 30);
                let name = if id == ROOT {
                    "MAIN".to_string()
                } else {
                    format!("type-{id}")
                };
                assert!(line(&text, "│▶ ").contains(&name), "{id}: {text}");
            }
            let end = if delta > 0 { "n59" } else { ROOT };
            assert_eq!(app.world.order[app.selected], end);
        }
        // Moving within the page does not scroll.
        app.select(5);
        frame(&mut app, 100, 30);
        let before = app.gantt.scroll;
        app.select(-2);
        frame(&mut app, 100, 30);
        assert_eq!(app.gantt.scroll, before);
    }

    #[test]
    fn axis_fills_its_width_and_never_goes_backwards() {
        let quiet = [
            (T0 + 5_000, T0 + 30 * MIN),
            (T0 + 31 * MIN, T0 + 40 * MIN),
            (T0 + 40 * MIN, T0 + 90 * MIN),
            (T0 + 90 * MIN, T0 + 300 * MIN),
        ];
        for cols in 0..160 {
            for end in [T0, T0 + 1, T0 + 31 * MIN, T0 + 300 * MIN, T0 + 400 * MIN] {
                let axis = Axis::new(T0, end, &quiet, cols);
                assert_eq!(axis.cols, cols.max(1), "{cols} cols");
                let mut next = 0;
                for s in &axis.segs {
                    assert_eq!(s.c0, next);
                    assert!(s.cols >= 1 && s.t0 <= s.t1);
                    next += s.cols;
                }
                assert_eq!(next, axis.cols);
                let mut prev = (0.0, 0);
                for k in 0..=200 {
                    let t = T0 + (end - T0) / 200 * k;
                    let x = axis.col(t, false);
                    assert!(x >= prev.0 && x <= axis.cols as f64, "{cols} {t}");
                    let bar = axis.bar(t, t);
                    assert!(bar.c1 <= axis.cols && bar.c1 > bar.c0);
                    assert!(bar.c0 + 1 >= prev.1, "{cols} cols at {t}");
                    prev = (x, bar.c0);
                }
                for c in 1..axis.cols {
                    assert!(axis.time_at(c) >= axis.time_at(c - 1));
                }
                assert_eq!(axis.time_at(0), T0);
            }
        }
    }

    #[test]
    fn timestamps_out_of_order_or_absurd_do_not_panic() {
        let mut events = session();
        events.reverse();
        // Year 5138 and before 1970; `World` itself overflows on i64::MAX.
        events.push(tool(100_000_000_000_000, ROOT));
        events.push(tool(-T0 - 5, "neg"));
        events.push(spawn(-100_000_000_000_000, "old", ROOT));
        let mut app = app(events);
        for (w, h) in [(140, 40), (60, 16), (250, 70)] {
            frame(&mut app, w, h);
        }
    }

    #[test]
    fn never_panics_at_any_terminal_size() {
        // A crowded session three levels deep, with cuts in the axis.
        let mut events = session();
        for i in 0..150i64 {
            let parent = match i % 3 {
                0 => ROOT.to_string(),
                _ => format!("n{}", i - 1),
            };
            let at = 300_000 + i * 90_000;
            events.push(spawn(at, &format!("n{i}"), &parent));
            if i % 4 == 3 {
                events.push(finish(at + 500, &format!("n{i}"), i % 8 == 3));
            }
        }
        events.sort_by_key(|e| e.ts);
        let mut app = app(events);
        let mut k = 0;
        for w in (1..220).step_by(7) {
            for h in (1..70).step_by(3) {
                app.panes.maximised = k % 3 == 0;
                app.panes.focus = [Panel::Graph, Panel::Stream, Panel::Roster][k % 3];
                app.help = k % 5 == 0;
                app.captions = k % 2 == 0;
                app.selected = (k * 37) % app.world.order.len();
                app.gantt.scroll = [0, 3, usize::MAX][k % 3];
                frame(&mut app, w, h);
                k += 1;
            }
        }
    }

    #[test]
    fn toggle_swaps_the_graph_for_the_chart_and_back() {
        let mut app = app(session());
        let chart = frame(&mut app, 140, 40);
        assert!(chart.contains("▸ AGENT GANTT") && !chart.contains("NEURAL TOPOLOGY"));
        assert!(chart.contains("t graph") && chart.contains("peak 3 at once"));
        // Same world and clock: the same frame again.
        assert_eq!(chart, frame(&mut app, 140, 40));
        app.gantt.on = false;
        let graph = frame(&mut app, 140, 40);
        assert!(graph.contains("NEURAL TOPOLOGY") && !graph.contains("AGENT GANTT"));
    }

    /// Frames for review: `cargo test gantt::tests::review_frames --
    /// --nocapture` prints the synthetic session with a cut in its axis.
    #[test]
    fn review_frames() {
        for (w, h) in [(140, 40), (60, 16), (200, 50)] {
            let mut app = app(session());
            app.selected = 1;
            println!("--- {w}x{h}\n{}", frame(&mut app, w, h));
        }
    }
}
