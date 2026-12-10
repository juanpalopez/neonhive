//! Normalized event stream. Every source adapter (Claude Code, Codex CLI and
//! the demo today) emits these; the rest of the app never sees a source format.

use crate::util::one_line;

/// Id of the top-level agent of a session.
pub const ROOT: &str = "main";

/// Tokens of one or more model responses, split by how they are billed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Input tokens that were not served from or written to a cache.
    pub input: u64,
    pub output: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the 5-minute prompt cache (1.25x input price).
    /// A usage record without a 5m/1h split lands here in full.
    pub cache_write_5m: u64,
    /// Input tokens written to the 1-hour prompt cache (2x input price).
    pub cache_write_1h: u64,
}

impl Tokens {
    /// All cache writes, whichever cache lifetime they used.
    pub fn cache_write(&self) -> u64 {
        self.cache_write_5m.saturating_add(self.cache_write_1h)
    }

    /// Split a combined cache-write count into its 5-minute and 1-hour parts.
    ///
    /// `combined` is `cache_creation_input_tokens`; `split` is the optional
    /// `(ephemeral_5m, ephemeral_1h)` pair. The combined number is the one
    /// the headline count has always used, so it wins when the parts
    /// disagree: the 1-hour part is kept (capped at `combined`) and the
    /// 5-minute part is the remainder. With no split, everything is
    /// 5-minute. When the parts sum to `combined` nothing changes. Never
    /// panics and the two results never sum to more than `combined`.
    pub fn split_cache_write(combined: u64, split: Option<(u64, u64)>) -> (u64, u64) {
        let one_hour = split.map_or(0, |(_, h)| h).min(combined);
        (combined - one_hour, one_hour)
    }

    /// Tokens the model processed for the first time: everything except cache
    /// reads. A long session reads the same cached context on every turn, so
    /// including reads would count that context once per turn.
    pub fn fresh(&self) -> u64 {
        // Saturating: counts come from files and a corrupt one must not panic.
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_write_5m)
            .saturating_add(self.cache_write_1h)
    }

    pub fn is_zero(&self) -> bool {
        *self == Tokens::default()
    }

    pub fn add(&mut self, o: &Tokens) {
        self.input = self.input.saturating_add(o.input);
        self.output = self.output.saturating_add(o.output);
        self.cache_read = self.cache_read.saturating_add(o.cache_read);
        self.cache_write_5m = self.cache_write_5m.saturating_add(o.cache_write_5m);
        self.cache_write_1h = self.cache_write_1h.saturating_add(o.cache_write_1h);
    }

    /// Field-wise `self - o`, never below zero.
    pub fn minus(&self, o: &Tokens) -> Tokens {
        Tokens {
            input: self.input.saturating_sub(o.input),
            output: self.output.saturating_sub(o.output),
            cache_read: self.cache_read.saturating_sub(o.cache_read),
            cache_write_5m: self.cache_write_5m.saturating_sub(o.cache_write_5m),
            cache_write_1h: self.cache_write_1h.saturating_sub(o.cache_write_1h),
        }
    }
}

/// What a tool call did on the machine, in terms no agent tool owns. Each
/// source adapter maps its own tool names to one of these; nothing after the
/// adapter looks at a tool name to decide this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Access {
    /// Read a file or searched files.
    Read,
    /// Created, edited or deleted a file.
    Write,
    /// Ran a command.
    Execute,
    /// Fetched a URL or searched the web.
    Network,
    /// Anything else, and every tool the adapter does not recognise.
    #[default]
    Other,
}

impl Access {
    /// The kinds an audit trail lists, in display order. `Other` is counted
    /// but never listed.
    pub const LISTED: [Access; 4] = [
        Access::Read,
        Access::Write,
        Access::Execute,
        Access::Network,
    ];

    /// Stable lower-case name, used as a key in report JSON.
    pub fn name(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
            Access::Execute => "execute",
            Access::Network => "network",
            Access::Other => "other",
        }
    }

    /// Position in per-kind count arrays.
    pub fn index(self) -> usize {
        match self {
            Access::Read => 0,
            Access::Write => 1,
            Access::Execute => 2,
            Access::Network => 3,
            Access::Other => 4,
        }
    }
}

/// The audit part of a tool call: what it did, as one or more kinds each
/// with what it acted on (paths, a command line, a URL, a search query).
/// Most calls have one kind; a shell command that also applies a patch has
/// two. Built only through [`Audit::new`] and [`Audit::search`], which bound
/// it: a transcript can carry a megabyte-long command or a patch over
/// thousands of files, and commands and URLs can carry private text. A call
/// with no target left is `Other`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Audit {
    /// Empty for `Other`. Never holds `Other` or an empty target list.
    parts: Vec<(Access, Vec<String>)>,
}

