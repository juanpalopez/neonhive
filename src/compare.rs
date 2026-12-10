//! Session comparison: two report summaries side by side, with the difference.
//!
//! Both renderers are pure and work only on [`Summary`], the numbers the
//! session report prints, so a comparison agrees with `neonhive report` on
//! each session, knows nothing about the tool that wrote either one, and
//! holds no prompts, messages or tool details.
//!
//! The rules, for every metric:
//!
//! - The difference is B minus A.
//! - The change is the difference relative to A, in percent. When A and B are
//!   equal it is 0, also when both are 0. When A is 0 and B is not, there is
//!   no percentage: Markdown prints `n/a` and JSON `null`, next to a
//!   difference that is a number.
//! - A value that is unknown (no timestamps, no tool calls to take a rate of,
//!   nothing priced) is `-` in Markdown and `null` in JSON, and so are its
//!   difference and change.
//! - Cost is an estimate. It gets a difference only when every agent of both
//!   sessions could be priced: a total that leaves agents out is a lower
//!   bound, and the difference of two lower bounds says nothing.

use crate::report::{esc, usd_json, Summary};
use crate::util::{fmt_date, fmt_dur, fmt_usd};
use serde_json::{json, Map, Value};

/// Version of the JSON layout. Bumped when a field is removed or changes meaning.
const SCHEMA: u32 = 1;

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Count,
    Usd,
    Ms,
    /// A share between 0 and 1, printed as a percentage.
    Rate,
}

/// One metric of both sessions. Values are `f64` so one rule covers counts,
/// dollars and rates; counts stay exact up to 2^53.
struct Row {
    key: &'static str,
    label: &'static str,
    unit: Unit,
    a: Option<f64>,
    b: Option<f64>,
    /// False when the two values cannot be subtracted (a lower-bound cost).
    comparable: bool,
}

impl Row {
    fn new(key: &'static str, label: &'static str, unit: Unit, a: f64, b: f64) -> Self {
        Row {
            key,
            label,
            unit,
            a: Some(a),
            b: Some(b),
            comparable: true,
        }
    }

    fn count(key: &'static str, label: &'static str, a: u64, b: u64) -> Self {
        Self::new(key, label, Unit::Count, a as f64, b as f64)
    }

    fn optional(mut self, a: Option<f64>, b: Option<f64>) -> Self {
        (self.a, self.b) = (a, b);
        self
    }

    /// B minus A; `None` when either is unknown or they cannot be compared.
    fn delta(&self) -> Option<f64> {
        if !self.comparable {
            return None;
        }
        Some(self.b? - self.a?)
    }

