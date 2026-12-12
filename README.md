<h1 align="center">neonhive</h1>

<p align="center">
  <b>See your AI agents and subagents at work.</b><br>
  A cyberpunk terminal UI that visualizes agents and subagents: who spawned whom, what each one is doing, how they talk, and what it cost. Live or as a replay.<br>
  Works with Claude Code and OpenAI Codex CLI today. More agent tools are planned.
</p>

<p align="center">
  <a href="https://github.com/juanpalopez/neonhive/actions/workflows/ci.yml"><img src="https://github.com/juanpalopez/neonhive/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://crates.io/crates/neonhive"><img src="https://img.shields.io/crates/v/neonhive.svg?color=fcee0a" alt="crates.io"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-ff2abe.svg" alt="MIT license"></a>
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20ratatui-00f0ff.svg" alt="Built with Rust and ratatui">
</p>

<p align="center">
  <img src="docs/demo.gif" alt="Recording of neonhive --demo: a main agent spawns subagents that run tools and send messages while tokens and cost climb; a subagent is selected, the graph is shown full size, and a search of the event stream finds a loop flag" width="100%">
</p>

When a coding agent fans out into ten subagents, the terminal shows you one spinner.
neonhive shows you the swarm. Every agent and subagent is a node. Every spawn, message
and result is a pulse travelling along an edge. Every tool call scrolls past in an
event stream. Select any agent to see its task, its model, its tokens and its cost.