impl Audit {
    /// Longest target kept, in chars. Longer ones end in an ellipsis.
    pub const TARGET_MAX: usize = 160;
    /// Most targets kept for one call (a patch can name many files).
    pub const TARGETS_MAX: usize = 16;
    /// What a web search's target starts with, before the query.
    pub const SEARCH_PREFIX: &'static str = "search: ";

    /// Targets are put on one line (control characters become spaces), cut
    /// to [`Audit::TARGET_MAX`] chars, empty ones are dropped, and at most
    /// [`Audit::TARGETS_MAX`] are kept. A network target is a fetched URL: it
    /// goes through [`strip_url`] first. For a web search use
    /// [`Audit::search`]. With no target left, or for `Other`, the audit is
    /// `Other`.
    pub fn new<S: AsRef<str>>(access: Access, targets: impl IntoIterator<Item = S>) -> Self {
        if access == Access::Other {
            return Self::default();
        }
        let targets: Vec<String> = targets
            .into_iter()
            .map(|t| {
                let t = t.as_ref().trim();
                let t = match access {
                    Access::Network => strip_url(t),
                    _ => t.to_string(),
                };
                one_line(&t, Self::TARGET_MAX)
            })
            .filter(|t| !t.is_empty())
            .take(Self::TARGETS_MAX)
            .collect();
        if targets.is_empty() {
            return Self::default();
        }
        Self {
            parts: vec![(access, targets)],
        }
    }

    /// A web search: network use whose target is [`Audit::SEARCH_PREFIX`]
    /// and the query, bounded like any target but not treated as a URL. An
    /// empty query is `Other`.
    pub fn search(query: &str) -> Self {
        let query = one_line(query, Self::TARGET_MAX);
        if query.is_empty() {
            return Self::default();
        }
        let target = one_line(&format!("{}{query}", Self::SEARCH_PREFIX), Self::TARGET_MAX);
        Self {
            parts: vec![(Access::Network, vec![target])],
        }
    }

    /// This audit and `other` together, for a call that did both.
    pub fn and(mut self, other: Audit) -> Self {
        self.parts.extend(other.parts);
        self
    }

    /// The first kind, `Other` when there is none.
    #[cfg(test)]
    pub fn access(&self) -> Access {
        self.parts.first().map_or(Access::Other, |p| p.0)
    }

    /// The targets of the first kind.
    #[cfg(test)]
    pub fn targets(&self) -> &[String] {
        self.parts.first().map_or(&[], |p| p.1.as_slice())
    }

    /// Every kind with its targets. Empty for `Other`.
    pub fn parts(&self) -> impl Iterator<Item = (Access, &[String])> {
        self.parts.iter().map(|(a, t)| (*a, t.as_slice()))
    }
}

/// A fetched URL as an audit trail shows it. The text is cut at the first
/// `?` or `#` (query and fragment, where tokens usually sit), and everything
/// up to the last `@` before that point is dropped as credentials, with or
/// without a scheme and however malformed. A scheme other than `http` or
/// `https` (`data:`, `file:`, `mailto:` and the like) is shown alone, since
/// the rest of such a target can be a body or a local path. A `host:port`
/// is not taken for a scheme.
pub fn strip_url(url: &str) -> String {
    let base = url.trim().split(['?', '#']).next().unwrap_or("");
    let scheme = base.split_once(':').filter(|(s, rest)| {
        let mut cs = s.chars();
        cs.next().is_some_and(|c| c.is_ascii_alphabetic())
            && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && !rest.starts_with(|c: char| c.is_ascii_digit())
    });
    let (prefix, rest) = match scheme {
        Some((s, rest)) => {
            if !s.eq_ignore_ascii_case("http") && !s.eq_ignore_ascii_case("https") {
                return format!("{s}:");
            }
            (format!("{s}:"), rest)
        }
        None => (String::new(), base),
    };
    let body = rest.trim_start_matches(['/', '\\']);
    let slashes = &rest[..rest.len() - body.len()];
    let body = body.rsplit_once('@').map_or(body, |(_, host)| host);
    format!("{prefix}{slashes}{body}")
}

