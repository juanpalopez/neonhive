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

`neonhive report` never includes prompts, agent output or tool results. It does
include an audit trail: the commands the agents ran, the paths they read and
wrote and the URLs they fetched, each cut to 160 characters, with URL
credentials, query strings and fragments removed. A command line can still hold
a secret or private text (a token passed as an argument, for example), and paths
can name private files. Read the audit section before you share a report, or
leave it out with `neonhive report --no-audit`.
