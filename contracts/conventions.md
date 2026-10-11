# Program conventions

Every WeForge program follows these rules for how it ends, what it writes
where, how it names an error and what a signal does, so that an agent or
operator who has learned one program can predict the others. Each program's
own contract keeps what is particular to it, such as its codes and its
documents, and refers here for the rest: [`weforge`](weforge.md),
[`registry`](registry.md) and its [HTTP service](registry-api.md), and
[`observatory`](observatory.md).

The `weforge-conventions` crate (`crates/conventions`) holds the code these
rules need. `xtask` is a development tool, and this contract does not bind
it.

## Modes

The rules are given by operating mode. The mode belongs to the command, and
one program may hold commands of more than one mode.

| Mode | Meaning | Programs |
| --- | --- | --- |
| Command | Runs to completion and yields a result. | `weforge init`, `remove` and `tools`; `registry add`, `remove`, `status`, `import`, `reconcile` and `restore`; `observatory stats` |
| Service | Runs until it is stopped. | `registry serve`; `registry work`; `weforge node-runner` until it becomes the node |

A **result document** is the one machine-readable document a command writes
to stdout: an envelope for `registry`, the report for `weforge`.
`observatory stats`, `registry serve` and the node runner have none.
`registry work` is the one service that writes results: a stream of outcome
lines on stdout, one for each request it processes.

## How a program ends

| Ending | Meaning |
| --- | --- |
| Exit 0 | It did what was asked. |
| Exit 1 | It failed. |
| Exit 2 | The invocation cannot be acted on as given: its arguments, or an input the caller must supply. |
| Ended by SIGINT or SIGTERM | A command was interrupted. A shell reports this as 130 or 143; a supervisor sees the signal. |

The first three are ordinary exits. No program exits with any other status
of its own, and none panics on a failed write. A program's contract says
which of its codes exit 2.

A command that a signal interrupts does not exit with 128 plus the signal's
number. A shell distinguishes a child that exited with 130 from one that
SIGINT ended, and uses the difference to decide whether Ctrl-C also ends the
surrounding script.

## Output

- **stdout carries the result and nothing else.** Requested help and version
  output are the exception: they go to stdout and exit 0.
- **stderr carries everything else:** progress, diagnostics, events and
  audit lines.
- **Machine-readable output is compact JSON, one document to a line.** The
  registry's result documents, its audit lines and every service's events
  are always JSON. Diagnostics of the form `<program>: <reason>` and usage
  text are plain text.
- **`weforge` chooses its report's form by its caller.** It writes JSON when
  `--json` is given or when either stdin or stdout is not a terminal, and
  text otherwise.

A diagnostic is `<program>: <reason>` on stderr. In the reason, every
control character other than tab and line feed is written as `?`. A reason
of several lines is written one line at a time, each as `<program>: <line>`;
a line feed that ends the reason adds no line, and an empty reason is the
single line `<program>: `.

What happens when output cannot be written depends on what was being
written.

| Output | When the write fails |
| --- | --- |
| A result document | The command fails. A command that would have exited 0 writes `<program>: cannot write the result: <reason>` to stderr and exits 1; one that was already failing keeps its status. |
| A line of `registry work`'s outcomes, or its stopping-failure envelope | `work` stops, writes the event `{"event":"work-failed","error":"<reason>"}` to stderr and exits 1. |
| The report of an interruption | Nothing. The signal still ends the command within its budget. |
| An event, an audit line or a diagnostic on stderr | Nothing. There is nowhere left to say so, and the outcome is unchanged. |
| Help or version output | Nothing. |

A failed result write rolls nothing back. A caller that did not receive a
result cannot conclude that the work was not done, and asks again:
`registry status` for the registry, and the same command for `weforge`,
whose commands resume.

## The version line

Every program answers `--version`, given before any command name, by
writing its version line to stdout and exiting 0, without requiring any
other option:

    registry 0.1.0-dev (1b7605c69ec770223971786978f7e85225016da1)

The line is the program's name, its package version, which follows the
[release grammar](../docs/release.md#versions) (`X.Y.Z`, `X.Y.Z-dev` or
`X.Y.Z-dev.N`), and, in parentheses, the commit its build came from: 40
lowercase hexadecimal digits, followed by `-dirty` when the build's Git tree
had uncommitted changes to tracked files. A build that knows no commit, such
as one from a Git archive without `WEFORGE_COMMIT`, the build-time variable
that names such a source's commit ([seed guide](../docs/seed.md#quick-start)),
writes the line without the parentheses: `registry 0.1.0-dev`. A build of
unreleased work says `-dev`, and a package keeps one version across many
builds, so the commit is what tells two builds apart. `weforge`, `registry`
and `observatory` are one toolset and write the line the same way.

## Failure

Where a failure is reported follows from what the program has.

| The program | Reports a failure |
| --- | --- |
| is a command with a result document | in that document, with an error code |
| is a service | as a JSON event on stderr, `{"event":"<name>-failed", ...}`, where `<name>` is the service's name in its contract |
| is anything else | on stderr as a diagnostic, `<program>: <reason>` |

