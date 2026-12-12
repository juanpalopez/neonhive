mod app;
mod caption;
mod claude;
mod codex;
mod compare;
mod demo;
mod event;
mod fx;
mod gantt;
mod health;
mod html;
mod picker;
mod pricing;
mod report;
mod state;
mod svg;
mod ui;
mod util;
mod watch;

use app::{App, Mode, Panel, SPEEDS};
use clap::{Parser, Subcommand};
use claude::{ClaudeSource, SessionInfo};
use event::Source;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    self as term_event, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::{DefaultTerminal, Terminal};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Watch AI agents and subagents interact in the terminal, live or as a replay.
///
/// Reads the session files that agent tools already write to your disk.
/// Supported today: Claude Code (~/.claude/projects) and OpenAI Codex CLI
/// ($CODEX_HOME/sessions, default ~/.codex/sessions). Read-only, no network.
#[derive(Parser)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Session transcript (.jsonl, or a Codex .jsonl.zst). Without it, a session list opens.
    session: Option<PathBuf>,
    /// Open the most recent session.
    #[arg(long)]
    latest: bool,
    /// Follow the session live, even if it looks finished.
    #[arg(long, conflicts_with = "replay")]
    live: bool,
    /// Replay the session from its start, even if it is still running.
    #[arg(long)]
    replay: bool,
    /// Replay speed multiplier: 1, 2, 4, 8, 16, 32, 64 or 128.
    #[arg(long, default_value_t = 8.0)]
    speed: f64,
    /// Play an endless synthetic swarm. Needs no sessions.
    #[arg(long, conflicts_with_all = ["session", "latest"])]
    demo: bool,
    /// Use the 256-color palette instead of 24-bit color.
    #[arg(long)]
    ansi256: bool,
    /// Print one frame as text after this many seconds of replay, then exit.
    /// With --svg and --to: where the exported animation starts.
    #[arg(long, visible_alias = "from", value_name = "SECONDS")]
    snapshot: Option<f64>,
    /// With --snapshot (or --from): write the frame to this SVG file instead
    /// of stdout.
    #[arg(long, value_name = "FILE")]
    svg: Option<PathBuf>,
    /// With --svg: number of frames in a looping animated SVG.
    #[arg(long, default_value_t = 1, requires = "svg", conflicts_with = "to")]
    frames: usize,
    /// With --svg and --from: export an animation up to this many seconds of
    /// replay.
    #[arg(long, value_name = "SECONDS")]
    to: Option<f64>,
    /// With --svg: frames per second of an animated SVG. Must divide 30: 1,
    /// 2, 3, 5, 6, 10, 15 or 30. Fewer frames make a smaller file.
    #[arg(long, default_value_t = 5, requires = "svg", value_parser = parse_fps)]
    fps: u32,
    /// Start with captions on: a plain-language line about each event.
    #[arg(long)]
    captions: bool,
    /// Start in the Gantt view: a bar per agent on a time axis, in place of
    /// the graph.
    #[arg(long)]
    gantt: bool,
    /// Start with the graph zoomed out: one-line nodes, every agent.
    #[arg(long)]
    zoom_out: bool,
    /// Frame size for --snapshot.
    #[arg(long, default_value = "140x40", value_name = "WxH")]
    size: String,
    /// JSON file of token prices (USD per million) that replace or extend the
    /// built-in table (Claude models only) used for cost estimates.
    #[arg(long, value_name = "FILE", global = true)]
    prices: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Print a summary of a session as Markdown or JSON, without opening the UI.
    Report {
        /// Session transcript (.jsonl, or a Codex .jsonl.zst). Defaults to the most
        /// recent session.
        session: Option<PathBuf>,
        /// Print JSON instead of Markdown.
        #[arg(long)]
        json: bool,
        /// Add the audit trail: commands run, paths read and written, URLs
        /// fetched and web searches, per agent. Off by default: a command
        /// can hold a secret, so read the section before sharing the report.
        #[arg(long)]
        audit: bool,
    },
    /// Write a session to one self-contained HTML file to open in a browser:
    /// totals, a chart of when each agent ran, the events and a panel per
    /// agent. No prompts; the page loads nothing from the network.
    Export {
        /// Session transcript (.jsonl, or a Codex .jsonl.zst). Defaults to the most
        /// recent session.
        session: Option<PathBuf>,
        /// The HTML file to write (must end in .html or .htm).
        #[arg(long, value_name = "FILE")]
        html: PathBuf,
        /// Add the audit trail as `report --audit` shows it: commands run,
        /// paths read and written, URLs fetched and web searches. Read it
        /// before sharing the file.
        #[arg(long)]
        audit: bool,
        /// Export the first 90 seconds of the synthetic demo instead of a
        /// session.
        #[arg(long, conflicts_with = "session")]
        demo: bool,
    },
    /// Print two sessions side by side as Markdown or JSON, with the difference
    /// (B minus A) in agents, tokens, estimated cost, duration, tool calls and
    /// error rate. For the same task run with two prompts or two models.
    Compare {
        /// The session to compare from (.jsonl, or a Codex .jsonl.zst).
        a: PathBuf,
        /// The session to compare with A. It may come from another agent tool.
        b: PathBuf,
        /// Print JSON instead of Markdown.
        #[arg(long)]
        json: bool,
    },
    /// Follow a session without a UI and print one line per alert: a failed
    /// agent, a looping, erroring or stalled one, a passed budget.
    Watch {
        /// Session transcript (.jsonl, or a Codex .jsonl.zst). Defaults to the most
        /// recent session.
        session: Option<PathBuf>,
        #[command(flatten)]
        opts: watch::Opts,
    },
}

/// Frame rates an animated SVG can have: frames are 1/30 s ticks apart, so
/// the rate must divide 30 for the loop to last exactly `--to` - `--from`.
const FPS: [u32; 8] = [1, 2, 3, 5, 6, 10, 15, 30];

/// Most frames one animated SVG may hold. At 140x40 the demo writes about
/// 11 KB a frame, so the limit is about 21 MB of SVG and 63 MB of memory.
const MAX_FRAMES: usize = 1_800;

fn parse_fps(s: &str) -> Result<u32, String> {
    match s.parse::<u32>() {
        Ok(n) if FPS.contains(&n) => Ok(n),
        _ => Err("must divide 30: one of 1, 2, 3, 5, 6, 10, 15, 30".into()),
    }
}