/// Command text with the home directory written as `~` wherever it stands
/// as a whole directory (`/home/u` and `/home/u/x`, not `/home/user2`).
/// Only this spelling of the home directory is found: not `$HOME`, not a
/// path through a symlink, not another machine's home in a session recorded
/// there. `home` may be empty (unknown).
pub fn tidy_command(cmd: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return cmd.to_string();
    }
    let path_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~');
    let mut out = String::with_capacity(cmd.len());
    let mut rest = cmd;
    while let Some(i) = rest.find(home) {
        out.push_str(&rest[..i]);
        let after = &rest[i + home.len()..];
        let starts = out.chars().next_back().is_none_or(|c| !path_char(c));
        let ends = after
            .chars()
            .next()
            .is_none_or(|c| c == '/' || !path_char(c));
        out.push_str(if starts && ends { "~" } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// A path as an audit trail shows it: relative to the session's working
/// directory when it is inside it, with `~` for the home directory otherwise.
/// Shorter to read, and a report then does not carry the user's home path.
/// `cwd` and `home` may be empty (unknown).
pub fn tidy_path(path: &str, cwd: &str, home: &str) -> String {
    let under = |dir: &str| {
        let dir = dir.trim_end_matches('/');
        (!dir.is_empty())
            .then(|| path.strip_prefix(dir))
            .flatten()
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            .map(|rest| rest.trim_start_matches('/'))
    };
    if let Some(rest) = under(cwd) {
        return if rest.is_empty() {
            ".".into()
        } else {
            rest.to_string()
        };
    }
    match under(home) {
        Some("") => "~".into(),
        Some(rest) => format!("~/{rest}"),
        None => path.to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct Event {
    /// Unix time in milliseconds.
    pub ts: i64,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Spawn {
        id: String,
        parent: String,
        agent_type: String,
        label: String,
    },
    Finish {
        id: String,
        ok: bool,
        /// Total reported by the tool itself. Used only when the agent has no
        /// `Usage` events of its own.
        tokens: Option<u64>,
    },
    Message {
        from: String,
        to: String,
        summary: String,
    },
    Tool {
        agent: String,
        tool: String,
        /// Short display summary of the input. Lossy: never compare it.
        detail: String,
        /// Identity of the call: equal for two calls with the same tool and
        /// the same full input, and (barring hash collisions) different
        /// otherwise. Used only to spot repeated calls.
        key: u64,
        /// What the call did on the machine, classified by the adapter.
        audit: Audit,
    },
    ToolError {
        agent: String,
    },
    Usage {
        agent: String,
        tokens: Tokens,
        model: String,
    },
    Text {
        agent: String,
        text: String,
    },
    Prompt {
        agent: String,
        text: String,
    },
}

/// A source of agent events. `poll` returns the events that arrived since the
/// previous call; the first call returns the whole history.
pub trait Source {
    fn poll(&mut self) -> Vec<Event>;

    /// Like `poll`, for a one-shot read of a file that is complete: a last
    /// line with no trailing newline counts too. `poll` holds such a line
    /// back, because while tailing it may still be half written. Later
    /// `poll` calls tail as usual.
    fn poll_to_end(&mut self) -> Vec<Event> {
        self.poll()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_bounds_what_it_keeps() {
        let long = "x".repeat(5_000);
        let many: Vec<String> = (0..500).map(|i| format!("f{i}.rs")).collect();
        let a = Audit::new(Access::Write, &many);
        assert_eq!(a.targets().len(), Audit::TARGETS_MAX);
        let a = Audit::new(Access::Execute, [long.as_str(), "", "  ", "ls\n-la"]);
        assert_eq!(a.targets().len(), 2);
        assert_eq!(a.targets()[0].chars().count(), Audit::TARGET_MAX);
        assert!(a.targets()[0].ends_with('…'));
        assert_eq!(a.targets()[1], "ls -la", "one line");
        assert_eq!(Audit::default().access(), Access::Other);
        assert!(Audit::default().targets().is_empty());
    }

    #[test]
    fn network_targets_lose_credentials_query_and_fragment() {
        let a = Audit::new(
            Access::Network,
            [
                "https://user:pw@example.com/a/b?token=SECRET#frag",
                "https://example.com?key=SECRET",
            ],
        );
        assert_eq!(
            a.targets(),
            ["https://example.com/a/b", "https://example.com"]
        );
        // Only network targets are URLs; a command keeps its text.
        let a = Audit::new(Access::Execute, ["curl https://example.com?q=1"]);
        assert_eq!(a.targets(), ["curl https://example.com?q=1"]);
    }

    #[test]
    fn strip_url_cuts_query_and_credentials_with_or_without_a_scheme() {
        for (url, want) in [
            // No scheme, or a malformed one: query and fragment still go.
            ("example.com/reset?token=SECRET1", "example.com/reset"),
            ("https:/example.com/a?token=SECRET2", "https:/example.com/a"),
            ("example.com#SECRET", "example.com"),
            ("user:123@example.com/x", "example.com/x"),
            // Read as a scheme that is not http: shown alone, nothing leaks.
            ("user:SECRET@example.com/x", "user:"),
            ("example.com:8080/x?SECRET", "example.com:8080/x"),
            // Credentials are everything up to the last `@` before `?`/`#`.
            (
                "https://user:p/SECRET@example.com/x",
                "https://example.com/x",
            ),
            ("https://host\\@evil/?q=SECRET", "https://evil/"),
            ("https://a@b@example.com/x?y=@z", "https://example.com/x"),
            ("HTTP://u:SECRET@Example.com", "HTTP://Example.com"),
            // Other schemes show only the scheme.
            ("data:text/plain,SECRETBODY", "data:"),
            ("file:///home/SECRET/x", "file:"),
            ("mailto:SECRET@example.com", "mailto:"),
            ("javascript:alert('SECRET')", "javascript:"),
            // Nothing left is nothing.
            ("?SECRET", ""),
            ("", ""),
        ] {
            assert_eq!(strip_url(url), want, "{url}");
            assert!(!strip_url(url).contains("SECRET"), "{url}");
        }
    }

    #[test]
    fn searches_are_not_urls_and_fetches_never_look_like_searches() {
        let q = "compare https://a.example/x and mail bob@b.example about c# ok";
        let a = Audit::search(q);
        assert_eq!(a.access(), Access::Network);
        assert_eq!(a.targets(), [format!("search: {q}")]);
        assert_eq!(Audit::search("  "), Audit::default());
        // A fetch target that spells the prefix is a scheme, shown alone.
        let a = Audit::new(Access::Network, ["search: secret query"]);
        assert_eq!(a.targets(), ["search:"]);
    }

    #[test]
    fn an_audit_with_no_target_is_other_and_parts_combine() {
        assert_eq!(Audit::new(Access::Write, [""; 0]), Audit::default());
        assert_eq!(Audit::new(Access::Read, ["", " "]), Audit::default());
        assert_eq!(Audit::new(Access::Other, ["x"]).parts().count(), 0);
        let a = Audit::new(Access::Execute, ["sh x"]).and(Audit::new(Access::Write, ["a.rs"]));
        let parts: Vec<_> = a.parts().collect();
        assert_eq!(
            parts,
            [
                (Access::Execute, &["sh x".to_string()][..]),
                (Access::Write, &["a.rs".to_string()][..])
            ]
        );
    }

    #[test]
    fn targets_keep_wide_chars_and_lose_control_chars() {
        let a = Audit::new(Access::Write, ["src/日本.rs", "src/中文.rs"]);
        assert_eq!(a.targets(), ["src/日本.rs", "src/中文.rs"]);
        let a = Audit::new(
            Access::Execute,
            ["echo \x1b]0;x\x07 \x1b[2J\u{9b}31m\u{202E}ok"],
        );
        let t = &a.targets()[0];
        assert!(!t.chars().any(|c| c.is_control()), "{t:?}");
        assert!(!t.contains('\u{202E}'), "{t:?}");
    }

    #[test]
    fn tidy_command_replaces_only_whole_home_directories() {
        let t = |c| tidy_command(c, "/home/u");
        assert_eq!(
            t("cd /home/u/proj && cat /home/u/.ssh/config"),
            "cd ~/proj && cat ~/.ssh/config"
        );
        assert_eq!(t("ls /home/u"), "ls ~");
        assert_eq!(
            t("X=/home/u/bin:/home/u ls '/home/u/a b'"),
            "X=~/bin:~ ls '~/a b'"
        );
        assert_eq!(
            t("ls /home/user2 /x/home/u/y"),
            "ls /home/user2 /x/home/u/y"
        );
        assert_eq!(tidy_command("ls /home/u", ""), "ls /home/u");
        assert_eq!(tidy_command("ls /", "/"), "ls /");
    }

    #[test]
    fn tidy_path_shortens_only_whole_directory_prefixes() {
        let t = |p| tidy_path(p, "/home/u/proj", "/home/u");
        assert_eq!(t("/home/u/proj/src/a.rs"), "src/a.rs");
        assert_eq!(t("/home/u/proj"), ".");
        assert_eq!(t("/home/u/proj2/a.rs"), "~/proj2/a.rs");
        assert_eq!(t("/home/u"), "~");
        assert_eq!(t("/home/user2/a.rs"), "/home/user2/a.rs");
        assert_eq!(t("src/a.rs"), "src/a.rs");
        assert_eq!(tidy_path("/a/b", "", ""), "/a/b");
        assert_eq!(tidy_path("/a/b", "/", ""), "/a/b");
    }
}
