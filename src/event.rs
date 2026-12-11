//! Normalized event stream. Every source adapter (Claude Code, Codex CLI and
//! the demo today) emits these; the rest of the app never sees a source format.

use std::collections::HashSet;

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
    /// Empty for `Other`. Never holds `Other`, an empty target list, the
    /// same kind twice or the same target twice in one kind.
    parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Part {
    access: Access,
    targets: Vec<String>,
    /// Distinct targets left out past [`Audit::TARGETS_MAX`].
    cut: u64,
}

impl Audit {
    /// Longest target kept, in chars. Longer ones end in an ellipsis.
    pub const TARGET_MAX: usize = 160;
    /// Most targets kept for one call (a patch can name many files). The
    /// rest are counted, see [`Audit::cut`].
    pub const TARGETS_MAX: usize = 16;
    /// What a web search's target starts with, before the query.
    pub const SEARCH_PREFIX: &'static str = "search: ";

    /// Targets are put on one line (control and format characters go), cut
    /// to [`Audit::TARGET_MAX`] chars, empty ones and repeats are dropped,
    /// and at most [`Audit::TARGETS_MAX`] are kept; the distinct targets
    /// past that are counted in [`Audit::cut`]. A network target is a
    /// fetched URL: it goes through [`strip_url`] first. For a web search use
    /// [`Audit::search`]. With no target left, or for `Other`, the audit is
    /// `Other`.
    pub fn new<S: AsRef<str>>(access: Access, targets: impl IntoIterator<Item = S>) -> Self {
        if access == Access::Other {
            return Self::default();
        }
        let mut part = Part {
            access,
            targets: Vec::new(),
            cut: 0,
        };
        // Targets past the limit, to count each distinct one once.
        let mut extra = HashSet::new();
        for t in targets {
            let t = t.as_ref().trim();
            let t = match access {
                Access::Network => strip_url(t),
                _ => t.to_string(),
            };
            let t = one_line(&t, Self::TARGET_MAX);
            if t.is_empty() || part.targets.contains(&t) {
                continue;
            }
            if part.targets.len() < Self::TARGETS_MAX {
                part.targets.push(t);
            } else if extra.insert(t) {
                part.cut = part.cut.saturating_add(1);
            }
        }
        Self::default().with(part)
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
        Self::default().with(Part {
            access: Access::Network,
            targets: vec![target],
            cut: 0,
        })
    }

    /// This audit and `other` together, for a call that did both. Targets
    /// of a kind both have are merged, each target once.
    pub fn and(mut self, other: Audit) -> Self {
        for part in other.parts {
            self = self.with(part);
        }
        self
    }

    /// Adds `part`, merging it into a part of the same kind.
    fn with(mut self, part: Part) -> Self {
        if part.targets.is_empty() {
            return self;
        }
        match self.parts.iter_mut().find(|p| p.access == part.access) {
            Some(p) => {
                p.cut = p.cut.saturating_add(part.cut);
                for t in part.targets {
                    p.push(t);
                }
            }
            None => self.parts.push(part),
        }
        self
    }

    /// The first kind, `Other` when there is none.
    #[cfg(test)]
    pub fn access(&self) -> Access {
        self.parts.first().map_or(Access::Other, |p| p.access)
    }

    /// The targets of the first kind.
    #[cfg(test)]
    pub fn targets(&self) -> &[String] {
        self.parts.first().map_or(&[], |p| p.targets.as_slice())
    }

    /// Every kind with its targets. Empty for `Other`.
    pub fn parts(&self) -> impl Iterator<Item = (Access, &[String])> {
        self.parts.iter().map(|p| (p.access, p.targets.as_slice()))
    }

    /// Distinct targets the call named past [`Audit::TARGETS_MAX`] of a
    /// kind, over all kinds: named by the call but not kept.
    pub fn cut(&self) -> u64 {
        self.parts.iter().fold(0u64, |n, p| n.saturating_add(p.cut))
    }
}

impl Part {
    /// Keeps `t` unless it is empty or already here; past the limit, counts
    /// it instead.
    fn push(&mut self, t: String) {
        if t.is_empty() || self.targets.contains(&t) {
            return;
        }
        if self.targets.len() < Audit::TARGETS_MAX {
            self.targets.push(t);
        } else {
            self.cut = self.cut.saturating_add(1);
        }
    }
}

/// What [`strip_url`] shows in place of a URL, or of all but its scheme, when
/// it is not sure what the URL is.
pub const URL_NOT_SHOWN: &str = "…";