/// Checks between flags that clap cannot word well: each names the flag
/// that is missing.
fn check_args(args: &Args) -> Result<(), String> {
    if args.to.is_some() && (args.snapshot.is_none() || args.svg.is_none()) {
        return Err("--to needs --from SECONDS (where the animation starts) and --svg FILE".into());
    }
    if args.svg.is_some() && args.snapshot.is_none() {
        return Err("--svg needs --snapshot SECONDS (or --from SECONDS with --to)".into());
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if let Err(msg) = check_args(&args) {
        use clap::CommandFactory;
        Args::command()
            .error(clap::error::ErrorKind::MissingRequiredArgument, msg)
            .exit();
    }
    if let Some(file) = &args.prices {
        if let Err(e) = pricing::load(file) {
            if matches!(args.command, Some(Command::Watch { .. })) {
                eprintln!("error: {e:#}");
                std::process::exit(watch::EXIT_ERROR);
            }
            return Err(e);
        }
    }
    if let Some(Command::Watch { session, opts }) = &args.command {
        std::process::exit(watch_session(session.as_deref(), opts));
    }
    if let Some(Command::Report {
        session,
        json,
        audit,
    }) = &args.command
    {
        return report(session.as_deref(), *json, *audit);
    }
    if let Some(Command::Export {
        session,
        html,
        audit,
        demo,
    }) = &args.command
    {
        return export(session.as_deref(), *demo, html, *audit);
    }
    if let Some(Command::Compare { a, b, json }) = &args.command {
        return print(compare_text(a, b, *json, &all_sessions())?);
    }
    let colorterm = std::env::var("COLORTERM").unwrap_or_default();
    fx::set_truecolor(
        args.svg.is_some()
            || !args.ansi256 && (colorterm.contains("truecolor") || colorterm.contains("24bit")),
    );

    if let Some(secs) = args.snapshot {
        return snapshot(&args, secs);
    }
    let mut term = ratatui::init();
    let result = run(&mut term, &args);
    ratatui::restore();
    result
}

/// Sessions of every supported agent tool, most recent first.
fn all_sessions() -> Vec<SessionInfo> {
    let mut sessions = claude::sessions();
    sessions.extend(codex::sessions());
    sessions.sort_by_key(|s| std::cmp::Reverse(s.mtime_ms));
    sessions
}

/// The adapter for a session file, chosen by its name or first line.
fn source(path: &Path) -> Box<dyn Source> {
    if codex::is_rollout(path) {
        Box::new(codex::CodexSource::open(path))
    } else {
        Box::new(ClaudeSource::open(path))
    }
}

fn open(path: &Path, info: Option<&SessionInfo>, args: &Args) -> App {
    let recent = info.is_some_and(|s| util::now_ms() - s.mtime_ms < picker::LIVE_WINDOW_MS);
    let mode = if args.replay {
        Mode::Replay
    } else if args.live || recent {
        Mode::Live
    } else {
        Mode::Replay
    };
    let project = info
        .map(|s| s.project.clone())
        .unwrap_or_else(|| "session".into());
    let title = match info {
        Some(s) if !s.title.is_empty() => format!("{} // {}", s.project, s.title),
        Some(s) => s.project.clone(),
        None => path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let mut app = App::new(source(path), mode, &project, &title);
    app.captions = args.captions;
    app.gantt.on = args.gantt;
    app.zoom(args.zoom_out);
    app.speed_idx = SPEEDS
        .iter()
        .position(|s| *s >= args.speed)
        .unwrap_or(SPEEDS.len() - 1);
    app
}

/// Sessions `report` looks at, newest first, for one with events when no
/// file is given.
const REPORT_SCAN: usize = 20;

/// Prints a session report to stdout. No UI, no animation.
fn report(session: Option<&Path>, json: bool, audit: bool) -> anyhow::Result<()> {
    let (title, events) = load_session(session, "report")?;
    let mut world = state::World::new(&title);
    report::load(&mut world, &events);
    let text = match (json, audit) {
        (true, false) => report::json(&world),
        (true, true) => report::json_with(&world, true),
        (false, false) => report::markdown(&world),
        (false, true) => report::markdown_with(&world, true),
    };
    print(text)
}

/// The title and events of the session `report` and `export` work on: the
/// file named, or the newest session with events. `command` names the
/// subcommand in the error that suggests passing a file.
fn load_session(
    session: Option<&Path>,
    command: &str,
) -> anyhow::Result<(String, Vec<event::Event>)> {
    let sessions = all_sessions();
    // A one-shot read: the file is taken as complete, last line included.
    let read = |p: &Path| source(p).poll_to_end();
    let (path, info, events) = match session {
        Some(p) => named_session(p, &sessions)?,
        None => {
            anyhow::ensure!(
                !sessions.is_empty(),
                "no Claude Code or Codex sessions found"
            );
            // The newest session may have just been created and hold nothing
            // yet; take the newest one with events, looking at a bounded
            // number so a directory of empty files is not read in full.
            sessions
                .iter()
                .take(REPORT_SCAN)
                .find_map(|s| {
                    let events = read(&s.path);
                    (!events.is_empty()).then(|| (s.path.clone(), Some(s), events))
                })
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "none of the {} most recent sessions has any events yet; \
                         pass a session file: neonhive {command} PATH",
                        sessions.len().min(REPORT_SCAN)
                    )
                })?
        }
    };
    Ok((report_title(&path, info), events))
}

/// How much of the demo `export --demo` writes.
const EXPORT_DEMO_SECS: u32 = 90;

/// Writes a session to one HTML file (`neonhive export --html FILE`).
fn export(session: Option<&Path>, demo: bool, html: &Path, audit: bool) -> anyhow::Result<()> {
    check_export_path(html)?;
    let (title, events) = if demo {
        (
            "demo // synthetic agent swarm".to_string(),
            demo::fixed(7, EXPORT_DEMO_SECS),
        )
    } else {
        load_session(session, "export --html FILE")?
    };
    let bytes = write_export(html, &title, &events, audit)?;
    eprintln!(
        "wrote {} ({bytes} bytes). Open it in a browser; it loads nothing from the network.",
        html.display()
    );
    if audit && !demo {
        eprintln!(
            "It includes the audit trail (commands, paths, URLs), which can hold \
             secrets or private paths: read it before you share the file."
        );
    } else if !demo {
        eprintln!(
            "It holds agent names, tool names, times, tokens and costs, never prompts \
             or output; names can still mention files or tasks, so look before you share it."
        );
    }
    Ok(())
}

/// Folds `events` into a world titled `title` the way `report` does and
/// writes its page to `html`, after [`check_export_path`]. Returns the
/// number of bytes written.
fn write_export(
    html: &Path,
    title: &str,
    events: &[event::Event],
    audit: bool,
) -> anyhow::Result<usize> {
    check_export_path(html)?;
    let mut world = state::World::new(title);
    report::load(&mut world, events);
    let page = html::render(&world, events, audit);
    replace_file(html, page.as_bytes())
        .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", html.display()))?;
    Ok(page.len())
}

/// Writes `bytes` to `path` without ever truncating an existing file in
/// place: they go to a new temporary file in the same directory, which is
/// then renamed over `path`. A rename replaces a symlink itself and never
/// follows it, so even a link that appears after [`check_export_path`] cannot
/// send the write to another file. The temporary file is removed on error.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    // `create_new` fails on any existing entry, a symlink included.
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.flush()))
        .and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Refuses an output path that could be a session transcript: the name must
/// end in `.html` or `.htm`, it must not be a symlink (whatever it points
/// to, or does not point to yet), and an existing file there must not be one
/// that an adapter reads events from. Writing a session file is never
/// allowed (see SECURITY.md).
fn check_export_path(path: &Path) -> anyhow::Result<()> {
    let html = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    anyhow::ensure!(
        html,
        "the output file must end in .html or .htm: {}",
        path.display()
    );
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        anyhow::ensure!(
            !meta.file_type().is_symlink(),
            "{} is a symlink; refusing to write through it",
            path.display()
        );
        anyhow::ensure!(!meta.is_dir(), "{} is a directory", path.display());
        anyhow::ensure!(meta.is_file(), "{} is not a regular file", path.display());
    }
    if path.is_file() {
        anyhow::ensure!(
            source(path).poll_to_end().is_empty(),
            "{} looks like a session transcript; refusing to write over it",
            path.display()
        );
    }
    Ok(())
}

