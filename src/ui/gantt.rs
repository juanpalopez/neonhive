//! Drawing of the Gantt view: one row per agent and a bar for each stretch
//! it ran on a shared time axis. It shows which agents overlapped, which
//! subagent a parent waited for, and where the wall time went.
//!
//! The rows, the runs and the axis come from [`crate::gantt`], derived
//! each frame from `World` on the world clock. Every cut in the axis is
//! drawn as one `≈` column with the length cut beside it where it fits, and
//! the total in the panel title, so the axis never passes compressed time
//! off as real time.

use super::{agent_color, bold, fg, pane_for, status_style, title_room, HEALTH_GLYPH};
use crate::app::{App, Panel};
use crate::event::ROOT;
use crate::fx;
use crate::gantt::{self, Axis, Row};
use crate::state::{Status, World};
use crate::util::{clean, fmt_dur};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::widgets::{Block, Widget};

/// Columns between elapsed-time ticks on the axis.
const TICK_COLS: usize = 12;
/// Marks a cut in the axis, and a bar that runs through one.
const GAP_GLYPH: char = '≈';
/// A resumed agent between a finish and the activity that resumed it.
const STOPPED_GLYPH: char = '╌';
/// Nesting shown by indent alone; deeper rows also give their depth.
const INDENT_MAX: usize = 4;
const TITLE: &str = " AGENT GANTT ";

