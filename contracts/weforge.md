# WeForge client contract

`weforge` adds a project to WeForge, reports how WeForge sees one, removes
one from the seed and keeps its own tools in order. Its
[product specification](../crates/weforge/docs/product-spec.md) governs what
it is for. This contract is what a script or an agent may rely
on when it runs the program: the report, the error codes, how it ends and
its node runner. What it shares with the other programs is in the
[program conventions](conventions.md).

## Commands

```text
weforge init [DIRECTORY] [options]
weforge remove [RID] [options]
weforge status [RID] [--json] [--timeout DURATION]
weforge tools [options]
weforge node-runner --profile PROFILE
```

`init` takes `--name`, `--description`, `--existing`, `--alias`,
`--protect-key`, `--timeout`, `--json`, `--no-install`, `--no-startup` and
`--external-node`, each with help text. `--name` and `--description` take
effect only when `init` creates the repository's identity document, and
`--alias` and `--protect-key` only when it creates the Radicle identity;
given when that layer exists, each is ignored with the warning
`re-init: ignored --<option>[=<value>]` in `warnings`.

`init`, `remove`, `status` and `tools` are commands in the conventions' sense.
`node-runner` is a [service](#the-node-runner), started by the user's
service manager and not meant to be typed. `weforge --help`, `weforge
--version` and `weforge <command> --help` write to stdout and exit 0;
`--version` writes the [version line](conventions.md#the-version-line).

### Authority

Registering a repository is a delegate's act. Attaching a working copy with
`--existing` is not: a non-delegate's `init` asks the registry first, and
when the repository is registered it attaches, seeds and reports `ready`;
when it is not, `permission-denied` and nothing changes.

### The key

`init` needs the profile's key where something is signed: `rad init` and
the registration's add. An existing protected key that nothing here can
unlock is `credential-required` at the first of those steps the run
reaches, not before: a registered repository's rerun, a non-delegate's
attachment and seeding need no key, and a repair of an interrupted
`rad init` needs it before anything is removed. A passphrase supplied
through `RAD_PASSPHRASE` is checked when the profile is read, before the
local environment or the Radicle layer changes; one that does not unlock
the key is `credential-required` there. Creating a protected key needs a
nonempty passphrase, from `RAD_PASSPHRASE` or a prompt.

### The seed's contract

Before its first registry request, a run reads the seed's discovery
document, `GET /registry` beside the configured `/registry/v1`, as the
[registry API contract](registry-api.md#discovery) defines it. It does so
once per run, under the run's timeout and cancellation, retrying an
unreachable or busy seed as it retries every request. A seed whose
`contracts` lacks `weforge-registry-v1`, a `404`, or a body that is not a
discovery document stops the run with `incompatible-seed`, status `error`,
and no resume command; running the same command after upgrading continues
as after any stop. `init` makes its Git and Radicle layers first, so only
the registration waits.

### Status

`weforge status` reports how WeForge sees one repository. `RID` is a
canonical `rad:z…` repository ID; without it, the repository is the one the
checkout around the current directory names in its `rad` remote, and with
neither the report is `not-git`. It needs no key or Radicle profile, starts no
node, changes nothing and never prompts.

It reads the seed's discovery document and then the registry's status for
the repository, as `init` does, then the status document of each WeForge
service it knows that the discovery document advertises, as the
[service status contract](service-status.md) defines it:
`<status><rid>.json` under the service's `status` address. This `weforge`
knows WeForge Pages, `pages`, and WeForge releases, `releases`; a service it
does not know is left out of its report. Every read shares one `--timeout`,
default `3m`, and an unreachable or busy seed or service is retried within it.

The report's `status` is `ready` when the registry answers that the
repository is registered and `not_registered` when it answers that it is not,
a registration in progress included; both exit 0, and both carry each
service's part. It adds two members:

- `registered`, the registry's answer; and
- `services`, an object with one member per service it knows that the
  seed advertises, `pages` first, then `releases`: the service's document
  less its `schema_version` and `rid`, the releases document's `releases`
  member included, or null when the service answers `404` and so holds
  nothing for the repository.

```json
{"schema_version":1,"status":"ready","path":"/home/alice/docs","rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","registered":true,"services":{"pages":{"run":"2026-10-30T18:20:11Z","stale_after":"2026-10-30T18:30:11Z","declared":true,"names":[{"name":"z6k5shckraee5zmjiuralvbken3c.weforge.page","kind":"derived","state":"serving","tip":"8fa0b0e5b1f3c0d4e6a7b8c9d0e1f2a3b4c5d6e7","reason":null},{"name":"docs.weforge.page","kind":"label","state":"skipped","tip":null,"reason":"the label docs is held by rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr"}],"notes":[]}},"warnings":[],"error":null,"resume":null,"next_steps":["docs.weforge.page is not served: the label docs is held by rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr. Choose another label in .weforge/pages.toml."]}
```

`next_steps` says what the publisher can do about each name or file that is
not served and each note: choose another label, check a domain's entry and
TXT record, wait for the service's next poll. A file the releases service
skipped has its reason as its step, since the reason says what the service
refused. For a `404` it gives both readings: the repository does not declare
the service, or the declaration was pushed after the service's last poll. A seed that advertises no service
this `weforge` knows gives `services` as `{}` and a warning; one that
advertises some of them reports those and no warning. A document whose
`stale_after` has passed is reported as it is, with a warning that the
service has not polled since its `run`.

The text form gives one block per service, with its first line
`<service>: declared|not declared, as of <run>`. Pages' block has a line per
name. The releases block has `latest: <version>` or `latest: none`, a line
`held <version>: <reason>` for each held version, a line
`<version> <name> <state>[: <reason>]` for each file, then
`<bytes> of <quota> bytes used`. Each block ends with its notes.

A status failure uses the codes `init` uses for the same reads:
`incompatible-seed` for the discovery document, `public-unavailable` for a
refusal or for an advertised address or a document outside its contract (a
`schema_version` this `weforge` does not read included),
`tool-verification-failed` for a registry answer outside the registry
contract, and `tool-failed` when the timeout runs out. A failed `status` has
no `resume`: running it again is the retry.

### The `.weforge` directory

`.weforge/config.toml` names the seed a repository belongs to. It is the
repository-wide half of the declaration that turns a WeForge service on; each
service's own file beside it is the other half. weforge-commons
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records the rule in
`docs/adr/0009-a-repository-turns-a-weforge-service-on-in-its-weforge-directory.md`
and `docs/adr/0010-a-service-file-carries-an-enabled-switch.md`.

A delegate's `init` that ends `ready` writes the file under the project root
when nothing is at that path:

```toml
[forge]
seed = "<host>"
```

`<host>` is the host of the configured registry, `seed.weforge.build` in
production. The report then lists `Wrote .weforge/config.toml (seed: <host>).`
in `next_steps`, after `View it at <url>.`.

A regular file whose `[forge] seed` is a string naming the same host is kept
byte for byte, whatever else it holds. Hosts are compared ASCII
case-insensitively, with surrounding whitespace and one trailing dot ignored.
Anything else at the path is kept as it is, and `warnings` carries
`.weforge/config.toml: <reason>; left unchanged`, where `<reason>` is one of:

| Reason | When |
| --- | --- |
| `names seed <seed>` | `[forge] seed` names another host. |
| `is not valid TOML` | The file is not UTF-8 TOML. |
| `has no [forge] seed` | `forge` is absent or not a table, or its `seed` is absent, not a string, or empty. |
| `is not a regular file` | The path is a directory, a symbolic link or a special file. |
| `.weforge is not a directory` | `.weforge` is a file, a symbolic link or a special file. |
| `cannot be read: <error>`, `cannot be written: <error>` | Reading or writing failed. |

The report's `status` is `ready` in every case. A non-delegate's `init` leaves
the working tree as it was.

`.weforge/releases.toml` is the releases service's file, which turns WeForge's
releases on for a repository. It holds one key, `enabled`, a boolean at its
top level:

```toml
enabled = true
```

Releases are on when `config.toml` names the releases service's seed and
`releases.toml` holds `enabled = true`, both on the repository's canonical
default branch; a missing file, a file without the key, and `enabled = false`
mean off. Every other key is reserved to the releases service, which owns the
file's schema. `weforge` never writes the file. The
[publisher's guide](../docs/releases.md) says what turning releases on does.

## The report

Each command writes one report to stdout and nothing else there. It is JSON
when `--json` is given or when either stdin or stdout is not a terminal,
and text otherwise. With JSON it never prompts. The JSON report is one line:

```json
{"schema_version":1,"status":"ready","path":"/home/alice/my-project","rid":"rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","warnings":[],"artifact_downloads":"ready","error":null,"resume":null,"next_steps":["View it at https://weforge.build/nodes/seed.weforge.build/rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c."]}
```

| Member | Value |
| --- | --- |
| `schema_version` | Integer `1`. It changes only when the report's shape changes. |
| `status` | `ready`, `removed`, `not_registered` or `cancelled` when the command ended as its name says (for `status`, `ready` and `not_registered` give the registry's answer); `incomplete` when `init` stopped after it found the project root for a reason rerunning may cure: it was interrupted, or `--timeout` ran out before the registry reported the repository registered, whatever `init` last observed (the seed may hold an add whose acknowledgement never arrived). Every other stop is `error`. |
| `path`, `rid` | What is known of the project, each null when unknown. |
| `warnings`, `next_steps` | Lists of text for a person. |
| `error` | Null, or `{code, message}`. |
| `resume` | Null, or `{cwd, argv}`: for `init`, the directory it ran in and its own invocation, every option and `DIRECTORY` included, so that running `argv` in `cwd` continues the same run; a run that repairs an interrupted `rad init` reports the invocation that recreates the same repository (the document's `--name` and `--description`, no `--existing`). Nothing in it is secret. |
| `registered`, `services` | Only from `weforge status`: the registry's answer and each advertised service's part, as [Status](#status) gives them. |
| `tools` | Only from `weforge tools`: each declared tool and what happened to it. |
| `artifact_downloads` | On a `ready` report from `init`: `ready` when the artifact daemon answers, or `not_running` when downloads still need it. Omitted from other reports. |

A caller reads failure from `status` and `error`, whichever command wrote
the report. The text form carries the same facts for a person and is not a
stable format.

## How a command ends

| Ending | When |
| --- | --- |
| Exit 0 | The report's `status` is `ready`, `removed` or `not_registered`. |
| Exit 1 | The command failed or left `init` incomplete, or the user declined a removal (`cancelled`). |
| Exit 2 | `error.code` is `invalid-input` or `credential-required`: the arguments, or an input only the caller can supply. |
| Ended by SIGINT or SIGTERM | The command was interrupted. Its report, written first, has `error.code` `interrupted`, and `status` `incomplete` when `init` had found the project root. |

An interrupted command stops and reaps the native processes it started,
releases its locks, writes its report and is then ended by the signal, all
within the conventions' five-second budget. Nothing is rolled back: running
the reported command again resumes it.

A report that cannot be written makes a command that would have exited 0
write `weforge: cannot write the result: <reason>` to stderr and exit 1.
The work stays done, and the same command run again reports it.

## Error codes

The list is closed. Adding a code is a change to this contract.

| Code | Exit | Meaning |
| --- | ---: | --- |
| `invalid-input` | 2 | The arguments, or a configuration value the caller supplied, cannot be used: a `DIRECTORY` whose existing ancestor is not a directory, a malformed `--existing` RID or one that differs from the `rad` remote, or an invalid `--name`, `--description` or `--alias` when `init` creates that layer (for a layer that exists the option is a warning, not an error). |
| `credential-required` | 2 | A credential is needed and was not supplied, or a supplied passphrase does not unlock the key. A protected key with no credential is required only where a signature is needed, `rad init` or the registration's add, not before; a supplied passphrase is checked when the profile is read. |
| `public-unavailable` | 1 | The WeForge seed, or a WeForge service it advertises, refused or could not complete the public request, or answered outside its contract. |
| `not-git` | 1 | `remove` or `status` needs a Git worktree or a repository ID and found neither. |
| `unsupported-repository` | 1 | `init` was run somewhere it does not work: inside a worktree but not at its root, inside a Git directory, in a bare repository, with a detached `HEAD`, in a private Radicle repository, or with a `rad` remote whose URL is not a Radicle URL. WeForge accepts public repositories only. |
| `permission-denied` | 1 | The repository is not registered, and the running identity is not one of its delegates. |
| `missing-prerequisite` | 1 | A tool, identity, running node, configuration or repository in Radicle storage that the command needs is absent. |
| `unsupported-environment` | 1 | The platform or environment cannot support the operation. |
| `startup-unavailable` | 1 | The user's service manager cannot start the node at login. |
| `initial-commit-required` | 1 | The current branch has no commit, which Radicle needs. |
| `state-conflict` | 1 | Local state is not what the operation needs; nothing was overwritten. From `init`, storage or the working copy is in a state `init` will not change on its own; the message names the command that inspects or resolves it. Examples include a repository this identity already created under this name and signed, with no `rad` remote (the message names `--existing <rid>` and `--name`), or Radicle storage that cannot be read. |
| `busy` | 1 | Another WeForge process holds the lock this one needs. |
| `tool-failed` | 1 | A native tool or a request failed or ran out of time. |
| `interrupted` | signal | The command was asked to stop; the signal ends it. |
| `profile-partial` | 1 | The Radicle profile is unreadable or incomplete. |
| `unlock-required` | 1 | The protected node needs its passphrase. |
| `node-unavailable` | 1 | The Radicle node, or the connection to the seed through it, is unavailable. |
| `unverified-environment` | 1 | The environment could not be verified as safe to change. |
| `tool-verification-failed` | 1 | A downloaded tool, or an answer from the seed, did not verify. |
| `incompatible-seed` | 1 | The WeForge seed does not serve the registry contract this `weforge` speaks, or does not say which it serves. The message says whether to upgrade `weforge` or to wait for the seed. |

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
rule for services. `init` registers automatic startup for a profile with a
protected key, and warns the user that each login needs them to start the
node with its passphrase. At login the service manager runs the runner
without a passphrase. The runner cannot start the node and is not meant to:
what that invocation is asked to do is leave the registration in place and
stand down until the user acts. It writes
`{"event":"node-runner-waiting","code":"unlock-required","error":"<message>"}`
to stderr and exits 0. Both service managers read exit 0 as "do not
restart"; the LaunchAgent restarts on every unsuccessful exit and has no
way to exclude one status.
