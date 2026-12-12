# Security

neonhive reads agent transcripts from your disk. Those files can hold prompts,
source code and command output, so two properties matter:

- neonhive has no network code. It does not send data anywhere.
- neonhive opens session files read-only. It does not modify or delete them.

A bug that breaks either property is a security issue. So is a crash or hang
caused by a crafted transcript file.

## Reporting a vulnerability

Please do not open a public issue. Use
[GitHub private vulnerability reporting](https://github.com/juanpalopez/neonhive/security/advisories/new).

## Sharing snapshots

Frames made with `--snapshot` show prompts, file names and commands from the
session. Check them before you post them in an issue.

## Sharing reports

`neonhive report` never includes prompts, agent output or tool results. It holds
labels, tool names and counts, which can still name files or tasks.

`neonhive report --audit` adds an audit trail: the commands the agents ran, the
paths they read and wrote, the URLs they fetched and their web searches, each
cut to 160 characters, with control characters and the invisible format
characters that can hide or reorder text removed, and URL credentials, query
strings and fragments removed. A URL whose host is not certain is shown only as
its scheme and `://…`. URL path segments are kept as they are, so a token inside
a path is shown. The home directory is written `~` in paths and commands where
it starts a path, but only as this machine spells it: `$HOME`, a path through a
symlink, a path glued to a word that is not an option (`cd/home/you`) or a
session recorded on another machine keep the real path. A Codex shell script
that may hold a patch is shown only in two exact shapes (`apply_patch <<'EOF'`
with the patch and a closing `EOF` that ends the script, or `apply_patch` with
one single-quoted patch, either after optional `cd <dir> && `), with the patch
as `…`; any other such script is cut before the first patch tool name, `<<`,
`*** ` or quote and ends with `… (rest of script not shown)`, so no patch line
is shown and commands after a patch are not either. The Claude Code adapter
does not cut patch text from `Bash` commands. File content written to a file
any other way (`cat > .env <<EOF`, `echo` into a file) stays
in the command. A command line can still hold a secret or private text (a token
passed as an argument, for example), and paths can name private files. The trail is left out unless you
pass `--audit`; when you do, read the audit section before you share the report.
The inspector in the UI always shows the trail, since it stays on your screen.

## Sharing HTML exports

`neonhive export --html FILE` writes one HTML file and nothing else; it never
writes to a session file, and refuses an output name that does not end in
`.html` or `.htm`, a symlink (so a link named `x.html` cannot send the write to
a session file, existing or not yet created) or a file that is a session
transcript. The page is written to a temporary file in the same directory and
renamed over the output, so an existing file is never truncated in place. The page opens no
connection: it references no external script, stylesheet, font or image, does
not call `fetch` or open sockets, and carries a Content-Security-Policy
(`default-src 'none'`, inline style and script only) so the browser blocks any
request. Session text is shown with `textContent` only, and the embedded data
is escaped so it cannot close its script element.

Like a report, an export embeds no prompts, messages, agent output, tool input
or tool results by default: names, tool names, times, tokens, costs and health
flags. `--audit` adds the audit trail exactly as `neonhive report --audit` shows
it (see above), with the same risks; read it before you share the file.
