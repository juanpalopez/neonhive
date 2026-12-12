# Architecture

neonhive is a pipeline. Each stage knows only about the stage before it. Only the
source adapters know which agent tool wrote a session (Claude Code and Codex CLI
today, plus the synthetic demo), so the rest is the same for every tool.

```
transcript files ──▶ Source ──▶ Event ──▶ World ──▶ App ──▶ ui
                     claude.rs  event.rs  state.rs  app.rs  ui.rs
                     codex.rs                │
                     demo.rs                 ├──▶ report.rs  (Markdown, JSON)
                                             └──▶ html.rs    (one HTML page)
```

## Events (`src/event.rs`)

Everything the UI can show is one of eight events:

| Event | Meaning |
| --- | --- |
| `Spawn { id, parent, agent_type, label }` | A subagent started |
| `Finish { id, ok, tokens }` | A subagent returned or failed |
| `Message { from, to, summary }` | One agent sent a message to another |
| `Tool { agent, tool, detail, key, audit }` | An agent called a tool |
| `ToolError { agent }` | A tool call failed |
| `Usage { agent, tokens, model }` | Tokens used by one model response, split into input, output, cache read and cache write (5-minute and 1-hour kept apart) |
| `Text { agent, text }` | An agent wrote text |
| `Prompt { agent, text }` | An agent received its prompt |

Each event carries a timestamp in Unix milliseconds. The top-level agent always
has the id `main` (`event::ROOT`).

**Audit.** Every `Tool` carries an `Audit`: what the call did on the machine, as
one or more `Access` kinds (`Read`, `Write`, `Execute`, `Network`), each with its
targets (paths, a command line, a URL, a search query), or none for `Other`. Most
calls have one kind; a shell script that changes directory and applies a patch
is `Execute` and `Write` (`Audit::and`). Tool names differ between agent tools, so
the adapter classifies its own calls and nothing after it looks at a tool name
for this. A tool the adapter does not know, or a known one whose input lacks the
expected field, is `Other` with no target. `Audit::new` (a fetch for `Network`)
and `Audit::search` (a web search, target `search: <query>`) are the only ways
to build one, and they bound what is kept: each target on one line without
control characters and at most 160 chars, at most 16 targets per call, and a
fetched URL through `event::strip_url`, which fails closed: credentials up to
the last `@` of the host part dropped, cut at `?` or `#`, only the scheme for
anything but `http` and `https`, and only `scheme://…` when the host is not
certain (not a plausible host, or an `@` after a `?` or `#` before the first
`/`). With no
target left the audit is `Other`. Targets keep wide characters as written; the
UI replaces them for the cell width only when drawing. Adapters pass paths
through `event::tidy_path`, which makes them relative to the session's first
working directory, or to `~`, when they are inside it, and command text through
`event::tidy_command`, which writes the home directory as `~`.

## Sources

A source implements one method:

```rust
pub trait Source {
    fn poll(&mut self) -> Vec<Event>;
}
```

The first call returns the whole history of the session. Later calls return only
what is new. The app calls `poll` four times a second.

### Claude Code (`src/claude.rs`)

A Claude Code session is a set of JSON Lines files:

```
~/.claude/projects/<project>/<session>.jsonl                          main agent
~/.claude/projects/<project>/<session>/subagents/agent-<id>.jsonl     one per subagent
~/.claude/projects/<project>/<session>/subagents/agent-<id>.meta.json type, description, spawning tool call
```

The adapter keeps a byte offset per file and reads only appended bytes. A line
that is not yet complete is held back until the rest arrives.

How lines become events:

- An `assistant` line holds content blocks. A `tool_use` block becomes a `Tool` event, a `SendMessage` tool call becomes a `Message`, a `text` block becomes `Text`. An `Agent` tool call is remembered: its id tells us later who spawned whom.
- A new `agent-<id>.jsonl` file becomes a `Spawn`. The parent is whoever made the tool call named in the `.meta.json` file. This is how nested subagents get the right parent.
- A background subagent finishes with a task notification in its parent's transcript, written as an attachment, as a queue operation, as a user turn that is the notification, or several of these at once; a foreground subagent finishes with a tool result. All become `Finish`. A notification only counts when it opens the text, so one quoted inside a file or command output does not.
- Every `Tool` event carries a `key`: a stable 64-bit hash of the tool name and the full input JSON. The display `detail` is lossy (a basename, a truncated command), so health compares keys, never details.
- Audit (`audit` in `claude.rs`): `Read`, `NotebookRead` and `LS` are reads of their path; `Grep` and `Glob` are reads of their `path`; with none, a `Glob` whose pattern is absolute reads the literal directory the pattern starts with, and otherwise the read is of `.` (a `Grep` pattern matches content, not paths); `Write`, `Edit`, `MultiEdit` and `NotebookEdit` are writes; `Bash` executes its `command`; `WebFetch` is network use of its `url` and `WebSearch` a search for its `query` (`Audit::search`). Everything else, MCP tools included, is `Other`. The working directory is the `cwd` of the first line that has one.
- Token usage is repeated on every line of a multi-line model response, so it is counted once per response id.
- Cache writes come as a combined count plus an optional 5-minute / 1-hour split (`cache_creation`). Both parts are deduplicated per response id like the rest. A line with no split counts as 5-minute; when the parts disagree with the combined count, the combined count wins and the 1-hour part is capped at it (`Tokens::split_cache_write`).
- The token count shown for an agent is input + output + cache writes. Cache reads are tracked but left out of that number: a session re-reads the same cached context on every turn, so adding reads would count it once per turn. The inspector shows all four.

This format is not a published contract. The adapter treats every field as
optional and skips lines it cannot parse.

### Codex CLI (`src/codex.rs`)

Codex writes one "rollout" file per thread:

```
$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl       CODEX_HOME defaults to ~/.codex
$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<time>-<thread id>.jsonl.zst   the same file once idle for 7 days
$CODEX_HOME/session_index.jsonl                                        {id, thread_name, updated_at}, last one wins
```

The format was learned from rollout files written by Codex CLI 0.163 to 0.171
(2026) and by releases from August to October 2025, and from the open-source
Codex repository (`codex-rs/protocol`, `codex-rs/rollout`). Two line formats
exist, and the adapter handles both:

- **Legacy** (2025): the first line is `{id, timestamp, instructions, git}`; every later line is a bare response item (`message`, `reasoning`, `function_call`, `function_call_output`) or a `{record_type: "state"}` marker. Lines have no timestamp of their own and there is no token usage, so every event takes the header's time and the session shows no tokens.
- **Envelope**: every line is `{timestamp, type, payload}`. `session_meta` opens the file (thread id, cwd, source, parent thread), `turn_context` carries the model, `response_item` is model input and output, `event_msg` holds events. Within this format, `session_meta.history_mode` is `legacy` (events such as `user_message` and `agent_message`) or `paginated` (events are `item_completed` with a typed item). All local 2026 files are paginated; the legacy history mode is handled from the source code only.

The adapter is picked per file in `main.rs`: a name `rollout-*.jsonl`, a `.jsonl.zst`
name, or a first line that is `session_meta` or a legacy header selects Codex;
anything else is Claude Code. Plain files are tailed like Claude transcripts
(byte offset, carry buffer for a partial line). Compressed files are cold, so they
are decoded once with `ruzstd`.

How records become events:

| Record | Event |
| --- | --- |
| `event_msg` `item_completed` `UserMessage`; `event_msg` `user_message`; legacy bare `message` with role `user` (skipping injected `<environment_context>` and `<user_instructions>`) | `Prompt` |
| `response_item` `message` with role `assistant` | `Text` |
| `function_call`, `custom_tool_call`, `local_shell_call`, `web_search_call` | `Tool`. `shell` shows the script of `sh -lc <script>`; a patch, through the shell or the `apply_patch` tool, shows the first file and how many more; anything else shows its first string argument. MCP calls are named `<namespace>.<name>`. |
| Code-mode `exec` call (a `custom_tool_call` whose input is a script) | Held back. The commands, patches and MCP calls the script makes arrive as `item_completed` items between the call and its output, and those are shown. A script with no such item is shown as `exec` when its output arrives, at the time of the call. |
| `item_completed` `CommandExecution`, `FileChange`, `McpToolCall`, `DynamicToolCall`, `WebSearch`, `ImageView`, `ImageGeneration`, `Extension` (`web.search`, `image_gen.generation`), `CollabAgentToolCall` | `Tool`. A command whose `parsed_cmd` is a read, a search or a listing is shown as `read`, `search` or `list_files`, otherwise `shell`. An item whose id is a call already shown (a direct MCP call) adds no second `Tool`. |
| Item `status` `failed` or `declined`, a non-zero `exit_code`, MCP `isError` or `error`, `success: false`, an extension `failure`; a script output starting `Script failed`; a legacy shell output whose `metadata.exit_code` is not zero | `ToolError` |
| The same calls and items, for the audit | Shell calls (`shell`, `container.exec`, `local_shell`, `shell_command`, `exec_command`, `local_shell_call`) and `CommandExecution` items execute their command line, with the home directory as `~`; a `CommandExecution` whose `parsed_cmd` holds only reads, searches and listings is a read of those paths (`.` where none is given). Patch text never reaches a command target, by a whitelist (no shell parsing). An argv of exactly `apply_patch` (or `applypatch`) and its patch writes the files the patch names. A script that may hold a patch (`patch_related`: it names a patch tool, holds `*** Begin Patch`, or holds `<<` and a patch line) is matched by `known_patch` against two exact shapes, start to end: optional `cd <plain word> && ` prefixes, the tool, then either ` <<'TAG'` or ` <<"TAG"`, a newline, one patch from a `*** Begin Patch` line to an `*** End Patch` line, and a line that is exactly TAG; or blanks and one single-quoted patch. Only blanks may follow; a carriage return or other control character, a line ending in `\`, or a second patch anywhere fails the match. A match writes the patch's files and, with a `cd` prefix, executes `cd … && apply_patch …`. Any other patch-related script fails closed (`cut_before_patch`): it executes only the plain text before the first tool name, `<<`, `*** ` or quote (nothing when that text holds `\`, `$`, a backquote or non-ASCII), followed by `… (rest of script not shown)`, and writes nothing. So no patch line is shown, and every command the shell runs is shown or after that mark; both can be checked without a shell (see the generated-script test). The `apply_patch` tool and a `FileChange` are writes of the files they name, a rename's new name (`*** Move to:`, `move_path`) included. `web_search_call`, `WebSearch` and the `web.search` extension are searches (`Audit::search`), or a fetch of the URL of an `open_page`. `view_image` and `ImageView` are reads. A code-mode `exec` shown on its own is `Other`: its source is a script, and its first line can be text the agent wrote. MCP, dynamic and collaboration calls and everything else are `Other`. The working directory is the first `cwd` of `session_meta` or a `turn_context`. |
| `event_msg` `token_count` | `Usage`, see below |
| A rollout file whose `session_meta` names a parent thread | `Spawn` |
| `event_msg` `task_complete` / `turn_aborted` in a subagent's file | `Finish` (`ok` true / false). The top-level agent waits for the human and never finishes. |
| `inter_agent_communication`, `response_item` `agent_message` | `Message`, when both agent paths are known; counted once if it is written in both agents' files |

Reasoning (encrypted, with optional summaries), `world_state`, `compacted`,
`token_usage_record`, `thread_settings_applied` and `additional_tools` lines are
skipped, as is everything unknown.

Every `Tool` carries a `key` hashed from the full input: the tool name and the
arguments JSON for calls, the script text for `exec`, and for completed items the
item with its id, timing, status and results removed. Two runs of the same
command therefore match even though their ids and outcomes differ.

**Tokens.** `token_count.info.total_token_usage` is cumulative for the thread, and
the same total is often written twice (a rate-limit update repeats it). The adapter
emits the increase since the previous total; when a total goes down it uses
`last_token_usage` instead. Codex counts cached tokens inside `input_tokens` (its
own display uses input minus cached as the uncached part; locally,
`total_tokens` = input + output in 319 of 321 records), and reasoning tokens inside
`output_tokens`. So `Tokens.input` = `input_tokens` - `cached_input_tokens`,
`Tokens.cache_read` = `cached_input_tokens`, `Tokens.output` = `output_tokens`.
Codex also records `cache_write_input_tokens`. It is zero in every local file, its
relation to `input_tokens` is not documented, and OpenAI's cache lifetimes (30
minutes, 12 hours) do not match the 5-minute / 1-hour split in `Tokens`, so cache
writes are left at zero. Summed increases matched the final cumulative total of
every local session exactly. `token_usage_record` lines repeat the same usage per
response and are skipped so nothing is counted twice.

**Subagents.** Codex has them. A subagent is a thread of its own with its own
rollout file in the same date tree. Its `session_meta` names the parent in
`parent_thread_id` or in `source.subagent.thread_spawn.parent_thread_id`, and
carries `agent_role`, `agent_nickname` and `agent_path` (`/root/<name>`; the
top-level agent is `/root`). Every 2 seconds the adapter reads the first line of
rollout files dated on or after the session's day; a thread whose parent is the
session or one of its subagents becomes a `Spawn` (id: the thread id, type: the
role, label: the nickname or path). Its file is then tailed like the root. The
session list hides subagent threads and counts them toward the session they
descend from. None of the local sessions used subagents, so this path is built
from the source code and tested with synthetic files only. Not handled yet:
`CollabAgentToolCall` states (`agents_states`) as a second source of `Finish`,
forks (`forked_from_id`), and review or compaction threads that name no parent.

### Demo (`src/demo.rs`)

A scripted generator. Its time advances by 250 ms per `poll` instead of following
the wall clock, so a given seed always produces the same frames. Tests and
screenshots rely on that.

## World (`src/state.rs`)

`World::apply` folds events into state: a map of agents, their spawn order, a
bounded log and running totals. It is tolerant of disorder:

- An event for an agent that has not spawned yet creates a placeholder; the real `Spawn` fills it in.
- A repeated `Finish` is ignored.
- Activity from a finished agent marks it running again (it was resumed).
- A `Finish` for an unknown id is dropped (background shell tasks send the same notification as agents).

Each agent keeps an `AuditTrail` built from the `Audit` of its tool calls: one
entry per distinct kind and target with a count and the time of the latest call,
and a count of calls per kind (a call with two kinds counts under both). It holds
at most 50 entries of each kind (`AUDIT_CAP`), 200 in all, so one busy kind never
pushes another out; a repeated target only raises its count, and when a kind is
full its entry used longest ago is dropped and counted in `dropped`. So memory
per agent is bounded (about 20 KB, 140 KB at worst) however long the session
runs, and the call counts stay complete. The inspector and `neonhive report
--audit` read the trail; neither knows a tool name. `neonhive report` without
`--audit` leaves it out.

Cost is derived, not stored: `Agent::cost` prices each entry of the agent's
per-model token split with `pricing::cost`, and `World::cost_summary` and
`World::cost_by_type` add those up. `src/pricing.rs` holds the price table as
data (model id families and their rates), merged with an optional `--prices`
file; nothing else knows which vendor a model belongs to.
### Health (`src/health.rs`)

Each agent carries a small `Tracker` that `apply` feeds with its tool calls,
tool errors, text and messages. `World::health` combines it with the world clock
into a flag: `Erroring` (3 failed calls in a row), `Looping` (the same call key
4 times in a row, each repeat issued within 60 seconds of the previous one) or
`Stalled` (running but silent for 10 minutes after text, or 30 after a tool
call or message, which may be a long build). The repeat window separates loops
from polling: on real transcripts, identical calls re-issued without waiting
came 2 to 10 seconds apart, while polls that waited were at least 256 seconds
apart. Silence counts from the last activity, tool errors included, and an
error does not end the wait for a call: a sibling call may still be running.
The main agent, which waits for the human, any agent with a running subagent,
and an agent that finished once and was resumed (its second completion is often
not written) are never stalled. Errors arrive after the call they belong to, so
a call followed by another call or by text with no error between counts as a
success and ends a streak; with parallel calls a sibling's success between two
errors is not seen, so failures from one batch add up. Time is
`World::now_ts` or event time, never the wall clock, so replays flag the same
agents at the same moments. `apply` re-checks the agent an event belongs to and
logs a line when it is first flagged; stalls happen with no event at all, so the
app also calls `sweep_health` after it moves the clock. The flag is stored on
the agent, so views read it instead of re-assessing every frame.

`apply` also queues animation requests (`Fx`): a packet between two agents or a
flash on one. When history is loaded in bulk these are suppressed.

## App (`src/app.rs`)

The view model. It owns:

- **Playback.** In live mode every event is applied as it arrives. In replay mode a virtual clock advances at the chosen speed and events are applied when the clock passes them. Gaps longer than one second of wall time are skipped.
- **Stepping.** A paused replay steps forward one timestamp at a time until an event writes a stream line (`step_forward`). The app records, per applied event, whether it wrote one; stepping back (`step_back`) uses that record to find the previous stop and rebuilds the world from the start up to it without animation. `World::apply` is deterministic, so the rebuilt world equals the one played to that point. Stalls come from the clock, not from events, so before each event the rebuild sweeps health where playback would have (`World::sweep_stalls_until`): at each stall limit passed since the last event, or, when playback skips dead time, where it lands after the skip. A stall line can then differ from the played one only by when, within one frame, playback noticed it, or be missing in playback when an event arrived within that frame.
- **Seeking.** `App::seek(target)` moves a replay to a position, counted in events applied: 0 is the start and the number of events loaded is the end. Forwards it applies the events in between without animation; backwards it rebuilds the world from the start, the same way a step back does, with the same health sweeps. Stepping back and `App::jump` (one twentieth of the session length in time, and never less than one timestamp) are built on it. The cost is linear in the events replayed and also grows with the number of running agents, because the stall sweep runs before every event and scans every agent. Measured on synthetic sessions in a release build, 300,000 events take about 236 ms with 1 running agent, 980 ms with 200 and 6.6 s with 2000; there are no checkpoints and the sweep is not optimised. The timeline bar reads `span`, `position_ts`, `timeline_col` and `density` (events per column, counted again only when events arrive or the width changes).
- **Error jumps.** `App::jump_error(dir)` seeks to just after the next or previous error, pauses, selects the agent involved and stops following. An error is a `ToolError`, or a `Finish` that is not `ok` for an agent running at that point: the events for which `World::apply` writes an error or failure line. They are found by one pass over the events (`ErrorScan`), continued when events arrive, that tracks which ids are agents and which are running by the same rules as `World::apply`; tests compare the two on synthetic sessions, the demo and a few thousand seeded random sequences. Health flags are not stops: they come from the clock and from counters, a stall has no event to land on, and an error streak consists of tool errors. A jump that cannot move (no errors, none in that direction, a live session) leaves the state alone and sets a footer notice, which expires by the app clock. `X` goes back past the last error jumped to but still reaches an error the view merely stands just after (`last_jump`); notices that describe the position go when the cursor moves. The timeline draws the columns that hold an error as `▓` in red, and the head on one as `╋` (`App::error_cols`).
- **Captions.** `caption::describe` turns the most recent event that wrote a stream line into plain words, from `Event` and agent names in the `World` only, so it needs nothing from an adapter and shows no more than the stream does.
- **Visibility.** `choose_visible` picks which agents get a node: active ones first, then the most recently active, up to a cap derived from the panel size, plus any ancestors needed to draw edges.
- **Layout.** `layout` places nodes radially (leaves on the rim, a node with a subtree part-way out), then `separate` pushes overlapping boxes apart in cell space.
- **Zoom and pan.** Zoomed out (`App::zoom`), nodes are one row high and up to `ZOOM_NODES` agents get one. The layout then fills a canvas, the panel grown until it has a slot per node (`zoom_canvas`), and the panel shows the part of it at `App::viewport`. `App::pan` moves that view and clamps it to the canvas; each tick scrolls it the least needed to show the selected agent's node, unless the user panned by hand since the selection last changed. Zoomed in, the canvas is the panel and the view cannot move. `ui` draws nodes where `App::node_cell` puts them and clips them to the panel.
- **Panes.** Focus, panel sizes, full size, scroll positions and the event-stream search (`Panes`). The stream scroll position is a line number (`World::log_seq` numbering), so it stays on the same line while new lines arrive and old ones are dropped. Keys are mapped to these in `main.rs` (`handle_key`), which tests drive without a terminal; `ui` only reads them and writes back what it measured.
- **Animation.** Node positions ease toward their layout targets. New nodes start at their parent's position. Nodes that leave the visible set dissolve before removal.

All animation runs on one clock that `tick(dt)` advances, never on the wall clock.
That makes every frame reproducible in tests.

## Rendering (`src/ui.rs`)

Draws straight into the ratatui buffer. Edges and packet trails use a small
braille canvas (2x4 dots per cell) so lines have sub-cell resolution. Node boxes
are composed cell by cell, which is what lets the spawn and dissolve effects
replace individual characters.

The Gantt view that `t` shows in place of the graph is split along the pipeline.
`src/gantt.rs` is its model: the view state (`GanttView`, kept in `App`: whether
it is on, and the row scroll), the rows (`rows`: every agent followed by its
subagents), selection stepping by row (`step`, which `App::select` uses, because
rows are in tree order and the roster is in spawn order), each agent's run intervals
(`runs`, from `Agent::pauses`, which `World` records when a finished agent acts
again, keeping the longest 256 and counting the rest in `Agent::dropped_pauses`,
which the view marks on the row), the peak, and the time axis (`Axis`). All are pure functions of `World` and
the events applied so far (`App::applied`), on the world clock, so a replay draws the
same chart every run; it imports nothing from `app` or `ui`. `Axis` cuts long
stretches with no events down to one marked column, the idea playback uses for dead
time, and lays the pieces between cuts out in whole columns, each piece at its own
scale. `src/ui/gantt.rs`, a submodule of `ui`, draws it into the graph panel's area.

`src/svg.rs` turns rendered buffers into SVG. For an animation it cuts every frame
into runs of same-styled text and writes each run once for every unbroken stretch
of frames it appears in, as a group with a CSS animation that shows it for that
stretch of the loop.

## HTML export (`src/html.rs`)

`neonhive export --html` leaves `App` and `ui` out: it reads a session the way
`report` does (same session resolution, `report::load`), and `html::render` turns
the `World` and its events into one page. Rust computes everything the page
shows and embeds it as one JSON object: totals and cost from the `report`
helpers, rows and run intervals from `gantt` (`rows`, `runs`, `quiet`), health
flags and reasons from `World`, and a short label per event built from its kind,
agent and tool name only (`html::label` says, per kind, what is left out). With
`--audit` each agent carries `report::audit_json`, the object `report --json
--audit` writes. `src/html/viewer.js` only lays the JSON out; it builds the page
with DOM calls and `textContent`. The JSON is escaped (`<`, `>`, `&`, `/`, U+2028,
U+2029) so it cannot end its script element, and a Content-Security-Policy in the
template blocks every request. Events and parents name an agent by its position in the agent list, not by its
id, so no lookup in the page is keyed by data. Whether the event list counts an
agent as finished follows `state::resumes`, the rule `World` resumes by. Times
are offsets from the session start, and the
demo export runs the script from a fixed start (`demo::fixed`), so the same
events give the same bytes.

## Adding an adapter for another agent tool

1. Add `src/<tool>.rs` with a type that implements `Source`.
2. Map the tool's records to the eight events. Use the agent's own id for `id`, and `event::ROOT` for the top-level agent.
3. Make `poll` incremental: return history on the first call and only new events afterwards.
4. Add session discovery if the tool stores sessions in a known place (return `claude::SessionInfo` with your tool's label in `tool`), add it to `all_sessions` in `main.rs`, and teach `source()` there to recognise your files by name or first line.
5. Add tests that build small synthetic transcripts in a temp directory. Do not commit real transcripts.

Nothing in `state.rs`, `app.rs` or `ui.rs` should need to change.