/// A fetched URL as an audit trail shows it. It fails closed: when the text
/// is not clearly a URL whose host can be read, it shows less and marks that
/// with [`URL_NOT_SHOWN`]; it never guesses another host.
///
/// Leading characters that are not letters or digits (a quote, `<`, an
/// invisible space) go first, so they cannot hide a scheme.
///
/// - `http` and `https`: the authority is the text after `scheme:` and its
///   slashes, up to the first `/`, `\`, `?` or `#`. Anything in it up to its
///   last `@` is userinfo and goes. What is left must be a plausible host (see
///   [`plausible_host`]), and no `@` may sit between a `?` or `#` and the
///   first `/` or `\` (in `user:pa?ss@host` the host depends on who reads
///   it). The URL is then shown as scheme, host and path, cut at the first
///   `?` or `#`; otherwise as `scheme://…`, and nothing else of it.
/// - Another scheme (`data:`, `file:`, `mailto:`) is shown alone, since the
///   rest can be a body or a local path; but text with an `@` in it is read
///   as having no scheme, so a `user:password@` never shows as a scheme.
/// - No scheme: the same rule on the whole text (`host:8080/x`,
///   `token:x-oauth-basic@github.com/o/r`), shown as host and path, or `…`.
///
/// The path is kept as it is, `@` included (`/package/@types/node`).
pub fn strip_url(url: &str) -> String {
    let s = url
        .trim()
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '?' && c != '#');
    if s.is_empty() {
        return String::new();
    }
    // A scheme: a word before the first `:` that does not go on with a
    // digit (`host:8080` is a port).
    let scheme = s.split_once(':').filter(|(name, rest)| {
        let mut cs = name.chars();
        cs.next().is_some_and(|c| c.is_ascii_alphabetic())
            && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            && !rest.starts_with(|c: char| c.is_ascii_digit())
    });
    match scheme {
        Some((name, rest))
            if name.eq_ignore_ascii_case("http") || name.eq_ignore_ascii_case("https") =>
        {
            let body = rest.trim_start_matches(['/', '\\']);
            let slashes = &rest[..rest.len() - body.len()];
            match host_and_path(body) {
                Some((host, path)) => format!("{name}:{slashes}{host}{path}"),
                None => format!("{name}://{URL_NOT_SHOWN}"),
            }
        }
        Some((name, _)) if !s.contains('@') => format!("{name}:"),
        _ => match host_and_path(s) {
            Some((host, path)) => format!("{host}{path}"),
            None => URL_NOT_SHOWN.to_string(),
        },
    }
}

/// The host (userinfo dropped) and the path of `body`, the text after a
/// URL's scheme and slashes; `None` unless the host is certain. See
/// [`strip_url`].
fn host_and_path(body: &str) -> Option<(&str, &str)> {
    let to_slash = body.find(['/', '\\']).unwrap_or(body.len());
    let to_end = body.find(['/', '\\', '?', '#']).unwrap_or(body.len());
    if body[to_end..to_slash].contains('@') {
        return None;
    }
    let authority = &body[..to_end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if !plausible_host(host) {
        return None;
    }
    let rest = &body[to_end..];
    Some((host, &rest[..rest.find(['?', '#']).unwrap_or(rest.len())]))
}

/// Whether `s` reads as `host` or `host:port`: a name or IPv4 address
/// (letters, digits, `-`, `.`, `_`), or an IPv6 address in brackets, with a
/// port of at least one digit or none.
fn plausible_host(s: &str) -> bool {
    let (host_ok, port) = match s.strip_prefix('[') {
        Some(v6) => match v6.split_once(']') {
            Some((inner, port)) => (
                !inner.is_empty()
                    && inner
                        .chars()
                        .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.')),
                port,
            ),
            None => (false, ""),
        },
        None => {
            let (host, port) = s.split_at(s.find(':').unwrap_or(s.len()));
            let name = |c: char| c.is_alphanumeric() || matches!(c, '-' | '.' | '_');
            (!host.is_empty() && host.chars().all(name), port)
        }
    };
    host_ok
        && (port.is_empty()
            || port
                .strip_prefix(':')
                .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())))
}