/// Writes a report to stdout, ending in a newline.
fn print(mut text: String) -> anyhow::Result<()> {
    if !text.ends_with('\n') {
        text.push('\n');
    }
    // A reader that closes the pipe early (`| head`) is not an error.
    match std::io::Write::write_all(&mut std::io::stdout().lock(), text.as_bytes()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

/// Reads a session file named on the command line in one go, with its entry
/// in the session list when it has one. A file with no events is an error.
fn named_session<'a>(
    p: &Path,
    sessions: &'a [SessionInfo],
) -> anyhow::Result<(PathBuf, Option<&'a SessionInfo>, Vec<event::Event>)> {
    anyhow::ensure!(p.is_file(), "no such session file: {}", p.display());
    let p = p.canonicalize()?;
    let info = sessions.iter().find(|s| s.path == p);
    // A one-shot read: the file is taken as complete, last line included.
    let events = source(&p).poll_to_end();
    // An empty, unreadable or foreign file would otherwise print a
    // report of nothing and look like a success.
    anyhow::ensure!(
        !events.is_empty(),
        "no session events in {}: the file is empty, not a Claude Code or Codex \
         transcript, unreadable (a corrupt .zst, for example), or a session with \
         no prompt or reply yet",
        p.display()
    );
    Ok((p, info, events))
}

/// The title a report gives a session: project and generated title from the
/// session list, or the file name for a file that is not in it.
fn report_title(path: &Path, info: Option<&SessionInfo>) -> String {
    match info {
        Some(s) if !s.title.is_empty() => format!("{} // {}", s.project, s.title),
        Some(s) => s.project.clone(),
        None => path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// The text of `neonhive compare A B`: each file is read and summarized the
/// way `report` does it, by whichever adapter recognises it, then the two
/// summaries are compared. Either file missing or without events is an error.
/// `sessions` is the session list, which gives a listed file its title.
fn compare_text(
    a: &Path,
    b: &Path,
    json: bool,
    sessions: &[SessionInfo],
) -> anyhow::Result<String> {
    let summary = |p: &Path| -> anyhow::Result<report::Summary> {
        let (path, info, events) = named_session(p, sessions)?;
        let mut world = state::World::new(&report_title(&path, info));
        report::load(&mut world, &events);
        Ok(report::summary(&world))
    };
    let (a, b) = (summary(a)?, summary(b)?);
    Ok(if json {
        compare::json(&a, &b)
    } else {
        compare::markdown(&a, &b)
    })
}

/// Runs `neonhive watch` and returns the process exit code.
fn watch_session(session: Option<&Path>, opts: &watch::Opts) -> i32 {
    match watch_loop(session, opts) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            watch::EXIT_ERROR
        }
    }
}

fn watch_loop(session: Option<&Path>, opts: &watch::Opts) -> anyhow::Result<i32> {
    use std::io::Write;
    let sessions = all_sessions();
    let (path, info) = match session {
        Some(p) => {
            anyhow::ensure!(p.is_file(), "no such session file: {}", p.display());
            let p = p.canonicalize()?;
            let info = sessions.iter().find(|s| s.path == p);
            (p, info)
        }
        None => {
            let first = sessions
                .first()
                .ok_or_else(|| anyhow::anyhow!("no Claude Code or Codex sessions found"))?;
            (first.path.clone(), Some(first))
        }
    };
    let title = match info {
        Some(s) => s.project.clone(),
        None => path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    let mut world = state::World::new(&title);
    let mut watcher = watch::Watcher::new(opts.max_tokens, opts.max_cost);
    let mut source = source(&path);
    let mut idle = watch::Idle::new(opts.idle_exit, util::now_ms());
    let mut fired = false;
    let mut out = std::io::stdout().lock();
    loop {
        // `--once` is a one-shot read like `report`, so the last line counts
        // even without a newline; a live watch holds it back until complete.
        let events = if opts.once {
            source.poll_to_end()
        } else {
            source.poll()
        };
        let clock = (!opts.once).then(util::now_ms);
        let mut closed = false;
        for alert in watcher.poll(&mut world, &events, clock) {
            fired |= alert.kind.is_problem();
            // A reader that closes the pipe early (`| head`) ends the watch.
            let wrote = writeln!(out, "{}", alert.render(opts.json)).and_then(|()| out.flush());
            match wrote {
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => closed = true,
                Err(e) => return Err(e.into()),
                Ok(()) => {}
            }
        }
        if opts.once || closed {
            break;
        }
        // The first poll returns the history, which counts as activity.
        idle.note(events.len(), util::now_ms());
        if idle.expired(util::now_ms()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(opts.interval));
    }
    Ok(if fired {
        watch::EXIT_ALERTS
    } else {
        watch::EXIT_OK
    })
}

fn demo() -> App {
    let source = Box::new(demo::DemoSource::new(7));
    let mut app = App::new(source, Mode::Live, "demo", "demo // synthetic agent swarm");
    // The demo is scripted, so it can pause and step like a replay.
    app.pausable = true;
    app
}

fn run(term: &mut DefaultTerminal, args: &Args) -> anyhow::Result<()> {
    if args.demo {
        let mut app = demo();
        app.captions = args.captions;
        app.gantt.on = args.gantt;
        app.zoom(args.zoom_out);
        view(term, app)?;
        return Ok(());
    }
    let sessions = all_sessions();
    let find = |path: &Path| sessions.iter().find(|s| s.path == path);

    if let Some(path) = &args.session {
        anyhow::ensure!(path.is_file(), "no such session file: {}", path.display());
        let path = path.canonicalize()?;
        view(term, open(&path, find(&path), args))?;
        return Ok(());
    }
    if args.latest {
        let first = sessions
            .first()
            .ok_or_else(|| anyhow::anyhow!("no Claude Code or Codex sessions found"))?;
        view(term, open(&first.path, Some(first), args))?;
        return Ok(());
    }
    let mut at = 0;
    while let Some(i) = picker::pick(term, &sessions, at)? {
        at = i;
        if !view(term, open(&sessions[i].path, Some(&sessions[i]), args))? {
            break;
        }
    }
    Ok(())
}

/// Runs the viewer. Returns true to go back to the session list.
fn view(term: &mut DefaultTerminal, mut app: App) -> anyhow::Result<bool> {
    let mut last = Instant::now();
    loop {
        let dt = last.elapsed().as_secs_f64();
        last = Instant::now();
        app.tick(dt.min(0.25));
        term.draw(|f| ui::draw(f, &mut app))?;

        if !term_event::poll(Duration::from_millis(33))? {
            continue;
        }
        let Event::Key(key) = term_event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match handle_key(&mut app, key) {
            Flow::Stay => {}
            Flow::Back => return Ok(true),
            Flow::Quit => return Ok(false),
        }
    }
}

/// What the viewer does after a key.
#[derive(Debug, PartialEq)]
enum Flow {
    Stay,
    /// Back to the session list.
    Back,
    Quit,
}

/// Maps one key press to an app change. No terminal needed, so tests can
/// drive it. Arrows, `j`/`k` and page keys act on the focused panel: they
/// select agents in the graph and roster and scroll the stream and inspector.
fn handle_key(app: &mut App, key: KeyEvent) -> Flow {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && key.code == KeyCode::Char('c') {
        return Flow::Quit;
    }
    if app.panes.input {
        // The query line takes every key, so typing `q` does not quit.
        match key.code {
            KeyCode::Esc => app.search_clear(),
            KeyCode::Enter => app.search_confirm(),
            KeyCode::Backspace => {
                app.panes.query.pop();
            }
            KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                app.panes.query.push(c);
            }
            _ => {}
        }
        return Flow::Stay;
    }
    let focus = app.panes.focus;
    // Move the focused panel by `rows`: change the selection or scroll.
    let mv = |app: &mut App, rows: i64| match focus {
        Panel::Stream => app.scroll_stream(rows),
        Panel::Inspector => app.scroll_inspector(rows),
        Panel::Graph | Panel::Roster => app.select(rows.clamp(-10, 10) as i32),
    };
    let page = match focus {
        Panel::Stream => app.stream_page(),
        Panel::Inspector => app.panes.inspect_rows.saturating_sub(1).max(1) as i64,
        _ => 10,
    };
    match key.code {
        KeyCode::Char('q') => return Flow::Quit,
        // Esc unwinds one layer at a time: help, full size, search, then back.
        KeyCode::Esc | KeyCode::Backspace => {
            if app.help {
                app.help = false;
            } else if app.panes.maximised {
                app.panes.maximised = false;
            } else if !app.panes.query.is_empty() {
                app.search_clear();
            } else {
                return Flow::Back;
            }
        }
        KeyCode::Char('?' | 'h') => app.help = !app.help,
        KeyCode::Tab => app.cycle_focus(1),
        KeyCode::BackTab => app.cycle_focus(-1),
        KeyCode::Char('z') => app.panes.maximised = !app.panes.maximised,
        KeyCode::Char('[') => app.resize_stream(-1),
        KeyCode::Char(']') => app.resize_stream(1),
        KeyCode::Char('<') => app.resize_side(-2),
        KeyCode::Char('>') => app.resize_side(2),
        KeyCode::Up | KeyCode::Char('k') => mv(app, -1),
        KeyCode::Down | KeyCode::Char('j') => mv(app, 1),
        KeyCode::PageUp => mv(app, -page),
        KeyCode::PageDown => mv(app, page),
        // Ends of the stream, or of the inspector when that has focus.
        KeyCode::Home | KeyCode::Char('g') if focus == Panel::Inspector => {
            app.scroll_inspector(i64::MIN);
        }
        KeyCode::End | KeyCode::Char('G') if focus == Panel::Inspector => {
            app.scroll_inspector(i64::MAX);
        }
        KeyCode::Home | KeyCode::Char('g') => app.stream_top(),
        KeyCode::End | KeyCode::Char('G') => app.stream_tail(),
        KeyCode::Char('/') => app.search_open(),
        KeyCode::Char('n') => app.search_step(true),
        KeyCode::Char('N') => app.search_step(false),
        KeyCode::Char('&') => app.panes.filter = !app.panes.filter,
        KeyCode::Char('f') => app.follow = !app.follow,
        KeyCode::Char('c') => app.cost_view = !app.cost_view,
        KeyCode::Char('t') => app.gantt.on = !app.gantt.on,
        KeyCode::Char(' ') => app.toggle_pause(),
        KeyCode::Char('.') => {
            app.step_forward();
        }
        KeyCode::Char(',') => {
            app.step_back();
        }
        KeyCode::Char('{') => {
            app.jump(-1);
        }
        KeyCode::Char('}') => {
            app.jump(1);
        }
        KeyCode::Char('x') => {
            app.jump_error(1);
        }
        KeyCode::Char('X') => {
            app.jump_error(-1);
        }
        KeyCode::Char('e') => app.captions = !app.captions,
        // Graph zoom and pan, whichever panel has focus.
        KeyCode::Char('o') => app.zoom(true),
        KeyCode::Char('i') => app.zoom(false),
        KeyCode::Char('w') => app.pan(0, -1),
        KeyCode::Char('s') => app.pan(0, 1),
        KeyCode::Char('a') => app.pan(-1, 0),
        KeyCode::Char('d') => app.pan(1, 0),
        KeyCode::Char('+' | '=') => {
            app.speed_idx = (app.speed_idx + 1).min(SPEEDS.len() - 1);
        }
        KeyCode::Char('-') => app.speed_idx = app.speed_idx.saturating_sub(1),
        KeyCode::Char('r') => app.restart(),
        KeyCode::Char('l') => app.jump_to_end(),
        _ => {}
    }
    Flow::Stay
}

/// The warning printed before an SVG export, or None when there is nothing
/// to warn about. The demo is synthetic; a real session is not.
fn export_warning(args: &Args) -> Option<String> {
    let file = args.svg.as_ref()?;
    if args.demo {
        return None;
    }
    Some(format!(
        "warning: {} is drawn from a real session and can contain private prompts, \
         code and file paths from it. Read it before you share it.",
        file.display()
    ))
}

/// Number of frames to export: `--frames`, or enough to cover `--from` to
/// `--to` at `--fps`. Refuses more than `MAX_FRAMES`.
fn frame_count(args: &Args, from: f64) -> anyhow::Result<usize> {
    let n = match args.to {
        None => args.frames.max(1),
        Some(to) => {
            anyhow::ensure!(to > from, "--to must be later than --from");
            (((to - from) * args.fps as f64).round() as usize).max(1)
        }
    };
    anyhow::ensure!(
        n <= MAX_FRAMES,
        "{n} frames is more than the limit of {MAX_FRAMES} for one SVG; \
         export a shorter range or a lower --fps (at {} fps the limit is {} s)",
        args.fps,
        MAX_FRAMES / args.fps as usize
    );
    Ok(n)
}

/// 1/30 s ticks between two exported frames.
fn ticks_per_frame(fps: u32) -> usize {
    (30 / fps.max(1)).max(1) as usize
}

/// Headless render of one frame, for tests, screenshots and bug reports.
fn snapshot(args: &Args, secs: f64) -> anyhow::Result<()> {
    let (w, h) = args
        .size
        .split_once('x')
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .ok_or_else(|| anyhow::anyhow!("--size must look like 140x40"))?;
    let frames = frame_count(args, secs)?;
    let mut app = if args.demo {
        demo()
    } else {
        let path = args
            .session
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("--snapshot needs a session file or --demo"))?;
        anyhow::ensure!(path.is_file(), "no such session file: {}", path.display());
        open(path, None, args)
    };
    app.captions = args.captions;
    app.gantt.on = args.gantt;
    app.zoom(args.zoom_out);
    if let Some(warning) = export_warning(args) {
        eprintln!("{warning}");
    }
    let mut term = Terminal::new(TestBackend::new(w, h))?;
    term.draw(|f| ui::draw(f, &mut app))?; // sizes the graph before layout
    let ticks = (secs * 30.0).ceil() as usize;
    for _ in 0..ticks.max(1) {
        app.tick(1.0 / 30.0);
    }
    term.draw(|f| ui::draw(f, &mut app))?;
    if let Some(file) = &args.svg {
        // Frames are captured 1/fps s apart (in 1/30 s ticks) and loop at
        // the same rate, so the animation plays in replay time. Each frame
        // is cut into runs as it is captured; no buffer is kept.
        let per = ticks_per_frame(args.fps);
        let mut anim = svg::Animation::new();
        anim.push(term.backend().buffer());
        for _ in 1..frames {
            for _ in 0..per {
                app.tick(1.0 / 30.0);
            }
            term.draw(|f| ui::draw(f, &mut app))?;
            anim.push(term.backend().buffer());
        }
        std::fs::write(file, anim.finish(args.fps as f32))?;
        return Ok(());
    }
    let buf = term.backend().buffer();
    for y in 0..h {
        let row: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
        println!("{}", row.trim_end());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo_app() -> App {
        let mut app = App::new(
            Box::new(demo::DemoSource::new(3)),
            Mode::Live,
            "demo",
            "demo",
        );
        for _ in 0..900 {
            app.tick(1.0 / 30.0);
        }
        assert!(app.world.log.len() > 40, "demo should have logged lines");
        app
    }

    fn press(app: &mut App, code: KeyCode) -> Flow {
        handle_key(app, KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(app: &mut App, s: &str) {
        for c in s.chars() {
            assert_eq!(press(app, KeyCode::Char(c)), Flow::Stay);
        }
    }

    /// Text of the bottom line the stream shows.
    fn bottom_text(app: &App) -> String {
        let list = app.stream_list();
        let b = app.stream_bottom(&list).unwrap();
        app.world.log[list[b]].text.clone()
    }

    #[test]
    fn tab_cycles_focus_and_skips_hidden_panels() {
        let mut app = demo_app();
        assert_eq!(app.panes.focus, Panel::Graph);
        let order = [Panel::Inspector, Panel::Roster, Panel::Stream, Panel::Graph];
        for want in order {
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.panes.focus, want);
        }
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.panes.focus, Panel::Stream);
        // Narrow terminal: no side column, so only graph and stream.
        app.panes.side_shown = false;
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.panes.focus, Panel::Graph);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.panes.focus, Panel::Stream);
        // Full size can show any panel.
        app.panes.maximised = true;
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.panes.focus, Panel::Inspector);
    }

    #[test]
    fn query_line_takes_every_key() {
        let mut app = demo_app();
        assert_eq!(press(&mut app, KeyCode::Char('/')), Flow::Stay);
        assert!(app.panes.input);
        assert_eq!(app.panes.focus, Panel::Stream);
        let (sel, follow, speed) = (app.selected, app.follow, app.speed_idx);
        typed(&mut app, "q?jkfcrlz+-n&G[<");
        assert_eq!(app.panes.query, "q?jkfcrlz+-n&G[<");
        assert!(!app.help && !app.panes.maximised && !app.panes.filter);
        assert_eq!(
            (app.selected, app.follow, app.speed_idx),
            (sel, follow, speed)
        );
        assert_eq!(press(&mut app, KeyCode::Backspace), Flow::Stay);
        assert_eq!(app.panes.query, "q?jkfcrlz+-n&G[");
        // Esc cancels and clears; it does not leave the view.
        assert_eq!(press(&mut app, KeyCode::Esc), Flow::Stay);
        assert!(!app.panes.input && app.panes.query.is_empty());
        // Ctrl-C still quits from the query line.
        press(&mut app, KeyCode::Char('/'));
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(handle_key(&mut app, ctrl_c), Flow::Quit);
        assert_eq!(press(&mut app, KeyCode::Esc), Flow::Stay);
        assert_eq!(press(&mut app, KeyCode::Char('q')), Flow::Quit);
    }

    #[test]
    fn esc_unwinds_one_layer_at_a_time() {
        let mut app = demo_app();
        press(&mut app, KeyCode::Char('z'));
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "read");
        // Esc on the open query line drops only the query.
        press(&mut app, KeyCode::Esc);
        assert!(!app.panes.input && app.panes.query.is_empty() && app.panes.maximised);
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "read");
        press(&mut app, KeyCode::Enter);
        assert!(!app.panes.input);
        assert_eq!(app.panes.query, "read");
        app.help = true;
        let steps: [fn(&App) -> bool; 3] = [
            |a| !a.help && a.panes.maximised,
            |a| !a.panes.maximised && a.panes.query == "read",
            |a| a.panes.query.is_empty(),
        ];
        for done in steps {
            assert_eq!(press(&mut app, KeyCode::Esc), Flow::Stay);
            assert!(done(&app));
        }
        assert_eq!(press(&mut app, KeyCode::Esc), Flow::Back);
        assert_eq!(press(&mut app, KeyCode::Backspace), Flow::Back);
    }

    #[test]
    fn arrows_act_on_the_focused_panel() {
        let mut app = demo_app();
        app.follow = true;
        let sel = app.selected;
        press(&mut app, KeyCode::Up);
        assert_eq!(app.selected, sel.saturating_sub(1));
        assert!(!app.follow);
        // Stream: scrolls, selection stays.
        app.panes.focus = Panel::Stream;
        let sel = app.selected;
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.selected, sel);
        assert!(app.panes.anchor.is_some());
        // Inspector: scrolls within what the renderer measured.
        app.panes.focus = Panel::Inspector;
        app.panes.inspect_max = 5;
        app.panes.inspect_rows = 3;
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panes.inspect_scroll, 1);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.panes.inspect_scroll, 3);
        press(&mut app, KeyCode::End);
        assert_eq!(app.panes.inspect_scroll, 5);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panes.inspect_scroll, 5);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.panes.inspect_scroll, 0);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.panes.inspect_scroll, 0);
        assert_eq!(app.selected, sel);
    }

    #[test]
    fn stream_scroll_is_clamped_at_both_ends() {
        let mut app = demo_app();
        app.panes.focus = Panel::Stream;
        let rows = app.panes.stream_rows;
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panes.anchor, None, "already at the tail");
        press(&mut app, KeyCode::Char('g'));
        let list = app.stream_list();
        assert_eq!(
            app.stream_bottom(&list),
            Some(rows - 1),
            "top fills the panel"
        );
        for _ in 0..3 {
            press(&mut app, KeyCode::Up);
            press(&mut app, KeyCode::PageUp);
        }
        assert_eq!(app.stream_bottom(&list), Some(rows - 1));
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.stream_bottom(&list), Some(rows - 1 + rows - 1));
        press(&mut app, KeyCode::End);
        assert_eq!(app.panes.anchor, None);
        // Scrolling down to the newest line follows again.
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up);
        assert!(app.panes.anchor.is_some());
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panes.anchor, None);
    }

    #[test]
    fn scrolled_back_stream_pauses_and_counts_new_lines() {
        let mut app = demo_app();
        app.panes.focus = Panel::Stream;
        press(&mut app, KeyCode::PageUp);
        let seen = bottom_text(&app);
        let anchor = app.panes.anchor;
        assert!(anchor.is_some());
        assert_eq!(app.new_lines(), 0);
        let before = app.world.log_seq;
        for _ in 0..300 {
            app.tick(1.0 / 30.0);
        }
        assert!(app.world.log_seq > before, "demo keeps logging");
        assert_eq!(app.panes.anchor, anchor, "paused view does not move");
        assert_eq!(bottom_text(&app), seen);
        assert_eq!(app.new_lines(), app.world.log_seq - before);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.panes.anchor, None);
        assert_eq!(app.new_lines(), 0);
    }

    #[test]
    fn restart_and_jump_to_end_drop_the_scroll_position() {
        let mut app = App::new(Box::new(demo::DemoSource::new(4)), Mode::Replay, "d", "d");
        for _ in 0..1800 {
            app.tick(1.0 / 30.0);
        }
        app.panes.focus = Panel::Stream;
        press(&mut app, KeyCode::Char('g'));
        assert!(app.panes.anchor.is_some());
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.panes.anchor, None);
        assert_eq!(app.new_lines(), 0);
        for _ in 0..600 {
            app.tick(1.0 / 30.0);
        }
        press(&mut app, KeyCode::PageUp);
        assert!(app.panes.anchor.is_some());
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.panes.anchor, None);
        // Still scrollable afterwards, with no stale offset.
        press(&mut app, KeyCode::Char('k'));
        let list = app.stream_list();
        assert_eq!(app.stream_bottom(&list), Some(list.len() - 2));
    }

    #[test]
    fn n_and_shift_n_walk_matches_and_wrap() {
        let mut app = demo_app();
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "READ");
        press(&mut app, KeyCode::Enter);
        let matches = app.matches();
        assert!(matches.len() >= 2, "demo reads files");
        let no = |app: &App, k: usize| app.log_no(matches[k]);
        let last = matches.len() - 1;
        assert_eq!(
            app.panes.current,
            Some(no(&app, last)),
            "enter: newest match"
        );
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.panes.current, Some(no(&app, last - 1)));
        press(&mut app, KeyCode::Char('N'));
        press(&mut app, KeyCode::Char('N'));
        assert_eq!(app.panes.current, Some(no(&app, 0)), "wraps to the oldest");
        // The match is on screen.
        let list = app.stream_list();
        let b = app.stream_bottom(&list).unwrap();
        let pos = list.iter().position(|&i| i == matches[0]).unwrap();
        assert!(pos <= b && pos + app.panes.stream_rows > b);
        // Grep mode lists only the matches.
        press(&mut app, KeyCode::Char('&'));
        assert!(app.filtering());
        assert_eq!(app.stream_list(), matches);
        // No match: nothing current, and keys still do not panic.
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "zzz no such text");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.panes.current, None);
        assert!(app.stream_list().is_empty());
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Char('g'));
        press(&mut app, KeyCode::Char('n'));
    }

    fn args(line: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("neonhive").chain(line.iter().copied())).unwrap()
    }

    #[test]
    fn only_real_session_exports_warn() {
        let demo = args(&["--demo", "--snapshot", "5", "--svg", "x.svg"]);
        assert_eq!(export_warning(&demo), None);
        let text = args(&["s.jsonl", "--snapshot", "5"]);
        assert_eq!(export_warning(&text), None, "text goes to the terminal");
        let real = args(&["s.jsonl", "--from", "5", "--to", "9", "--svg", "x.svg"]);
        let w = export_warning(&real).expect("warns");
        assert!(w.contains("x.svg") && w.contains("private prompts"), "{w}");
    }

    #[test]
    fn range_export_frame_count() {
        let a = args(&["--demo", "--from", "30", "--to", "90", "--svg", "x.svg"]);
        assert_eq!(a.snapshot, Some(30.0));
        assert_eq!(frame_count(&a, 30.0).unwrap(), 300);
        let a = args(&[
            "--demo", "--from", "30", "--to", "90", "--svg", "x.svg", "--fps", "2",
        ]);
        assert_eq!(frame_count(&a, 30.0).unwrap(), 120);
        let a = args(&[
            "--demo",
            "--snapshot",
            "4",
            "--svg",
            "x.svg",
            "--frames",
            "30",
        ]);
        assert_eq!(frame_count(&a, 4.0).unwrap(), 30);
        let a = args(&["--demo", "--snapshot", "4", "--svg", "x.svg"]);
        assert_eq!(frame_count(&a, 4.0).unwrap(), 1);
        let back = args(&["--demo", "--from", "9", "--to", "3", "--svg", "x.svg"]);
        assert!(frame_count(&back, 9.0).is_err());
        let bad = [
            "--demo", "--from", "1", "--to", "3", "--svg", "x", "--frames", "4",
        ];
        assert!(Args::try_parse_from(std::iter::once("neonhive").chain(bad)).is_err());
        let fast = [
            "--demo", "--from", "1", "--to", "3", "--svg", "x", "--fps", "60",
        ];
        assert!(Args::try_parse_from(std::iter::once("neonhive").chain(fast)).is_err());
        assert!(args(&["--demo", "--captions"]).captions);
    }

    #[test]
    fn every_accepted_fps_loops_for_exactly_the_range() {
        for fps in FPS {
            let f = fps.to_string();
            let a = args(&[
                "--demo", "--from", "10", "--to", "20", "--svg", "x", "--fps", &f,
            ]);
            let frames = frame_count(&a, 10.0).unwrap();
            // Frames are ticks_per_frame 1/30 s ticks apart; the loop lasts
            // frames / fps.
            assert_eq!(frames * ticks_per_frame(fps), 10 * 30, "fps {fps}");
            assert_eq!(frames as f32 / fps as f32, 10.0, "fps {fps}");
        }
        for bad in ["0", "4", "7", "20", "25", "31", "x"] {
            let line = [
                "--demo", "--from", "1", "--to", "3", "--svg", "x", "--fps", bad,
            ];
            assert!(
                Args::try_parse_from(std::iter::once("neonhive").chain(line)).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn long_ranges_are_refused_with_the_limit() {
        let ok = args(&["--demo", "--from", "0", "--to", "360", "--svg", "x"]);
        assert_eq!(frame_count(&ok, 0.0).unwrap(), MAX_FRAMES);
        let long = args(&["--demo", "--from", "0", "--to", "600", "--svg", "x"]);
        let e = frame_count(&long, 0.0).unwrap_err().to_string();
        assert!(
            e.contains("1800") && e.contains("--fps") && e.contains("360 s"),
            "{e}"
        );
        let many = args(&[
            "--demo",
            "--snapshot",
            "1",
            "--svg",
            "x",
            "--frames",
            "5000",
        ]);
        assert!(frame_count(&many, 1.0).is_err());
    }

    #[test]
    fn missing_flags_are_named() {
        let e = check_args(&args(&["--demo", "--to", "9", "--svg", "x"])).unwrap_err();
        assert!(e.contains("--from"), "{e}");
        let e = check_args(&args(&["--demo", "--from", "1", "--to", "9"])).unwrap_err();
        assert!(e.contains("--svg"), "{e}");
        let e = check_args(&args(&["--demo", "--svg", "x"])).unwrap_err();
        assert!(e.contains("--snapshot"), "{e}");
        assert!(check_args(&args(&["--demo", "--from", "1", "--to", "9", "--svg", "x"])).is_ok());
        assert!(check_args(&args(&["--demo", "--snapshot", "1"])).is_ok());
        assert!(check_args(&args(&["--demo"])).is_ok());
    }

    #[test]
    fn export_never_writes_over_a_session_file() {
        let dir = Scratch::new("export");
        let line = r#"{"type":"user","timestamp":"2026-01-01T10:00:00.000Z","message":{"role":"user","content":"hi"}}"#;
        let session = dir.file("s.jsonl", &[line.to_string()]);
        let before = std::fs::read(&session).unwrap();
        let events = source(&session).poll_to_end();
        assert!(!events.is_empty());
        // Not an HTML name: a transcript, a compressed one, its meta file.
        for name in [
            "s.jsonl",
            "r.jsonl.zst",
            "a.meta.json",
            "page",
            "x.html.jsonl",
        ] {
            let path = dir.0.join(name);
            let e = write_export(&path, "t", &events, false).unwrap_err();
            assert!(e.to_string().contains(".html or .htm"), "{e}");
        }
        // A transcript that is named like a page, also through `export`.
        let disguised = dir.file("t.html", &[line.to_string()]);
        let e = write_export(&disguised, "t", &events, false).unwrap_err();
        assert!(e.to_string().contains("session transcript"), "{e}");
        let e = export(None, true, &disguised, false).unwrap_err();
        assert!(e.to_string().contains("session transcript"), "{e}");
        assert_eq!(std::fs::read(&disguised).unwrap(), before);
        assert_eq!(std::fs::read(&session).unwrap(), before);
        // A directory.
        let sub = dir.0.join("d.html");
        std::fs::create_dir_all(&sub).unwrap();
        assert!(export(None, true, &sub, false).is_err());
        // A real page is written, and written again over itself.
        let out = dir.0.join("Out.HTML");
        write_export(&out, "t", &events, false).unwrap();
        write_export(&out, "t", &events, true).unwrap();
        let page = std::fs::read_to_string(&out).unwrap();
        assert!(page.starts_with("<!DOCTYPE html>") && !page.contains("\"hi\""));
        assert_eq!(std::fs::read(&session).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn export_refuses_symlinks_and_replaces_pages_by_rename() {
        use std::os::unix::fs::symlink;
        let dir = Scratch::new("export-link");
        let events = demo::fixed(7, 10);
        // A bookkeeping file that no adapter reads events from: the old
        // check would have let a write through a link reach it.
        let target = dir.file("p.meta.json", &["{\"agentType\":\"x\"}".to_string()]);
        let before = std::fs::read(&target).unwrap();
        let link = dir.0.join("meta.html");
        symlink(&target, &link).unwrap();
        for audit in [false, true] {
            let e = write_export(&link, "t", &events, audit).unwrap_err();
            assert!(e.to_string().contains("symlink"), "{e}");
            let e = export(None, true, &link, audit).unwrap_err();
            assert!(e.to_string().contains("symlink"), "{e}");
        }
        assert_eq!(std::fs::read(&target).unwrap(), before);
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        // A link to a directory, and a link that points at nothing yet.
        let to_dir = dir.0.join("dirlink.html");
        symlink(&dir.0, &to_dir).unwrap();
        assert!(write_export(&to_dir, "t", &events, false).is_err());
        let ghost = dir.0.join("ghost.jsonl");
        let dangling = dir.0.join("dangling.html");
        symlink(&ghost, &dangling).unwrap();
        let e = write_export(&dangling, "t", &events, false).unwrap_err();
        assert!(e.to_string().contains("symlink"), "{e}");
        assert!(!ghost.exists(), "the link target was created");
        // An existing page is replaced, as a new file, with no temporary
        // file left behind.
        let out = dir.file("old.html", &["<p>old</p>".to_string()]);
        write_export(&out, "t", &events, false).unwrap();
        let page = std::fs::read_to_string(&out).unwrap();
        assert!(page.starts_with("<!DOCTYPE html>"), "{page}");
        let mut names: Vec<String> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
        // A failed write leaves no temporary file either.
        let missing = dir.0.join("no-such-dir").join("x.html");
        assert!(write_export(&missing, "t", &events, false).is_err());
        assert!(!dir.0.join("no-such-dir").exists());
    }

    #[test]
    fn replace_file_cleans_up_when_the_rename_fails() {
        let dir = Scratch::new("export-rename");
        // A non-empty directory cannot be renamed over, so the rename fails
        // after the temporary file was written.
        let target = dir.0.join("t.html");
        std::fs::create_dir_all(target.join("inner")).unwrap();
        assert!(replace_file(&target, b"x").is_err());
        let left: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, [std::ffi::OsString::from("t.html")]);
    }

    #[test]
    fn export_of_the_demo_is_the_same_every_run() {
        let dir = Scratch::new("export-demo");
        let (a, b) = (dir.0.join("a.html"), dir.0.join("b.html"));
        export(None, true, &a, true).unwrap();
        export(None, true, &b, true).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
        let cli = args(&["export", "--demo", "--html", "x.html", "--audit"]);
        assert!(matches!(
            cli.command,
            Some(Command::Export {
                demo: true,
                audit: true,
                ..
            })
        ));
        let both = [
            "neonhive", "export", "s.jsonl", "--demo", "--html", "x.html",
        ];
        assert!(Args::try_parse_from(both).is_err());
        assert!(Args::try_parse_from(["neonhive", "export", "s.jsonl"]).is_err());
    }

    /// A scratch directory of synthetic session files, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("neonhive-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn file(&self, name: &str, lines: &[String]) -> PathBuf {
            let path = self.0.join(name);
            let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A one-agent session in the first adapter's format: 2 tool calls, 1
    /// failed, 2,000 input and 500 output tokens on a priced model, 60 s.
    fn session_a(s: &Scratch) -> PathBuf {
        let at = |sec: u32| format!("2026-01-01T00:{:02}:{:02}.000Z", sec / 60, sec % 60);
        let reply = |sec: u32, id: &str, output: u32, content: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"{}","message":{{"id":"{id}","model":"claude-opus-5-5","usage":{{"input_tokens":1000,"output_tokens":{output}}},"content":[{content}]}}}}"#,
                at(sec)
            )
        };
        let call = |id: &str| {
            format!(
                r#"{{"type":"tool_use","id":"{id}","name":"Read","input":{{"file_path":"/x/SECRET-PATH.rs"}}}}"#
            )
        };
        s.file(
            "first.jsonl",
            &[
                format!(
                    r#"{{"type":"user","timestamp":"{}","message":{{"role":"user","content":"SECRET-PROMPT"}}}}"#,
                    at(0)
                ),
                reply(10, "m1", 200, &format!("{},{}", call("t1"), call("t2"))),
                format!(
                    r#"{{"type":"user","timestamp":"{}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t1","is_error":true}}]}}}}"#,
                    at(20)
                ),
                reply(60, "m2", 300, r#"{"type":"text","text":"SECRET-TEXT"}"#),
            ],
        )
    }

    /// A one-agent session in the second adapter's format: 4 tool calls, 1
    /// failed, 4,000 uncached and 1,000 cached input tokens and 700 output
    /// tokens on a model with no price, 30 s.
    fn session_b(s: &Scratch) -> PathBuf {
        let env = |sec: u32, kind: &str, payload: &str| {
            format!(
                r#"{{"timestamp":"2026-01-01T00:00:{sec:02}.000Z","type":"{kind}","payload":{payload}}}"#
            )
        };
        let item = |sec: u32, item: &str| {
            env(
                sec,
                "event_msg",
                &format!(
                    r#"{{"type":"item_completed","thread_id":"t","turn_id":"u","item":{item}}}"#
                ),
            )
        };
        let run = |id: u32, exit: u32| {
            let status = if exit == 0 { "completed" } else { "failed" };
            item(
                5,
                &format!(
                    r#"{{"type":"CommandExecution","id":"exec-{id}","command":["/bin/zsh","-lc","SECRET-COMMAND {id}"],"cwd":"/work","parsed_cmd":[{{"type":"unknown","cmd":"SECRET-COMMAND {id}"}}],"status":"{status}","exit_code":{exit}}}"#
                ),
            )
        };
        let usage = r#"{"input_tokens":5000,"cached_input_tokens":1000,"output_tokens":700,"reasoning_output_tokens":0,"total_tokens":5700}"#;
        s.file(
            "rollout-2026-01-01T00-00-00-t-root.jsonl",
            &[
                env(
                    0,
                    "session_meta",
                    r#"{"id":"t-root","session_id":"s","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/work","source":"cli","thread_source":"user"}"#,
                ),
                env(0, "turn_context", r#"{"model":"no-such-model","cwd":"/work"}"#),
                item(
                    0,
                    r#"{"type":"UserMessage","id":"m1","content":[{"type":"text","text":"SECRET-PROMPT","text_elements":[]}]}"#,
                ),
                run(1, 0),
                run(2, 101),
                run(3, 0),
                run(4, 0),
                env(
                    30,
                    "event_msg",
                    &format!(
                        r#"{{"type":"token_count","info":{{"total_token_usage":{usage},"last_token_usage":{usage}}}}}"#
                    ),
                ),
            ],
        )
    }

    #[test]
    fn compare_reads_two_files_written_by_different_tools() {
        use serde_json::{json, Value};
        let s = Scratch::new("compare");
        let (a, b) = (session_a(&s), session_b(&s));
        let text = compare_text(&a, &b, true, &[]).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["a"]["title"], "first");
        assert_eq!(v["b"]["title"], "rollout-2026-01-01T00-00-00-t-root");
        assert_eq!(v["a"]["models"], json!(["claude-opus-5-5"]));
        let want = |key: &str, a: Value, b: Value, delta: Value, percent: Value| {
            let m = &v["metrics"][key];
            assert_eq!(
                (&m["a"], &m["b"], &m["delta"], &m["percent"]),
                (&a, &b, &delta, &percent),
                "{key}"
            );
        };
        want("agents", json!(1), json!(1), json!(0), json!(0.0));
        want("tokens", json!(2500), json!(4700), json!(2200), json!(88.0));
        want(
            "input_tokens",
            json!(2000),
            json!(4000),
            json!(2000),
            json!(100.0),
        );
        want(
            "output_tokens",
            json!(500),
            json!(700),
            json!(200),
            json!(40.0),
        );
        want(
            "cache_read_tokens",
            json!(0),
            json!(1000),
            json!(1000),
            Value::Null,
        );
        // $4 and $20 per million input and output tokens; B has no price.
        want(
            "cost_usd",
            json!(0.018),
            Value::Null,
            Value::Null,
            Value::Null,
        );
        want(
            "duration_ms",
            json!(60_000),
            json!(30_000),
            json!(-30_000),
            json!(-50.0),
        );
        want("tool_calls", json!(2), json!(4), json!(2), json!(100.0));
        want("errors", json!(1), json!(1), json!(0), json!(0.0));
        want(
            "error_rate",
            json!(0.5),
            json!(0.25),
            json!(-0.25),
            json!(-50.0),
        );

        let md = compare_text(&a, &b, false, &[]).unwrap();
        assert!(
            md.contains("| Tokens | 2500 | 4700 | +2200 | +88.0% |\n"),
            "{md}"
        );
        assert!(
            md.contains("| Estimated cost | ~$0.02 | - | - | - |\n"),
            "{md}"
        );
        assert!(md.contains("B has 1 agent on a model with no known price"));
        for out in [text, md] {
            assert!(!out.contains("SECRET"), "{out}");
        }
    }

    #[test]
    fn compare_of_a_session_with_itself_is_all_zero() {
        let s = Scratch::new("compare-same");
        let a = session_a(&s);
        let text = compare_text(&a, &a, true, &[]).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        for (key, m) in v["metrics"].as_object().unwrap() {
            assert_eq!(m["delta"].as_f64(), Some(0.0), "{key}");
            assert_eq!(m["percent"].as_f64(), Some(0.0), "{key}");
        }
    }

    #[test]
    fn compare_refuses_empty_missing_and_foreign_files() {
        let s = Scratch::new("compare-bad");
        let good = session_a(&s);
        let empty = s.file("empty.jsonl", &[]);
        let foreign = s.file("notes.jsonl", &["not a transcript".to_string()]);
        let missing = s.0.join("gone.jsonl");
        // Either side: the error names the file that is at fault.
        for bad in [&empty, &foreign] {
            for (a, b) in [(bad, &good), (&good, bad)] {
                let e = compare_text(a, b, false, &[]).unwrap_err().to_string();
                assert!(e.contains("no session events in"), "{e}");
                let name = bad.file_name().unwrap().to_string_lossy();
                assert!(e.contains(name.as_ref()), "{e}");
            }
        }
        // Missing, as either argument.
        for (a, b) in [(&good, &missing), (&missing, &good)] {
            let e = compare_text(a, b, true, &[]).unwrap_err().to_string();
            assert!(
                e.contains("no such session file") && e.contains("gone.jsonl"),
                "{e}"
            );
        }
        assert!(
            compare_text(&s.0, &good, false, &[]).is_err(),
            "a directory"
        );
    }

    #[test]
    fn compare_needs_two_sessions() {
        let parse = |line: &[&str]| {
            Args::try_parse_from(std::iter::once("neonhive").chain(line.iter().copied()))
        };
        assert!(parse(&["compare"]).is_err());
        assert!(parse(&["compare", "a.jsonl"]).is_err());
        assert!(parse(&["compare", "a.jsonl", "b.jsonl", "c.jsonl"]).is_err());
        let ok = parse(&["compare", "a.jsonl", "b.jsonl", "--json"]);
        assert!(matches!(
            ok.map(|a| a.command),
            Ok(Some(Command::Compare { json: true, .. }))
        ));
    }

    #[test]
    fn step_and_caption_keys() {
        let mut app = App::new(
            Box::new(demo::DemoSource::new(3)),
            Mode::Replay,
            "demo",
            "demo",
        );
        for _ in 0..300 {
            app.tick(1.0 / 30.0);
        }
        let seq = app.world.log_seq;
        press(&mut app, KeyCode::Char(','));
        assert!(app.paused);
        assert!(app.world.log_seq < seq);
        press(&mut app, KeyCode::Char('.'));
        assert_eq!(app.world.log_seq, seq);
        assert!(!app.captions);
        press(&mut app, KeyCode::Char('e'));
        assert!(app.captions);
        // While typing a search they are just characters.
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, ".,e");
        assert_eq!(app.panes.query, ".,e");
        assert!(app.captions);
    }

    #[test]
    fn t_toggles_the_gantt_view_and_the_flag_starts_in_it() {
        let mut app = demo_app();
        assert!(!app.gantt.on);
        press(&mut app, KeyCode::Char('t'));
        assert!(app.gantt.on);
        // Selection keys move by chart row and the inspector follows.
        app.selected = 0;
        press(&mut app, KeyCode::Down);
        assert_eq!(app.selected, gantt::rows(&app.world)[1].agent.order);
        assert!(!app.follow);
        // While typing a search it is just a character.
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "t");
        assert!(app.gantt.on);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('t'));
        assert!(!app.gantt.on);
        assert!(args(&["--demo", "--gantt"]).gantt);
        assert!(args(&["--demo", "--snapshot", "5", "--gantt", "--svg", "x.svg"]).gantt);
        assert!(!args(&["--demo"]).gantt);
    }

    #[test]
    fn brace_keys_jump_through_a_replay() {
        let mut app = App::new(
            Box::new(demo::DemoSource::new(3)),
            Mode::Replay,
            "demo",
            "demo",
        );
        for _ in 0..300 {
            app.tick(1.0 / 30.0);
        }
        let at = app.applied().len();
        assert!(at > 0);
        press(&mut app, KeyCode::Char('{'));
        let back = app.applied().len();
        assert!(back < at);
        assert!(!app.paused, "a jump does not pause");
        press(&mut app, KeyCode::Char('}'));
        assert!(app.applied().len() > back);
        // The resize keys next to them are untouched.
        let h = app.panes.stream_h;
        press(&mut app, KeyCode::Char(']'));
        assert_ne!(app.panes.stream_h, h);
        // While typing a search they are just characters.
        let at = app.applied().len();
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "{}");
        assert_eq!(app.panes.query, "{}");
        assert_eq!(app.applied().len(), at);
    }

    #[test]
    fn error_keys_jump_between_errors() {
        let mut app = App::new(
            Box::new(demo::DemoSource::new(3)),
            Mode::Replay,
            "demo",
            "demo",
        );
        for _ in 0..1200 {
            app.tick(1.0 / 30.0);
        }
        // Back from wherever playback got to, then forwards again.
        let at = app.applied().len();
        press(&mut app, KeyCode::Char('X'));
        let first = app.applied().len();
        assert!(first < at && app.paused && !app.follow);
        assert!(matches!(
            app.applied().last().map(|e| &e.kind),
            Some(event::Kind::ToolError { .. } | event::Kind::Finish { ok: false, .. })
        ));
        assert!(app.notice().is_some_and(|n| n.starts_with("error ")));
        press(&mut app, KeyCode::Char('X'));
        assert!(app.applied().len() < first, "an earlier error");
        press(&mut app, KeyCode::Char('x'));
        assert_eq!(app.applied().len(), first);
        // While typing a search they are just characters.
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "xX");
        assert_eq!(app.panes.query, "xX");
        assert_eq!(app.applied().len(), first);
    }

    #[test]
    fn resize_keys_stay_within_bounds() {
        let mut app = demo_app();
        app.panes.term = (140, 40);
        for _ in 0..100 {
            press(&mut app, KeyCode::Char(']'));
            press(&mut app, KeyCode::Char('>'));
        }
        assert_eq!(app.panes.stream_h, Some(40 - 2 - app::BODY_MIN_H));
        assert_eq!(app.panes.side_w, 140 - app::GRAPH_MIN_W);
        for _ in 0..100 {
            press(&mut app, KeyCode::Char('['));
            press(&mut app, KeyCode::Char('<'));
        }
        assert_eq!(app.panes.stream_h, Some(app::STREAM_MIN_H));
        assert_eq!(app.panes.side_w, app::SIDE_MIN_W);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.panes.stream_h, Some(app::STREAM_MIN_H + 1));
    }

    #[test]
    fn zoom_and_pan_keys() {
        let mut app = demo_app();
        // A graph panel too small for the demo's agents as one-line nodes.
        app.view = (30, 8);
        let speed = app.speed_idx;
        press(&mut app, KeyCode::Char('o'));
        assert!(app.zoomed_out);
        press(&mut app, KeyCode::Char('o'));
        assert!(app.zoomed_out, "o zooms out, it does not toggle");
        for _ in 0..60 {
            app.tick(1.0 / 30.0);
        }
        let (cw, ch) = app.canvas();
        assert!(cw > 30 && ch > 8, "canvas {cw}x{ch}");
        for _ in 0..40 {
            press(&mut app, KeyCode::Char('a'));
            press(&mut app, KeyCode::Char('w'));
        }
        assert_eq!(app.viewport(), (0, 0));
        assert!(!app.follow, "panning stops following");
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.viewport(), (7, 0));
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(app.viewport(), (7, 2));
        for _ in 0..40 {
            press(&mut app, KeyCode::Char('d'));
            press(&mut app, KeyCode::Char('s'));
        }
        assert_eq!(app.viewport(), (i32::from(cw) - 30, i32::from(ch) - 8));
        press(&mut app, KeyCode::Char('i'));
        assert!(!app.zoomed_out);
        assert_eq!(app.viewport(), (0, 0));
        assert_eq!(app.speed_idx, speed, "zoom keys leave the speed alone");
        // The query line still takes these letters.
        press(&mut app, KeyCode::Char('/'));
        typed(&mut app, "wasdio");
        assert_eq!(app.panes.query, "wasdio");
        assert!(!app.zoomed_out);
    }

    #[test]
    fn zoom_out_flag_parses() {
        assert!(args(&["--demo", "--zoom-out"]).zoom_out);
        assert!(!args(&["--demo"]).zoom_out);
    }
}
