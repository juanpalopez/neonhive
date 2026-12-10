//! Claude Code source adapter.
//!
//! Reads a session transcript `<session>.jsonl` and its subagent transcripts
//! `<session>/subagents/agent-<id>.jsonl` (+ `.meta.json`), tailing them for
//! new lines. The transcript format is not a documented contract, so parsing
//! is tolerant: unknown lines and fields are skipped.

use crate::event::{tidy_command, tidy_path, Access, Audit, Event, Kind, Source, Tokens, ROOT};
use crate::util::{clean, parse_ts, str_hash64};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub struct ClaudeSource {
    main: Tailer,
    sub_dir: PathBuf,
    subs: Vec<Tailer>,
    known: HashSet<String>,
    /// tool_use id of an `Agent` call -> id of the agent that made the call.
    spawners: HashMap<String, String>,
    /// Set by [`Source::poll_to_end`]; passed to every tailer.
    to_end: bool,
}

impl ClaudeSource {
    pub fn open(path: &Path) -> Self {
        Self {
            main: Tailer::new(path.to_path_buf(), ROOT.to_string()),
            sub_dir: path.with_extension("").join("subagents"),
            subs: Vec::new(),
            known: HashSet::new(),
            spawners: HashMap::new(),
            to_end: false,
        }
    }

    fn discover(&mut self) {
        let Ok(rd) = fs::read_dir(&self.sub_dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(id) = stem.strip_prefix("agent-") else {
                continue;
            };
            if self.known.insert(id.to_string()) {
                let mut sub = Tailer::new(path.clone(), id.to_string());
                sub.to_end = self.to_end;
                self.subs.push(sub);
            }
        }
    }
}

impl Source for ClaudeSource {
    fn poll(&mut self) -> Vec<Event> {
        self.discover();
        let mut events = Vec::new();
        self.main.read(&mut self.spawners, &mut events);
        for sub in &mut self.subs {
            sub.read(&mut self.spawners, &mut events);
        }
        // Announce subagents after all files are read, so the spawning
        // tool_use is known whichever file was read first.
        let mut out = Vec::new();
        for sub in &mut self.subs {
            let (false, Some(ts)) = (sub.announced, sub.first_ts) else {
                continue;
            };
            sub.announced = true;
            let meta = load_meta(&sub.path);
            let parent = meta
                .as_ref()
                .and_then(|m| self.spawners.get(&m.tool_use_id))
                .cloned()
                .unwrap_or_else(|| ROOT.to_string());
            out.push(Event {
                ts,
                kind: Kind::Spawn {
                    id: sub.agent.clone(),
                    parent,
                    agent_type: meta
                        .as_ref()
                        .map(|m| m.agent_type.clone())
                        .unwrap_or_else(|| "agent".into()),
                    label: meta.map(|m| m.description).unwrap_or_default(),
                },
            });
        }
        out.append(&mut events);
        out.sort_by_key(|e| e.ts); // stable: a spawn stays ahead of same-time events
        out
    }

    fn poll_to_end(&mut self) -> Vec<Event> {
        self.set_to_end(true);
        let events = self.poll();
        // Back to tailing: a later `poll` holds a half-written line back.
        self.set_to_end(false);
        events
    }
}

impl ClaudeSource {
    fn set_to_end(&mut self, on: bool) {
        self.to_end = on;
        self.main.to_end = on;
        for sub in &mut self.subs {
            sub.to_end = on;
        }
    }
}

struct Meta {
    agent_type: String,
    description: String,
    tool_use_id: String,
}

fn load_meta(jsonl: &Path) -> Option<Meta> {
    let text = fs::read_to_string(jsonl.with_extension("meta.json")).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(Meta {
        agent_type: v["agentType"].as_str().unwrap_or("agent").to_string(),
        description: v["description"].as_str().unwrap_or("").to_string(),
        tool_use_id: v["toolUseId"].as_str().unwrap_or("").to_string(),
    })
}

struct Tailer {
    path: PathBuf,
    agent: String,
    offset: u64,
    carry: Vec<u8>,
    first_ts: Option<i64>,
    last_ts: i64,
    announced: bool,
    /// Usage already emitted, per API message id.
    counted: HashMap<String, Tokens>,
    /// Treat a last line without a newline as complete. See
    /// [`Source::poll_to_end`].
    to_end: bool,
    /// Working directory of the first line that named one, and the home
    /// directory: audit paths are shown relative to them.
    cwd: String,
    home: String,
}

impl Tailer {
    fn new(path: PathBuf, agent: String) -> Self {
        Self {
            path,
            agent,
            offset: 0,
            carry: Vec::new(),
            first_ts: None,
            last_ts: 0,
            announced: false,
            counted: HashMap::new(),
            to_end: false,
            cwd: String::new(),
            home: std::env::var("HOME").unwrap_or_default(),
        }
    }