    fn percent(&self) -> Percent {
        let (Some(d), Some(a)) = (self.delta(), self.a) else {
            return Percent::Unknown;
        };
        if d == 0.0 {
            Percent::Of(0.0)
        } else if a == 0.0 {
            Percent::ZeroBase
        } else {
            Percent::Of(d / a * 100.0)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Percent {
    Of(f64),
    /// A is 0 and B is not: the relative change is undefined.
    ZeroBase,
    /// A value is unknown or the two cannot be compared.
    Unknown,
}

/// Tool errors per tool call; `None` with no tool calls.
fn error_rate(s: &Summary) -> Option<f64> {
    (s.tool_calls > 0).then(|| s.errors as f64 / s.tool_calls as f64)
}

fn rows(a: &Summary, b: &Summary) -> Vec<Row> {
    let ms = |s: &Summary| s.duration_ms.map(|d| d as f64);
    let mut cost = Row::new("cost_usd", "Estimated cost", Unit::Usd, 0.0, 0.0)
        .optional(a.cost_usd, b.cost_usd);
    cost.comparable = a.unpriced_agents == 0 && b.unpriced_agents == 0;
    vec![
        Row::count("agents", "Agents", a.agents as u64, b.agents as u64),
        Row::count("tokens", "Tokens", a.total_tokens, b.total_tokens),
        Row::count(
            "input_tokens",
            "Input tokens",
            a.tokens.input,
            b.tokens.input,
        ),
        Row::count(
            "output_tokens",
            "Output tokens",
            a.tokens.output,
            b.tokens.output,
        ),
        Row::count(
            "cache_write_tokens",
            "Cache write tokens",
            a.tokens.cache_write(),
            b.tokens.cache_write(),
        ),
        Row::count(
            "cache_read_tokens",
            "Cache read tokens",
            a.tokens.cache_read,
            b.tokens.cache_read,
        ),
        cost,
        Row::new("duration_ms", "Duration", Unit::Ms, 0.0, 0.0).optional(ms(a), ms(b)),
        Row::count("tool_calls", "Tool calls", a.tool_calls, b.tool_calls),
        Row::count("errors", "Tool errors", a.errors, b.errors),
        Row::new("error_rate", "Error rate", Unit::Rate, 0.0, 0.0)
            .optional(error_rate(a), error_rate(b)),
    ]
}

fn dash() -> String {
    "-".into()
}

/// `+` or `-` for a non-zero number, nothing for zero.
fn sign(v: f64) -> &'static str {
    if v > 0.0 {
        "+"
    } else if v < 0.0 {
        "-"
    } else {
        ""
    }
}

fn value_md(unit: Unit, v: Option<f64>) -> String {
    let Some(v) = v else { return dash() };
    match unit {
        Unit::Count => format!("{v:.0}"),
        Unit::Usd => fmt_usd(v),
        Unit::Ms => fmt_dur(v as i64),
        Unit::Rate => format!("{:.1}%", v * 100.0),
    }
}

fn delta_md(unit: Unit, d: Option<f64>) -> String {
    let Some(d) = d else { return dash() };
    match unit {
        Unit::Count => format!("{}{:.0}", sign(d), d.abs()),
        // The `~` of an estimate stays in front: ~+$1.50. The sign follows
        // the rounded cents, so a difference under half a cent has none.
        Unit::Usd => {
            let body = fmt_usd(d.abs());
            let s = if body.chars().all(|c| c == '0' || !c.is_ascii_digit()) {
                ""
            } else {
                sign(d)
            };
            body.replacen('~', &format!("~{s}"), 1)
        }
        // Whole seconds, as printed: under one second has no sign.
        Unit::Ms => {
            let ms = d.abs() as i64;
            let s = if ms < 1000 { "" } else { sign(d) };
            format!("{s}{}", fmt_dur(ms))
        }
        // A difference of two percentages is in percentage points.
        Unit::Rate => format!("{} pp", signed_tenths(d * 100.0)),
    }
}

/// One decimal with a sign; a value that rounds to zero has none.
fn signed_tenths(v: f64) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 {
        "0.0".into()
    } else {
        format!("{r:+.1}")
    }
}

fn percent_md(p: Percent) -> String {
    match p {
        Percent::Of(v) => format!("{}%", signed_tenths(v)),
        Percent::ZeroBase => "n/a".into(),
        Percent::Unknown => dash(),
    }
}

fn plural(n: usize) -> String {
    format!("{n} {}", if n == 1 { "agent" } else { "agents" })
}

pub fn markdown(a: &Summary, b: &Summary) -> String {
    let mut o = String::from("# Session comparison\n\n");
    for (side, s) in [("A", a), ("B", b)] {
        let models = if s.models.is_empty() {
            dash()
        } else {
            s.models
                .iter()
                .map(|m| esc(m))
                .collect::<Vec<_>>()
                .join(", ")
        };
        o.push_str(&format!(
            "- **{side}:** {} (started {}, models: {models})\n",
            esc(&s.title),
            s.start_ms.map_or_else(dash, fmt_date),
        ));
    }
    o.push_str("\n| Metric | A | B | Difference | Change |\n");
    o.push_str("| --- | ---: | ---: | ---: | ---: |\n");
    for r in rows(a, b) {
        let cell = |v: Option<f64>, s: &Summary| {
            let text = value_md(r.unit, v);
            // A cost that leaves agents out is a lower bound, as in the report.
            if r.unit == Unit::Usd && s.cost_lower_bound {
                format!("{text}+")
            } else {
                text
            }
        };
        o.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            r.label,
            cell(r.a, a),
            cell(r.b, b),
            delta_md(r.unit, r.delta()),
            percent_md(r.percent()),
        ));
    }
    o.push_str(
        "\nDifference is B minus A. Change is the difference relative to A: `n/a` when A \
         is 0 and B is not, `-` when a value is unknown. Error rate is tool errors per \
         tool call, and its difference is in percentage points (pp). Tokens are input + \
         output + cache writes; cache reads are listed apart. Cost is an estimate from \
         list prices. Cost and duration are rounded for display (cents, whole seconds); \
         the JSON output carries the exact values.\n",
    );
    for (side, s) in [("A", a), ("B", b)] {
        if s.unpriced_agents > 0 {
            o.push_str(&format!(
                "\n{side} has {} on a model with no known price, so its cost is {} and \
                 cost has no difference; compare tokens instead.\n",
                plural(s.unpriced_agents),
                if s.cost_usd.is_some() {
                    "a lower bound"
                } else {
                    "unknown"
                },
            ));
        }
    }
    o
}

