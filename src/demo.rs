//! Synthetic source: an endless, scripted agent swarm. Needs no agent tool
//! installed, so it doubles as a showcase and as a second `Source` adapter.

use crate::event::{Access, Audit, Event, Kind, Source, Tokens, ROOT};
use crate::util::{hash, now_ms, str_hash64};

const TYPES: [&str; 6] = [
    "explorer",
    "code-reviewer",
    "test-runner",
    "architect",
    "researcher",
    "builder",
];
const LABELS: [&str; 10] = [
    "Map auth module call graph",
    "Review diff for race conditions",
    "Run integration test suite",
    "Design cache invalidation",
    "Survey rate limiter crates",
    "Patch flaky retry logic",
    "Trace memory leak in worker",
    "Audit SQL for injection",
    "Benchmark hot path",
    "Write migration plan",
];
/// Tool, display detail, and what the call did: its audit kind and target
/// (for `Network`, a search query).
/// This adapter classifies its own calls, as every adapter does.
type Call = (&'static str, &'static str, Access, &'static str);
const TOOLS: [Call; 8] = [
    (
        "Bash",
        "cargo test --workspace",
        Access::Execute,
        "cargo test --workspace",
    ),
    ("Read", "scheduler.rs", Access::Read, "src/scheduler.rs"),
    ("Grep", "fn handle_.*request", Access::Read, "src"),
    ("Edit", "retry.rs", Access::Write, "src/retry.rs"),
    (
        "Bash",
        "git diff --stat",
        Access::Execute,
        "git diff --stat",
    ),
    (
        "WebSearch",
        "token bucket vs leaky bucket",
        Access::Network,
        "token bucket vs leaky bucket",
    ),
    ("Read", "Cargo.toml", Access::Read, "Cargo.toml"),
    ("Write", "plan.md", Access::Write, "docs/plan.md"),
];
const TEXTS: [&str; 5] = [
    "Found the root cause: lock held across await.",
    "Three call sites need the new signature.",
    "Tests pass. Summarizing findings for the parent.",
    "Two candidates fit; comparing maintenance status.",
    "Reproduced the failure with a minimal case.",
];

/// Files the main agent reads. It cycles through them so that it does not look
/// like it is looping itself.
const ROOT_READS: [&str; 3] = ["checkout.test.ts", "checkout.ts", "cart.ts"];
/// The call a looping demo agent repeats.
const LOOP_CALL: Call = (
    "Bash",
    "npm test -- checkout.test.ts",
    Access::Execute,
    "npm test -- checkout.test.ts",
);
/// Every this many spawns, one agent gets stuck repeating `LOOP_CALL`, so the
/// health flags show up in `--demo`. Chosen by spawn count, not by `rand`, so
/// the rest of the script is unchanged.
const LOOP_EVERY: u32 = 5;

struct Live {
    id: String,
    until: i64,
    looper: bool,
}

pub struct DemoSource {
    seed: u32,
    step: u32,
    now: i64,
    next: i64,
    spawned: u32,
    live: Vec<Live>,
}

impl DemoSource {
    pub fn new(seed: u32) -> Self {
        Self::starting_at(seed, now_ms())
    }

    /// The script starting at `now` (Unix ms) instead of the wall clock.
    fn starting_at(seed: u32, now: i64) -> Self {
        Self {
            seed,
            step: 0,
            now,
            next: now,
            spawned: 0,
            live: Vec::new(),
        }
    }

    fn rand(&mut self, n: u32) -> u32 {
        self.step += 1;
        hash(self.seed, self.step, 0x5EED) % n.max(1)
    }

    /// A call key no other scripted call shares.
    fn fresh_key(&self, tool: &str, detail: &str) -> u64 {
        str_hash64(&[tool, detail, &self.step.to_string()])
    }

    fn next_event(&mut self, ts: i64) -> Kind {
        if self.step == 0 {
            self.step = 1;
            return Kind::Prompt {
                agent: ROOT.into(),
                text: "Find and fix the flaky checkout test".into(),
            };
        }
        if let Some(i) = self.live.iter().position(|l| l.until <= ts) {
            let done = self.live.remove(i);
            let ok = self.rand(8) != 0;
            // Not every scripted agent emits usage; this total covers those.
            let tokens = Some(8_000 + self.rand(90_000) as u64);
            return Kind::Finish {
                id: done.id,
                ok,
                tokens,
            };
        }
        if self.live.len() < 3 || (self.live.len() < 9 && self.rand(7) == 0) {
            self.spawned += 1;
            let id = format!("demo{:04}", self.spawned);
            // One spawn in four is nested under a running subagent.
            let parent = match self.rand(4) {
                0 if !self.live.is_empty() => {
                    let i = self.rand(self.live.len() as u32) as usize;
                    self.live[i].id.clone()
                }
                _ => ROOT.to_string(),
            };
            let looper = self.spawned % LOOP_EVERY == 2;
            // A looper lives longer, so it has time to repeat itself on screen.
            let until = ts + 6_000 + self.rand(20_000) as i64 + if looper { 15_000 } else { 0 };
            self.live.push(Live {
                id: id.clone(),
                until,
                looper,
            });
            return Kind::Spawn {
                id,
                parent,
                agent_type: TYPES[self.rand(TYPES.len() as u32) as usize].into(),
                label: LABELS[self.rand(LABELS.len() as u32) as usize].into(),
            };
        }
        let i = self.rand(self.live.len() as u32) as usize;
        let agent = self.live[i].id.clone();
        let looper = self.live[i].looper;
        match self.rand(20) {
            0 => Kind::ToolError { agent },
            1 => Kind::Message {
                from: ROOT.into(),
                to: agent,
                summary: "Narrow scope to the retry path".into(),
            },
            2 | 3 => Kind::Text {
                agent,
                text: TEXTS[self.rand(TEXTS.len() as u32) as usize].into(),
            },
            n @ 4..=7 => Kind::Usage {
                // The main agent and its subagents run on different models,
                // so the demo shows a cost split. Prices come from the
                // built-in table; these are real model ids.
                model: if n == 7 {
                    "claude-opus-5-5"
                } else {
                    "claude-sonnet-5-5"
                }
                .into(),
                agent: if n == 7 { ROOT.into() } else { agent },
                tokens: Tokens {
                    input: 40 + self.rand(300) as u64,
                    output: 300 + self.rand(2_000) as u64,
                    cache_read: 20_000 + self.rand(60_000) as u64,
                    cache_write_5m: self.rand(4_000) as u64,
                    // Some sessions write to the 1-hour cache; show both.
                    cache_write_1h: if n % 2 == 0 {
                        self.rand(6_000) as u64
                    } else {
                        0
                    },
                },
            },
            8 => {
                let detail = ROOT_READS[self.step as usize % ROOT_READS.len()];
                Kind::Tool {
                    agent: ROOT.into(),
                    tool: "Read".into(),
                    detail: detail.into(),
                    key: self.fresh_key("Read", detail),
                    audit: Audit::new(Access::Read, [format!("src/{detail}")]),
                }
            }
            _ => {
                let pick = TOOLS[self.rand(TOOLS.len() as u32) as usize];
                let (tool, detail, access, target) = if looper { LOOP_CALL } else { pick };
                // The looper repeats one exact call. Every other call stands
                // for a real one with its own full input, even when two share
                // a display detail, so none of them repeats.
                let key = if looper {
                    str_hash64(&[tool, detail])
                } else {
                    self.fresh_key(tool, detail)
                };
                Kind::Tool {
                    agent,
                    tool: tool.into(),
                    detail: detail.into(),
                    key,
                    // The script's only network use is a web search.
                    audit: match access {
                        Access::Network => Audit::search(target),
                        _ => Audit::new(access, [target]),
                    },
                }
            }
        }
    }
}

/// When [`fixed`] starts the script: 2026-01-01 09:00 UTC.
const FIXED_START_MS: i64 = 1_767_258_000_000;

/// The first `secs` seconds of the script with seed `seed`, from a fixed
/// start time instead of the wall clock, so that an export of the demo
/// (`neonhive export --demo`) gives the same bytes every run.
pub fn fixed(seed: u32, secs: u32) -> Vec<Event> {
    let mut source = DemoSource::starting_at(seed, FIXED_START_MS);
    (0..secs.saturating_mul(4))
        .flat_map(|_| source.poll())
        .collect()
}

impl Source for DemoSource {
    /// Each poll advances the script by 250 ms, matching the app's poll rate.
    /// Time is scripted, not read from the wall clock, so runs are repeatable.
    fn poll(&mut self) -> Vec<Event> {
        self.now += 250;
        let mut out = Vec::new();
        while self.next <= self.now {
            let ts = self.next;
            let kind = self.next_event(ts);
            out.push(Event { ts, kind });
            self.next += 60 + self.rand(420) as i64;
        }
        out
    }
}