/// A length in at most five cells, for a cut label where the full one does
/// not fit: `40s`, `35m`, `2h06`, `150h`.
fn fmt_short(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    let m = s / 60;
    if m >= 6000 {
        format!("{}h", m / 60)
    } else if m >= 60 {
        format!("{}h{:02}", m / 60, m % 60)
    } else if m >= 1 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

fn put(buf: &mut Buffer, x: usize, y: u16, ch: char, style: Style) {
    if let Some(cell) = u16::try_from(x).ok().and_then(|x| buf.cell_mut((x, y))) {
        cell.set_char(ch).set_style(style);
    }
}

/// The axis row: a rule with a `≈` at every cut and the length cut beside
/// it (in short form when the full one does not fit), and elapsed-time
/// ticks in every piece between cuts wherever they fit. A piece with room
/// for one tick only also gives its end time at its right edge.
///
/// Every label has a free cell of rule on each side, except that a cut's
/// label touches its own marker: so no label ever touches a marker that is
/// not its own, and none runs into another label.
fn axis_row(axis: &Axis) -> Vec<(char, Style)> {
    let cols = axis.cols;
    let mut row = vec![('─', fg(fx::DIM)); cols];
    let mut free = vec![true; cols];
    // Write `text` at `at` if it fits on free cells, with a free cell (or
    // the end of the row) before it unless `own` is `Before`, and after it
    // unless `own` is `After`: the side its own marker is on.
    let write =
        |row: &mut Vec<(char, Style)>, free: &mut Vec<bool>, at: usize, text: &str, own: Side| {
            let n = text.chars().count();
            let fits = at + n <= cols
                && (at..at + n).all(|c| free[c])
                && (own == Side::Before || at == 0 || free[at - 1])
                && (own == Side::After || at + n == cols || free[at + n]);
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
    // Right of the marker, else (after the ticks, which give a piece its
    // scale) left of it; the full label, else the short one, else only the
    // marker (the panel title gives the total).
    let labels = |ms: i64| [format!("{} cut", fmt_dur(ms)), fmt_short(ms)];
    let left: Vec<(usize, i64)> = axis
        .gaps()
        .filter(|&(c, ms)| {
            !labels(ms)
                .iter()
                .any(|text| write(&mut row, &mut free, c + 1, text, Side::Before))
        })
        .collect();
    // Each piece between cuts has its own scale, so each gets its own
    // ticks, from its first free column on.
    let mut last = String::new();
    for s in axis.segs.iter().filter(|s| !s.gap) {
        let mut c = s.c0;
        let mut ticks = 0;
        while c < s.c0 + s.cols {
            let text = format!("┬{}", fmt_dur(axis.time_at(c) - axis.start));
            if text != last && write(&mut row, &mut free, c, &text, Side::Neither) {
                last = text;
                ticks += 1;
                c += TICK_COLS;
            } else {
                c += 1;
            }
        }
        // One tick gives no scale: add the end of the piece at its right
        // edge, which may touch the cut that follows (`┤` closes it).
        if ticks == 1 {
            let text = format!("{}┤", fmt_dur(s.t1 - axis.start));
            let n = text.chars().count();
            if let Some(at) = (s.c0 + s.cols).checked_sub(n) {
                write(&mut row, &mut free, at, &text, Side::After);
            }
        }
    }
    for (c, ms) in left {
        for text in labels(ms) {
            let n = text.chars().count();
            if c >= n && write(&mut row, &mut free, c - n, &text, Side::After) {
                break;
            }
        }
    }
    row
}

/// Which side of a label its own marker is on, where it needs no free cell.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Before,
    After,
    Neither,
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
    // Deeper than the indent goes, the depth is written after the corner.
    let indent = match row.depth {
        0 => String::new(),
        d if d <= INDENT_MAX => format!("{}└ ", "  ".repeat(d - 1)),
        d => format!("{}└{d} ", "  ".repeat(INDENT_MAX - 1)),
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
    out.push((mark, bold(fx::CYAN)));
    // Some of its stops were not kept: its bar and RAN count them as
    // running (see `Agent::pauses`).
    if a.dropped_pauses > 0 {
        out.push((MERGED_GLYPH, bold(fx::YELLOW)));
    } else {
        out.push((' ', fg(fx::DIM)));
    }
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

/// Marks a row whose agent had more stops than are kept: some stopped time
/// is drawn and counted as running.
const MERGED_GLYPH: char = '*';
/// Leads the legend when a row has [`MERGED_GLYPH`].
const MERGED_LEGEND: &str = " * some stops not kept: running time overstated, peak may be too ";

const LEGEND: &str = " █▶ running  ▓ done  ▒✖ failed  ░ idle  ╌ stopped, resumed later  \
▲ flagged  ≈ quiet time cut  ▎ under one column";

/// The parts on the right of the panel title, highest priority first in
/// the order they are placed: the time cut (it changes how the axis
/// reads), rows on screen, the peak, then the key hint.
fn title_parts(
    room: usize,
    axis: &Axis,
    peak: usize,
    rows: Option<String>,
) -> Vec<(u8, Span<'static>)> {
    let mut left = room;
    let mut take = |forms: [String; 2]| {
        let [full, short] = forms;
        let pick = if full.chars().count() <= left {
            full
        } else {
            short
        };
        left = left.saturating_sub(pick.chars().count());
        pick
    };
    let cut: i64 = axis.gaps().map(|(_, ms)| ms).sum();
    let cut = (cut > 0).then(|| {
        let n = axis.gaps().count();
        take([
            format!(" {GAP_GLYPH} {n} cut, {} hidden ", fmt_dur(cut)),
            format!(" {GAP_GLYPH}{} cut ", fmt_short(cut)),
        ])
    });
    let rows = rows.map(|r| take([r.clone(), r]));
    let peak = (peak > 0).then(|| {
        take([
            format!(" peak active subagents: {peak} "),
            format!(" peak {peak} subagents "),
        ])
    });
    let mut right = vec![(1, Span::styled(" t graph ", fg(fx::DIM)))];
    if let Some(p) = peak {
        right.push((2, Span::styled(p, fg(fx::TEXT))));
    }
    if let Some(c) = cut {
        right.push((4, Span::styled(c, fg(fx::YELLOW))));
    }
    if let Some(r) = rows {
        right.push((3, Span::styled(r, fg(fx::TEXT))));
    }
    right
}

/// Draw the Gantt view into the graph panel's area.
pub fn draw(buf: &mut Buffer, area: Rect, app: &mut App) {
    let world = &app.world;
    let rows = gantt::rows(world);
    let (start, now) = gantt::span(app.applied(), world);
    let inner = Block::bordered().inner(area);
    let width = inner.width as usize;
    let label_w = (width / 3).clamp(16, 36).min(width);
    let cols = width.saturating_sub(label_w + 1);
    let quiet = gantt::quiet(app.applied(), world, start, now);
    let axis = Axis::new(start, now, &quiet, cols);

    let legend = inner.height >= 8;
    let shown = (inner.height as usize).saturating_sub(1 + usize::from(legend));
    let sel = rows
        .iter()
        .position(|r| r.agent.order == app.selected)
        .unwrap_or(0);
    let scroll = gantt::scroll_for(app.gantt.scroll, sel, rows.len(), shown.max(1));

    let peak = gantt::peak_parallel(world, start, now);
    let paged = (rows.len() > shown).then(|| {
        let to = (scroll + shown).min(rows.len());
        format!(" rows {}-{to} of {} ", scroll + 1, rows.len())
    });
    let room = title_room(TITLE, app, Panel::Graph, area.width);
    let right = title_parts(room, &axis, peak, paged);
    pane_for(TITLE, app, Panel::Graph, area.width, right).render(area, buf);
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
        let selected = i == sel;
        if selected {
            let line = Rect::new(inner.x, y, inner.width, 1);
            buf.set_style(line, Style::default().bg(fx::GRID.c()));
        }
        let ran = gantt::ran(world, row.agent, start, now);
        let cells = label(world, row, selected, ran, label_w);
        for (c, (ch, style)) in cells.into_iter().enumerate() {
            put(buf, x0 + c, y, ch, style);
        }
        draw_bar(buf, chart_x, y, world, row, &axis, selected);
    }

    if rows.len() <= 1 && shown >= 3 {
        let msg = "NO SUBAGENTS YET // AWAITING SPAWN";
        buf.set_stringn(inner.x + 4, inner.y + 3, msg, width - 4, fg(fx::DIM));
    }
    if legend {
        let (mut x, y) = (inner.x, inner.bottom() - 1);
        if world.agents.values().any(|a| a.dropped_pauses > 0) {
            x = buf
                .set_stringn(x, y, MERGED_LEGEND, width, fg(fx::YELLOW))
                .0;
        }
        let room = width.saturating_sub(usize::from(x - inner.x));
        buf.set_stringn(x, y, LEGEND, room, fg(fx::DIM));
    }
}

/// One row's bar: a stretch per run, `╌` where a resumed agent was stopped,
/// `░` after an idle agent's last activity, and the status cap on the last
/// cell (also when that cell is a cut).
fn draw_bar(
    buf: &mut Buffer,
    x: usize,
    y: u16,
    world: &World,
    row: &Row,
    axis: &Axis,
    selected: bool,
) {
    let a = row.agent;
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
    let runs = gantt::runs(a, axis.start, axis.end);
    let bars: Vec<_> = runs.iter().map(|&(f, t)| axis.bar(f, t)).collect();
    let (Some(first), Some(&(from, to))) = (bars.first().copied(), runs.last()) else {
        return;
    };
    let last = bars.len() - 1;
    let end = bars[last];
    // An idle agent's bar thins out after its last activity.
    let quiet_from = if idle {
        axis.bar(from, a.last_ts.clamp(from, to)).c1
    } else {
        end.c1
    };
    for c in 0..axis.cols {
        let gap = axis.is_gap(c);
        let run = bars.iter().position(|b| c >= b.c0 && c < b.c1);
        let (ch, style) = match run {
            Some(i) if bars[i].brief => ('▎', fg(color)),
            Some(i) if i == last && c + 1 == end.c1 && cap.is_some() => {
                (cap.unwrap_or(fill), bold(color))
            }
            Some(_) if gap => (GAP_GLYPH, fg(color)),
            Some(i) if i == last && c >= quiet_from => ('░', fg(color)),
            Some(_) => (fill, fg(color)),
            None if gap => ('┆', fg(fx::DIM)),
            None if c >= first.c0 && c < end.c1 => (STOPPED_GLYPH, fg(color.scale(0.7))),
            None => continue,
        };
        put(buf, x + c, y, ch, style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Mode;
    use crate::event::{Audit, Event, Kind, Source};
    use crate::gantt::*;
    use crate::state::MAX_PAUSES;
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
            audit: Audit::default(),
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

    /// The cells from an agent's first start to its last end.
    fn bar_of(app: &App, axis: &Axis, id: &str) -> Bar {
        let runs = runs(&app.world.agents[id], axis.start, axis.end);
        axis.bar(runs[0].0, runs[runs.len() - 1].1)
    }

    /// The chart cells of a row: what follows the label and its gap.
    fn chart(frame: &str, needle: &str, label_w: usize) -> String {
        line(frame, needle)
            .chars()
            .skip(1 + label_w + 1)
            .take_while(|c| *c != '│')
            .collect()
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
        // Sequential agents never share a column, however close the finish
        // of one and the start of the next, at any width.
        for cols in 6..200 {
            let axis = Axis::new(T0, T0 + 300_000, &[], cols);
            for k in 0..60 {
                let stop = T0 + 1_000 + k * 4_877;
                let first = axis.bar(T0 + 1_000, stop);
                let next = axis.bar(stop + 100, T0 + 300_000);
                // A bar under one column may have to share its cell.
                let brief = first.brief || next.brief;
                assert!(brief || first.c1 <= next.c0, "{cols}: {first:?} {next:?}");
            }
        }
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
                audit: Audit::default(),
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
        // A single event: all of the time is one instant, so the main agent
        // ran for no time and gets one thin cell.
        let mut one = app(vec![tool(0, ROOT)]);
        let text = frame(&mut one, 140, 40);
        let main = chart(&text, " MAIN", 32);
        assert_eq!(main.matches('▎').count(), 1, "{text}");
        assert!(!main.contains('█'), "{text}");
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

    /// A crowded session up to seven levels deep, with a resumed agent and
    /// two hours of silence that stay cut at every width with room for it.
    fn crowd() -> Vec<Event> {
        let late = 130 * MIN;
        let mut events = session();
        for i in 0..150i64 {
            let parent = match i % 7 {
                0 => ROOT.to_string(),
                _ => format!("n{}", i - 1),
            };
            let at = 300_000 + i * 1_000;
            events.push(spawn(at, &format!("n{i}"), &parent));
            if i % 4 == 3 {
                events.push(finish(at + 500, &format!("n{i}"), i % 8 == 3));
            }
        }
        // n3 finished; it acts again after the silence.
        events.push(tool(late + 60_000, "n3"));
        events.sort_by_key(|e| e.ts);
        events
    }

    #[test]
    fn never_panics_at_any_terminal_size() {
        let mut app = app(crowd());
        assert!(app.world.agents["n3"].resumed);
        for cols in 6..220 {
            assert!(axis_of(&app, cols).gaps().count() >= 1, "{cols} cols");
        }
        let (mut k, mut scrolled, mut cut) = (0, 0, 0);
        for w in (1..220).step_by(7) {
            for h in (1..70).step_by(3) {
                app.panes.maximised = k % 3 == 0;
                app.panes.focus = [Panel::Graph, Panel::Stream, Panel::Roster][k % 3];
                app.help = k % 5 == 0;
                app.captions = k % 2 == 0;
                app.selected = (k * 37) % app.world.order.len();
                app.gantt.scroll = [0, 3, usize::MAX][k % 3];
                let text = frame(&mut app, w, h);
                scrolled += usize::from(app.gantt.scroll > 0);
                cut += usize::from(text.contains('≈'));
                k += 1;
            }
        }
        // The sweep drew rows scrolled away from the top, and cuts.
        assert!(scrolled > 50, "{scrolled} scrolled frames");
        assert!(cut > 50, "{cut} frames with a cut");
    }

    #[test]
    fn toggle_swaps_the_graph_for_the_chart_and_back() {
        let mut app = app(session());
        let chart = frame(&mut app, 140, 40);
        assert!(chart.contains("▸ AGENT GANTT") && !chart.contains("NEURAL TOPOLOGY"));
        assert!(chart.contains("t graph") && chart.contains("peak active subagents: 3"));
        // Same world and clock: the same frame again.
        assert_eq!(chart, frame(&mut app, 140, 40));
        app.gantt.on = false;
        let graph = frame(&mut app, 140, 40);
        assert!(graph.contains("NEURAL TOPOLOGY") && !graph.contains("AGENT GANTT"));
    }

    /// Frames for review: `cargo test ui::gantt::tests::review_frames --
    /// --nocapture` prints the sessions with a cut and with a resumed agent.
    #[test]
    fn review_frames() {
        for (w, h) in [(140, 40), (60, 16), (200, 50)] {
            for events in [session(), resumed(), many_cuts()] {
                let mut app = app(events);
                app.selected = 1;
                let text = frame(&mut app, w, h);
                println!("--- {w}x{h}\n{text}");
                assert!(text.contains("AGENT GANTT"), "{text}");
                assert!(text.contains('≈') || !text.contains("cut"), "{text}");
            }
        }
    }

    /// `a` finishes, `b` runs, then `a` acts again: they never overlapped.
    fn resumed() -> Vec<Event> {
        vec![
            tool(0, ROOT),
            spawn(1_000, "a", ROOT),
            finish(60_000, "a", true),
            spawn(61_000, "b", ROOT),
            finish(200_000, "b", true),
            tool(240_000, "a"),
        ]
    }

    #[test]
    fn resumed_agent_is_not_drawn_running_while_it_was_stopped() {
        let mut app = app(resumed());
        let (start, now) = span(app.applied(), &app.world);
        let a = &app.world.agents["a"];
        assert_eq!(
            runs(a, start, now),
            [(T0 + 1_000, T0 + 60_000), (T0 + 240_000, T0 + 240_000)]
        );
        assert_eq!(peak_parallel(&app.world, start, now), 1);
        assert_eq!(ran(&app.world, a, start, now), 59_000);
        let text = frame(&mut app, 140, 40);
        assert!(text.contains("peak active subagents: 1"), "{text}");
        let row = chart(&text, "└ type-a ", 32);
        let b = chart(&text, "└ type-b ", 32);
        // Stopped while b ran: no cell of a's run is in b's columns.
        for (ca, cb) in row.chars().zip(b.chars()) {
            assert!(!(ca == '█' && cb == '▓'), "{text}");
        }
        assert!(row.contains("█╌") && row.contains('╌'), "{text}");
        assert!(line(&text, "└ type-a ").contains("00:59"), "{text}");
    }

    #[test]
    fn agents_in_turn_within_one_column_do_not_share_it() {
        let mut app = app(vec![
            tool(0, ROOT),
            spawn(1_000, "a", ROOT),
            finish(100_500, "a", true),
            spawn(100_600, "b", ROOT),
            finish(300_000, "b", true),
        ]);
        let axis = axis_of(&app, 60);
        let (a, b) = (bar_of(&app, &axis, "a"), bar_of(&app, &axis, "b"));
        assert!(a.c1 <= b.c0, "{a:?} {b:?}");
        assert_eq!(peak_parallel(&app.world, axis.start, axis.end), 1);
        let text = frame(&mut app, 140, 40);
        let (ra, rb) = (chart(&text, "└ type-a", 32), chart(&text, "└ type-b", 32));
        for (ca, cb) in ra.chars().zip(rb.chars()) {
            assert!(ca == ' ' || cb == ' ', "{text}");
        }
    }

    /// Eight quiet stretches of 60 to 130 minutes, 5 s of activity between.
    fn many_cuts() -> Vec<Event> {
        let mut events = vec![tool(0, ROOT)];
        let mut at = 0;
        for k in 0..8 {
            at += (60 + k * 10) * MIN;
            events.push(tool(at, ROOT));
            at += 5_000;
            events.push(tool(at, ROOT));
        }
        events
    }

    #[test]
    fn the_total_cut_is_always_on_screen_and_each_cut_labelled_where_there_is_room() {
        let mut app = app(many_cuts());
        let total: i64 = (0..8).map(|k| (60 + k * 10) * MIN).sum();
        for (w, h) in [(100, 30), (60, 16), (140, 40), (200, 60)] {
            let text = frame(&mut app, w, h);
            let title = text.lines().nth(1).unwrap_or_default();
            // As many cuts as fit, and how much they hid.
            let head = line(&text, "AGENT  ");
            let n = head.matches('≈').count();
            let cut: i64 = (8 - n as i64..8).map(|k| (60 + k * 10) * MIN).sum();
            let long = format!("≈ {n} cut, {} hidden", crate::util::fmt_dur(cut));
            let short = format!("≈{} cut", fmt_short(cut));
            assert!(n > 0 && cut <= total, "{w}x{h}\n{text}");
            assert!(
                title.contains(&long) || title.contains(&short),
                "{w}x{h}\n{text}"
            );
        }
        // With room for one cut per six columns, each marker is labelled.
        let axis = axis_of(&app, 65);
        assert_eq!(axis.gaps().count(), 8);
        let row: String = axis_row(&axis).iter().map(|c| c.0).collect();
        for (c, ms) in axis.gaps() {
            let label = fmt_short(ms);
            let after: String = row.chars().skip(c + 1).take(label.len()).collect();
            let left = c.saturating_sub(label.len());
            let before: String = row.chars().skip(left).take(label.len()).collect();
            assert!(after == label || before == label, "{c} {label}: {row}");
        }
        assert_eq!(fmt_short(65 * MIN), "1h05");
        assert_eq!(fmt_short(35 * MIN), "35m");
        assert_eq!(fmt_short(40_000), "40s");
        assert_eq!(fmt_short(150 * 60 * MIN), "150h");
        for cols in 6..220 {
            labels_touch_only_their_own_cut(&axis_of(&app, cols));
        }
    }

    /// Every text next to a `≈` on the axis row is that cut's own label, so
    /// no label reads as belonging to its neighbour; the end of a piece
    /// (`…┤`) may touch the cut after it.
    fn labels_touch_only_their_own_cut(axis: &Axis) {
        let row: Vec<char> = axis_row(axis).iter().map(|c| c.0).collect();
        let text: String = row.iter().collect();
        let word = |r: std::ops::Range<usize>| -> String { row[r].iter().collect() };
        for (c, ms) in axis.gaps() {
            let own = [format!("{} cut", crate::util::fmt_dur(ms)), fmt_short(ms)];
            let plain = |ch: char| ch == '─' || ch == GAP_GLYPH;
            if c + 1 < row.len() && !plain(row[c + 1]) {
                let end = (c + 1..row.len())
                    .find(|&i| plain(row[i]))
                    .unwrap_or(row.len());
                let w = word(c + 1..end);
                assert!(own.contains(&w), "right of {c}: {w:?} in {text}");
            }
            if c > 0 && !plain(row[c - 1]) {
                let from = (0..c).rev().find(|&i| plain(row[i])).map_or(0, |i| i + 1);
                let w = word(from..c);
                assert!(
                    own.contains(&w) || w.ends_with('┤'),
                    "left of {c}: {w:?} in {text}"
                );
            }
        }
    }

    #[test]
    fn a_cut_label_never_touches_another_cut() {
        // 40 busy minutes, two quiet hours, 5 busy minutes, three quiet
        // hours, one more minute.
        let mut events: Vec<Event> = (0..=40).map(|m| tool(m * MIN, ROOT)).collect();
        events.extend((0..=5).map(|m| tool((160 + m) * MIN, ROOT)));
        events.extend((0..=1).map(|m| tool((345 + m) * MIN, ROOT)));
        let mut app = app(events);
        let text = frame(&mut app, 104, 16);
        let head = line(&text, "AGENT  ");
        assert_eq!(head.matches('≈').count(), 2, "{text}");
        assert!(!head.contains("≈3h00"), "{text}");
        for cols in 6..220 {
            labels_touch_only_their_own_cut(&axis_of(&app, cols));
        }
        // With no room on either side, a cut is a bare marker.
        let axis = Axis::new(
            T0,
            T0 + 300 * MIN,
            &[
                (T0 + 5 * MIN, T0 + 120 * MIN),
                (T0 + 122 * MIN, T0 + 295 * MIN),
            ],
            12,
        );
        assert_eq!(axis.gaps().count(), 2, "{:?}", axis.segs);
        labels_touch_only_their_own_cut(&axis);
    }

    #[test]
    fn a_piece_with_one_tick_also_gives_its_end() {
        // 130 minutes in 20 columns, a three-hour cut, one more minute:
        // the first piece has room for one tick, and then its end.
        let axis = Axis::new(T0, T0 + 311 * MIN, &[(T0 + 130 * MIN, T0 + 310 * MIN)], 22);
        let row: String = axis_row(&axis).iter().map(|c| c.0).collect();
        let first = axis.segs[0];
        let piece: String = row.chars().skip(first.c0).take(first.cols).collect();
        assert_eq!(piece, "┬00:00──────2:10:00┤", "{row}");
        // In every piece with one tick, the end is there unless the cells
        // it needs are taken.
        let app = app(many_cuts());
        for cols in 6..220 {
            let axis = axis_of(&app, cols);
            let row: Vec<char> = axis_row(&axis).iter().map(|c| c.0).collect();
            for s in axis.segs.iter().filter(|s| !s.gap) {
                let piece = &row[s.c0..s.c0 + s.cols];
                if piece.iter().filter(|c| **c == '┬').count() != 1 || piece.contains(&'┤') {
                    continue;
                }
                let n = crate::util::fmt_dur(s.t1 - axis.start).chars().count() + 2;
                let room = s.cols >= n && piece[s.cols - n..].iter().all(|c| *c == '─');
                assert!(!room, "{cols}: {}", row.iter().collect::<String>());
            }
        }
    }

    /// `a` works 5 s and stops 10 minutes, `cycles` times, then resumes
    /// once more; `b` runs only inside `a`'s first stop.
    fn stop_and_go(cycles: i64) -> Vec<Event> {
        let mut events = vec![tool(0, ROOT), spawn(0, "a", ROOT)];
        let mut t = 0;
        for k in 0..cycles {
            events.push(finish(t + 5_000, "a", true));
            if k == 0 {
                events.push(spawn(t + MIN, "b", ROOT));
                events.push(finish(t + 2 * MIN, "b", true));
            }
            t += 5_000 + 10 * MIN;
            events.push(tool(t, "a"));
        }
        events
    }

    #[test]
    fn many_stops_draw_as_stopped_and_count_the_true_peak() {
        let mut app = app(stop_and_go(40));
        app.selected = 0;
        let a = &app.world.agents["a"];
        assert_eq!((a.pauses.len(), a.dropped_pauses), (40, 0));
        let text = frame(&mut app, 140, 40);
        assert!(text.contains("peak active subagents: 1"), "{text}");
        let row = line(&text, "└ type-a");
        assert!(row.contains(" 03:20"), "{text}");
        assert!(
            !row.contains("│ *") && !text.contains("overstated"),
            "{text}"
        );
    }

    #[test]
    fn an_agent_with_dropped_stops_is_marked() {
        let mut app = app(stop_and_go(MAX_PAUSES as i64 + 4));
        app.selected = 0;
        assert_eq!(app.world.agents["a"].dropped_pauses, 4);
        assert_eq!(app.world.agents["b"].dropped_pauses, 0);
        let text = frame(&mut app, 140, 40);
        assert!(line(&text, "└ type-a").contains("│ *"), "{text}");
        assert!(!line(&text, "└ type-b").contains("│ *"), "{text}");
        assert!(
            text.contains("* some stops not kept: running time overstated, peak may be too"),
            "{text}"
        );
        for (w, h) in [(60, 16), (200, 60), (30, 10)] {
            frame(&mut app, w, h);
        }
    }

    #[test]
    fn a_zero_length_run_in_a_one_instant_piece_is_thin() {
        let at = T0 + 120 * MIN;
        let axis = Axis::new(
            T0,
            T0 + 300 * MIN,
            &[(T0 + 5 * MIN, at), (at, T0 + 295 * MIN)],
            60,
        );
        let piece = axis
            .segs
            .iter()
            .find(|s| !s.gap && s.t0 == at && s.t1 == at)
            .copied()
            .expect("a one-instant piece between the cuts");
        let bar = axis.bar(at, at);
        assert!(bar.brief, "{bar:?}");
        assert_eq!((bar.c0, bar.c1), (piece.c0, piece.c0 + 1));
    }

    #[test]
    fn a_one_cell_running_bar_has_its_cap() {
        let app = app(vec![
            tool(0, ROOT),
            spawn(90_000, "r", ROOT),
            tool(100_000, "r"),
        ]);
        let axis = Axis::new(T0, T0 + 100_000, &[], 10);
        let r = &app.world.agents["r"];
        let bar = axis.bar(r.spawned_ts, T0 + 100_000);
        assert_eq!((bar.c0, bar.c1, bar.brief), (9, 10, false));
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 1));
        let row = Row { agent: r, depth: 1 };
        draw_bar(&mut buf, 0, 0, &app.world, &row, &axis, false);
        assert_eq!(buf[(9, 0)].symbol(), "▶");
    }

    #[test]
    fn activity_out_of_time_order_is_never_inside_a_cut() {
        let mut app = app(vec![
            tool(0, ROOT),
            tool(60_000, ROOT),
            tool(100 * MIN, ROOT),
            tool(101 * MIN, ROOT),
            spawn(50 * MIN, "x", ROOT),
            tool(50 * MIN + 30_000, "x"),
            finish(51 * MIN, "x", true),
        ]);
        let (start, now) = span(app.applied(), &app.world);
        let at = T0 + 50 * MIN + 30_000;
        let quiet = quiet(app.applied(), &app.world, start, now);
        assert!(quiet.iter().all(|q| at < q.0 || at > q.1), "{quiet:?}");
        let axis = axis_of(&app, 80);
        assert_eq!(axis.gaps().count(), 2, "{:?}", axis.segs);
        let x = bar_of(&app, &axis, "x");
        assert!(
            (x.c0..x.c1).all(|c| !axis.is_gap(c)),
            "{x:?} {:?}",
            axis.segs
        );
        frame(&mut app, 140, 40);
        // A bar never runs past the replay position.
        let x = &app.world.agents["x"];
        assert_eq!(
            runs(x, start, T0 + 50 * MIN + 10_000).last().unwrap().1,
            T0 + 50 * MIN + 10_000
        );
    }

    #[test]
    fn each_piece_between_cuts_gets_its_own_ticks() {
        // 11 minutes, a two-hour cut, 21 minutes, another, then 23. The
        // middle piece holds no multiple of the tick spacing a label fits at.
        let quiet = [
            (T0 + 11 * MIN, T0 + 131 * MIN),
            (T0 + 152 * MIN, T0 + 272 * MIN),
        ];
        let axis = Axis::new(T0, T0 + 295 * MIN, &quiet, 60);
        let pieces: Vec<&Seg> = axis.segs.iter().filter(|s| !s.gap).collect();
        assert_eq!(
            pieces.iter().map(|s| s.cols).collect::<Vec<_>>(),
            [12, 22, 24]
        );
        let row: Vec<char> = axis_row(&axis).iter().map(|c| c.0).collect();
        for s in pieces {
            let ticks = row[s.c0..s.c0 + s.cols]
                .iter()
                .filter(|c| **c == '┬')
                .count();
            assert!(ticks >= 1, "{s:?}: {}", row.iter().collect::<String>());
        }
    }

    #[test]
    fn a_cap_at_a_cut_is_still_drawn() {
        let mut app = app(vec![
            tool(0, ROOT),
            spawn(1_000, "f", ROOT),
            tool(60_000, ROOT),
            finish(120 * MIN, "f", false),
            tool(121 * MIN, ROOT),
        ]);
        let axis = axis_of(&app, 60);
        let (col, _) = axis.gaps().next().expect("a cut");
        assert_eq!(bar_of(&app, &axis, "f").c1, col + 1);
        let text = frame(&mut app, 140, 40);
        assert!(chart(&text, "└ type-f", 32).contains('✖'), "{text}");
    }

    #[test]
    fn idle_agents_count_up_to_their_last_activity() {
        let mut app = app(vec![
            spawn(0, "a", ROOT),
            tool(MIN, "a"),
            spawn(60 * MIN, "b", ROOT),
            tool(61 * MIN, "b"),
            spawn(120 * MIN, "c", ROOT),
            tool(121 * MIN, "c"),
        ]);
        let (start, now) = span(app.applied(), &app.world);
        assert!(app.world.is_idle(&app.world.agents["a"]));
        assert_eq!(peak_parallel(&app.world, start, now), 1);
        assert_eq!(ran(&app.world, &app.world.agents["a"], start, now), MIN);
        let text = frame(&mut app, 140, 40);
        assert!(text.contains("peak active subagents: 1"), "{text}");
        let row = line(&text, "└ type-a");
        assert!(row.contains("01:00") && row.contains('░'), "{text}");
    }

    #[test]
    fn a_narrow_title_gives_the_short_peak() {
        let axis = Axis::new(T0, T0 + MIN, &[], 40);
        let text = |room| -> String {
            title_parts(room, &axis, 3, None)
                .iter()
                .map(|(_, s)| s.content.to_string())
                .collect()
        };
        assert!(text(80).contains("peak active subagents: 3"));
        assert!(text(20).contains(" peak 3 subagents "), "{}", text(20));
    }

    #[test]
    fn one_instant_seen_later_has_a_plain_axis() {
        let mut app = app(vec![tool(0, ROOT)]);
        app.world.now_ts = T0 + 30 * MIN;
        let axis = axis_of(&app, 58);
        assert_eq!(axis.gaps().count(), 0);
        let text = frame(&mut app, 140, 40);
        let head = line(&text, "AGENT  ");
        assert_eq!(head.matches("┬30:00").count(), 0, "{text}");
        assert!(
            head.contains("┬00:00") && head.matches('┬').count() >= 3,
            "{text}"
        );
        let main = chart(&text, " MAIN", 32);
        assert!(main.starts_with('█') && main.contains("░░░"), "{text}");
    }

    #[test]
    fn rows_deeper_than_the_indent_give_their_depth() {
        let mut events = vec![spawn(0, "d1", ROOT)];
        events.extend((2..=7).map(|d| spawn(d * 1_000, &format!("d{d}"), &format!("d{}", d - 1))));
        let mut app = app(events);
        let text = frame(&mut app, 200, 60);
        let mut prefixes = Vec::new();
        for d in 1..=7 {
            let row = line(&text, &format!("type-d{d} · task"));
            let at = row.find("type-").unwrap();
            prefixes.push(row[..at].to_string());
        }
        prefixes.sort();
        prefixes.dedup();
        assert_eq!(prefixes.len(), 7, "{text}");
        assert!(
            line(&text, "type-d7 · task").contains("└7 type-d7"),
            "{text}"
        );
        assert!(
            line(&text, "type-d4 · task").contains("      └ type-d4"),
            "{text}"
        );
    }
}