/// A percentage in JSON, rounded to 2 decimals.
fn percent_json(p: Percent) -> Value {
    match p {
        Percent::Of(v) => json!(no_negative_zero((v * 100.0).round() / 100.0)),
        Percent::ZeroBase | Percent::Unknown => Value::Null,
    }
}

/// A rounded zero is `0.0`, never `-0.0`.
fn no_negative_zero(v: f64) -> f64 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

fn number_json(unit: Unit, v: Option<f64>) -> Value {
    match (unit, v) {
        (_, None) => Value::Null,
        (Unit::Count | Unit::Ms, Some(v)) => json!(v as i64),
        // Dollars and rates: 6 decimals, like the report's dollars.
        (Unit::Usd | Unit::Rate, v) => json!(usd_json(v).map(no_negative_zero)),
    }
}

fn side_json(s: &Summary) -> Value {
    json!({
        "title": s.title,
        "start_ms": s.start_ms,
        "models": s.models,
        "cost": {
            "usd": usd_json(s.cost_usd),
            "lower_bound": s.cost_lower_bound,
            "unpriced_agents": s.unpriced_agents,
        },
    })
}

pub fn json(a: &Summary, b: &Summary) -> String {
    let mut metrics = Map::new();
    for r in rows(a, b) {
        metrics.insert(
            r.key.into(),
            json!({
                "a": number_json(r.unit, r.a),
                "b": number_json(r.unit, r.b),
                "delta": number_json(r.unit, r.delta()),
                "percent": percent_json(r.percent()),
            }),
        );
    }
    let doc = json!({
        "schema": SCHEMA,
        "a": side_json(a),
        "b": side_json(b),
        "metrics": metrics,
    });
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Audit, Event, Kind, Tokens, ROOT};
    use crate::report;
    use crate::state::World;

    fn ev(ts: i64, kind: Kind) -> Event {
        Event { ts, kind }
    }

    /// What one synthetic session holds.
    struct Spec {
        subagents: usize,
        /// Input tokens of the main agent, on `model`.
        input: u64,
        output: u64,
        cache_read: u64,
        model: &'static str,
        tools: usize,
        errors: usize,
        /// Milliseconds from the prompt to the last event.
        length: i64,
    }

    fn world(title: &str, s: &Spec) -> World {
        let mut evs = vec![ev(
            1_000,
            Kind::Prompt {
                agent: ROOT.into(),
                text: "SECRET-PROMPT".into(),
            },
        )];
        for i in 0..s.subagents {
            evs.push(ev(
                1_000,
                Kind::Spawn {
                    id: format!("a{i}"),
                    parent: ROOT.into(),
                    agent_type: "worker".into(),
                    label: format!("Task {i}"),
                },
            ));
        }
        for i in 0..s.tools {
            evs.push(ev(
                2_000,
                Kind::Tool {
                    agent: ROOT.into(),
                    tool: "Read".into(),
                    detail: "SECRET-DETAIL".into(),
                    key: i as u64,
                    audit: Audit::default(),
                },
            ));
        }
        for _ in 0..s.errors {
            evs.push(ev(2_000, Kind::ToolError { agent: ROOT.into() }));
        }
        evs.push(ev(
            2_000,
            Kind::Text {
                agent: ROOT.into(),
                text: "SECRET-TEXT".into(),
            },
        ));
        evs.push(ev(
            1_000 + s.length,
            Kind::Usage {
                agent: ROOT.into(),
                tokens: Tokens {
                    input: s.input,
                    output: s.output,
                    cache_read: s.cache_read,
                    ..Tokens::default()
                },
                model: s.model.into(),
            },
        ));
        let mut w = World::new(title);
        report::load(&mut w, &evs);
        w
    }

    fn session(title: &str, s: &Spec) -> Summary {
        report::summary(&world(title, s))
    }

    /// $4 per million input tokens and $20 per million output tokens.
    const PRICED: &str = "claude-opus-5-5";

    fn base() -> Spec {
        Spec {
            subagents: 1,
            input: 1_000_000,
            output: 100_000,
            cache_read: 0,
            model: PRICED,
            tools: 10,
            errors: 1,
            length: 60_000,
        }
    }

    /// Twice the input, 3 subagents, 25 calls with 5 errors, 90 seconds.
    fn bigger() -> Spec {
        Spec {
            subagents: 3,
            input: 2_000_000,
            output: 100_000,
            cache_read: 500,
            model: PRICED,
            tools: 25,
            errors: 5,
            length: 90_000,
        }
    }

    fn parsed(a: &Summary, b: &Summary) -> Value {
        serde_json::from_str(&json(a, b)).unwrap()
    }

    fn metric(v: &Value, key: &str) -> (Value, Value, Value, Value) {
        let m = &v["metrics"][key];
        assert!(m.is_object(), "no metric {key}");
        (
            m["a"].clone(),
            m["b"].clone(),
            m["delta"].clone(),
            m["percent"].clone(),
        )
    }

    #[test]
    fn known_sessions_give_exact_differences_in_json() {
        let (a, b) = (session("one", &base()), session("two", &bigger()));
        let v = parsed(&a, &b);
        assert_eq!(v["schema"], 1);
        assert_eq!(v["a"]["title"], "one");
        assert_eq!(v["b"]["title"], "two");
        assert_eq!(v["a"]["start_ms"], 1_000);
        assert_eq!(v["a"]["models"], json!([PRICED]));
        let want = |key: &str, a: Value, b: Value, delta: Value, percent: Value| {
            assert_eq!(metric(&v, key), (a, b, delta, percent), "{key}");
        };
        want("agents", json!(2), json!(4), json!(2), json!(100.0));
        want(
            "tokens",
            json!(1_100_000),
            json!(2_100_000),
            json!(1_000_000),
            json!(90.91),
        );
        want(
            "input_tokens",
            json!(1_000_000),
            json!(2_000_000),
            json!(1_000_000),
            json!(100.0),
        );
        want(
            "output_tokens",
            json!(100_000),
            json!(100_000),
            json!(0),
            json!(0.0),
        );
        want(
            "cache_write_tokens",
            json!(0),
            json!(0),
            json!(0),
            json!(0.0),
        );
        // $4 + $2 against $8 + $2, plus 500 cache reads at $0.20 per million.
        want(
            "cost_usd",
            json!(6.0),
            json!(10.0001),
            json!(4.0001),
            json!(66.67),
        );
        want(
            "duration_ms",
            json!(60_000),
            json!(90_000),
            json!(30_000),
            json!(50.0),
        );
        want("tool_calls", json!(10), json!(25), json!(15), json!(150.0));
        want("errors", json!(1), json!(5), json!(4), json!(400.0));
        want(
            "error_rate",
            json!(0.1),
            json!(0.2),
            json!(0.1),
            json!(100.0),
        );
        assert_eq!(v["a"]["cost"]["usd"], 6.0);
        assert_eq!(v["a"]["cost"]["lower_bound"], false);
        assert_eq!(v["b"]["cost"]["unpriced_agents"], 0);
    }

    fn with(input: u64, length: i64) -> Spec {
        Spec {
            input,
            output: 0,
            length,
            ..base()
        }
    }

    #[test]
    fn a_difference_that_rounds_to_zero_has_no_sign_in_markdown() {
        let line = |a: &Spec, b: &Spec, label: &str| {
            let md = markdown(&session("one", a), &session("two", b));
            md.lines()
                .find(|l| l.starts_with(&format!("| {label} |")))
                .unwrap()
                .to_string()
        };
        // $4 per million input tokens: 500 tokens are 0.2 cents.
        let up = line(&with(1_000, 60_000), &with(1_500, 60_000), "Estimated cost");
        assert_eq!(up, "| Estimated cost | ~$0.00 | ~$0.01 | ~$0.00 | +50.0% |");
        let down = line(
            &with(1_000_000, 60_000),
            &with(999_999, 60_000),
            "Estimated cost",
        );
        assert_eq!(down, "| Estimated cost | ~$4.00 | ~$4.00 | ~$0.00 | 0.0% |");
        let dur = line(&with(1_000, 1_500), &with(1_000, 2_400), "Duration");
        assert_eq!(dur, "| Duration | 00:01 | 00:02 | 00:00 | +60.0% |");
        // A real difference keeps its sign.
        let real = line(&with(1_000, 60_000), &with(1_000, 90_000), "Duration");
        assert_eq!(real, "| Duration | 01:00 | 01:30 | +00:30 | +50.0% |");
    }

    #[test]
    fn a_percent_that_rounds_to_zero_is_not_negative_zero_in_json() {
        let v = parsed(
            &session("one", &with(1_000_000, 60_000)),
            &session("two", &with(999_999, 60_000)),
        );
        for key in ["tokens", "input_tokens", "cost_usd"] {
            let p = v["metrics"][key]["percent"].as_f64().unwrap();
            assert!(p == 0.0 && p.is_sign_positive(), "{key}: {p}");
        }
        let d = v["metrics"]["cost_usd"]["delta"].as_f64().unwrap();
        assert!((d + 0.000004).abs() < 1e-12, "{d}");
        assert!(serde_json::to_string(&v).unwrap().find("-0.0").is_none());
    }

    #[test]
    fn known_sessions_give_exact_differences_in_markdown() {
        let md = markdown(&session("one", &base()), &session("two", &bigger()));
        assert!(md.starts_with("# Session comparison\n\n- **A:** one (started "));
        for line in [
            "| Metric | A | B | Difference | Change |",
            "| Agents | 2 | 4 | +2 | +100.0% |",
            "| Tokens | 1100000 | 2100000 | +1000000 | +90.9% |",
            "| Output tokens | 100000 | 100000 | 0 | 0.0% |",
            "| Cache read tokens | 0 | 500 | +500 | n/a |",
            "| Estimated cost | ~$6.00 | ~$10.00 | ~+$4.00 | +66.7% |",
            "| Duration | 01:00 | 01:30 | +00:30 | +50.0% |",
            "| Tool calls | 10 | 25 | +15 | +150.0% |",
            "| Tool errors | 1 | 5 | +4 | +400.0% |",
            "| Error rate | 10.0% | 20.0% | +10.0 pp | +100.0% |",
        ] {
            assert!(md.contains(&format!("{line}\n")), "{line}\n{md}");
        }
        assert!(md.contains(&format!("models: {PRICED})")), "{md}");
        assert!(md.contains("Cost is an estimate"));
    }

    #[test]
    fn a_smaller_b_gives_negative_differences() {
        let md = markdown(&session("two", &bigger()), &session("one", &base()));
        for line in [
            "| Agents | 4 | 2 | -2 | -50.0% |",
            "| Cache read tokens | 500 | 0 | -500 | -100.0% |",
            "| Estimated cost | ~$10.00 | ~$6.00 | ~-$4.00 | -40.0% |",
            "| Duration | 01:30 | 01:00 | -00:30 | -33.3% |",
            "| Error rate | 20.0% | 10.0% | -10.0 pp | -50.0% |",
        ] {
            assert!(md.contains(&format!("{line}\n")), "{line}\n{md}");
        }
    }

    #[test]
    fn identical_sessions_differ_by_zero() {
        let s = session("same", &bigger());
        let v = parsed(&s, &s);
        let metrics = v["metrics"].as_object().unwrap();
        assert_eq!(metrics.len(), 11);
        for (key, m) in metrics {
            assert_eq!(m["a"], m["b"], "{key}");
            assert_eq!(m["delta"].as_f64(), Some(0.0), "{key}");
            assert_eq!(m["percent"].as_f64(), Some(0.0), "{key}");
        }
        let md = markdown(&s, &s);
        assert!(md.contains("| Agents | 4 | 4 | 0 | 0.0% |\n"), "{md}");
        assert!(
            md.contains("| Estimated cost | ~$10.00 | ~$10.00 | ~$0.00 | 0.0% |\n"),
            "{md}"
        );
        assert!(md.contains("| Duration | 01:30 | 01:30 | 00:00 | 0.0% |\n"));
        assert!(md.contains("| Error rate | 20.0% | 20.0% | 0.0 pp | 0.0% |\n"));
        assert!(!md.contains("n/a |"), "{md}");
    }

    #[test]
    fn a_zero_base_has_a_difference_and_no_percentage() {
        let quiet = Spec {
            subagents: 0,
            tools: 4,
            errors: 0,
            ..base()
        };
        let noisy = Spec { errors: 2, ..quiet };
        let (a, b) = (session("a", &quiet), session("b", &noisy));
        let v = parsed(&a, &b);
        assert_eq!(
            metric(&v, "errors"),
            (json!(0), json!(2), json!(2), Value::Null)
        );
        assert_eq!(
            metric(&v, "error_rate"),
            (json!(0.0), json!(0.5), json!(0.5), Value::Null)
        );
        // Zero on both sides is no change, not an undefined one.
        assert_eq!(
            metric(&v, "cache_read_tokens"),
            (json!(0), json!(0), json!(0), json!(0.0))
        );
        let md = markdown(&a, &b);
        assert!(md.contains("| Tool errors | 0 | 2 | +2 | n/a |\n"), "{md}");
        assert!(
            md.contains("| Error rate | 0.0% | 50.0% | +50.0 pp | n/a |\n"),
            "{md}"
        );
        assert!(md.contains("| Cache read tokens | 0 | 0 | 0 | 0.0% |\n"));
    }

    #[test]
    fn an_empty_session_compares_without_panicking() {
        // No events at all: no start, no duration, no calls to take a rate of.
        let empty = report::summary(&World::new("empty"));
        let full = session("full", &base());
        for (a, b) in [(&empty, &full), (&full, &empty), (&empty, &empty)] {
            let v = parsed(a, b);
            let (_, _, delta, percent) = metric(&v, "duration_ms");
            assert!(delta.is_null() && percent.is_null());
            let (_, _, delta, percent) = metric(&v, "error_rate");
            assert!(delta.is_null() && percent.is_null());
            assert!(markdown(a, b).contains("| Duration |"));
        }
        let v = parsed(&empty, &full);
        assert!(v["a"]["start_ms"].is_null());
        assert_eq!(v["a"]["models"], json!([]));
        assert_eq!(
            metric(&v, "agents"),
            (json!(1), json!(2), json!(1), json!(100.0))
        );
        assert_eq!(
            metric(&v, "tokens"),
            (json!(0), json!(1_100_000), json!(1_100_000), Value::Null)
        );
        let md = markdown(&empty, &full);
        assert!(
            md.contains("- **A:** empty (started -, models: -)\n"),
            "{md}"
        );
        assert!(md.contains("| Duration | - | 01:00 | - | - |\n"), "{md}");
        assert!(md.contains("| Error rate | - | 10.0% | - | - |\n"), "{md}");
        assert!(md.contains("| Tokens | 0 | 1100000 | +1100000 | n/a |\n"));
        let md = markdown(&empty, &empty);
        assert!(md.contains("| Tool calls | 0 | 0 | 0 | 0.0% |\n"), "{md}");
    }

    #[test]
    fn an_unknown_model_shows_tokens_only() {
        let unknown = Spec {
            model: "no-such-model",
            ..base()
        };
        let (a, b) = (session("a", &base()), session("b", &unknown));
        let v = parsed(&a, &b);
        assert_eq!(
            metric(&v, "cost_usd"),
            (json!(6.0), Value::Null, Value::Null, Value::Null)
        );
        assert_eq!(v["b"]["cost"]["unpriced_agents"], 1);
        assert_eq!(
            metric(&v, "tokens"),
            (json!(1_100_000), json!(1_100_000), json!(0), json!(0.0))
        );
        let md = markdown(&a, &b);
        assert!(
            md.contains("| Estimated cost | ~$6.00 | - | - | - |\n"),
            "{md}"
        );
        assert!(
            md.contains(
                "B has 1 agent on a model with no known price, so its cost is unknown \
                 and cost has no difference; compare tokens instead.\n"
            ),
            "{md}"
        );
        assert!(!md.contains("\nA has "), "{md}");
    }

    #[test]
    fn a_lower_bound_cost_is_marked_and_not_subtracted() {
        // The main agent is priced and one subagent is not.
        let mut w = World::new("partial");
        let usage = |agent: &str, model: &str| {
            ev(
                2_000,
                Kind::Usage {
                    agent: agent.into(),
                    tokens: Tokens {
                        input: 1_000_000,
                        ..Tokens::default()
                    },
                    model: model.into(),
                },
            )
        };
        let spawn = ev(
            1_000,
            Kind::Spawn {
                id: "a1".into(),
                parent: ROOT.into(),
                agent_type: "worker".into(),
                label: "Task".into(),
            },
        );
        let evs = [spawn, usage(ROOT, PRICED), usage("a1", "no-such-model")];
        report::load(&mut w, &evs);
        let (a, b) = (session("full", &base()), report::summary(&w));
        assert!(b.cost_lower_bound);
        let v = parsed(&a, &b);
        assert_eq!(
            metric(&v, "cost_usd"),
            (json!(6.0), json!(4.0), Value::Null, Value::Null)
        );
        assert_eq!(v["b"]["cost"]["lower_bound"], true);
        assert_eq!(v["b"]["models"], json!([PRICED, "no-such-model"]));
        let md = markdown(&a, &b);
        assert!(
            md.contains("| Estimated cost | ~$6.00 | ~$4.00+ | - | - |\n"),
            "{md}"
        );
        assert!(md.contains("so its cost is a lower bound and cost has no"));
    }

    #[test]
    fn output_never_contains_prompts_text_or_tool_details() {
        let (a, b) = (session("one", &base()), session("two", &bigger()));
        for out in [markdown(&a, &b), json(&a, &b)] {
            assert!(!out.contains("SECRET"), "{out}");
        }
    }

    #[test]
    fn titles_are_escaped_in_markdown() {
        let a = session("a|b <x>", &base());
        let md = markdown(&a, &a);
        assert!(md.contains(r"- **A:** a\|b \<x\> (started "), "{md}");
    }

    #[test]
    fn summary_agrees_with_the_report_of_the_same_session() {
        let w = world("proj", &bigger());
        let s = report::summary(&w);
        let r: Value = serde_json::from_str(&report::json(&w)).unwrap();
        assert_eq!(r["title"], s.title);
        assert_eq!(r["start_ms"], json!(s.start_ms));
        assert_eq!(r["duration_ms"], json!(s.duration_ms));
        assert_eq!(r["agent_count"], s.agents);
        assert_eq!(r["tool_calls"], s.tool_calls);
        assert_eq!(r["errors"], s.errors);
        assert_eq!(r["tokens"]["total"], s.total_tokens);
        assert_eq!(r["tokens"]["input"], s.tokens.input);
        assert_eq!(r["tokens"]["cache_read"], s.tokens.cache_read);
        assert_eq!(r["cost"]["usd"], json!(usd_json(s.cost_usd)));
        assert_eq!(r["cost"]["lower_bound"], s.cost_lower_bound);
        assert_eq!(r["cost"]["unpriced_agents"], s.unpriced_agents);
    }
}
