# WeForge client contract

`weforge` sets up a project for WeForge, removes one from the seed and keeps
its own tools in order. Its [product specification](../crates/weforge/docs/product-spec.md)
governs what it is for. This contract is what a script or an agent may rely
on when it runs the program: the report, the error codes, how it ends and
its node runner. What it shares with the other programs is in the
[program conventions](conventions.md).

## Commands

```text
weforge new NAME [options]
weforge init [options]
weforge remove [RID] [options]
weforge tools [options]
weforge node-runner --profile PROFILE
```

`new`, `init`, `remove` and `tools` are commands in the conventions' sense.
`node-runner` is a [service](#the-node-runner), started by the user's
service manager and not meant to be typed. `weforge --help`, `weforge
--version` and `weforge <command> --help` write to stdout and exit 0.

## The report

Each command writes one report to stdout and nothing else there. It is JSON
when `--json` is given or when either stdin or stdout is not a terminal,
and text otherwise. With JSON it never prompts. The JSON report is one line:

```json
{"schema_version":1,"status":"ready","path":"/home/alice/my-project","rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","visibility":"private","initial_commit":"9f2c…","warnings":[],"error":null,"resume":null,"next_steps":[]}
```

| Member | Value |
| --- | --- |
| `schema_version` | Integer `1`. It changes only when the report's shape changes. |
| `status` | `ready`, `removed`, `not_registered` or `cancelled` when the command ended as its name says; `incomplete` when a recorded setup can be resumed; `error` otherwise. |
| `path`, `rid`, `visibility`, `initial_commit` | What is known of the project, each null when unknown. |
| `warnings`, `next_steps` | Lists of text for a person. |
| `error` | Null, or `{code, message}`. |
| `resume` | Null, or `{cwd, argv}`: the directory and argument list that resume the setup. |
| `tools` | Only from `weforge tools`: each declared tool and what happened to it. |
| `artifact_downloads` | Only from setup: `ready` or `not_running`. |

A caller reads failure from `status` and `error`, whichever command wrote
the report. The text form carries the same facts for a person and is not a
stable format.

## How a command ends

| Ending | When |
| --- | --- |
| Exit 0 | The report's `status` is `ready`, `removed` or `not_registered`. |
| Exit 1 | The command failed or left a setup incomplete, or the user declined a removal (`cancelled`). |
| Exit 2 | `error.code` is `invalid-input` or `credential-required`: the arguments, or an input only the caller can supply. |
| Ended by SIGINT or SIGTERM | The command was interrupted. Its report, written first, has `error.code` `interrupted`, and `status` `incomplete` when a setup was recorded. |

An interrupted command stops and reaps the native processes it started,
releases its locks, writes its report and is then ended by the signal, all
within the conventions' five-second budget. Nothing is rolled back: running
the same command again resumes the recorded setup.

A report that cannot be written makes a command that would have exited 0
write `weforge: cannot write the result: <reason>` to stderr and exit 1.
The work stays done, and the same command run again reports it.

## Error codes

The list is closed. Adding a code is a change to this contract.

| Code | Exit | Meaning |
| --- | ---: | --- |
| `invalid-input` | 2 | The arguments, or a configuration value the caller supplied, cannot be used. |
| `credential-required` | 2 | A passphrase or signing credential is needed and was not supplied. |
| `public-unavailable` | 1 | The WeForge seed refused or could not complete the public request. |
| `existing-path` | 1 | The target path exists and does not belong to this setup. |
| `not-git` | 1 | The command needs a Git worktree, or a repository ID, and found neither. |
| `unowned-repository` | 1 | The worktree is not an ordinary checkout that setup can adopt. |
| `choice-conflict` | 1 | An option conflicts with a choice a recorded setup already made. |
| `missing-prerequisite` | 1 | A tool, identity, running node or configuration the command needs is absent. |
| `unsupported-environment` | 1 | The platform or environment cannot support the operation. |
| `startup-unavailable` | 1 | The user's service manager cannot start the node at login. |
| `initial-commit-required` | 1 | The project needs an initial commit that setup may not create itself. |
| `path-conflict` | 1 | A path setup would write is occupied. |
| `state-conflict` | 1 | Recorded or local state is not what the operation left; nothing was overwritten. |
| `busy` | 1 | Another WeForge process holds the lock this one needs. |
| `tool-failed` | 1 | A native tool or a request failed or ran out of time. |
| `interrupted` | signal | The command was asked to stop; the signal ends it. |
| `profile-partial` | 1 | The Radicle profile is unreadable or incomplete. |
| `unlock-required` | 1 | The protected node needs its passphrase. |
| `node-unavailable` | 1 | The Radicle node, or the connection to the seed through it, is unavailable. |
| `unverified-environment` | 1 | The environment could not be verified as safe to change. |
| `unowned-radicle-repository` | 1 | The worktree already has Radicle configuration that setup did not write. |
| `tool-verification-failed` | 1 | A downloaded tool, or an answer from the seed, did not verify. |

`interrupted`, `invalid-input` and `busy` mean what they mean in every
WeForge program.

## The node runner

`weforge node-runner --profile PROFILE` is started at login by the user's
service manager. It watches the profile's node, and when the node is stopped
it replaces itself with `radicle-node` through `exec`. From then on the
process is the node, which this contract does not bind. Until the `exec` it
is a service:

- SIGINT or SIGTERM while it watches stops it with exit 0. It does not stop
  the artifact daemon it started; that stays with the service manager.
- It checks for a stop request a final time immediately before the `exec`.
  A stop request seen at or before that check prevents the node from being
  launched. After a successful `exec` the node owns its behaviour, including
  what it does with a signal.
- A failure is the event
  `{"event":"node-runner-failed","code":"<code>","error":"<message>"}` on
  stderr, with exit 1, and the service manager restarts the runner. A
  failure that a signal follows still exits 1.
- It writes nothing to stdout. When it goes on without the artifact daemon
  it says why in a diagnostic, `weforge: artifact daemon: <reason>`.

`unlock-required` is an exit 0, as a case of this program alone and not a
rule for services. Setup registers automatic startup for a profile with a
protected key, and warns the user that each login needs them to start the
node with its passphrase. At login the service manager runs the runner
without a passphrase. The runner cannot start the node and is not meant to:
what that invocation is asked to do is leave the registration in place and
stand down until the user acts. It writes
`{"event":"node-runner-waiting","code":"unlock-required","error":"<message>"}`
to stderr and exits 0. Both service managers read exit 0 as "do not
restart"; the LaunchAgent restarts on every unsuccessful exit and has no
way to exclude one status.