/// Whether `home` can be looked for in text: an absolute path other than
/// the root (`/home/u`, `C:\Users\u`). A relative value would match
/// ordinary words.
fn usable_home(home: &str) -> bool {
    let mut cs = home.chars();
    match (cs.next(), cs.next(), cs.next(), cs.next()) {
        (Some('/'), Some(_), _, _) => true,
        (Some(d), Some(':'), Some('\\' | '/'), Some(_)) => d.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Command text with the home directory written as `~` wherever it starts
/// a path and stands as a whole directory (`/home/u` and `/home/u/x`, not
/// `/home/user2` or `/x/home/u`). A path starts after anything that cannot
/// be part of one (a space, a quote, `=`, `:`), after an option glued to it
/// (`-I/home/u/include`) and after `scheme://`. Only this spelling of the
/// home directory is found: not `$HOME`, not a path through a symlink, not
/// another machine's home in a session recorded there, and not a path glued
/// to a word that is not an option (`cd/home/u`). `home` may be empty
/// (unknown); one that is not an absolute path is not looked for.
pub fn tidy_command(cmd: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    if !usable_home(home) {
        return cmd.to_string();
    }
    let path_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~');
    let mut out = String::with_capacity(cmd.len());
    let mut rest = cmd;
    while let Some(i) = rest.find(home) {
        out.push_str(&rest[..i]);
        let after = &rest[i + home.len()..];
        // The path characters right before the match, in the same word.
        let lead = out.trim_end_matches(path_char);
        let glued = &out[lead.len()..];
        let option = glued
            .strip_prefix('-')
            .is_some_and(|o| !o.is_empty() && o.chars().all(|c| c.is_ascii_alphabetic()));
        let scheme = glued == "//" && lead.ends_with(':');
        let starts = glued.is_empty() || option || scheme;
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
/// `cwd` and `home` may be empty (unknown). Both `/` and `\` separate
/// directories, so a drive-letter home (`C:\Users\you`) is found as
/// [`tidy_command`] finds it, and keeps its separator (`~\x`).
pub fn tidy_path(path: &str, cwd: &str, home: &str) -> String {
    const SEP: [char; 2] = ['/', '\\'];
    // The rest of `path` after `dir`, starting with a separator or empty.
    let under = |dir: &str| {
        let dir = dir.trim_end_matches(SEP);
        (!dir.is_empty())
            .then(|| path.strip_prefix(dir))
            .flatten()
            .filter(|rest| rest.is_empty() || rest.starts_with(SEP))
    };
    if let Some(rest) = under(cwd) {
        let rest = rest.trim_start_matches(SEP);
        return if rest.is_empty() {
            ".".into()
        } else {
            rest.to_string()
        };
    }
    if !usable_home(home.trim_end_matches(SEP)) {
        return path.to_string();
    }
    match under(home) {
        Some("") => "~".into(),
        Some(rest) => {
            let sep = &rest[..1];
            format!("~{sep}{}", rest.trim_start_matches(SEP))
        }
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
            // Userinfo without a scheme goes; it is never read as a scheme.
            ("user:SECRET@example.com/x", "example.com/x"),
            ("SECRETtok:x-oauth-basic@github.com/o/r", "github.com/o/r"),
            ("//user:SECRET@host/x", "host/x"),
            ("example.com:8080/x?SECRET", "example.com:8080/x"),
            // Credentials are everything up to the last `@` in the authority.
            ("https://a@b@example.com/x?y=@z", "https://example.com/x"),
            // Unsure what the host is: the scheme and a mark, nothing else.
            ("https://user:p/SECRET@example.com/x", "https://…"),
            ("https://user:SECRET\\x@example.com/y", "https://…"),
            ("https://user:Winter#SECRET@intranet.example/x", "https://…"),
            ("https://user:pa?SECRET@host.example/x", "https://…"),
            ("https://user:p@SECRET:w/rd@host.example/x", "https://…"),
            ("https://example.com?a=@SECRET", "https://…"),
            ("1https://u:SECRET@h.example/x", "…"),
            ("user:pa?SECRET@host.example/x", "…"),
            ("ftp://u:SECRET@h.example/x", "…"),
            ("localhost:/x?SECRET", "localhost:"),
            ("SECRET:@/x", "…"),
            ("HTTP://u:SECRET@Example.com", "HTTP://Example.com"),
            ("https://u:SECRET@[::1]:8080/x", "https://[::1]:8080/x"),
            (
                "https://SECRET@example.com:8443",
                "https://example.com:8443",
            ),
            // Other schemes show only the scheme.
            ("data:text/plain,SECRETBODY", "data:"),
            ("file:///home/SECRET/x", "file:"),
            ("mailto:SECRET@example.com", "example.com"),
            ("javascript:alert('SECRET')", "javascript:"),
            // Junk before the scheme does not hide it.
            ("\u{200B}javascript:alert('SECRET')", "javascript:"),
            ("\"data:text/plain,SECRET", "data:"),
            ("<file:///home/SECRET>", "file:"),
            ("'https://u:SECRET@example.com/x'", "https://example.com/x'"),
            // Nothing is nothing; only a query is not a URL.
            ("?SECRET", "…"),
            ("", ""),
            ("  <> ", ""),
        ] {
            assert_eq!(strip_url(url), want, "{url}");
            assert!(!strip_url(url).contains("SECRET"), "{url}");
        }
    }

    #[test]
    fn strip_url_fails_closed_on_the_reviewed_inputs() {
        for (url, want) in [
            ("https://user:Winter#2024@intranet.example/x", "https://…"),
            ("https://user:pa?ss@host.example/x", "https://…"),
            ("https://user:p@ss:w/rd@host.example/x", "https://…"),
            ("1https://u:SECRET@h.example/x", "…"),
            ("abc123tok:x-oauth-basic@github.com/o/r", "github.com/o/r"),
            ("//user:SECRET@host/x", "host/x"),
        ] {
            assert_eq!(strip_url(url), want, "{url}");
        }
    }

    /// URLs built from parts, a secret in the userinfo, the query or the
    /// fragment (and sometimes a `?`, `#`, `/` or `@` that makes the
    /// authority unclear): the secret never shows, and the host shown is the
    /// real one or none.
    #[test]
    fn generated_urls_never_show_a_secret_or_another_host() {
        let schemes = ["https://", "http://", "HTTPS://", "https:/", "", "//"];
        let userinfo = [
            "",
            "SECRET@",
            "user:SECRET@",
            "SECRET:x-oauth-basic@",
            "a@SECRET@",
            "user:x#SECRET@",
            "user:x?SECRET@",
            "SECRET#x@",
            "SECRET?x@",
            "user:SECRET/x@",
            "user:SECRET\\x@",
            "user:x@SECRET:w/x@",
            "user:SECRET:@",
        ];
        let hosts = [
            "example.com",
            "example.com:8080",
            "h.example",
            "[::1]:8443",
            "192.168.0.1",
        ];
        let paths = ["", "/", "/a/b", "/@types/node", "/a@b.txt", "/u:p@x"];
        let queries = ["", "?token=SECRET", "?a=@SECRET", "?"];
        let fragments = ["", "#SECRET", "#x@SECRET", "#"];
        let mut n = 0;
        for scheme in schemes {
            for user in userinfo {
                for host in hosts {
                    for path in paths {
                        for query in queries {
                            for frag in fragments {
                                let url = format!("{scheme}{user}{host}{path}{query}{frag}");
                                let got = strip_url(&url);
                                assert!(!got.contains("SECRET"), "{url} -> {got}");
                                // As written, or not shown at all.
                                let lead = scheme.trim_start_matches('/');
                                let name = lead.split(':').next().unwrap_or("");
                                let closed = [
                                    URL_NOT_SHOWN.to_string(),
                                    format!("{name}://{URL_NOT_SHOWN}"),
                                ];
                                let real = got.strip_prefix(lead).is_some_and(|r| {
                                    r == host || r.starts_with(&format!("{host}/"))
                                });
                                assert!(closed.contains(&got) || real, "{url} -> {got}");
                                n += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(n > 5_000);
    }

    #[test]
    fn strip_url_keeps_the_host_when_the_path_has_an_at_sign() {
        for (url, want) in [
            (
                "https://www.npmjs.com/package/@types/node",
                "https://www.npmjs.com/package/@types/node",
            ),
            (
                "https://medium.com/@author/post-1?source=x",
                "https://medium.com/@author/post-1",
            ),
            (
                "https://github.com/org/repo/blob/main/a@b.txt",
                "https://github.com/org/repo/blob/main/a@b.txt",
            ),
            ("https://example.com/@", "https://example.com/@"),
            ("https://example.com:8080/@x", "https://example.com:8080/@x"),
            ("https://[2001:db8::1]/@x", "https://[2001:db8::1]/@x"),
            ("https://[::1]:8080/a@b", "https://[::1]:8080/a@b"),
            ("https://192.168.0.1:80/u@v", "https://192.168.0.1:80/u@v"),
            ("example.com/@scope/pkg", "example.com/@scope/pkg"),
            // A backslash ends the authority, as browsers read it.
            ("https://host\\@evil/", "https://host\\@evil/"),
            // Credentials and an `@` in the path: only the credentials go.
            (
                "https://u:p@example.com/@scope/pkg",
                "https://example.com/@scope/pkg",
            ),
        ] {
            assert_eq!(strip_url(url), want, "{url}");
        }
        // Not a plausible host: no host is shown, neither the one before
        // nor the one after a later `@`.
        for url in [
            "https://user:p/SECRET@example.com/x",
            "https://user:p\\SECRET@example.com/x",
            "https://[::1/SECRET@example.com/x",
            "https://us er/SECRET@example.com/x",
        ] {
            assert_eq!(strip_url(url), "https://…", "{url}");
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
    fn tidy_command_finds_home_after_options_and_schemes() {
        let t = |c| tidy_command(c, "/home/u");
        assert_eq!(
            t("gcc -I/home/u/include -L/home/u/lib -isystem/home/u/x"),
            "gcc -I~/include -L~/lib -isystem~/x"
        );
        assert_eq!(t("open file:///home/u/x"), "open file://~/x");
        assert_eq!(
            t("--prefix=/home/u -Wl,-rpath,/home/u/l"),
            "--prefix=~ -Wl,-rpath,~/l"
        );
        // Not the home directory, or not where a path starts.
        for c in [
            "ls /home/u2 /home/u.bak /home/u-old /home/u_x",
            "ls /x/home/u/y ./home/u ~/home/u a-I/home/u",
            "cd/home/u x://home/u",
        ] {
            assert_eq!(t(c), c);
        }
    }

    #[test]
    fn a_relative_home_is_never_replaced() {
        assert_eq!(tidy_command("a u b u/x", "u"), "a u b u/x");
        assert_eq!(tidy_command("a u b", "u/"), "a u b");
        assert_eq!(tidy_path("u/x", "", "u"), "u/x");
        assert_eq!(
            tidy_command("dir C:\\Users\\u\\x", "C:\\Users\\u"),
            "dir ~\\x"
        );
    }

    #[test]
    fn one_call_names_each_target_once_and_counts_the_cut() {
        let a = Audit::new(Access::Write, ["a.rs", "b.rs", "a.rs", " a.rs "]);
        assert_eq!(a.targets(), ["a.rs", "b.rs"]);
        assert_eq!(a.cut(), 0);
        let many: Vec<String> = (0..40).map(|i| format!("f{i}.rs")).collect();
        let a = Audit::new(Access::Write, many.iter().chain(many.iter()));
        assert_eq!(a.targets().len(), Audit::TARGETS_MAX);
        assert_eq!(a.cut(), 40 - Audit::TARGETS_MAX as u64);
        // Two parts of one kind merge, each target once.
        let a =
            Audit::new(Access::Write, ["a.rs"]).and(Audit::new(Access::Write, ["a.rs", "b.rs"]));
        assert_eq!(a.parts().count(), 1);
        assert_eq!(a.targets(), ["a.rs", "b.rs"]);
    }

    #[test]
    fn targets_lose_invisible_format_chars() {
        let a = Audit::new(
            Access::Execute,
            ["r\u{200B}m\u{FEFF} -\u{00AD}rf\u{206A} x\u{180E}\u{FFF9}\u{E0001}y 日本"],
        );
        assert_eq!(a.targets(), ["rm -rf xy 日本"]);
    }

    #[test]
    fn tidy_path_shortens_only_whole_directory_prefixes() {
        let t = |p| tidy_path(p, "/home/u/proj", "/home/u");
        assert_eq!(t("/home/u/proj/src/a.rs"), "src/a.rs");
        assert_eq!(t("/home/u/proj"), ".");
        assert_eq!(t("/home/u/proj2/a.rs"), "~/proj2/a.rs");
        assert_eq!(t("/home/u"), "~");
        assert_eq!(t("/home/user2/a.rs"), "/home/user2/a.rs");
        assert_eq!(t("/home/u//x"), "~/x");
        // A drive-letter home, as `tidy_command` finds it.
        let w = |p| tidy_path(p, "", "C:\\Users\\u");
        assert_eq!(w("C:\\Users\\u\\x"), "~\\x");
        assert_eq!(w("C:\\Users\\u"), "~");
        assert_eq!(w("C:\\Users\\u2\\x"), "C:\\Users\\u2\\x");
        assert_eq!(
            tidy_command("type C:\\Users\\u\\x", "C:\\Users\\u"),
            "type ~\\x"
        );
        assert_eq!(tidy_path("C:\\p\\src\\a.rs", "C:\\p", ""), "src\\a.rs");
        assert_eq!(t("src/a.rs"), "src/a.rs");
        assert_eq!(tidy_path("/a/b", "", ""), "/a/b");
        assert_eq!(tidy_path("/a/b", "/", ""), "/a/b");
    }
}