    fn read(&mut self, spawners: &mut HashMap<String, String>, out: &mut Vec<Event>) {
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
                self.parse(line, spawners, out);
            }
            start += pos + 1;
        }
        buf.drain(..start);
        if self.to_end && !buf.is_empty() {
            // One-shot read of a complete file: the last line is whole.
            if let Ok(line) = std::str::from_utf8(&buf) {
                self.parse(line, spawners, out);
            }
            buf.clear();
        }
        self.carry = buf; // incomplete last line, finished on a later poll
    }

    fn parse(&mut self, line: &str, spawners: &mut HashMap<String, String>, out: &mut Vec<Event>) {
        // Cheap prefilter: most lines are bookkeeping with nothing to show.
        if !line.contains("\"message\"") && !line.contains("task-notification") {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let ts = v["timestamp"]
            .as_str()
            .and_then(parse_ts)
            .unwrap_or(self.last_ts);
        self.last_ts = ts;
        self.first_ts.get_or_insert(ts);
        // The first one only: paths relative to a directory that changes
        // mid-session could name two files with the same text.
        if let (true, Some(cwd)) = (self.cwd.is_empty(), v["cwd"].as_str()) {
            self.cwd = cwd.to_string();
        }
        let agent = self.agent.clone();
        let mut push = |kind: Kind| out.push(Event { ts, kind });

        match v["type"].as_str().unwrap_or("") {
            "assistant" => {
                let msg = &v["message"];
                let id = msg["id"].as_str().unwrap_or("");
                let n = |key: &str| msg["usage"][key].as_u64().unwrap_or(0);
                // `cache_creation` splits the combined write count by cache
                // lifetime. Older transcripts lack it: then every write is
                // counted as 5-minute (see `Tokens::split_cache_write`).
                let cc = &msg["usage"]["cache_creation"];
                let split = (cc["ephemeral_5m_input_tokens"].is_u64()
                    || cc["ephemeral_1h_input_tokens"].is_u64())
                .then(|| {
                    (
                        cc["ephemeral_5m_input_tokens"].as_u64().unwrap_or(0),
                        cc["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0),
                    )
                });
                let (cache_write_5m, cache_write_1h) =
                    Tokens::split_cache_write(n("cache_creation_input_tokens"), split);
                let total = Tokens {
                    input: n("input_tokens"),
                    output: n("output_tokens"),
                    cache_read: n("cache_read_input_tokens"),
                    cache_write_5m,
                    cache_write_1h,
                };
                // One API message spans several lines, each repeating its
                // usage (the output count can grow); emit only what is new.
                // A line without an id cannot be matched to earlier lines, so
                // it counts in full.
                let new = if id.is_empty() {
                    total
                } else {
                    let counted = self.counted.entry(id.to_string()).or_default();
                    let new = total.minus(counted);
                    counted.add(&new);
                    new
                };
                if !new.is_zero() {
                    push(Kind::Usage {
                        agent: agent.clone(),
                        tokens: new,
                        model: msg["model"].as_str().unwrap_or("").to_string(),
                    });
                }
                for block in msg["content"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    match block["type"].as_str().unwrap_or("") {
                        "text" => {
                            let text = clean(block["text"].as_str().unwrap_or(""), 400);
                            if !text.is_empty() {
                                push(Kind::Text {
                                    agent: agent.clone(),
                                    text,
                                });
                            }
                        }
                        "tool_use" => {
                            let name = block["name"].as_str().unwrap_or("?");
                            let input = &block["input"];
                            match name {
                                "Agent" | "Task" => {
                                    if let Some(id) = block["id"].as_str() {
                                        spawners.insert(id.to_string(), agent.clone());
                                    }
                                }
                                "SendMessage" => {
                                    let to = input["to"]
                                        .as_str()
                                        .or(input["recipient"].as_str())
                                        .unwrap_or("");
                                    let summary = input["summary"]
                                        .as_str()
                                        .or(input["message"].as_str())
                                        .or(input["content"].as_str())
                                        .unwrap_or("");
                                    push(Kind::Message {
                                        from: agent.clone(),
                                        to: to.to_string(),
                                        summary: clean(summary, 120),
                                    });
                                }
                                _ => push(Kind::Tool {
                                    agent: agent.clone(),
                                    tool: name.to_string(),
                                    detail: tool_detail(name, input),
                                    key: call_key(name, input),
                                    audit: audit(name, input, &self.cwd, &self.home),
                                }),
                            }
                        }
                        _ => {}
                    }
                }
            }
            "user" => {
                let content = &v["message"]["content"];
                let prompt = |text: &str| {
                    let t = text.trim_start();
                    // Skip injected reminders and command wrappers.
                    (!t.is_empty() && !t.starts_with('<')).then(|| Kind::Prompt {
                        agent: agent.clone(),
                        text: clean(t, 400),
                    })
                };
                if let Some(text) = content.as_str() {
                    // A background subagent's completion can also arrive as
                    // the user turn itself.
                    if let Some(kind) = notification(text, None) {
                        push(kind);
                    } else if let Some(kind) = prompt(text) {
                        push(kind);
                    }
                }
                for block in content.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    match block["type"].as_str().unwrap_or("") {
                        "text" => {
                            if let Some(kind) = prompt(block["text"].as_str().unwrap_or("")) {
                                push(kind);
                            }
                        }
                        "tool_result" if block["is_error"].as_bool() == Some(true) => {
                            push(Kind::ToolError {
                                agent: agent.clone(),
                            });
                        }
                        _ => {}
                    }
                }
                // Foreground subagent: the tool result carries the final state.
                let r = &v["toolUseResult"];
                if let (Some(id), Some("completed")) = (r["agentId"].as_str(), r["status"].as_str())
                {
                    push(Kind::Finish {
                        id: id.to_string(),
                        ok: true,
                        tokens: r["totalTokens"].as_u64(),
                    });
                }
            }
            "attachment" => {
                // Background subagent: completion arrives as a task notification.
                let a = &v["attachment"];
                let text = match a["prompt"].as_str() {
                    Some(s) => s.to_string(),
                    None => a["prompt"].to_string(),
                };
                // The prompt is normally the notification text itself; when it
                // is structured, the notification starts somewhere inside.
                let text = text.find("<task-notification>").map_or("", |i| &text[i..]);
                if let Some(kind) = notification(text, a["usage"]["totalTokens"].as_u64()) {
                    push(kind);
                }
            }
            "queue-operation" => {
                // The same notification, queued for the parent's next turn.
                // In long sessions this can be the only form that is written.
                if let Some(kind) = v["content"].as_str().and_then(|t| notification(t, None)) {
                    push(kind);
                }
            }
            _ => {}
        }
    }
}