neonhive is not tied to one agent tool. It reads the session files that
[Claude Code](https://claude.com/claude-code) and the OpenAI
[Codex CLI](https://github.com/openai/codex) write to your disk, and the core knows
nothing about either of them. Each tool is one source adapter, so adding another
does not touch the UI. See [Supported agent tools](#supported-agent-tools) for what
each one shows.

Try it in ten seconds, no agent sessions needed:

```sh
cargo install neonhive
neonhive --demo
```

No Rust toolchain? Prebuilt binaries and Homebrew are on the way; see [Install](#install).

## Features

### See the agents

- **Live agent graph.** Main agent in the centre, subagents around it, nested subagents further out. Nodes glitch into existence, pulse while they work and dim when they finish.
- **Message flow.** Coloured packets travel along edges: magenta for a spawn, green for a returned result, yellow for a message between agents, red for a failure.
- **Inspector.** Select an agent to see its prompt, parent, model, tokens, cost, tool calls, errors and last output.
- **Event stream.** A running log of spawns, tool calls, messages and results, coloured by agent. Scroll back through the last 10,000 lines; the stream pauses while you read and counts what arrived meanwhile. Press `/` to search it, `n` and `N` to move between matches, and `&` to show matching lines only.
- **Panels your size.** `tab` moves focus between the graph, inspector, roster and stream. Resize the stream and the side column, or press `z` to show the focused panel full size; the full-size inspector shows the whole prompt and last output.
- **Replay.** Open any past session and watch it again at 1x to 128x. Dead time is skipped, so a three-hour session takes minutes.
- **Scales to big sessions.** Hundreds of subagents stay readable: active agents hold the screen, finished ones dissolve into an archive counter. Press `o` to zoom the graph out to one-line nodes for every agent, and pan with `w` `a` `s` `d` when they do not all fit.

### Understand what they did

- **Cost estimates.** Estimated cost per agent, per agent type and for the whole session, and how much of it the subagents spent. See [Cost estimates](#cost-estimates).
- **Stuck and loop detection.** Agents that repeat the exact same tool call in quick succession (polling with pauses between calls does not count), fail several calls in a row or go silent mid-task are flagged in orange on the graph, in the roster and in the inspector, which says why. Works in replay too.
- **Session reports.** `neonhive report` prints a Markdown or JSON summary of a session: tokens by kind, estimated cost, an agent table, most used tools, failures and health flags. Paste it into a pull request or feed it to a script.
- **Audit trail.** What each agent did on the machine: commands run, files read, files written or edited, URLs fetched and web searches. In the inspector (`AUDIT`, at the end; press `z` on the focused inspector for the whole list), and in `neonhive report --audit` when you ask for it. See [Session reports](#session-reports).
- **A web page of a session.** `neonhive export --html FILE` writes one self-contained HTML file to open in any browser: totals in words, a chart of when each agent ran with a legend, the events with a filter, and the details of each agent on a click. No server, nothing fetched, no prompts. See [Sharing a session as a web page](#sharing-a-session-as-a-web-page).
- **Session comparison.** `neonhive compare A B` puts two sessions side by side with the difference in agents, tokens, estimated cost, duration, tool calls and error rate: the same task with two prompts or two models. See [Comparing two sessions](#comparing-two-sessions).
- **Watchdog.** `neonhive watch` follows a session with no UI and prints one line per alert: an agent failed, an agent is looping, erroring or stalled, or the session passed a token or cost budget. Exit codes make it usable in scripts and CI. See [Watching a session](#watching-a-session).

### Safe to run

- **Read-only and local.** neonhive only reads transcript files that the agent tool already writes to your disk. It sends nothing over the network and changes no files.
- **Works anywhere.** 24-bit colour where the terminal supports it, a 256-colour palette where it does not.

## Install

### Homebrew (macOS and Linux)

Not available yet: this works once the `juanpalopez/homebrew-tap` repository is
published, after the first release with prebuilt binaries.

```sh
brew install juanpalopez/tap/neonhive
```

### Prebuilt binaries

Starting with the first [release](https://github.com/juanpalopez/neonhive/releases)
after 0.1.0 (not yet cut; 0.1.0 has no binaries), every release carries a binary for
each platform below, and a `SHA256SUMS` file. No Rust toolchain is needed. Until then,
install [from source](#from-source).

| Platform | Archive |
| --- | --- |
| macOS, Apple silicon | `neonhive-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `neonhive-x86_64-apple-darwin.tar.gz` |
| Linux, x86_64 | `neonhive-x86_64-unknown-linux-musl.tar.gz` |
| Linux, arm64 | `neonhive-aarch64-unknown-linux-musl.tar.gz` |
| Windows, x86_64 | `neonhive-x86_64-pc-windows-msvc.zip` |

The Linux binaries are statically linked, so they run on any distribution. To install
the latest release, pick your archive and unpack the binary into a directory on your
`PATH`:

```sh
archive=neonhive-x86_64-unknown-linux-musl
curl -fsSL "https://github.com/juanpalopez/neonhive/releases/latest/download/$archive.tar.gz" | tar -xz
sudo mkdir -p /usr/local/bin    # missing on a fresh Apple-silicon Mac, still on its PATH
sudo install "$archive/neonhive" /usr/local/bin/
```

To check a download first, fetch `SHA256SUMS` from the same release and compare:

```sh
base=https://github.com/juanpalopez/neonhive/releases/latest/download
curl -fsSLO "$base/$archive.tar.gz" -O "$base/SHA256SUMS"
grep "$archive.tar.gz" SHA256SUMS | shasum -a 256 --check    # or sha256sum --check
```

The binaries are not signed. An archive downloaded with a browser on macOS is
quarantined; `curl` and Homebrew do not set that flag. On Windows, unpack the zip and
run `neonhive.exe` from a terminal.

### From source

Building needs a [Rust toolchain](https://rustup.rs) (1.87 or newer).

```sh
# from crates.io
cargo install neonhive

# latest from GitHub
cargo install --git https://github.com/juanpalopez/neonhive

# or from a checkout
git clone https://github.com/juanpalopez/neonhive
cd neonhive
cargo install --path .
```

## Usage

```sh
neonhive                    # pick a session from a list (Claude Code and Codex)
neonhive --latest           # open the most recent session
neonhive path/to/session.jsonl
neonhive ~/.codex/sessions/2026/11/22/rollout-...jsonl   # a Codex session
neonhive --demo             # endless synthetic swarm
```

The session list shows sessions from both tools, labelled `claude` or `codex`. A file
given on the command line is recognised by its name or its first line.

A session that was written to in the last two minutes opens **live** and follows
new activity. An older session opens as a **replay** from its start. Force either with
`--live` or `--replay`, and set the replay speed with `--speed 32`.

Start your agent tool (Claude Code or Codex) in one terminal, run `neonhive --latest`
in another, and give the agent a task that uses subagents.

### Presenting a session

For talks, posts and onboarding, a replay (or the demo) can be walked through one
event at a time. Press `space` to pause, then `.` to step to the next event and `,`
to step back to the previous one; a step while playing pauses first. A step
applies every event of the next moment (events with the same timestamp) and keeps
going until one of them shows up in the event stream, so token-usage updates ride
along with the next visible event. Stepping back rebuilds the session from its
start up to that point, which takes a few milliseconds even on a session of more
than ten thousand events. A live session cannot be stepped; the demo pauses into a
replay, and `l` makes it live again.

A replay and the demo show a **timeline** above the footer: the time since the
session started, a bar for how busy each slice of the session was, a `┃` at the
current position, and the session length. `}` jumps forwards and `{` backwards by
one twentieth of the session, and the graph, inspector and event stream show the
session as it was at that moment. A jump never stops in a stretch where nothing
happened: it always reaches the next event, or goes back before the last one. A
playing replay keeps playing from where it lands. Jumping forwards applies the
events in between; jumping backwards rebuilds the session from its start like a
step back does.

To find out why a session went wrong, press `x` to jump to the next **error** and
`X` to the previous one. An error is a failed tool call or a failed agent; each is
its own stop. The view lands just after the error and pauses, the agent involved is
selected so the inspector shows its prompt and last output (follow is switched off
so it stays selected), and the event stream is at the point of the error (a health line may follow the error line, and a search filter may hide it). The footer says
which error this is (`error 2 of 5: tool error in builder`), or why nothing moved:
the session has no errors, there is none further in that direction, or the session
is live (press `r` to replay it first). Columns of the timeline that hold an error
are red and drawn as `▓`, and the position head on one is `╋`. Agents flagged as looping or stalled are not stops: a flag is an estimate,
not an event of the session, and an error streak is made of failed tool calls that
are stops already.

Press `e`, or start with `--captions`, for a caption above the footer that explains
the most recent event in plain words, for example "main spawned a subagent explorer
to work on: Map auth module call graph", with a second line on what that means. A
caption shows only what the event stream already shows.

```sh
neonhive --demo --captions
neonhive session.jsonl --replay --captions
```

### Watching a session

`neonhive watch [SESSION]` follows a session without opening the UI and prints one
line per alert to stdout. Without an argument it watches the most recent session.

```sh
neonhive watch                                  # follow the latest session
neonhive watch --max-tokens 2000000 --max-cost 5
neonhive watch --json | jq -r .message          # one JSON object per line
neonhive watch --once path/to/session.jsonl     # print current alerts and exit
neonhive watch --idle-exit 300                  # stop after 5 quiet minutes
```

Alerts: an agent failed; an agent was flagged looping, erroring or stalled (same
rules as the UI; one alert when the flag appears, and a `recovered` line when it
goes away); the session passed `--max-tokens N` (input + output + cache writes) or
`--max-cost USD` (the estimate from [Cost estimates](#cost-estimates); if some
agents could not be priced the alert says so, since the real cost is then higher).
Each budget alert fires once. `--prices FILE` works as everywhere else.
`--interval MS` sets the poll interval (default 1000, lowest 100).

With `--json` every line has the same keys, `null` where they do not apply:

```json
{"ts":1700000000000,"kind":"looping","agent":"a1","label":"Fix it","message":"agent loop: Bash x4","value":null,"limit":null,"unpriced":null}
{"ts":1700000060000,"kind":"max_cost","agent":null,"label":"","message":"estimated cost ~$5.20 passed the limit of $5.00","value":5.2,"limit":5.0,"unpriced":0}
```

`kind` is `failed`, `looping`, `erroring`, `stalled`, `recovered`, `max_tokens` or
`max_cost`. `ts` is Unix milliseconds.

Exit codes: `0` when the session ended cleanly or `--once` found nothing, `1` when
at least one alert fired (`recovered` lines do not count), `2` for a usage error or
an unreadable session. Transcripts have no end marker, so a live session counts as
ended when no new events arrive for `--idle-exit SECONDS`. That is off by default:
without it, watch runs until you stop it. Press Ctrl-C to stop; neonhive installs no
signal handler, so the shell reports the usual interrupted status. `--once` uses the
session's own clock (its last event), so it cannot report stalls that only show as
real time passes. Alerts name agents by id and label, never prompts or tool input.

A file with no events yet (empty, or not a transcript) is not an error for `watch`:
a live watch waits for events, and `--once` finds nothing and exits `0`. `report`
exits `1` on such a file, since there is nothing to report; see
[Session reports](#session-reports). `2` is for a usage error or a file that does
not exist.

### Session reports

`neonhive report` summarizes a session on stdout and does not open the UI. Without
an argument it reports the most recent session that has any events, so a session
that was just started and holds nothing yet is skipped; it looks at the 20 most
recent sessions and, if none has events, says so and asks for a file.

```sh
neonhive report                          # Markdown, most recent session
neonhive report path/to/session.jsonl    # a specific session
neonhive report --json > report.json     # JSON for scripts
neonhive report >> "$GITHUB_STEP_SUMMARY"
```

The Markdown has a header (start, duration, agents, tool calls, errors, tokens,
estimated cost), a token table split into input, output, cache write (5-minute and
1-hour) and cache read, an agent table in spawn order with nesting (`↳`) and a cost
per agent, the ten most used tools, a list of failed agents and agents with tool
errors, and the agents flagged as looping, erroring or stalled, with the reason. It
renders on GitHub.

With `--audit` the report also ends with the audit trail; without it, nothing of
the trail is in the report, Markdown or JSON:

```sh
neonhive report --audit                  # Markdown with the audit trail
neonhive report --json --audit           # JSON with the audit keys
```

The audit trail lists, for each agent, the commands it ran, the files it read,
the files it wrote or edited and its network use (URLs fetched, web searches),
most recent first, with how often each was used, and how many of its tool calls
were not classified (MCP tools and tools the adapter does not know). Each entry
is printed as inline code, so nothing in it is read as Markdown. Markdown lists
up to 10 entries of each kind per agent; JSON carries every kept entry in
`agents[].audit.entries` (`kind`, `target`, `count`, `last_ms`), with call counts
per kind in `agents[].audit.calls` (`read`, `write`, `execute`, `network`,
`other`) and, for the session, in `audit.calls`. A web search is a `network`
entry whose target is `search: ` followed by the query. A call that both ran a
command and wrote files (`cd src && apply_patch …`) counts under both kinds.

The trail keeps at most 50 entries of each kind per agent (200 in all). When a
kind is full, the entry used longest ago is dropped and `agents[].audit.dropped`
counts it. One tool call lists at most 16 targets of each kind (a patch can name
hundreds of files); the distinct targets past that are not kept and are counted
in `dropped` too, which Markdown reports as entries not kept. The call counts
per kind stay complete, but the count on each entry (how many tool calls named
it, once per call) is the count since that entry was last added: an entry that
was dropped and used again starts over at 1.

What the trail does to limit what it shows:

- Each entry is one line of at most 160 characters; control characters and
  invisible format characters that can hide or reorder text (bidirectional
  controls, the zero-width space, the byte order mark and the like) are
  removed. The zero-width joiner and non-joiner are kept, since they are part
  of some names. Other invisible characters (variation selectors, for example)
  are not removed, so two targets can still look alike.
- A fetched URL is shown only when its host is certain. Credentials go
  (everything up to the last `@` in the host part, the text before the first
  `/`, `\`, `?` or `#`), and the URL is cut at the first `?` or `#`. When what
  is left is not a plausible `host`, `host:port` or bracketed IPv6 address, or
  an `@` sits after a `?` or `#` in the host part (`https://user:pa?ss@host/`),
  the entry is only the scheme and `://…` (or `…` without a scheme): nothing
  else of the URL is shown, and no guess at the host. A URL without a scheme
  is read the same way, so `token:x-oauth-basic@github.com/o/r` shows
  `github.com/o/r`. The path is kept as it is, `@` included, so a token
  inside a path segment (`/reset/<token>`) is shown. A URL whose scheme is not
  `http` or `https` (`data:`, `file:` and the like) shows only the scheme. A
  backslash ends the host part, as browsers read it. Search queries are kept
  as written.
- Paths inside the session's first working directory are shown relative to it,
  and the home directory is written `~` in paths and in command text, wherever
  it starts a path: after a space, a quote, `=` or `:`, after an option glued
  to it (`-I/home/you/include`) and after `scheme://`. It is not found as `$HOME`,
  through a symlink, glued to a word that is not an option (`cd/home/you`), or
  as the home directory of another machine, so a session recorded elsewhere and
  replayed here keeps its absolute paths. A home directory that is not an
  absolute path is not looked for.
- Patches are never shown among commands, by a whitelist rather than by
  reading the shell. A Codex shell script that may hold a patch (it names
  `apply_patch` or `applypatch`, holds a `*** Begin Patch` line, or feeds a
  heredoc and holds a patch line) is shown only in one of two exact shapes:
  `apply_patch <<'EOF'` (or `<<"EOF"`) with the patch on the next lines and a
  line `EOF` that ends the script, or `apply_patch '<patch>'` with the patch in
  one single-quoted argument. Either may start with `cd <dir> && `, and
  `applypatch` works the same. In these shapes the patched files are listed as
  written, and the command, when there is a `cd`, is listed with the patch as
  `…` (`cd src && apply_patch …`). Every other such script is listed as a
  command cut before the first patch tool name, `<<`, `*** ` or quote, ending
  with `… (rest of script not shown)`, and no file write is taken from it.
  The text before the cut is kept only when it is plain (no `\`, `$`,
  backquote or character outside printable ASCII); otherwise the entry is the
  mark alone. So a patch followed by another command (`… EOF` then `cargo
  test`) shows the mark instead of `cargo test`: commands may be missing from
  an entry with the mark, but never from one without it.
- File content written to a file any other way (`cat > .env <<EOF`, `echo ... >
  file`) is part of the command and is shown. The Claude Code adapter does not
  cut patch text from `Bash` commands.
- Commands are not searched for secrets. A token passed as an argument or set in
  an inline environment variable appears as written, up to the 160-character cut.

The report never includes prompts, agent output or tool results, with or without
`--audit`. A report with the trail holds command lines, paths and URLs, which can
be private: read the audit section before you paste it somewhere public.

- **Start and duration** run from the first prompt to the last event. A session
  with no timestamps shows `-` (`null` in JSON).
- **Tool calls** counts the calls shown as tool calls in the event stream. A call
  that the adapter turns into a subagent spawn or a message to another agent is
  shown as that instead and is not counted; Claude Code's subagent and message
  calls are such calls. Where an adapter sees such a call only as an ordinary call,
  it is counted.
- **Cost** is the estimate from [Cost estimates](#cost-estimates), and
  `--prices FILE` changes it. An agent on a model with no known price shows `-`
  (`null`), never 0, and the session total is then marked as a lower bound (`+`
  and `lower_bound: true`). When no agent could be priced the total is `-`
  (`usd: null`, `lower_bound: false`, since there is no number to bound) and
  `unpriced_agents` says how many agents lack a price. Markdown rounds each cost to
  cents, so the per-agent cells may not add up exactly to the total shown. JSON
  rounds to 6 decimals.
- **Health flags** are the same as the UI's and as `neonhive watch --once`: the
  rules run once at the session's own clock (its last event), so a stall that only
  shows as real time passes is not reported. A reason names a tool and a count, or
  a silence; never tool input.

A report is read in one go, so a last line with no trailing newline still counts.
A file named on the command line that yields no events at all (empty, not a
transcript, a corrupt `.zst`, or a session with no prompt or reply yet) is an
error: `report` prints a message on stderr and exits with status 1.

Without `--audit`, a report never includes prompts, messages or tool arguments
(with it, the audit trail above adds commands, paths and URLs). It does hold:

- the **title**: the project directory name and, when the agent tool wrote one, its
  generated session title, which is a short summary of the first prompt;
- **agent labels**: the description each subagent was spawned with, which can name
  files, tasks or internal projects;
- tool names, counts, tokens and costs.

So **review a report before you share it in public.**

The JSON layout is stable within a `schema` version. Keys are sorted, durations and
times are milliseconds, and `start_ms` is Unix time. An abridged example:

```json
{
  "agent_count": 2,
  "agents": [
    {
      "cost_usd": 0.0012, "depth": 0, "duration_ms": 60000, "errors": 0,
      "health": "looping", "id": "main", "label": "myproject", "models": ["model-a"],
      "parent": null, "start_ms": 1700000000000, "status": "running", "tool_calls": 3,
      "tokens": { "cache_read": 1000, "cache_write": 20, "cache_write_1h": 8, "cache_write_5m": 12, "input": 100, "output": 50, "total": 170 },
      "type": "main"
    },
    {
      "cost_usd": null, "depth": 1, "duration_ms": 4000, "errors": 1,
      "health": "ok", "id": "a1", "label": "Map the code", "models": [],
      "parent": "main", "start_ms": 1700000001000, "status": "failed", "tool_calls": 2,
      "tokens": { "cache_read": 0, "cache_write": 0, "cache_write_1h": 0, "cache_write_5m": 0, "input": 0, "output": 0, "total": 0 },
      "type": "explorer"
    }
  ],
  "cost": { "lower_bound": true, "unpriced_agents": 1, "usd": 0.0012 },
  "duration_ms": 60000,
  "errors": 1,
  "failures": [
    { "errors": 1, "failed": true, "id": "a1", "label": "Map the code", "type": "explorer" }
  ],
  "flags": [
    { "health": "looping", "id": "main", "label": "myproject", "reason": "loop: Bash x4", "type": "main" }
  ],
  "schema": 1,
  "start_ms": 1700000000000,
  "title": "myproject",
  "tokens": { "cache_read": 1000, "cache_write": 20, "cache_write_1h": 8, "cache_write_5m": 12, "input": 100, "output": 50, "total": 170 },
  "tool_calls": 5,
  "tools": [ { "calls": 3, "tool": "Read" }, { "calls": 2, "tool": "Bash" } ]
}
```

`tokens.total` is the headline number shown in the UI: input, output and cache
writes, without cache reads. `cache_write` is the total of both write kinds, as it
always was; `cache_write_5m` and `cache_write_1h` split it. An agent's `status` is `running` if its session never
recorded a result for it. `start_ms` and `duration_ms` are `null` when the session
has no timestamps. `cost.usd` and `cost_usd` are USD, `null` when nothing could be
priced; `cost.unpriced_agents` counts agents on a model with no known price.
`health` is `ok`, `looping`, `erroring` or `stalled`; `flags` lists the agents that
are not `ok`. Labels are cut at 80 characters in JSON and 60 in Markdown, to keep
the table readable.

### Sharing a session as a web page

`neonhive export` writes a session to one HTML file for people who do not use a
terminal. Open it from disk in any browser; it needs no server and works offline.

```sh
neonhive export --html session.html                  # most recent session with events
neonhive export path/to/session.jsonl --html s.html  # a specific session
neonhive export --demo --html demo.html              # the synthetic demo, no sessions needed
neonhive export --audit --html s.html                # add the audit trail
```

The session is the same one `neonhive report` would pick, read the same way. The
page shows:

- the session title and its totals in words: agents, tool calls, tool errors,
  tokens, estimated cost, how long it lasted, failed and flagged agents;
- a chart with one row per agent, subagents nested under the agent that started
  them, and a bar from each agent's start to its finish on a shared time axis. A
  gap with a dashed line is a pause (the agent finished and was resumed); failed
  agents are striped and marked `✕`, flagged ones (looping, erroring, stalled) are
  outlined and marked `⚠`, and every row says its status in words, so colour is
  never the only signal. Stretches of five minutes or more with no events are
  hatched; in this version they are drawn to scale;
- every event in time order, with a filter box. Clicking an event selects its
  agent and marks its time on the chart;
- the details of the selected agent: status, health flag and why, when it ran,
  estimated cost, tokens, models, tool calls by tool, errors and the agents it
  started, and with `--audit` its audit trail.

The chart and the event list are each one tab stop: arrow keys, `home` and `end`
move within them, and `enter` or `space` selects. The chart scrolls on its own
(its header stays in view) and the event list shows 400 events at a time with a
button for the next batch. The start time is written in UTC, so the same file
reads the same everywhere. The page follows the system's light or dark setting and works in
a narrow window.

What the file holds is what a report holds: the session title, agent names and
types, tool names, times, token counts, costs and health flags. Events are listed
by kind only: a tool call shows the tool name, a message shows whom it went to, a
prompt or a reply shows that it happened. No prompt, message, agent output, tool
input or tool result is in the file. With `--audit` it also holds each agent's
audit trail exactly as `report --audit` lists it (commands, paths, URLs, web
searches), which can contain secrets: read it before you share the file. Names can
still mention files or tasks, so look at any export before you post it.

The file loads nothing: no script, font, image or stylesheet from anywhere, and its
Content-Security-Policy tells the browser to block every request. Text from the
session is only ever shown as text, never run as code. The same session gives the
same bytes every time. The output file must end in `.html` or `.htm`, and
neonhive refuses a symlink as the output and to write over a session transcript;
the page is written to a temporary file next to it and renamed into place, so an
existing file is never truncated in place. The page itself is about
33 KB; in the demo export (63 KB) each event adds about 55 bytes and each agent
about 370, more with the longer agent ids of real sessions, plus the audit trail.

### Comparing two sessions

`neonhive compare A B` puts two sessions side by side on stdout, with the
difference: the same task run with two prompts, two models or two agent tools. Both
arguments are session files. Each one is read by the adapter that recognises it, so
a Claude Code session can be compared with a Codex one.

```sh
neonhive compare prompt-v1.jsonl prompt-v2.jsonl          # Markdown
neonhive compare prompt-v1.jsonl prompt-v2.jsonl --json   # JSON for scripts
```

```markdown
# Session comparison

- **A:** prompt-v1 (started 2026-11-01 10:00, models: claude-opus-5-5)
- **B:** prompt-v2 (started 2026-11-01 10:00, models: claude-sonnet-5-5)

| Metric | A | B | Difference | Change |
| --- | ---: | ---: | ---: | ---: |
| Agents | 1 | 1 | 0 | 0.0% |
| Tokens | 282000 | 261000 | -21000 | -7.4% |
| Input tokens | 180000 | 150000 | -30000 | -16.7% |
| Output tokens | 42000 | 51000 | +9000 | +21.4% |
| Cache write tokens | 60000 | 60000 | 0 | 0.0% |
| Cache read tokens | 900000 | 700000 | -200000 | -22.2% |
| Estimated cost | ~$2.04 | ~$1.03 | ~-$1.01 | -49.5% |
| Duration | 12:34 | 10:12 | -02:22 | -18.8% |
| Tool calls | 24 | 18 | -6 | -25.0% |
| Tool errors | 3 | 0 | -3 | -100.0% |
| Error rate | 12.5% | 0.0% | -12.5 pp | -100.0% |
```

Every number is the one `neonhive report` prints for that session, so the
definitions under [Session reports](#session-reports) apply: tokens are input +
output + cache writes, with cache reads listed apart, and duration runs from the
first prompt to the last event.

- **Difference** is B minus A. **Change** is the difference relative to A, in
  percent.
- **A base of zero.** When A and B are equal the change is `0.0%`, also when both
  are 0. When A is 0 and B is not, a percentage is undefined: the change is `n/a`
  (`null` in JSON) and the difference is still a number.
- **Unknown values.** A value the session does not have (no timestamps, so no
  duration; no tool calls, so no error rate) is `-` (`null`), and so are its
  difference and change.
- **Error rate** is tool errors divided by tool calls. Its difference is in
  percentage points (`pp`); JSON gives the rate as a fraction between 0 and 1. A
  failed call that the adapter shows as a spawn or a message is an error with no
  counted tool call, so the rate can pass 100% in such a session.
- **Cost** is an estimate from the price table ([Cost estimates](#cost-estimates)),
  and `--prices FILE` changes it for both sessions. A session with an agent on a
  model with no known price shows `-`, or a lower bound marked `+` when other
  agents could be priced, and cost then has no difference: the difference of a
  total and a partial total says nothing. Compare tokens for such a pair. Markdown
  rounds costs to cents; JSON rounds to 6 decimals.

The JSON has `a` and `b` (`title`, `start_ms`, `models`, and `cost` with `usd`,
`lower_bound` and `unpriced_agents`, as in the report) and `metrics`, an object
with one entry per row: `agents`, `tokens`, `input_tokens`, `output_tokens`,
`cache_write_tokens`, `cache_read_tokens`, `cost_usd`, `duration_ms`, `tool_calls`,
`errors` and `error_rate`. Each entry is `{"a", "b", "delta", "percent"}`, with
`percent` rounded to 2 decimals. The layout is stable within a `schema` version.

A file that does not exist, or one with no session events (empty, not a
transcript, a corrupt `.zst`), is an error: `compare` prints a message on stderr
that names the file, prints nothing on stdout and exits with status 1. Leaving out
one of the two files is a usage error, status 2.

Like a report, a comparison never includes prompts, messages or tool arguments. It
does hold the two session titles and the model names, so read it before you share
it in public.

### Keys

| Key | Action |
| --- | --- |
| `tab` `shift-tab` | Move focus between graph, inspector, roster and event stream |
| `↑` `↓` or `j` `k` | Graph or roster focused: select an agent. Stream or inspector focused: scroll a line |
| `PgUp` `PgDn` | The same, ten agents or a page at a time |
| `g` `G` or `Home` `End` | Stream: oldest line, back to the newest (follow again). Inspector focused: top, bottom |
| `z` | Show the focused panel full size, or restore it |
| `[` `]` | Shorter or taller event stream (starts at about a third of the terminal height) |
| `<` `>` | Narrower or wider side column (inspector and roster) |
| `o` `i` | Zoom the graph out to one-line nodes for every agent, or back in |
| `w` `a` `s` `d` | Zoomed out: pan the graph up, left, down, right when the layout is larger than the panel |
| `/` | Search the event stream: type, `enter` to keep, `esc` to drop |
| `n` `N` | Older or newer match |
| `&` | Show matching lines only, or all lines |
| `f` | Follow the most recently active agent |
| `c` | Switch the roster between agents and cost by agent type |
| `t` | Gantt view in place of the graph: a bar per agent from its start to its end, or back |
| `space` | Pause or resume a replay; pauses the demo into a replay |
| `.` `,` | Step to the next or previous event (pauses first); not in a live session |
| `{` `}` | Jump backwards or forwards by one twentieth of the session; not in a live session |
| `x` `X` | Jump to the next or previous error (failed tool call or failed agent), pause and select its agent; not in a live session |
| `e` | Captions: explain the most recent event in plain words |
| `+` `-` | Replay speed |
| `r` | Replay the session from its start |
| `l` | Jump to the end and follow live |
| `?` | Help |
| `esc` | One step back: close the search line, leave full size, clear the search, then back to the session list |
| `q` | Quit |

Search is a case-insensitive substring match on the agent type and the text of each
line. While the search line is open every key goes to it, so `q` types a `q`.
Scrolling the stream back pauses it: the title shows `PAUSED` and how many lines
arrived since; `G` or scrolling down to the last line follows again. Panel sizes
are kept within limits that leave every panel usable and adapt when the terminal is
resized.

Zoomed in, the graph shows as many agents as fit in the panel without covering each
other, 16 subagents at most, and counts the rest as `+N archived`. Zoomed out
(`o`, or start with `--zoom-out`) every agent gets a one-line node: type, the start
of its label and a status glyph. When they need more room than the panel has, the
panel shows a part of the layout, its title shows which ways it continues
(`pan ←→↑↓`), and `w` `a` `s` `d` move the view a quarter of the panel at a time.
The view follows the selected agent, so selecting an agent always brings its node on
screen; panning by hand stops following, and holds until you select another agent.
Zoomed out, the graph lays out at most 96 nodes; in a larger session the selected
agent and flagged agents come first. The graph panel needs 8 rows inside its border,
so in a terminal under about 21 rows press `z` to show it full size.

### Gantt view

Press `t`, or start with `--gantt`, to swap the graph for a Gantt chart: one row per
agent, subagents under the agent that spawned them, and a bar from when each started
to when it finished (or to the current replay position while it is still running).
An agent that finished and was later resumed shows `╌` for the time it was stopped.
An agent keeps its 256 longest stops; past that the shortest are dropped, drawn and
counted as running, and the row gets a `*` before its status glyph, explained in the
legend: its bar and `RAN` are longer than the time it really ran, and the peak may
be too high.
It shows whether subagents really ran in parallel, which one a parent waited for, and
where the time went. The panel title gives the peak: the most subagents active at
the same moment, where an idle subagent counts only up to its last activity and a
resumed one not while it was stopped. `RAN` beside each name is counted the same
way. `t` again brings the graph back. The selection keys, the inspector and `z` work
as in the graph; rows scroll with the selection. Rows nested deeper than four levels
give their depth after the corner (`└5`).

Status reads without colour: the glyph before each name is the one the roster uses
(`●` running, `◌` idle, `✔` done, `✖` failed, `▲` flagged), a running bar is solid
and ends in `▶`, a finished one is `▓`, a failed one is `▒` ending in `✖`, and an
idle agent's bar turns to `░` after its last activity. An agent that ran for less
than one column of time is a thin `▎`; it may share its column with a neighbour.
Otherwise two bars that did not overlap in time never share a column.

A long stretch with no events at all (at least five minutes, and at least a quarter
of the time that stays on the axis) is cut down to a single `≈` column, as a replay
skips dead time. The panel title gives the number of cuts and the total time cut,
or only the total in a short form such as `≈13h40 cut` when the panel is narrow; it
is dropped only when even that does not fit. The axis labels each `≈` with the time
it cut where there is room, in a short form such as `1h05` when the full one does not
fit, and leaves the marker alone when neither does. A label always touches its own `≈`
and has a free cell on its other side, so it never reads as another cut's. Each
stretch between two cuts has its own scale (a five-second stretch still gets a
column), so compare widths only within one stretch; the ticks give elapsed time
since the session started, in every stretch they fit in, and a stretch with room for
only one tick also gives its end time at its right edge (`2:10:00┤`).

### Cost estimates

The header shows `COST ~$1.24` next to the token count, the inspector shows the
selected agent's cost, and the main agent's inspector shows what its subagents spent
and their share of the session. Press `c` for cost by agent type.

These are **estimates**, marked with `~`. They multiply the token counts in the
transcript by list prices built into neonhive (taken 2026-11-22 from Anthropic's
pricing page). They do not know about discounts, batch or fast mode, data residency
or long-context tiers. Cache writes are priced by cache lifetime: the 5-minute
rate (1.25x input) and the 1-hour rate (2x input), using the split Claude Code records
in each usage entry. An entry with no split is priced as 5-minute. An agent
whose model has no known price shows tokens only and a dash for cost; a trailing `+`
on a total means some agents could not be priced.

There are no OpenAI prices in the built-in table yet, so Codex sessions show tokens
and a dash for cost. Add your own with `--prices` (below) if you want an estimate.

To use your own prices, pass a JSON file of model-id prefixes and USD per million
tokens. Entries replace or extend the built-in table. A key matches every model id
that starts with it, also behind a provider prefix such as `us.anthropic.`, and the
longest matching key wins, whether it is yours or built in:

```sh
neonhive --latest --prices prices.json
```

```json
{
  "claude-sonnet-4-5": { "input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75, "cache_write_1h": 6.0 },
  "my-local-model":    { "input": 0,   "output": 0,    "cache_read": 0,   "cache_write": 0 }
}
```

`cache_write_1h` is optional. When it is missing, 1-hour writes are priced at that
entry's `cache_write` rate, so price files written before it existed keep working.

neonhive never fetches prices from the network.

### Screenshots without a terminal

neonhive can render a frame headlessly, as text or as SVG. The images in this README
are made this way.

```sh
neonhive --demo --snapshot 20                              # text to stdout
neonhive --demo --snapshot 20 --svg shot.svg               # one frame
neonhive --demo --snapshot 14 --svg loop.svg --frames 30   # animated loop
neonhive --demo --svg range.svg --from 30 --to 90          # 60 s of replay, animated
neonhive --demo --snapshot 20 --captions                   # with a caption
neonhive --demo --snapshot 20 --gantt                      # the Gantt view
```

`--from` is another name for `--snapshot`; both count seconds of replay as you would
watch it, at the replay speed and with long gaps skipped. `--to` exports every frame
up to that time as one looping SVG (CSS animation, no scripts), at `--fps` frames per
second: 1, 2, 3, 5 (the default), 6, 10, 15 or 30, so the loop lasts exactly the
range. Text that stays put across frames is written once, so a 60 second range of
the demo at 140x40 is about 3.5 MB at 5 fps and 1.8 MB at 2 fps. One SVG holds at
most 1,800 frames (6 minutes at 5 fps, about 21 MB); for a longer range, export
less of it or lower `--fps`. Characters that XML does not allow are written as `�`.

An export of a real session (anything but `--demo`) can contain private prompts,
code and file paths from that session. neonhive prints a warning when it writes one;
read the file before you share it.

## How it works

Agent tools already record their sessions on disk. A source adapter for each tool
tails those files, turns each line into a small normalized event (spawn, tool call,
message, finish), and feeds the events to a renderer that knows nothing about the
tool they came from.

Claude Code records every session as JSON Lines under `~/.claude/projects/`. Each
subagent gets its own transcript beside the main one.

Codex CLI writes one "rollout" file per thread under
`~/.codex/sessions/YYYY/MM/DD/` (or `$CODEX_HOME/sessions`), and compresses files idle
for a week to `.jsonl.zst`. A Codex subagent is a thread with its own rollout file
that names its parent. neonhive reads plain and compressed rollouts the same way.

```
transcript files ──▶ source adapter ──▶ events ──▶ world state ──▶ layout + animation ──▶ terminal
```

That split is deliberate. Supporting another agent tool means writing one adapter,
not touching the UI. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

Two things to know:

- The transcript formats are internal to Claude Code and Codex and can change between versions. The parser skips what it does not understand; if a new version breaks something, please [open an issue](https://github.com/juanpalopez/neonhive/issues).
- Claude Code deletes old transcripts after a retention period (the `cleanupPeriodDays` setting). A session that is gone from disk cannot be replayed.

## Supported agent tools

| Tool | Sessions read from | Subagents | Tokens | Cost | Limits |
| --- | --- | --- | --- | --- | --- |
| Claude Code | `~/.claude/projects/` | Yes, with messages between agents | Input, output, cache read, cache write (5-minute and 1-hour) | Estimated from the built-in Claude price table | Old transcripts are deleted after `cleanupPeriodDays` |
| OpenAI Codex CLI | `$CODEX_HOME/sessions/` (default `~/.codex/sessions/`), plain `.jsonl` or `.jsonl.zst` | Yes, as threads that name their parent. Not yet tested on a real multi-agent session | Input, output, cached input | A dash: no OpenAI prices built in yet. Add them with `--prices` | Rollouts written in 2025 have no timestamps or token counts, so they replay as one instant with no tokens |
| Demo (`--demo`) | Built in, scripted | Yes | Yes | Yes | Synthetic data only |

More adapters (Gemini CLI, OpenCode, LangGraph, OpenTelemetry traces) are planned
in [issue #2](https://github.com/juanpalopez/neonhive/issues/2) and open to
contributions. An adapter implements one trait; see
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Roadmap

Planned work is tracked as issues on the [roadmap board](https://github.com/users/juanpalopez/projects/5).

- Adapters for more agent tools (Codex CLI is done; Gemini CLI and OpenCode are open)
- Audit trail: commands run and files touched, per agent
- Zoom and pan for very wide swarms
- Themes
- Homebrew tap and the first release with prebuilt binaries (the release workflow builds them; see [Install](#install))

## FAQ

**How do I see what my Claude Code or Codex subagents are doing?**
Run `neonhive --latest` while the agent works. Each subagent appears as a node the moment it starts, with its current tool call and token count.

**Does it slow down or interfere with my agent?**
No. It reads files that are already being written and never writes to them.

**Does my data leave my machine?**
No. There is no network code in neonhive.

**Which terminals work?**
Any terminal with Unicode and at least 256 colours, 60x16 cells or larger. It looks best at 140x40 or more with 24-bit colour: iTerm2, Ghostty, Kitty, WezTerm, Alacritty, Windows Terminal. If colours look wrong, try `--ansi256`.

**Which agent tools does it work with?**
Claude Code and the OpenAI Codex CLI today. Sessions from both appear in the same list. The core is tool-agnostic, so other tools need only an adapter; see [Supported agent tools](#supported-agent-tools) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Contributions are welcome.

## Contributing

Bug reports, adapters and ideas are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE)

neonhive is an independent project. It is not affiliated with or endorsed by Anthropic or OpenAI.
