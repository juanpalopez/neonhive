//! `neonhive export --html`: one self-contained HTML page that shows a
//! session in a browser, for people who do not read the terminal view.
//!
//! Pure: a [`World`] and the events it was built from go in, a `String`
//! comes out. Rust computes everything the page shows (totals, cost, health
//! flags, run intervals from [`gantt`], short event labels) and embeds it as
//! one JSON object; the viewer script in `src/html/viewer.js` only draws it.
//! The template, stylesheet and script are compiled in with `include_str!`.
//!
//! What the page may hold is what `neonhive report` holds: the session title,
//! agent names and types, tool names, counts, times, tokens, costs and health
//! flags. No prompt, message, agent output, tool input or tool result is
//! embedded; event labels are built here from the event kind, the agent and
//! the tool name (see [`label`]). With `audit` set, each agent also carries
//! its audit trail exactly as `report --json --audit` writes it.
//!
//! Nothing in the data can become markup or code: the JSON is escaped so it
//! cannot end its script element ([`script_json`]), the title is escaped as
//! HTML text ([`text`]), and the viewer builds the page with `textContent`
//! and DOM calls only. A Content-Security-Policy in the template blocks every
//! network request, so the page works from `file://` and offline.

use crate::event::{Event, Kind, ROOT};
use crate::gantt;
use crate::report;
use crate::state::{resumes, Agent, World};
use crate::util::clean;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const TEMPLATE: &str = include_str!("html/template.html");
const CSS: &str = include_str!("html/viewer.css");
const JS: &str = include_str!("html/viewer.js");

/// Version of the embedded JSON layout.
const SCHEMA: u32 = 2;
/// Longest agent name, as in `report --json`.
const NAME_MAX: usize = 80;
/// Longest tool name or agent type in a label.
const WORD_MAX: usize = 60;

