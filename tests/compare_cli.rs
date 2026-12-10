//! `neonhive compare` run as a user would, on small synthetic transcripts in
//! a scratch directory.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

/// A scratch directory, removed on drop. It is also `HOME`, so no real
/// session is ever listed.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("neonhive-compare-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> String {
        let p = self.0.join(name);
        fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_neonhive"))
            .args(args)
            .env("HOME", &self.0)
            .env("CODEX_HOME", self.0.join(".codex"))
            .output()
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A session of one prompt and one reply `secs` later with `input` input
/// tokens of a model priced at $3 per million.
fn session(secs: u32, input: u64) -> String {
    format!(
        concat!(
            r#"{{"type":"user","timestamp":"2026-11-01T10:00:00.000Z","message":{{"role":"user","content":"SECRET-PROMPT"}}}}"#,
            "\n",
            r#"{{"type":"assistant","timestamp":"2026-11-01T10:00:{:02}.000Z","message":{{"id":"m1","model":"claude-sonnet-4-5","role":"assistant","content":[{{"type":"text","text":"SECRET-TEXT"}}],"usage":{{"input_tokens":{},"output_tokens":0}}}}}}"#,
            "\n"
        ),
        secs, input
    )
}

#[test]
fn two_sessions_are_compared_as_markdown_and_json() {
    let s = Scratch::new("ok");
    let a = s.file("a.jsonl", session(30, 1_000_000).as_bytes());
    let b = s.file("b.jsonl", session(45, 1_500_000).as_bytes());

    let out = s.run(&["compare", &a, &b]);
    assert!(out.status.success());
    let md = String::from_utf8(out.stdout).unwrap();
    assert!(md.starts_with("# Session comparison\n\n- **A:** a (started "));
    for line in [
        "| Tokens | 1000000 | 1500000 | +500000 | +50.0% |",
        "| Estimated cost | ~$3.00 | ~$4.50 | ~+$1.50 | +50.0% |",
        "| Duration | 00:30 | 00:45 | +00:15 | +50.0% |",
        "| Tool calls | 0 | 0 | 0 | 0.0% |",
        "| Error rate | - | - | - | - |",
    ] {
        assert!(md.contains(&format!("{line}\n")), "{line}\n{md}");
    }
    assert!(md.ends_with('\n') && !md.contains("SECRET"));

    for args in [["compare", &a, &b, "--json"], ["compare", "--json", &a, &b]] {
        let out = s.run(&args);
        assert!(out.status.success());
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["schema"], 1);
        assert_eq!(v["b"]["title"], "b");
        let cost = &v["metrics"]["cost_usd"];
        assert_eq!(cost["a"], 3.0);
        assert_eq!(cost["b"], 4.5);
        assert_eq!(cost["delta"], 1.5);
        assert_eq!(cost["percent"], 50.0);
        assert_eq!(v["metrics"]["duration_ms"]["delta"], 15_000);
        assert!(v["metrics"]["error_rate"]["a"].is_null());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("SECRET"));
    }
}

#[test]
fn the_prices_flag_applies_to_both_sessions() {
    let s = Scratch::new("prices");
    let a = s.file("a.jsonl", session(30, 1_000_000).as_bytes());
    let b = s.file("b.jsonl", session(30, 2_000_000).as_bytes());
    let prices = s.file(
        "prices.json",
        br#"{"claude-sonnet-4-5": {"input": 10, "output": 0, "cache_read": 0, "cache_write": 0}}"#,
    );
    let out = s.run(&["compare", &a, &b, "--json", "--prices", &prices]);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["metrics"]["cost_usd"]["a"], 10.0);
    assert_eq!(v["metrics"]["cost_usd"]["b"], 20.0);
    assert_eq!(v["metrics"]["cost_usd"]["percent"], 100.0);
}

#[test]
fn input_with_no_events_fails_with_a_message_and_no_output() {
    let s = Scratch::new("bad");
    let good = s.file("good.jsonl", session(30, 1_000).as_bytes());
    let bad = [
        s.file("empty.jsonl", b""),
        s.file("garbage.jsonl", b"not json\n{]\n"),
        // A zstd magic number followed by junk.
        s.file("corrupt.jsonl.zst", b"\x28\xb5\x2f\xfd\x00\x00junk"),
    ];
    for path in &bad {
        for args in [
            ["compare", path, &good, ""],
            ["compare", &good, path, "--json"],
        ] {
            let args: Vec<&str> = args.into_iter().filter(|a| !a.is_empty()).collect();
            let out = s.run(&args);
            assert_eq!(out.status.code(), Some(1), "{path}");
            assert!(out.stdout.is_empty(), "no comparison on stdout");
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("no session events in"), "{err}");
            assert!(err.contains(path.rsplit('/').next().unwrap()), "{err}");
        }
    }
    let missing = s.0.join("gone.jsonl").to_string_lossy().into_owned();
    let out = s.run(&["compare", &good, &missing]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no such session file"), "{err}");
}

#[test]
fn one_session_is_a_usage_error() {
    let s = Scratch::new("usage");
    let good = s.file("good.jsonl", session(30, 1_000).as_bytes());
    let out = s.run(&["compare", &good]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