/// `Finish` from a task notification: a `<task-notification>` block with a
/// `<task-id>` and a final `<status>`. The block must open the text (after
/// whitespace), so a notification quoted inside a file or command output is
/// not taken for a real one. Notifications without a status are progress
/// events, and `running` is not final; neither finishes anything. The same
/// notification is often written in several forms; `World` ignores a repeated
/// `Finish`.
fn notification(text: &str, tokens: Option<u64>) -> Option<Kind> {
    if !text.trim_start().starts_with("<task-notification>") {
        return None;
    }
    let id = tag(text, "task-id")?;
    let status = tag(text, "status").unwrap_or("");
    (!status.is_empty() && status != "running").then(|| Kind::Finish {
        id: id.to_string(),
        ok: status == "completed",
        tokens,
    })
}

/// Identity of a tool call for repeat detection: the tool name and its whole
/// input. `Value`'s text form is canonical here, because serde_json keeps
/// object keys sorted (its `preserve_order` feature is off), so two equal
/// inputs always serialize alike.
fn call_key(name: &str, input: &Value) -> u64 {
    str_hash64(&[name, &input.to_string()])
}

fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&format!("</{name}>"))?;
    Some(text[start..start + end].trim())
}

fn tool_detail(name: &str, input: &Value) -> String {
    let base = |v: &Value| {
        v.as_str()
            .map(|p| p.rsplit('/').next().unwrap_or(p).to_string())
    };
    let s = match name {
        "Bash" => input["description"]
            .as_str()
            .or(input["command"].as_str())
            .map(str::to_string),
        "Read" | "Write" | "Edit" | "NotebookEdit" => base(&input["file_path"]),
        "Grep" | "Glob" => input["pattern"].as_str().map(str::to_string),
        "WebSearch" => input["query"].as_str().map(str::to_string),
        "WebFetch" => input["url"].as_str().map(str::to_string),
        _ => None,
    };
    let s = s.or_else(|| {
        input
            .as_object()?
            .values()
            .find_map(|v| v.as_str().map(str::to_string))
    });
    clean(&s.unwrap_or_default(), 80)
}

/// What a tool call did on the machine: the one place that maps Claude Code
/// tool names to a tool-neutral [`Access`]. A tool not named here (MCP tools
/// included) is `Other`, and so is a known tool whose input lacks the field
/// that says what it acted on.
fn audit(name: &str, input: &Value, cwd: &str, home: &str) -> Audit {
    let text = |keys: &[&str]| keys.iter().find_map(|k| input[*k].as_str());
    let path = |keys: &[&str]| text(keys).map(|p| tidy_path(p, cwd, home));
    let (access, target) = match name {
        "Read" | "NotebookRead" | "LS" => {
            (Access::Read, path(&["file_path", "notebook_path", "path"]))
        }
        // A search reads files under a directory: the given one, the
        // literal directory an absolute glob starts with, or the working
        // directory. A `Grep` pattern matches file content, not paths.
        "Grep" | "Glob" => {
            let glob_dir = match (name, text(&["pattern"])) {
                ("Glob", Some(p)) if p.starts_with('/') => Some(tidy_path(glob_dir(p), cwd, home)),
                _ => None,
            };
            let dir = path(&["path"]).or(glob_dir);
            (Access::Read, Some(dir.unwrap_or_else(|| ".".into())))
        }
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            (Access::Write, path(&["file_path", "notebook_path"]))
        }
        "Bash" => (
            Access::Execute,
            text(&["command"]).map(|c| tidy_command(c, home)),
        ),
        "WebFetch" => (Access::Network, text(&["url"]).map(str::to_string)),
        "WebSearch" => return text(&["query"]).map_or_else(Audit::default, Audit::search),
        _ => return Audit::default(),
    };
    match target {
        Some(t) => Audit::new(access, [t]),
        None => Audit::default(),
    }
}

/// The directory a glob pattern starts with: everything before the first
/// wildcard, up to its last `/`. `/` when nothing is left.
fn glob_dir(pattern: &str) -> &str {
    let literal = pattern
        .find(['*', '?', '[', '{'])
        .map_or(pattern, |i| &pattern[..i]);
    match literal.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &literal[..i],
    }
}

// ---------------------------------------------------------------- discovery

pub struct SessionInfo {
    pub path: PathBuf,
    pub project: String,
    pub title: String,
    pub mtime_ms: i64,
    pub agents: usize,
    /// Agent tool that wrote the session, as shown in the session list.
    pub tool: &'static str,
}