Every result document of one program carries failure in the same members,
so a caller can read a failure without knowing which document it received.
For `registry` those are `ok` and `error`, which is null or `{code, message,
retryable}`. For `weforge` they are `status` and `error`, which is null or
`{code, message}`.

`registry work` is an exception to the service row. Its stopping failure is
the reconcile-shaped envelope on stdout that its contract defines. It writes
a failure event to stderr only when stdout itself cannot be written.

## Usage failures

A usage failure is an invocation whose arguments do not parse. It exits 2 in
every program. Where it is reported follows the failure table.

- A command with a result document writes one, with the program's code for
  invalid arguments: `invalid-option` for `registry`, `invalid-input` for
  `weforge`. When the arguments fail before a command can be identified,
  the program writes the document its contract names for that case: `registry`
  writes the reconcile envelope, and `weforge` has one report shape.
- Every other program writes a diagnostic to stderr and nothing to stdout.
  That includes a service, because nothing has started that could fail as a
  service: a `registry` command line that names `serve` keeps the argument
  parser's `error: ` text.

## Error codes

- A code is kebab-case: lowercase ASCII letters and digits in words joined
  by single hyphens.
- A program's codes are a closed list in its contract. Adding one is a
  contract change.
- A name that two programs use means the same in both. Today those are
  `interrupted`, `invalid-input` and `busy`.

## Signals

**A command** handles SIGINT and SIGTERM alike. The first of them to arrive
starts the shutdown and is the signal that ends the command.

1. It stops its work.
2. It cleans up the child processes and state it owns. A child that does
   not stop when asked is killed.
3. It attempts to report `interrupted` where it reports any failure.
4. It restores that signal's default disposition and raises it, so the
   signal is what ends the command.

Steps 1 to 3 share a budget of five seconds from the signal. When the budget
runs out the command goes to step 4 at once, whatever is unfinished: a
cleanup that has not returned, or a report blocked on a reader that has
stopped reading. A command therefore ends within its budget after one
signal, by its own doing. State a command leaves must already be safe to
find after a kill, so an abandoned cleanup loses nothing a rerun cannot
recover.

A further SIGINT or SIGTERM during the shutdown ends the command at once, by
that further signal. This is an escape for a person at a terminal and does
not replace the budget.

A signal is recorded by its handler, so a command's decision about how to
end never lags behind a signal the process has already handled. The
command's last check is the moment it ends: a signal handled before that
ends the command, however shortly before. When SIGINT and SIGTERM are both
pending, the one handled second is a further signal and ends the command at
once; which of the two that is, is not defined. A command that reads both as
recorded ends by SIGTERM.

Two guarantees hold together.

- **Completed work stays committed and is described truthfully.** An
  interruption rolls nothing back, and the report says what was completed
  before the stop: a `registry add` interrupted in its reconciliation still
  reports the add it committed. When the work had already finished, the
  report of step 3 is the command's ordinary result.
- **A signal starts the bounded shutdown for as long as anything is
  unfinished,** and delivering the result is part of that. A command that
  has finished its work and is blocked writing its result when the signal
  arrives ends by the signal within the budget, like any other.

A command may define a commit point: the point after which its operation is
carried through because its outcome is decided. Before it, a stop request
cancels the operation as above, and a stop requested first refuses the
commit. After it, the command completes the committed operation and exits
by that outcome: the signal policy is no longer armed, so neither a further
signal nor the end of the budget ends the command. `observatory stats`
commits immediately before it publishes.

**A service** treats SIGINT and SIGTERM as the request to stop. It shuts
down and exits 0 when the shutdown succeeds. A signal does not hide a
failure: a service whose shutdown fails, or which had already failed when
the signal arrived, reports that failure and exits 1.

## Test environment variables

A native suite finds an external program through a variable that holds the
path of one executable file. Programs released together are found beside
it. These are all of them:

| Variable | Names | Found beside it |
| --- | --- | --- |
| `WEFORGE_RAD_BIN` | `rad` | `radicle-node`, `git-remote-rad` |
| `WEFORGE_RAD_ARTIFACT_BIN` | `rad-artifact` | `rad-artifact-node` |
| `WEFORGE_HTTPD_BIN` | `radicle-httpd` | |
| `WEFORGE_REGISTRY_BIN` | `registry` | |

`WEFORGE_INSTALL_TEST=1` opts in to the installation test, which changes
the host it runs on. `WEFORGE_REGISTRY_CONFIG` is the client's own
configuration, not a test variable.

## A new program

A new binary states its mode, follows these rules through the
`weforge-conventions` crate, and gains a conformance test that uses
`test_fixture::conformance`: help on stdout with exit 0; the version line on
stdout with exit 0; a usage failure with exit 2, reported where the failure
table says; for a command, each signal ending it by that signal after its
report, and, when it has a result document, a stdout that cannot be written
turning success into exit 1.