/// The page for a session, with the audit trail when `audit` is set.
/// `events` are the events `world` was built from; they give the event list
/// and the time axis. The same input always gives the same bytes.
pub fn render(world: &World, events: &[Event], audit: bool) -> String {
    let data = data(world, events, audit);
    let title = data["title"].as_str().unwrap_or_default().to_string();
    let mut out = String::with_capacity(TEMPLATE.len() + CSS.len() + JS.len() + 4096);
    let mut rest = TEMPLATE;
    // Each piece goes in once, in template order; what goes in is never
    // searched again, so a title that reads `{{JS}}` stays text.
    for (mark, value) in [
        ("{{TITLE}}", text(&title)),
        ("{{CSS}}", CSS.to_string()),
        ("{{DATA}}", script_json(&data)),
        ("{{JS}}", JS.to_string()),
    ] {
        if let Some((before, after)) = rest.split_once(mark) {
            out.push_str(before);
            out.push_str(&value);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `s` as HTML text: nothing in it can open a tag or an entity.
fn text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// `v` as JSON that is safe inside a `<script>` element: `<`, `>`, `&` and
/// `/` are written as escapes, so the text can hold neither `</script` nor
/// `<!--`, and U+2028 and U+2029 are escaped too. All of these occur only
/// inside JSON strings, where the escapes mean the same characters, so
/// `JSON.parse` gives back exactly what was serialized.
fn script_json(v: &Value) -> String {
    let s = serde_json::to_string(v).unwrap_or_else(|_| "{}".into());
    let mut out = String::with_capacity(s.len() + s.len() / 16);
    for c in s.chars() {
        match c {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '/' => out.push_str("\\/"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Milliseconds from `start`, never negative.
fn off(t: i64, start: i64) -> i64 {
    t.saturating_sub(start).max(0)
}

/// Kinds of event in the list. Usage is left out: it is counted in tokens.
#[derive(Clone, Copy)]
enum EventKind {
    Spawn,
    Done,
    Failed,
    Message,
    Tool,
    Error,
    Text,
    Prompt,
}

impl EventKind {
    fn name(self) -> &'static str {
        match self {
            EventKind::Spawn => "spawn",
            EventKind::Done => "done",
            EventKind::Failed => "failed",
            EventKind::Message => "message",
            EventKind::Tool => "tool",
            EventKind::Error => "error",
            EventKind::Text => "text",
            EventKind::Prompt => "prompt",
        }
    }
}

/// The short detail of one event, its agent and its kind, or `None` for an
/// event the list leaves out. The viewer shows the kind in words and then
/// this detail, so each fact appears once and the detail may be empty. Built
/// only from the kind, agent names and types and tool names; never from a
/// prompt, a message, agent text or tool input, which the events also carry:
///
/// - `Spawn`: the agent type. The task label is the agent's name, shown next
///   to every event anyway.
/// - `Finish`: nothing; the kind says "finished" or "failed".
/// - `Message`: "to" and the recipient's name when it resolves to an agent,
///   else nothing. The summary is left out, and so is an unresolved
///   recipient, which is free text.
/// - `Tool`: the tool name. The display detail (a command, a path) is left
///   out; with `--audit` the inspector lists the trail instead.
/// - `ToolError`: nothing. The event does not say which call failed.
/// - `Text`, `Prompt`: nothing; the text is left out.
/// - `Usage`: not listed.
fn label<'a>(world: &World, kind: &'a Kind) -> Option<(&'a str, EventKind, String)> {
    Some(match kind {
        Kind::Spawn { id, agent_type, .. } => {
            (id.as_str(), EventKind::Spawn, clean(agent_type, WORD_MAX))
        }
        Kind::Finish { id, ok: true, .. } => (id.as_str(), EventKind::Done, String::new()),
        Kind::Finish { id, ok: false, .. } => (id.as_str(), EventKind::Failed, String::new()),
        Kind::Message { from, to, .. } => {
            let text = match world.resolve(to).and_then(|t| world.agents.get(&t)) {
                Some(a) => format!("to {}", report::name_max(a, NAME_MAX)),
                None => String::new(),
            };
            (from.as_str(), EventKind::Message, text)
        }
        Kind::Tool { agent, tool, .. } => (agent.as_str(), EventKind::Tool, clean(tool, WORD_MAX)),
        Kind::ToolError { agent } => (agent.as_str(), EventKind::Error, String::new()),
        Kind::Text { agent, .. } => (agent.as_str(), EventKind::Text, String::new()),
        Kind::Prompt { agent, .. } => (agent.as_str(), EventKind::Prompt, String::new()),
        Kind::Usage { .. } => return None,
    })
}

/// The event list, in time order (ties keep their order), with details from
/// [`label`] and each agent's tool calls by tool name. An event names its
/// agent by `index`, its position in the agent list.
fn event_list<'a>(
    world: &World,
    events: &'a [Event],
    start: i64,
    index: &HashMap<&str, usize>,
) -> (Vec<Value>, HashMap<&'a str, HashMap<&'a str, u64>>) {
    let mut sorted: Vec<&Event> = events.iter().collect();
    sorted.sort_by_key(|e| e.ts);
    let mut out = Vec::new();
    let mut tools: HashMap<&str, HashMap<&str, u64>> = HashMap::new();
    // Agents that finished and have not acted since: a repeated finish is
    // not listed, as `World::apply` ignores it. What counts as acting is
    // `state::resumes`, the rule `World` resumes by.
    let mut finished: HashSet<&str> = HashSet::new();
    for e in sorted {
        if let Some(id) = resumes(&e.kind) {
            finished.remove(id);
        }
        let Some((agent, kind, text)) = label(world, &e.kind) else {
            continue;
        };
        let Some(&at) = index.get(agent) else {
            continue;
        };
        match &e.kind {
            Kind::Finish { .. } if !finished.insert(agent) => continue,
            Kind::Tool { tool, .. } => {
                *tools.entry(agent).or_default().entry(tool).or_insert(0) += 1;
            }
            _ => {}
        }
        out.push(json!({
            "t": off(e.ts, start),
            "a": at,
            "k": kind.name(),
            "l": text,
        }));
    }
    (out, tools)
}

fn tokens_json(a: &Agent) -> Value {
    json!({
        "input": a.tokens.input,
        "output": a.tokens.output,
        "cache_read": a.tokens.cache_read,
        "cache_write": a.tokens.cache_write(),
        "total": a.shown_tokens(),
    })
}

/// The JSON the viewer draws. See the README for its fields.
pub fn data(world: &World, events: &[Event], audit: bool) -> Value {
    let (start, end) = gantt::span(events, world);
    let rows = gantt::rows(world);
    let index: HashMap<&str, usize> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| (row.agent.id.as_str(), i))
        .collect();
    let (event_rows, tool_use) = event_list(world, events, start, &index);
    let agents: Vec<Value> = rows
        .iter()
        .map(|row| {
            let a = row.agent;
            // The parent's position in this list, the main agent's own for a
            // parent that never had a record.
            let parent = if a.id == ROOT {
                None
            } else {
                a.parent
                    .as_deref()
                    .filter(|p| *p != a.id)
                    .and_then(|p| index.get(p))
                    .or_else(|| index.get(ROOT))
            };
            let runs: Vec<[i64; 2]> = gantt::runs(a, start, end)
                .into_iter()
                .map(|(from, to)| [off(from, start), off(to, start)])
                .collect();
            let mut tools: Vec<(&str, u64)> = tool_use
                .get(a.id.as_str())
                .map(|m| m.iter().map(|(k, n)| (*k, *n)).collect())
                .unwrap_or_default();
            tools.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(y.0)));
            let tools: Vec<Value> = tools
                .into_iter()
                .map(|(t, n)| json!([clean(t, WORD_MAX), n]))
                .collect();
            // Cleaned and cut before sorting, so two names that read the same
            // once cleaned are listed once.
            let mut models: Vec<String> = a
                .by_model
                .iter()
                .map(|(m, _)| clean(m, WORD_MAX))
                .filter(|m| !m.is_empty())
                .collect();
            models.sort_unstable();
            models.dedup();
            let mut v = json!({
                "id": clean(&a.id, NAME_MAX),
                "name": report::name_max(a, NAME_MAX),
                "type": clean(&a.agent_type, WORD_MAX),
                "parent": parent,
                "depth": row.depth,
                "status": report::status_name(a.status),
                "health": report::health_name(world.health(a)),
                "reason": world.health_reason(a),
                "cost_usd": report::usd_json(a.cost()),
                "tokens": tokens_json(a),
                "models": models,
                "tool_calls": a.tools,
                "errors": a.errors,
                "tools": tools,
                "runs": runs,
                "dropped_pauses": a.dropped_pauses,
            });
            if audit {
                v["audit"] = report::audit_json(a);
            }
            v
        })
        .collect();
    let quiet: Vec<[i64; 2]> = gantt::quiet(events, world, start, end)
        .into_iter()
        .map(|(from, to)| [off(from, start), off(to, start)])
        .collect();
    let cost = report::session_cost(world);
    let failed = world
        .agents
        .values()
        .filter(|a| a.status == crate::state::Status::Failed)
        .count();
    json!({
        "schema": SCHEMA,
        "title": report::name_max(&world.agents[ROOT], NAME_MAX),
        "start_ms": report::start_ms(world),
        "span_ms": off(end, start),
        "totals": {
            "agents": rows.len(),
            "tool_calls": world.total_tools,
            "errors": report::errors(world),
            "tokens": world.total_tokens(),
            "cost_usd": report::usd_json(cost.usd),
            "cost_lower_bound": cost.lower_bound,
            "unpriced_agents": cost.unpriced,
            "duration_ms": report::session_duration_ms(world),
            "flagged": world.flagged(),
            "failed": failed,
        },
        "quiet": quiet,
        "agents": agents,
        "events": event_rows,
        "audit": audit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Access, Audit, Tokens};

    fn ev(ts: i64, kind: Kind) -> Event {
        Event { ts, kind }
    }
    fn spawn(id: &str, parent: &str, ty: &str, label: &str) -> Kind {
        Kind::Spawn {
            id: id.into(),
            parent: parent.into(),
            agent_type: ty.into(),
            label: label.into(),
        }
    }
    fn tool(agent: &str, name: &str, detail: &str, audit: Audit) -> Kind {
        Kind::Tool {
            agent: agent.into(),
            tool: name.into(),
            detail: detail.into(),
            key: 0,
            audit,
        }
    }
    fn finish(id: &str, ok: bool) -> Kind {
        Kind::Finish {
            id: id.into(),
            ok,
            tokens: None,
        }
    }

    /// Every kind of event, each carrying user content marked SECRET.
    fn session() -> Vec<Event> {
        vec![
            ev(
                1_000,
                Kind::Prompt {
                    agent: ROOT.into(),
                    text: "SECRET-PROMPT".into(),
                },
            ),
            ev(1_500, spawn("a1", ROOT, "explorer", "Map code")),
            ev(1_600, spawn("a2", "a1", "worker", "Fix it")),
            ev(
                1_700,
                Kind::Prompt {
                    agent: "a2".into(),
                    text: "SECRET-SUBPROMPT".into(),
                },
            ),
            ev(
                2_000,
                tool(
                    "a1",
                    "Bash",
                    "SECRET-DETAIL",
                    Audit::new(Access::Execute, ["cargo test SECRET-AUDIT"]),
                ),
            ),
            ev(2_100, Kind::ToolError { agent: "a1".into() }),
            ev(
                2_200,
                Kind::Text {
                    agent: "a1".into(),
                    text: "SECRET-TEXT".into(),
                },
            ),
            ev(
                2_300,
                Kind::Message {
                    from: "a1".into(),
                    to: "a2".into(),
                    summary: "SECRET-MESSAGE".into(),
                },
            ),
            ev(
                2_350,
                Kind::Message {
                    from: "a1".into(),
                    to: "SECRET-RECIPIENT".into(),
                    summary: "SECRET-MESSAGE".into(),
                },
            ),
            ev(
                2_400,
                Kind::Usage {
                    agent: "a1".into(),
                    tokens: Tokens {
                        input: 1_000,
                        output: 500,
                        ..Tokens::default()
                    },
                    model: "claude-opus-5-5".into(),
                },
            ),
            ev(3_000, finish("a2", false)),
            ev(4_000, finish("a1", true)),
            ev(4_100, finish("a1", true)),
            // Resumed after it finished: a pause from 4_000 to 9_000.
            ev(9_000, tool("a1", "Read", "SECRET-DETAIL", Audit::default())),
            ev(10_000, finish("a1", true)),
            // A finish for something that is not an agent.
            ev(10_500, finish("shell-task", true)),
        ]
    }

    fn build(events: &[Event]) -> World {
        let mut w = World::new("proj");
        report::load(&mut w, events);
        w
    }

    /// The JSON embedded in a page, parsed the way the viewer parses it.
    fn embedded(page: &str) -> Value {
        let open = "<script type=\"application/json\" id=\"session-data\">";
        let from = page.find(open).expect("data block") + open.len();
        let to = from + page[from..].find("</script>").expect("end of data block");
        serde_json::from_str(&page[from..to]).expect("data block is JSON")
    }

    fn page(events: &[Event], audit: bool) -> String {
        render(&build(events), events, audit)
    }

    /// The parts of the page that are not session data: the template, the
    /// stylesheet and the script.
    fn code_parts() -> [&'static str; 3] {
        [TEMPLATE, CSS, JS]
    }

    #[test]
    fn page_has_no_external_reference() {
        let demo = crate::demo::fixed(7, 90);
        for out in [
            page(&session(), false),
            page(&session(), true),
            render(&build(&demo), &demo, true),
        ] {
            // Compared in lower case: HTML and URL schemes ignore case.
            let out = out.to_ascii_lowercase();
            for bad in [
                "http://",
                "https://",
                "=\"//",
                "='//",
                "=//",
                "@import",
                "url(",
                "fetch",
                "xmlhttprequest",
                "websocket",
                "eventsource",
                "sendbeacon",
                "import(",
                "<link",
                "<iframe",
                "<object",
                "<embed",
                "<img",
                "<a ",
                "<form",
                "<base",
                "new image",
                "window.open",
                "location",
                "srcdoc",
                " src=",
                " href=",
                " action=",
                " formaction=",
            ] {
                assert!(!out.contains(bad), "page contains {bad:?}");
            }
        }
    }

    #[test]
    fn page_sets_a_content_security_policy_that_blocks_the_network() {
        let out = page(&session(), false);
        let csp = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
                   style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
                   base-uri 'none'; form-action 'none'\">";
        assert!(out.contains(csp), "missing CSP");
        assert!(
            !out.contains("img-src"),
            "nothing in the page loads an image"
        );
        // Before anything else the browser would load or run.
        let at = out.find(csp).unwrap();
        assert!(at < out.find("<style").unwrap() && at < out.find("<script").unwrap());
        assert_eq!(out.matches("http-equiv").count(), 1);
    }

    /// A tripwire, not a proof: it catches the plain ways of turning text
    /// into markup, code or a navigation, and the obvious ways of hiding one.
    /// What keeps the page safe is that the viewer only ever calls
    /// `textContent`, `createElement`, `createTextNode` and `setAttribute`
    /// with a fixed name, and the Content-Security-Policy.
    #[test]
    fn viewer_never_turns_text_into_markup_or_code() {
        for part in code_parts() {
            let lower = part.to_ascii_lowercase();
            for bad in [
                "innerhtml",
                "outerhtml",
                "insertadjacenthtml",
                "document.write",
                "eval(",
                "new function",
                "settimeout(\"",
                "settimeout('",
                "settimeout(",
                "setinterval(",
                "createcontextualfragment",
                "domparser",
                "srcdoc",
                ".href",
                ".src",
                "location",
                "window.open",
                "<a ",
                "<form",
                "new image",
                "globalthis",
                "window[",
                "document[",
                "this[",
                "reflect.",
                "import(",
                "setattribute(\"on",
                "setattribute('on",
                "setattribute(\"style",
                "setattribute(\"href",
                "setattribute(\"src",
                "setattributens",
                "setattributenode",
                "attributes[",
                "dangerouslyset",
            ] {
                assert!(!lower.contains(bad), "viewer code contains {bad:?}");
            }
            // "Function(" as a constructor; `function (` with a space is not.
            assert!(!part.contains("Function("), "viewer code builds code");
        }
        assert!(JS.contains("textContent"));
    }

    /// Names of a dangerous property or attribute assembled from pieces are
    /// out of reach of a text scan, so this refuses the shapes they need: a
    /// property read with a quoted name, a computed attribute name, and a
    /// string literal that is a piece of such a name.
    #[test]
    fn viewer_builds_no_property_names_from_pieces() {
        let bytes = JS.as_bytes();
        for (at, &c) in bytes.iter().enumerate() {
            // `x["name"]` or `x['name']`; an array literal follows `(`, `,`,
            // `=`, `:` or `return`, never an identifier or a closing bracket.
            if c == b'[' && at > 0 {
                let prev = bytes[at - 1];
                let next = bytes.get(at + 1).copied().unwrap_or(b' ');
                let access = prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b']' | b')');
                assert!(
                    !(access && matches!(next, b'"' | b'\'' | b'`')),
                    "property read with a quoted name near byte {at}"
                );
            }
        }
        // Every `setAttribute` names its attribute with a literal from a
        // short list; none is computed.
        let allowed = [
            "aria-pressed",
            "aria-hidden",
            "aria-current",
            "tabindex",
            "title",
            "data-t",
        ];
        let mut seen = 0;
        for piece in JS.split("setAttribute(").skip(1) {
            let name = piece
                .strip_prefix('"')
                .and_then(|p| p.split('"').next())
                .expect("setAttribute takes a literal name");
            assert!(allowed.contains(&name), "setAttribute({name:?})");
            seen += 1;
        }
        assert!(seen > 3);
        // No string literal that is the start or end of a risky name.
        let lower = JS.to_ascii_lowercase();
        for piece in [
            "\"inner\"",
            "\"outer\"",
            "\"html\"",
            "\"src\"",
            "\"href\"",
            "\"srcdoc\"",
            "\"on\"",
            "\"onclick\"",
            "\"style\"",
            "\"location\"",
            "\"eval\"",
            "\"function\"",
            "\"constructor\"",
            "\"__proto__\"",
            "\"prototype\"",
        ] {
            assert!(!lower.contains(piece), "viewer holds the literal {piece}");
        }
    }

    #[test]
    fn hostile_names_stay_text_and_round_trip() {
        let script = "</script><script>alert(1)</script>";
        let img = "<img src=x onerror=alert(1)>";
        let comment = "<!-- a\u{2028}b\u{2029}c & d -->";
        let events = vec![
            ev(1_000, spawn("x1", ROOT, "worker", script)),
            ev(1_100, spawn("x2", ROOT, img, img)),
            ev(1_200, spawn("x3", "x1", "worker", comment)),
            ev(1_300, tool("x2", script, "", Audit::default())),
        ];
        let mut w = World::new(script);
        report::load(&mut w, &events);
        for audit in [false, true] {
            let out = render(&w, &events, audit);
            // The template's two script elements: the data and the viewer.
            assert_eq!(out.matches("<script").count(), 2, "{out}");
            assert_eq!(out.matches("</script").count(), 2);
            assert!(!out.contains("<img") && !out.contains("<!--"));
            assert!(!out.contains('\u{2028}') && !out.contains('\u{2029}'));
            let v = embedded(&out);
            let names: Vec<&str> = v["agents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["name"].as_str().unwrap())
                .collect();
            // `clean` turns the line and paragraph separators into spaces;
            // everything else arrives as written.
            assert_eq!(
                names,
                [script, script, "<!-- a b c & d -->", img],
                "names after a JSON parse"
            );
            assert_eq!(v["title"], script);
            assert_eq!(v["agents"][3]["type"], img);
            // The title element holds it as text.
            assert!(out.contains(
                "<title>&lt;/script&gt;&lt;script&gt;alert(1)&lt;/script&gt; · neonhive</title>"
            ));
        }
        // Separators reach the JSON escaped, through a type label.
        let raw = Value::String("a\u{2028}b\u{2029}</script>".into());
        let s = script_json(&raw);
        assert_eq!(s, "\"a\\u2028b\\u2029\\u003c\\/script\\u003e\"");
        assert_eq!(serde_json::from_str::<Value>(&s).unwrap(), raw);
    }

    #[test]
    fn a_title_that_looks_like_a_placeholder_stays_text() {
        let w = World::new("{{JS}} {{DATA}}");
        let out = render(&w, &[], false);
        assert_eq!(out.matches("<script").count(), 2);
        assert_eq!(embedded(&out)["title"], "{{JS}} {{DATA}}");
        assert!(out.contains("<title>{{JS}} {{DATA}} · neonhive</title>"));
    }

    #[test]
    fn output_is_deterministic() {
        let events = session();
        let a = page(&events, true);
        for _ in 0..5 {
            assert_eq!(page(&events, true), a);
        }
        let demo = crate::demo::fixed(7, 90);
        let first = render(&build(&demo), &demo, true);
        let again = crate::demo::fixed(7, 90);
        assert_eq!(render(&build(&again), &again, true), first);
    }

    #[test]
    fn labels_never_carry_prompts_messages_text_or_tool_input() {
        let out = page(&session(), false);
        assert!(!out.contains("SECRET"), "{out}");
        let v = embedded(&out);
        // Agents by position: main, a1, a2.
        let ids = ["main", "a1", "a2"];
        let list: Vec<(String, String, String)> = v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let s = |k: &str| e[k].as_str().unwrap().to_string();
                let at = e["a"].as_u64().unwrap() as usize;
                (ids[at].to_string(), s("k"), s("l"))
            })
            .collect();
        // Each fact once: the kind is its own field, the detail adds to it.
        let want = [
            ("main", "prompt", ""),
            ("a1", "spawn", "explorer"),
            ("a2", "spawn", "worker"),
            ("a2", "prompt", ""),
            ("a1", "tool", "Bash"),
            ("a1", "error", ""),
            ("a1", "text", ""),
            ("a1", "message", "to Fix it"),
            ("a1", "message", ""),
            ("a2", "failed", ""),
            ("a1", "done", ""),
            ("a1", "tool", "Read"),
            ("a1", "done", ""),
        ];
        let want: Vec<(String, String, String)> = want
            .iter()
            .map(|(a, k, l)| (a.to_string(), k.to_string(), l.to_string()))
            .collect();
        assert_eq!(list, want);
        let times: Vec<i64> = v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["t"].as_i64().unwrap())
            .collect();
        assert_eq!(times[0], 0);
        assert!(times.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn audit_entries_match_report_audit() {
        let events = session();
        let w = build(&events);
        let plain = embedded(&render(&w, &events, false));
        assert_eq!(plain["audit"], false);
        assert!(plain["agents"][1].get("audit").is_none());
        let with = embedded(&render(&w, &events, true));
        assert_eq!(with["audit"], true);
        let report: Value = serde_json::from_str(&report::json_with(&w, true)).unwrap();
        for a in with["agents"].as_array().unwrap() {
            let r = report["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == a["id"])
                .unwrap();
            assert_eq!(a["audit"], r["audit"], "{}", a["id"]);
        }
        let a1 = &with["agents"][1];
        assert_eq!(
            a1["audit"]["entries"][0]["target"],
            "cargo test SECRET-AUDIT"
        );
    }

    #[test]
    fn agents_carry_tree_status_flags_cost_and_runs() {
        let events = session();
        let v = embedded(&page(&events, false));
        let agents = v["agents"].as_array().unwrap();
        let ids: Vec<&str> = agents.iter().map(|a| a["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["main", "a1", "a2"]);
        // A parent is its position in the list.
        assert_eq!(agents[0]["parent"], Value::Null);
        assert_eq!(agents[1]["parent"], 0);
        assert_eq!(agents[2]["parent"], 1);
        assert_eq!(v["schema"], 2);
        assert_eq!(agents[2]["depth"], 2);
        assert_eq!(agents[2]["status"], "failed");
        assert_eq!(agents[1]["status"], "done");
        // From its spawn to the first finish, then from the resume to the last.
        assert_eq!(agents[1]["runs"], json!([[500, 3_000], [8_000, 9_000]]));
        assert_eq!(agents[1]["tools"], json!([["Bash", 1], ["Read", 1]]));
        assert_eq!(agents[1]["tool_calls"], 2);
        assert_eq!(agents[1]["errors"], 1);
        assert_eq!(agents[1]["models"], json!(["claude-opus-5-5"]));
        assert!(agents[1]["cost_usd"].as_f64().unwrap() > 0.0);
        let t = &v["totals"];
        assert_eq!(t["agents"], 3);
        assert_eq!(t["tool_calls"], 2);
        assert_eq!(t["errors"], 1);
        assert_eq!(t["failed"], 1);
        assert_eq!(t["duration_ms"], 9_500);
        assert_eq!(v["span_ms"], 9_500);
        assert_eq!(v["start_ms"], 1_000);
    }

    #[test]
    fn flagged_agents_carry_their_reason() {
        let mut events = vec![ev(1_000, spawn("loop", ROOT, "worker", "Loops"))];
        for i in 0..4 {
            let mut k = tool("loop", "Bash", "", Audit::default());
            if let Kind::Tool { key, .. } = &mut k {
                *key = 7;
            }
            events.push(ev(2_000 + i * 1_000, k));
        }
        let v = embedded(&page(&events, false));
        assert_eq!(v["totals"]["flagged"], 1);
        assert_eq!(v["agents"][1]["health"], "looping");
        assert_eq!(v["agents"][1]["reason"], "loop: Bash x4");
        assert_eq!(v["agents"][0]["reason"], Value::Null);
    }

    /// The event list must agree with the chart about how an agent ended.
    #[test]
    fn a_failure_after_a_usage_only_line_is_listed() {
        let usage = Kind::Usage {
            agent: "a1".into(),
            tokens: Tokens {
                input: 10,
                ..Tokens::default()
            },
            model: "claude-opus-5-5".into(),
        };
        let events = vec![
            ev(10_000, spawn("a1", ROOT, "worker", "Job")),
            ev(20_000, finish("a1", true)),
            ev(30_000, usage),
            ev(40_000, finish("a1", false)),
        ];
        let w = build(&events);
        assert_eq!(w.agents["a1"].status, crate::state::Status::Failed);
        let v = embedded(&render(&w, &events, false));
        assert_eq!(v["agents"][1]["status"], "failed");
        let kinds: Vec<&str> = v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["k"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["spawn", "done", "failed"]);
        // A late tool error is not a resume: the second finish stays unlisted.
        let events = vec![
            ev(10_000, spawn("a1", ROOT, "worker", "Job")),
            ev(20_000, finish("a1", true)),
            ev(30_000, Kind::ToolError { agent: "a1".into() }),
            ev(40_000, finish("a1", false)),
        ];
        let v = embedded(&render(&build(&events), &events, false));
        assert_eq!(v["agents"][1]["status"], "done");
        assert_eq!(v["events"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn long_and_odd_model_names_and_ids_are_cleaned() {
        let hostile = format!("m\u{0}\nx\u{202e}{}", "z".repeat(100_000));
        let tokens = Tokens {
            input: 5,
            ..Tokens::default()
        };
        let usage = |model: &str| Kind::Usage {
            agent: "a1".into(),
            tokens,
            model: model.into(),
        };
        let id = format!("id\n\u{202e}{}", "i".repeat(10_000));
        let events = vec![
            ev(1_000, spawn(&id, ROOT, "worker", "Job")),
            ev(1_100, spawn("a1", ROOT, "worker", "Job")),
            ev(2_000, usage(&hostile)),
            ev(2_100, usage(&format!("{hostile}!"))),
            ev(2_200, usage("claude-opus-5-5")),
        ];
        let out = page(&events, false);
        assert!(out.len() < 100_000, "{} bytes", out.len());
        let v = embedded(&out);
        for a in v["agents"].as_array().unwrap() {
            let id = a["id"].as_str().unwrap();
            assert!(id.chars().count() <= NAME_MAX, "{}", id.len());
            assert!(!id.contains(['\n', '\u{0}', '\u{202e}']));
        }
        let models: Vec<&str> = v["agents"][2]["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap())
            .collect();
        // The two long names read the same once cut, so they are listed once.
        assert_eq!(models.len(), 2, "{models:?}");
        for m in &models {
            assert!(m.chars().count() <= WORD_MAX, "{}", m.len());
            assert!(!m.contains(['\n', '\u{0}', '\u{202e}']));
        }
        assert!(models.contains(&"claude-opus-5-5"));
        assert!(models.iter().any(|m| m.starts_with("m x")), "{models:?}");
    }

    #[test]
    fn agents_named_like_object_properties_are_embedded_by_position() {
        let events = vec![
            ev(1_000, spawn("__proto__", ROOT, "worker", "Proto")),
            ev(1_100, spawn("constructor", "__proto__", "worker", "Ctor")),
            ev(1_200, tool("__proto__", "Read", "", Audit::default())),
            ev(1_300, tool("constructor", "toString", "", Audit::default())),
            ev(1_400, finish("constructor", true)),
        ];
        let v = embedded(&page(&events, false));
        let agents = v["agents"].as_array().unwrap();
        let ids: Vec<&str> = agents.iter().map(|a| a["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["main", "__proto__", "constructor"]);
        assert_eq!(agents[2]["parent"], 1);
        // Events name agents by position, so a lookup by id never happens.
        let who: Vec<u64> = v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["a"].as_u64().unwrap())
            .collect();
        assert_eq!(who, [1, 2, 1, 2, 2]);
        // The tables the viewer looks data up in have no prototype.
        assert!(JS.contains("Object.create(null)"));
        assert!(!JS.contains("= {};"), "an object literal used as a table");
    }

    #[test]
    fn odd_input_never_panics() {
        // Nothing at all.
        let empty = World::new("");
        let v = embedded(&render(&empty, &[], false));
        assert_eq!(v["agents"].as_array().unwrap().len(), 1);
        assert_eq!(v["events"], json!([]));
        assert_eq!(v["agents"][0]["runs"], json!([[0, 0]]));
        // One event, with no time.
        let one = vec![ev(0, tool(ROOT, "Read", "", Audit::default()))];
        let v = embedded(&page(&one, true));
        assert_eq!(v["events"].as_array().unwrap().len(), 1);
        assert_eq!(v["start_ms"], Value::Null);
        // An agent whose parent never had a record of its own, a self
        // parent and a cycle.
        let orphans = vec![
            ev(5, spawn("kid", "ghost", "worker", "Orphan")),
            ev(6, spawn("me", "me", "worker", "Self")),
            ev(7, spawn("p", "q", "worker", "P")),
            ev(8, spawn("q", "p", "worker", "Q")),
        ];
        let v = embedded(&page(&orphans, false));
        let n = v["agents"].as_array().unwrap().len();
        assert_eq!(n, build(&orphans).agents.len());
        // Extreme timestamps, as far as `World` itself takes them.
        for (a, b) in [
            (0, i64::MAX),
            (i64::MAX - 1, i64::MAX),
            (-5, 1),
            (1, i64::MAX),
        ] {
            let events = vec![
                ev(a, spawn("x", ROOT, "worker", "X")),
                ev(b, finish("x", false)),
                ev(a, Kind::ToolError { agent: "x".into() }),
            ];
            let out = page(&events, true);
            let v = embedded(&out);
            for e in v["events"].as_array().unwrap() {
                assert!(e["t"].as_i64().unwrap() >= 0);
            }
        }
    }

    #[test]
    fn no_rust_network_code() {
        // Every Rust file under src/, read at test time so a new file is
        // covered too. The names are assembled so this test does not match
        // itself.
        let bad = [
            format!("std::{}", "net"),
            format!("{}Stream", "Tcp"),
            format!("{}Listener", "Tcp"),
            format!("{}Socket", "Udp"),
        ];
        let mut dirs = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let src = std::fs::read_to_string(&path).unwrap();
                    for b in &bad {
                        assert!(!src.contains(b.as_str()), "{} uses {b}", path.display());
                    }
                    seen += 1;
                }
            }
        }
        assert!(seen > 10, "only {seen} Rust files found");
    }
}