/// All Claude Code sessions on this machine, most recent first.
pub fn sessions() -> Vec<SessionInfo> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let root = PathBuf::from(home).join(".claude").join("projects");
    let mut found = Vec::new();
    for dir in fs::read_dir(&root).into_iter().flatten().flatten() {
        for entry in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            found.push((
                path,
                mtime_ms,
                meta.len(),
                dir.file_name().to_string_lossy().to_string(),
            ));
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.1));
    found.truncate(200);
    found
        .into_iter()
        .map(|(path, mtime_ms, len, dir_name)| {
            let tail = read_tail(&path, len, 256 * 1024);
            let project = last_json_string(&tail, "cwd")
                .map(|cwd| cwd.rsplit('/').next().unwrap_or(&cwd).to_string())
                .unwrap_or(dir_name);
            let agents = fs::read_dir(path.with_extension("").join("subagents"))
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("jsonl"))
                        .count()
                })
                .unwrap_or(0);
            SessionInfo {
                title: last_json_string(&tail, "aiTitle").unwrap_or_default(),
                path,
                project,
                mtime_ms,
                agents,
                tool: "claude",
            }
        })
        .collect()
}

fn read_tail(path: &Path, len: u64, max: u64) -> String {
    let mut buf = Vec::new();
    if let Ok(mut f) = File::open(path) {
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(max)));
        let _ = f.read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Last value of `"key":"..."` in raw JSON text.
fn last_json_string(text: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let start = text.rfind(&pat)? + pat.len();
    let mut end = start;
    let bytes = text.as_bytes();
    while end < bytes.len() && bytes[end] != b'"' {
        end += if bytes[end] == b'\\' { 2 } else { 1 };
    }
    let raw = text.get(start..end.min(bytes.len()))?;
    serde_json::from_str::<String>(&format!("\"{raw}\"")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A scratch session directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("neonhive-test-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("s1/subagents")).unwrap();
            Self(dir)
        }
        fn main(&self) -> PathBuf {
            self.0.join("s1.jsonl")
        }
        fn append(&self, rel: &str, text: &str) {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.0.join(rel))
                .unwrap();
            f.write_all(text.as_bytes()).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const T: &str = "2026-01-01T00:00:";

    fn assistant(sec: u32, msg_id: &str, block: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{T}{sec:02}.000Z","message":{{"id":"{msg_id}","model":"m1","usage":{{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":20}},"content":[{block}]}}}}"#
        ) + "\n"
    }

    fn spawn_call(tool_use_id: &str) -> String {
        format!(
            r#"{{"type":"tool_use","id":"{tool_use_id}","name":"Agent","input":{{"description":"d","prompt":"p"}}}}"#
        )
    }

    fn sub_files(s: &Scratch, id: &str, tool_use_id: &str, sec: u32) {
        s.append(
            &format!("s1/subagents/agent-{id}.meta.json"),
            &format!(r#"{{"agentType":"explorer","description":"Map the code","toolUseId":"{tool_use_id}"}}"#),
        );
        s.append(
            &format!("s1/subagents/agent-{id}.jsonl"),
            &format!(r#"{{"type":"user","timestamp":"{T}{sec:02}.000Z","message":{{"role":"user","content":"Map the code please"}}}}"#),
        );
        s.append(&format!("s1/subagents/agent-{id}.jsonl"), "\n");
    }

    fn kinds(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|e| match &e.kind {
                Kind::Spawn {
                    id,
                    parent,
                    agent_type,
                    ..
                } => format!("spawn {id}<{parent} {agent_type}"),
                Kind::Finish { id, ok, tokens } => format!("finish {id} {ok} {tokens:?}"),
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
    fn reads_session_with_nested_subagents() {
        let s = Scratch::new("nested");
        s.append("s1.jsonl", r#"{"type":"mode","mode":"x"}"#);
        s.append("s1.jsonl", "\nnot json at all \"message\"\n");
        s.append(
            "s1.jsonl",
            &format!(r#"{{"type":"user","timestamp":"{T}01.000Z","message":{{"role":"user","content":"Fix the bug"}}}}"#),
        );
        s.append("s1.jsonl", "\n");
        s.append("s1.jsonl", &assistant(2, "m1", &spawn_call("tu1")));
        sub_files(&s, "aaa", "tu1", 3);
        s.append(
            "s1/subagents/agent-aaa.jsonl",
            &assistant(4, "m2", &spawn_call("tu2")),
        );
        sub_files(&s, "bbb", "tu2", 5);
        s.append(
            "s1/subagents/agent-bbb.jsonl",
            &assistant(
                6,
                "m3",
                r#"{"type":"tool_use","id":"x","name":"Read","input":{"file_path":"/a/b/lib.rs"}}"#,
            ),
        );

        let mut src = ClaudeSource::open(&s.main());
        let got = kinds(&src.poll());
        assert_eq!(
            got,
            vec![
                "prompt main Fix the bug",
                "usage main 35",
                "spawn aaa<main explorer",
                "prompt aaa Map the code please",
                "usage aaa 35",
                "spawn bbb<aaa explorer",
                "prompt bbb Map the code please",
                "usage bbb 35",
                "tool bbb Read lib.rs",
            ]
        );
        assert!(src.poll().is_empty(), "second poll must not repeat history");
    }

    #[test]
    fn tails_appended_lines_and_waits_for_complete_line() {
        let s = Scratch::new("tail");
        s.append(
            "s1.jsonl",
            &assistant(1, "m1", r#"{"type":"text","text":"hello"}"#),
        );
        let mut src = ClaudeSource::open(&s.main());
        assert_eq!(kinds(&src.poll()), vec!["usage main 35", "text main hello"]);

        let line = assistant(
            2,
            "m2",
            r#"{"type":"tool_use","id":"x","name":"Bash","input":{"command":"ls -la"}}"#,
        );
        let (head, tail) = line.split_at(40);
        s.append("s1.jsonl", head);
        assert!(src.poll().is_empty(), "half a line is not an event yet");
        s.append("s1.jsonl", tail);
        assert_eq!(
            kinds(&src.poll()),
            vec!["usage main 35", "tool main Bash ls -la"]
        );
    }

    #[test]
    fn poll_to_end_counts_a_last_line_without_newline() {
        let s = Scratch::new("to-end");
        let first = assistant(1, "m1", r#"{"type":"text","text":"one"}"#);
        let last = assistant(2, "m2", r#"{"type":"text","text":"two"}"#);
        s.append("s1.jsonl", &first);
        s.append("s1.jsonl", last.trim_end_matches('\n'));
        // Tailing holds the unterminated line back; a one-shot read does not.
        let tailed = kinds(&ClaudeSource::open(&s.main()).poll());
        assert_eq!(tailed, vec!["usage main 35", "text main one"]);
        let whole = kinds(&ClaudeSource::open(&s.main()).poll_to_end());
        assert_eq!(
            whole,
            vec![
                "usage main 35",
                "text main one",
                "usage main 35",
                "text main two"
            ]
        );
        // A half-written line is still skipped, never a panic.
        s.append("s1.jsonl", "\n{\"type\":\"assistant\",\"mess");
        assert_eq!(ClaudeSource::open(&s.main()).poll_to_end().len(), 4);
    }

    #[test]
    fn poll_after_poll_to_end_tails_again() {
        let s = Scratch::new("to-end-then-tail");
        s.append(
            "s1.jsonl",
            &assistant(1, "m1", r#"{"type":"text","text":"one"}"#),
        );
        let mut src = ClaudeSource::open(&s.main());
        assert_eq!(src.poll_to_end().len(), 2);
        let line = assistant(2, "m2", r#"{"type":"text","text":"two"}"#);
        let (head, tail) = line.split_at(40);
        s.append("s1.jsonl", head);
        assert!(src.poll().is_empty(), "half a line is not an event yet");
        s.append("s1.jsonl", tail);
        assert_eq!(kinds(&src.poll()), vec!["usage main 35", "text main two"]);
    }

    #[test]
    fn usage_is_counted_once_per_api_message() {
        let s = Scratch::new("usage");
        // One API message written as two lines, one content block each.
        s.append(
            "s1.jsonl",
            &assistant(1, "m1", r#"{"type":"text","text":"a"}"#),
        );
        s.append(
            "s1.jsonl",
            &assistant(1, "m1", r#"{"type":"text","text":"b"}"#),
        );
        let got = kinds(&ClaudeSource::open(&s.main()).poll());
        assert_eq!(got.iter().filter(|k| k.starts_with("usage")).count(), 1);
    }

    fn usage_total(events: &[Event]) -> u64 {
        events
            .iter()
            .map(|e| match &e.kind {
                Kind::Usage { tokens, .. } => tokens.fresh(),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn interleaved_message_ids_are_not_counted_twice() {
        let s = Scratch::new("usage-interleaved");
        for id in ["m1", "m2", "m1"] {
            s.append(
                "s1.jsonl",
                &assistant(1, id, r#"{"type":"text","text":"a"}"#),
            );
        }
        assert_eq!(usage_total(&ClaudeSource::open(&s.main()).poll()), 70);
    }

    #[test]
    fn messages_without_an_id_each_count() {
        let s = Scratch::new("usage-no-id");
        for _ in 0..2 {
            s.append(
                "s1.jsonl",
                &assistant(1, "", r#"{"type":"text","text":"a"}"#),
            );
        }
        assert_eq!(usage_total(&ClaudeSource::open(&s.main()).poll()), 70);
    }

    #[test]
    fn absurd_token_counts_do_not_overflow() {
        let s = Scratch::new("usage-overflow");
        let line = format!(
            r#"{{"type":"assistant","timestamp":"{T}01.000Z","message":{{"id":"x","usage":{{"input_tokens":18446744073709551615,"output_tokens":7}},"content":[]}}}}"#
        ) + "\n";
        s.append("s1.jsonl", &line);
        s.append("s1.jsonl", &line.replace("\"x\"", "\"y\""));
        let mut w = crate::state::World::new("p");
        for e in ClaudeSource::open(&s.main()).poll() {
            w.apply(&e, false);
        }
        assert_eq!(w.total_tokens(), u64::MAX);
    }

    #[test]
    fn usage_is_split_by_token_kind() {
        let s = Scratch::new("usage-split");
        s.append(
            "s1.jsonl",
            &assistant(1, "m1", r#"{"type":"text","text":"a"}"#),
        );
        let events = ClaudeSource::open(&s.main()).poll();
        let got = events.iter().find_map(|e| match &e.kind {
            Kind::Usage { tokens, model, .. } => Some((*tokens, model.as_str())),
            _ => None,
        });
        let want = Tokens {
            input: 10,
            output: 5,
            cache_read: 100,
            cache_write_5m: 20,
            cache_write_1h: 0,
        };
        assert_eq!(got, Some((want, "m1")));
    }

    fn usage_line(sec: u32, id: &str, usage: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{T}{sec:02}.000Z","message":{{"id":"{id}","model":"m1","usage":{usage},"content":[]}}}}
"#
        )
    }

    fn first_usage(s: &Scratch) -> Tokens {
        ClaudeSource::open(&s.main())
            .poll()
            .iter()
            .find_map(|e| match &e.kind {
                Kind::Usage { tokens, .. } => Some(*tokens),
                _ => None,
            })
            .unwrap()
    }

    const SPLIT: &str = r#"{"cache_creation_input_tokens":30,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20}}"#;

    #[test]
    fn cache_writes_are_split_by_lifetime() {
        let s = Scratch::new("cache-split");
        s.append("s1.jsonl", &usage_line(1, "a", SPLIT));
        let t = first_usage(&s);
        assert_eq!((t.cache_write_5m, t.cache_write_1h), (10, 20));
        assert_eq!(t.fresh(), 30);
    }

    #[test]
    fn a_disagreeing_split_defers_to_the_combined_count() {
        // Parts below the total: the rest is 5-minute.
        assert_eq!(Tokens::split_cache_write(30, Some((5, 20))), (10, 20));
        // Parts above the total: capped, never more than the combined count.
        assert_eq!(Tokens::split_cache_write(30, Some((50, 90))), (0, 30));
        assert_eq!(Tokens::split_cache_write(0, Some((5, 5))), (0, 0));
        // No split: all 5-minute.
        assert_eq!(Tokens::split_cache_write(30, None), (30, 0));
        assert_eq!(
            Tokens::split_cache_write(u64::MAX, Some((0, u64::MAX))),
            (0, u64::MAX)
        );
    }

    #[test]
    fn a_usage_line_without_the_split_counts_as_five_minute() {
        let s = Scratch::new("cache-nosplit");
        s.append(
            "s1.jsonl",
            &usage_line(1, "a", r#"{"cache_creation_input_tokens":30}"#),
        );
        let t = first_usage(&s);
        assert_eq!((t.cache_write_5m, t.cache_write_1h), (30, 0));
    }

    #[test]
    fn the_one_hour_part_is_deduplicated_per_message_id() {
        let s = Scratch::new("cache-dedup");
        // Same id twice, then again with more 1-hour tokens: only the growth counts.
        let more = r#"{"cache_creation_input_tokens":40,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":30}}"#;
        let text = [
            usage_line(1, "a", SPLIT),
            usage_line(2, "a", SPLIT),
            usage_line(3, "a", more),
        ]
        .concat();
        s.append("s1.jsonl", &text);
        let mut sum = Tokens::default();
        for e in ClaudeSource::open(&s.main()).poll() {
            if let Kind::Usage { tokens, .. } = &e.kind {
                sum.add(tokens);
            }
        }
        assert_eq!((sum.cache_write_5m, sum.cache_write_1h), (10, 30));
    }

    #[test]
    fn task_notification_finishes_agent() {
        let s = Scratch::new("notify");
        for (sec, id, status) in [(1, "aaa", "completed"), (2, "bbb", "failed")] {
            let prompt = format!(
                "<task-notification>\\n<task-id>{id}</task-id>\\n<status>{status}</status>"
            );
            s.append(
                "s1.jsonl",
                &format!(
                    r#"{{"type":"attachment","timestamp":"{T}{sec:02}.000Z","attachment":{{"type":"queued_command","prompt":"{prompt}","usage":{{"totalTokens":4200}}}}}}"#
                ),
            );
            s.append("s1.jsonl", "\n");
        }
        let got = kinds(&ClaudeSource::open(&s.main()).poll());
        assert_eq!(
            got,
            vec!["finish aaa true Some(4200)", "finish bbb false Some(4200)"]
        );
    }

    #[test]
    fn task_notification_as_user_turn_or_queue_operation_finishes_agent() {
        let s = Scratch::new("notify-forms");
        let block = |id: &str, status: &str| {
            format!("<task-notification>\\n<task-id>{id}</task-id>\\n<status>{status}</status>\\n<summary>done</summary>\\n</task-notification>")
        };
        let lines = [
            // The user turn itself is the notification.
            format!(
                r#"{{"type":"user","timestamp":"{T}01.000Z","message":{{"role":"user","content":"{}"}}}}"#,
                block("aaa", "completed")
            ),
            // Queued for the parent, then taken off the queue: the same
            // notification twice, which `World` ignores the second time.
            format!(
                r#"{{"type":"queue-operation","operation":"enqueue","timestamp":"{T}02.000Z","content":"{}"}}"#,
                block("bbb", "killed")
            ),
            format!(
                r#"{{"type":"queue-operation","operation":"remove","timestamp":"{T}03.000Z","content":"{}"}}"#,
                block("bbb", "killed")
            ),
            // Not final, or not a notification at all: no finish.
            format!(
                r#"{{"type":"queue-operation","operation":"enqueue","timestamp":"{T}04.000Z","content":"<task-notification><task-id>ccc</task-id><event>line</event></task-notification>"}}"#
            ),
            format!(
                r#"{{"type":"user","timestamp":"{T}05.000Z","message":{{"role":"user","content":"see this: {}"}}}}"#,
                block("ddd", "completed")
            ),
            format!(
                r#"{{"type":"queue-operation","operation":"enqueue","timestamp":"{T}06.000Z","content":"{}"}}"#,
                block("eee", "running")
            ),
        ];
        for l in &lines {
            s.append("s1.jsonl", l);
            s.append("s1.jsonl", "\n");
        }
        let got = kinds(&ClaudeSource::open(&s.main()).poll());
        assert_eq!(
            got,
            vec![
                "finish aaa true None",
                "finish bbb false None",
                "finish bbb false None",
                "prompt main see this: <task-notification> <task-id>ddd</task-id> <status>completed</status> <summary>done</summary> </task-notification>",
            ]
        );
    }

    #[test]
    fn call_key_covers_the_whole_input() {
        let s = Scratch::new("call-key");
        let long =
            "cd /a/very/long/path/that/goes/on/and/on/and/fills/the/eighty/character/summary";
        let calls = [
            format!(r#"{{"command":"{long} && make a"}}"#),
            format!(r#"{{"command":"{long} && make b"}}"#),
            format!(r#"{{"command":"{long} && make a"}}"#),
            r#"{"file_path":"/x/lib.rs","old_string":"a","new_string":"b"}"#.to_string(),
            r#"{"file_path":"/x/lib.rs","old_string":"b","new_string":"c"}"#.to_string(),
            r#"{"new_string":"b","old_string":"a","file_path":"/x/lib.rs"}"#.to_string(),
        ];
        for (i, input) in calls.iter().enumerate() {
            let name = if i < 3 { "Bash" } else { "Edit" };
            let block =
                format!(r#"{{"type":"tool_use","id":"t{i}","name":"{name}","input":{input}}}"#);
            s.append("s1.jsonl", &assistant(i as u32, &format!("m{i}"), &block));
        }
        let events = ClaudeSource::open(&s.main()).poll();
        let tools: Vec<(&str, u64)> = events
            .iter()
            .filter_map(|e| match &e.kind {
                Kind::Tool { detail, key, .. } => Some((detail.as_str(), *key)),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 6);
        // Same display detail, different input: different calls.
        assert_eq!(tools[0].0, tools[1].0);
        assert_ne!(tools[0].1, tools[1].1);
        assert_eq!(tools[3].0, tools[4].0);
        assert_ne!(tools[3].1, tools[4].1);
        // Same input, even with keys in another order: the same call.
        assert_eq!(tools[0].1, tools[2].1);
        assert_eq!(tools[3].1, tools[5].1);
    }

    #[test]
    fn messages_errors_and_injected_text() {
        let s = Scratch::new("misc");
        s.append(
            "s1.jsonl",
            &assistant(1, "m1", r#"{"type":"tool_use","id":"x","name":"SendMessage","input":{"to":"aaa","summary":"Narrow scope"}}"#),
        );
        s.append(
            "s1.jsonl",
            &format!(
                r#"{{"type":"user","timestamp":"{T}02.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"x","is_error":true}},{{"type":"text","text":"<system-reminder>ignore me</system-reminder>"}}]}}}}"#
            ),
        );
        s.append("s1.jsonl", "\n");
        let got = kinds(&ClaudeSource::open(&s.main()).poll());
        assert_eq!(
            got,
            vec!["usage main 35", "msg main>aaa Narrow scope", "error main"]
        );
    }

    /// `kind target|target` of every tool call, in order.
    fn audits(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match &e.kind {
                Kind::Tool { audit, .. } => Some(
                    format!("{} {}", audit.access().name(), audit.targets().join("|"))
                        .trim_end()
                        .to_string(),
                ),
                _ => None,
            })
            .collect()
    }

    /// One assistant line in `/work/proj` holding these tool calls.
    fn calls(sec: u32, blocks: &[&str]) -> String {
        format!(
            r#"{{"type":"assistant","cwd":"/work/proj","timestamp":"{T}{sec:02}.000Z","message":{{"id":"m{sec}","content":[{}]}}}}"#,
            blocks.join(",")
        ) + "\n"
    }

    fn call(name: &str, input: &str) -> String {
        format!(r#"{{"type":"tool_use","id":"x","name":"{name}","input":{input}}}"#)
    }

    #[test]
    fn classifies_tool_calls_for_the_audit_trail() {
        let s = Scratch::new("audit");
        let blocks = [
            call("Read", r#"{"file_path":"/work/proj/src/a.rs"}"#),
            call("Grep", r#"{"pattern":"fn main"}"#),
            call("Glob", r#"{"pattern":"*.rs","path":"/work/proj/tests"}"#),
            call(
                "Edit",
                r#"{"file_path":"/work/proj/src/a.rs","old_string":"PRIVATE","new_string":"PRIVATE"}"#,
            ),
            call(
                "Write",
                r#"{"file_path":"/elsewhere/b.txt","content":"PRIVATE"}"#,
            ),
            call(
                "NotebookEdit",
                r#"{"notebook_path":"/work/proj/n.ipynb","new_source":"PRIVATE"}"#,
            ),
            call(
                "Bash",
                r#"{"command":"cargo test\n  --all","description":"Run the tests"}"#,
            ),
            call(
                "WebFetch",
                r#"{"url":"https://u:pw@example.org/p?token=PRIVATE","prompt":"PRIVATE"}"#,
            ),
            call("WebSearch", r#"{"query":"rust fmt"}"#),
        ];
        let blocks: Vec<&str> = blocks.iter().map(String::as_str).collect();
        s.append("s1.jsonl", &calls(1, &blocks));
        let events = ClaudeSource::open(&s.main()).poll();
        assert_eq!(
            audits(&events),
            vec![
                "read src/a.rs",
                "read .",
                "read tests",
                "write src/a.rs",
                "write /elsewhere/b.txt",
                "write n.ipynb",
                "execute cargo test --all",
                "network https://example.org/p",
                "network search: rust fmt",
            ]
        );
        // Only the target is kept: no file content, no fetch prompt.
        assert!(!audits(&events).join(" ").contains("PRIVATE"));
    }

    #[test]
    fn paths_stay_relative_to_the_first_working_directory() {
        let s = Scratch::new("audit-cwd");
        // The session starts in /work/proj and later runs in /work/proj/sub:
        // two different files must not end up with the same text.
        s.append(
            "s1.jsonl",
            &calls(
                1,
                &[&call("Read", r#"{"file_path":"/work/proj/sub/a.rs"}"#)],
            ),
        );
        let later = calls(
            2,
            &[&call("Read", r#"{"file_path":"/work/proj/sub/sub/a.rs"}"#)],
        )
        .replace("\"cwd\":\"/work/proj\"", "\"cwd\":\"/work/proj/sub\"");
        s.append("s1.jsonl", &later);
        let events = ClaudeSource::open(&s.main()).poll();
        assert_eq!(audits(&events), ["read sub/a.rs", "read sub/sub/a.rs"]);
    }

    #[test]
    fn commands_lose_the_home_path_and_globs_name_their_directory() {
        let input = |j: &str| serde_json::from_str::<Value>(j).unwrap();
        let a = |name, j: &str| {
            let a = audit(name, &input(j), "/home/u/proj", "/home/u");
            format!("{} {}", a.access().name(), a.targets().join("|"))
        };
        assert_eq!(
            a(
                "Bash",
                r#"{"command":"cd /home/u/proj && cat /home/u/.ssh/config"}"#
            ),
            "execute cd ~/proj && cat ~/.ssh/config"
        );
        assert_eq!(a("Glob", r#"{"pattern":"/etc/**/*.conf"}"#), "read /etc");
        assert_eq!(
            a("Glob", r#"{"pattern":"/home/u/proj/src/*.rs"}"#),
            "read src"
        );
        assert_eq!(
            a("Glob", r#"{"pattern":"/home/u/notes/a.md"}"#),
            "read ~/notes"
        );
        assert_eq!(a("Glob", r#"{"pattern":"/*.rs"}"#), "read /");
        assert_eq!(
            a("Glob", r#"{"pattern":"/etc/*","path":"/tmp"}"#),
            "read /tmp"
        );
        assert_eq!(a("Glob", r#"{"pattern":"src/*.rs"}"#), "read .");
        // A grep pattern is text to find, not a place to look.
        assert_eq!(a("Grep", r#"{"pattern":"/etc/passwd"}"#), "read .");
        assert_eq!(
            a(
                "WebSearch",
                r#"{"query":"see https://a.example/x?q=1 c# ok"}"#
            ),
            "network search: see https://a.example/x?q=1 c# ok"
        );
    }

    #[test]
    fn unknown_tools_and_malformed_input_are_other() {
        let s = Scratch::new("audit-other");
        let long = format!(r#"{{"command":"echo {}"}}"#, "x".repeat(5_000));
        let blocks = [
            // Not a tool this adapter knows, whatever its input looks like.
            call(
                "mcp__files__read",
                r#"{"file_path":"/etc/hosts","command":"ls"}"#,
            ),
            call("FutureTool", r#"{"url":"https://example.org"}"#),
            // Known tools whose input is not what is expected.
            call("Read", "{}"),
            call("Read", r#"{"file_path":5}"#),
            call("Bash", r#"{"command":["ls","-la"]}"#),
            call("Write", r#""not an object""#),
            call("WebFetch", "null"),
            r#"{"type":"tool_use","id":"y"}"#.to_string(),
            // A huge command is cut, not dropped.
            call("Bash", &long),
        ];
        let blocks: Vec<&str> = blocks.iter().map(String::as_str).collect();
        s.append("s1.jsonl", &calls(1, &blocks));
        s.append("s1.jsonl", "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"comm\n");
        let events = ClaudeSource::open(&s.main()).poll();
        let got = audits(&events);
        assert_eq!(got.len(), 9, "{got:?}");
        assert!(got[..8].iter().all(|a| a == "other"), "{got:?}");
        assert!(got[8].starts_with("execute echo xxx"));
        assert_eq!(got[8].chars().count(), "execute ".len() + Audit::TARGET_MAX);
    }

    #[test]
    fn missing_files_yield_nothing() {
        let s = Scratch::new("missing");
        assert!(ClaudeSource::open(&s.0.join("nope.jsonl"))
            .poll()
            .is_empty());
    }

    #[test]
    fn extracts_last_json_string() {
        let text = r#"{"cwd":"/a/b"} {"aiTitle":"Fix \"quoted\" bug","cwd":"/x/proj"}"#;
        assert_eq!(last_json_string(text, "cwd").as_deref(), Some("/x/proj"));
        assert_eq!(
            last_json_string(text, "aiTitle").as_deref(),
            Some("Fix \"quoted\" bug")
        );
        assert_eq!(last_json_string(text, "nope"), None);
    }
}
