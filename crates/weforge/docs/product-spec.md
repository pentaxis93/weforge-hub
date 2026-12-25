# WeForge CLI product specification

This specification describes intended product behavior. Proposals and unresolved
decisions are identified separately. See the [README](../README.md) for current
implementation limits and the [roadmap](roadmap.md) for project direction.

## Audience and purpose

WeForge CLI adds a project to WeForge, a peer-to-peer system using Radicle.
It is for the projects of WeForge's operator and, later, of those WeForge
invites. Neither registration open to anyone nor an install that works on a
stranger's machine is a goal, as weforge-commons
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records in
`docs/adr/0047-the-weforge-ecosystem-has-no-front-door-and-weforge-does-not-aim-at-mass-adoption.md`.
Its users may build with coding agents, have little coding experience and find
Git intimidating. Coding agents also use the CLI directly.

One command follows `git init` and `rad init`: it creates the Git and Radicle
layers where they are missing and registers the repository with WeForge.
The CLI handles the Radicle tools, identity and local node it needs. It is
written in Rust and distributed as a single executable.

## Commands

| Command | Starting condition and result |
| --- | --- |
| `weforge init [DIRECTORY]` | Create the Git and Radicle layers where they are missing and register the repository with WeForge. Rerunning resumes. The result is a public Radicle repository. |
| `weforge status [RID]` | Target the current Radicle checkout or an explicit `rad:z…` repository ID. Report whether the repository is registered and what the WeForge services the seed advertises report for it: WeForge Pages, every name it serves or refuses and why, and WeForge releases, each version's files with their state and why, latest and the bytes against the quota. It reads only: no key, no node, no prompt. |
| `weforge remove [RID]` | Target the current Radicle checkout or an explicit `rad:z…` repository ID. Ask `[y/N]` before deleting only the seed's copy; automation supplies `--yes`. The local repository and other nodes' copies stay unchanged. |
| `weforge tools` | Install or repair the Radicle tools WeForge uses: Radicle (`rad`, `radicle-node`, `git-remote-rad`), Radicle's artifact tools (`rad-artifact`, `rad-artifact-node`) and the Git and OpenSSH prerequisites. Compatible installed tools are reused and existing commands are never overwritten. It is safe to rerun, and the WeForge installer runs it. |

## How `init` follows `git init` and `rad init`

`git init` makes a directory a Git repository; `rad init` makes a Git
repository a Radicle repository. `weforge init` runs each where its layer is
missing, then registers the result with WeForge. Where their rules differ,
`init` follows these rules:

- **Rerunning follows Git.** An existing layer is reused. Rerunning resumes
  an interrupted run and lets a repository already on Radicle join WeForge.
  A working copy without a `rad` remote whose repository this identity has
  already created and signed under this name is the exception: `init` reports
  `state-conflict` with the RID and the choices described in
  [Starting states](#starting-states).
- **Where it runs follows Radicle.** `DIRECTORY` must be the project root,
  or a path outside any Git repository. Without it, the current directory is
  the project root. A missing directory and its missing parents are created
  as by `git init`. A subdirectory inside a worktree is refused.

```text
weforge init [DIRECTORY] [--name NAME] [--description TEXT] [--existing RID]
             [--alias ALIAS] [--protect-key] [--timeout DURATION] [--json]
             [--no-install] [--no-startup] [--external-node]
```

| Option | Source | Meaning |
| --- | --- | --- |
| `--name NAME` | `rad init --name` | Name in the repository's identity document. Defaults to the project root's directory name, as Radicle's prompt does. Checked against Radicle's project-name rules when creating the document. |
| `--description TEXT` | `rad init --description` | Description in the repository's identity document. Empty by default. |
| `--existing RID` | `rad init --existing` | Attach to a Radicle repository already in the profile's storage instead of creating one. |
| `--alias ALIAS` | `rad auth --alias` | Node alias of a new Radicle identity. |
| `--protect-key` | WeForge | Protect a new identity's key with a passphrase. `rad auth` has no such flag; it asks for a passphrase or reads one from `RAD_PASSPHRASE` or `--stdin`. |
| `--timeout DURATION` | WeForge | Registration waiting budget: a positive integer with `ms`, `s`, `m` or `h`, default `3m`. |
| `--json` | WeForge | Write a JSON report and never prompt. Non-terminal input or output also selects JSON. |
| `--no-install` | WeForge | Reuse installed tools without installing missing ones. |
| `--no-startup` | WeForge | Do not register the node to start at login. |
| `--external-node` | WeForge | Use a node started and managed externally. |

`--name` and `--description` take effect only when `init` creates the
repository's identity document; `--alias` and `--protect-key` only when it
creates the Radicle identity. Given when that layer exists, an option is
ignored with a warning in the report, following Git's re-init rule:

```text
warning: re-init: ignored --alias=bob
```

An ignored option is not validated. An invalid name for an existing Radicle
repository therefore gives a warning, rather than `invalid-input`.
`--existing` and `--timeout` apply on every run and are checked first.

`init` creates the Radicle layer with native `rad init`, passing `--public`,
`--no-seed`, `--name`, `--description` and `--no-confirm`, so nothing is
seeded or announced until the seed accepts the add. Attachment runs
`rad init --existing RID --no-confirm`. The default branch is the current
branch, as in `rad init`.

Other options of `git init` and `rad init` are not accepted by `weforge init`.
Run the native command first when its options are needed; `init` then finds
that layer present, provided the repository is supported. These include Git's
`-q`, `--bare`, `--template`, `--separate-git-dir`, `--object-format`,
`--ref-format`, `-b`/`--initial-branch` and `--shared`, and Radicle's
private creation or explicit public selection, `--default-branch`, `--scope`,
`--no-seed`, `--no-confirm`, `-u`/`--set-upstream`, `--setup-signing` and `-v`.
Bare and private repositories remain unsupported.

The three layers are observed in order and created only where missing:

| Layer | Where its state lives | How `init` observes it |
| --- | --- | --- |
| Git | Git metadata for the working copy | `git rev-parse` in the project root |
| Radicle | Repository storage in the profile, the `rad` remote, and the node's seeding policy | Remote URL or predicted RID, identity document, this identity's signed refs, other identities' refs, and seeding policy |
| WeForge | Registry ledger | Registry status endpoint |

Before creating the Radicle layer, `init` ensures the local environment it
needs. Every Radicle repository it registers or finds registered is checked
for seeding; an unseeded repository is seeded with scope `all`, as by
`rad seed <rid>`, once the seed accepts the add or reports the repository
pending or registered.
`init` writes one project file, `.weforge/config.toml`, as
[The `.weforge` directory](#the-weforge-directory) describes, and keeps every
other project file, history and work as it finds them.

## Starting states

| Starting state | What `init` does |
| --- | --- |
| Directory missing, or present without Git | Creates the directory if needed and runs `git init`. Stops with `initial-commit-required`; existing files stay as they were. |
| Git repository without a commit | Stops with `initial-commit-required`, Radicle's prerequisite. |
| Git repository with a commit, no `rad` remote | Runs `rad init --public` for the current branch. The running identity becomes the sole delegate. Registers the repository. Initialized. |
| Git repository with a commit, no `rad` remote, `--existing RID` given | Attaches through `rad init --existing RID --no-confirm` and continues as for that Radicle repository below. Missing storage is `missing-prerequisite`, with recovery `rad seed <rid>`. |
| Radicle repository with `--existing RID` naming another repository | `invalid-input`, naming the RID of the `rad` remote. Nothing changes. |
| Public Radicle repository, running identity is a delegate, not registered | Registers it. Initialized. |
| Public Radicle repository, registered | Completes any missing local layers. Reinitialized. |
| Public Radicle repository, running identity is not a delegate, not registered | `permission-denied`, naming the delegates. Nothing changes. |

An empty directory becomes a Git repository and waits for its first commit,
as when `git init` is followed by `rad init`. After that commit, rerunning
`weforge init` continues.

Without `--existing`, a Git repository with no `rad` remote gets a new
Radicle identity document even when its history came from a Radicle
repository, for example through a Git mirror. The result is another Radicle
repository with its own RID. To join the original, fetch it into the profile's
storage and use `--existing`. Given with a remote naming the same RID,
`--existing` has nothing to do and `init` continues.

A new RID is the hash of the initial identity document: its name,
description, default branch, public access and creating identity as sole
delegate. Before running `rad init`, `init` predicts that RID and looks for
it in storage. If it finds this identity's signed refs there, this identity
has already initialized the repository, from this or another working copy.
A document naming this identity as sole delegate beside another identity's
refs means the same: the repository was fetched from the network. In either
case `init` stops with `state-conflict`, naming the RID and two choices: join
it with `--existing <rid>`, or create a separate repository with `--name`.
If storage holds neither this identity's signed refs nor another identity's
refs, the interrupted creation is repaired as below.

## Interrupted `rad init`

Native `rad init` writes the storage repository and its identity document,
then the `rad` remote, the current branch in storage, identity and canonical
refs, and finally this identity's signed refs. A failed step removes the
storage and remote; killing the process can leave them behind. Native reruns
refuse half-written storage, while `rad init --existing` only sets the remote
and does not finish pushing or signing. `init` recognizes these states from
storage, reading this identity's signed refs and other identities' refs
independently of the identity document:

| Reachable state | Recognition and action |
| --- | --- |
| Git storage directory without a readable identity document, without this identity's signed refs and without another identity's refs | At the predicted RID, or named by a remote matching that prediction: repair. |
| Readable identity document with this identity as sole delegate, without its signed refs and without another identity's refs | Found through the predicted RID or remote: repair using the document's name, description and default branch. The branch may already have been pushed. |
| Complete repository without a seeding policy | Seed it as any unseeded repository. |

An unopenable storage directory, or an unreadable document beside this
identity's signed refs or another identity's refs, is `state-conflict`, with
`rad inspect <rid>` as recovery guidance. A document naming this identity as
sole delegate beside another identity's refs is this identity's repository
fetched from the network: `init` treats it as a repository this identity has
signed. A document naming another delegate follows the authority rules; it
is not cleaned. An explicit `--existing` naming this identity's unsigned
creation is also `state-conflict`: follow the reported recovery in the
original project instead of attaching to unfinished storage.

Native `rad init` writes refs in its creator's namespace and the canonical
refs, never in another identity's namespace. A node moves a fetched
repository into storage only once the fetch has succeeded, and every other
identity's namespace a fetch writes carries that identity's signed refs. A
fetch of this identity's own repository normally brings this identity's
signed refs. It can succeed without them when the copy it fetches lacks them
or they fail validation, because a sole delegate's own fetch needs no
delegate's signed refs. Storage holding another identity's refs therefore
came from the network, and is never an interrupted creation. Canonical refs
distinguish nothing: `rad init` writes them before signing, and a node
writes them after a fetch.

For an interrupted creation, `init` repairs in this order:

1. Settle the inputs that reproduce the RID. A readable document supplies its
   name, description and default branch; differing supplied name or description
   is ignored with the re-init warning. Without a document, use the inputs
   behind the predicted RID. The current branch must match the document's
   default branch; otherwise stop with `state-conflict` before removal.
2. Run `rad clean <rid> --no-confirm`, which removes storage this key has not
   signed. Read storage again; if it remains, stop with `state-conflict` and
   leave the remote in place.
3. Remove the `rad` remote if present, as native failure cleanup does.
4. Run `rad init` again and verify that the RID is unchanged.

The first two states precede the repository's announcement. Repair never cleans a
repository this identity has signed. Its deterministic identity document
keeps the RID the same.

A repair can itself be interrupted. After cleaning, a remaining remote at
the predicted RID identifies the next step; after remote removal, creation
with the same inputs reproduces the RID. A remote absent from storage and
not matching the prediction gives `missing-prerequisite`: fetch it with
`rad seed <rid>`, rerun the command an interrupted run reported, or remove
it with `git remote remove rad` and initialize this working copy anew.

The reported repair command preserves the document's name and description
because cleaning removes the document. Rerun that command to retain the RID
at every boundary; a plain invocation with different inputs can predict and
create a different repository once the document is gone.

## Authority

The repository's Radicle identity document governs authority. Creating it
makes the running identity the delegate. Once it exists, registering the
repository with WeForge is a delegate's act. The seed's admission door checks
whether the signing identity is invited before the command seeds or announces
the repository, refusing an uninvited add before the command sends the
repository's contents off the machine. `init` reads the delegates in local storage and
compares them with the profile's identity before making changes to the Radicle
or local environment layers.

A non-delegate's run reads registry status first. If the repository is not
registered, it reports `permission-denied` and changes nothing. If registered,
it completes the local environment, the attachment requested by `--existing`
and the seeding policy, then reports Reinitialized. Attaching a working copy
needs no delegate authority, as cloning needs none. A later plain
`weforge init` finds the remote and reuses that repository.

### The key

`init` needs the profile's key where something is signed: native `rad init`
and the registration's add. A key that cannot be unlocked raises
`credential-required` at the first signing step reached, rather than before.
A registered repository's rerun needs no signing key; neither do a
non-delegate's attachment or seeding. A repair of an interrupted `rad init`
needs the key before it removes anything, because its own `rad init` signs.
A passphrase supplied through `RAD_PASSPHRASE` is checked when the profile
is read, so one that does not unlock the key stops the run before the local
environment or the Radicle layer changes. A protected node may still need
its passphrase to start.

## What `init` does not support

Radicle seeds private repositories on allowed nodes; WeForge accepts public
repositories only. `init` creates public identity documents and refuses an
existing private repository. Its delegates can make it public through
`rad publish`; that decision is irreversible.

The following are refused with `unsupported-repository` before changes,
naming the reason and the correct root where applicable:

- A path inside a Git worktree that is not its root, including a proposed
  nested repository.
- A bare repository.
- A detached `HEAD`.
- A private Radicle repository.
- A remote named `rad` whose URL is not a Radicle URL.

Linked worktrees, `.git` files (including a separate Git directory) and `.git`
symlinks are accepted. Their project root is the worktree's top level.
A remote naming a repository absent from the profile's storage is
`missing-prerequisite`, except at a recognized repair boundary described above.

## The local environment

Each run inspects and repairs the environment, reusing suitable tools,
identity and node configuration. Missing prerequisites are installed by default;
`--no-install` limits the run to reuse. `weforge tools` performs the same tool
operation, including Radicle's artifact tools and Git and OpenSSH prerequisites.
`init`'s help text says what it will do. The report's warnings and next steps
say what it did and what remains. The overrides `--no-install`, `--no-startup`
and `--external-node` serve environments managed elsewhere.

Reuse a native Radicle identity, or create one with `rad auth` when absent.
Use native keystore and authentication behavior. New keys are passphrase-free
by default; `--protect-key` requests native protection and existing encrypted
keys retain it. No separate WeForge account is required. At a terminal, ask
for a new identity's alias; automation must provide `--alias`. Passphrases
arrive through native credential input or `RAD_PASSPHRASE`, never command-line
arguments or persisted service configuration.

Reuse a running node or start it when needed, and register login startup by
default. `--no-startup` skips that registration; `--external-node` requires
an externally managed running node and skips startup management. A protected
profile retains its startup registration, but the login runner waits for an
explicit passphrase-assisted start at each login. The node connects to the
WeForge seed when registration needs it.

Choices are supplied on each run, including `--alias`, `--protect-key`,
`--no-startup` and `--external-node`; they are not recorded as setup choices.
Creation-only options are ignored with warnings once their layer exists.
The artifact daemon starts alongside the node where managed; its reported
state is `ready` or `not_running`. Download readiness does not block registration.

## Registration and completion

Success is exit 0 once the registry reports the repository registered.
An accepted add or a repository identity alone is insufficient. The registry
registers only after seeding, fetching and verifying public access and the
requester's delegate authority.

Every run reads status: registered means done, pending means wait, and unknown
means add. When an add is needed, the profile's key signs and sends the add
first. Once the seed accepts the add, or reports a registration already
pending, `init` seeds the repository if needed, connects the node to the seed
and announces the repository. If the seed refuses an uninvited identity,
`init` stops before seeding or announcing it. Registration retries transient
connections and polls within `--timeout`, three minutes by default. That budget
does not limit tool installation or local setup.

Text reports name the result in Git's terms:

```text
Initialized WeForge project in /home/alice/my-project (rad:z…)
Reinitialized existing WeForge project in /home/alice/my-project (rad:z…)
```

A run is `incomplete` when, after finding the project root, it is interrupted
or the timeout runs out before the registry reports registration, whatever
`init` last observed. The registry may hold an add whose acknowledgement never
arrived. Timeout exits 1; interruption writes the report and ends by the signal.
Every other stop is `error`, without a resume command. See the
[client contract](../../../contracts/weforge.md) for codes and exit statuses.

The resume command is the invocation: its original working directory and
arguments, including `DIRECTORY` and all options. It writes options first,
valued options as `--option=VALUE`, and the directory last, after `--` when
needed. A repairing run substitutes the document's name and description and
omits `--existing`, so its command recreates the same repository after cleaning.
A non-delegate's unanswered status read has the same timeout and resumption rule.

There is no setup record. The state is what each layer created; rerunning
observes it and supplies what is missing. Locks last only for the run.
A completed rerun contacts the registry again, and an invocation after removal
can register the repository again. Project work remains usable after a
registration timeout.

## The `.weforge` directory

A repository turns a WeForge service on in its `.weforge` directory, as
weforge-commons (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records in
`docs/adr/0009-a-repository-turns-a-weforge-service-on-in-its-weforge-directory.md`,
amended by `docs/adr/0010-a-service-file-carries-an-enabled-switch.md`.
`.weforge/config.toml` names the seed the repository belongs to:

```toml
[forge]
seed = "seed.weforge.build"
```

A service is on for a registered repository when this file names the
service's seed and the service's own file beside it, such as `pages.toml`,
holds `enabled = true`. Services read both files from the canonical default
branch, so they take effect once a delegate commits them there.

A delegate's run that ends `ready` writes the file when it is missing, naming
the seed it registered with, and reports
`Wrote .weforge/config.toml (seed: seed.weforge.build).` among its next steps.
A file whose `[forge] seed` names that seed, compared as a host name
regardless of case, surrounding whitespace and one trailing dot, is kept byte
for byte with everything else it holds. Anything else at the path is kept as
it is, with a warning naming the reason: another seed, text that is not valid
TOML, no `[forge] seed`, something other than a regular file, a `.weforge`
that is not a directory, or an error reading or writing it. The run still
ends `ready`, since the repository is registered. A non-delegate's run leaves
the working tree as it was.

## Reading the status

A publisher learns WeForge's verdicts from `weforge status`. Publishing is a
commit with no reply, and a service's verdicts, such as a label another
repository already holds, otherwise reach only the operator's journal. Each
service publishes one public status document per repository, typed by the
[service status contract](../../../contracts/service-status.md), and the
seed's discovery document advertises where. weforge-commons records the
convention in
`docs/adr/0011-a-service-reports-a-repository-s-status-in-a-document-the-seed-advertises.md`.

`status` finds the repository as `remove` does, from its argument or the
checkout's `rad` remote, and needs no Radicle profile, so anyone can run it
for any repository. It reads the discovery document and the registry's
status as `init` does, under one timeout, then the document of each service
it knows that the seed advertises: WeForge Pages and WeForge releases. The
report says whether the repository is registered; for WeForge Pages, each
name with its kind, its state and the service's own reason; and for WeForge
releases, the latest version, each held version and why, each version's
files with their state and reason, and the bytes against the quota. Its next
steps say what the publisher can change: another label, a domain's TXT
record, a declaration, a file the service refused, or a poll to wait for. A document the
service has not rewritten in time is still reported, with a warning; a seed
that advertises no service is reported for registration alone, with a
warning. A website view of the same documents is a later change.

## Platform targets

- Linux on x86_64 and ARM64.
- macOS on Intel and Apple Silicon. The macOS code is compile-checked for
  Apple Silicon with every change and has never been run or qualified on a Mac.
- Windows through WSL2 using the Linux environment; native Windows is deferred.

Support includes prerequisite installation and node lifecycle. Test WSL2 startup
and shutdown explicitly. Minimum OS versions, Linux service environments, tool
versions, and installation mechanisms remain to be selected and verified.

## Observable acceptance conditions

1. Initialize a missing directory and one present without Git. Verify that Git
   is created and Radicle waits for a first commit; after that commit the same
   command continues, keeping project files and staged work as they were and
   adding `.weforge/config.toml`.
2. Initialize committed Git repositories and public Radicle repositories.
   Verify Initialized on registration and Reinitialized on a registered rerun,
   with registry status read each time, and `.weforge/config.toml` written
   when missing and kept when present.
3. Attach a plain clone with `--existing`; verify reuse of the RID, matching
   remote acceptance, differing remote rejection, and missing-storage recovery.
   Without attachment, verify that a plain clone gets a new RID, or a
   `state-conflict` naming attachment and a separate name if already signed.
4. Verify delegate registration, non-delegate refusal without changes, and
   non-delegate attachment and seeding of a registered repository. Require the
   signing key only at creation or add, including protected-key cases.
5. Refuse subdirectories, nested locations, bare repositories, detached `HEAD`
   and private repositories. Accept linked worktrees, `.git` files and symlinks.
6. Verify creation-only validation and ignored-option warnings for name,
   description, alias and key protection. Check `--existing` and `--timeout`
   on every run and preserve existing identity protection.
7. Seed an unseeded repository with scope `all` after the seed accepts the add
   or reports it pending or registered, and leave it unseeded and unannounced
   when the seed refuses an uninvited identity. Verify prerequisite reuse,
   installation overrides, identity creation and managed or external node
   behavior.
8. Interrupt native creation at each reachable storage boundary and repair
   with the same RID. Preserve signed damaged storage, another identity's
   repository, and this identity's repository beside another identity's
   refs; stop before cleaning when the default branch differs.
9. Exercise timeout, transient failures, lost add acknowledgements and signals.
   Resume the reported invocation, including options and directory; verify the
   repairing invocation retains name and description after document removal.
10. Verify registration as the completion condition and repeat initialization
    after removal. Verify that fatal failures have no resume command.
11. Read the status of a registered repository whose label is held, one
    whose label is refused, an unregistered one, one Pages holds nothing for,
    one whose releases have files serving, pending and skipped, one on a seed
    that advertises Pages alone and one on a seed that advertises no service;
    verify the report, its next steps and that nothing local changes.
12. Run the host checks and macOS compile check for every change; qualify
    installation and node lifecycle on supported platform hosts, including
    WSL2 shutdown and restart, as [testing](testing.md) describes.

## Seed integration dependency and growth

Registration uses the WeForge seed's registry, the defined interface for adding
and removing individual repositories and reading their status. Its contract is
this repository's [registry API contract](../../../contracts/registry-api.md).
The seed registers a repository only after it has seeded and fetched it and
verified that it is public and that the requester is a delegate.
Radicle handles repository transfer and native authorization; the registering
node must be able to connect to the seed. Configurable alternative endpoints
have not been established as an MVP requirement; `WEFORGE_REGISTRY_CONFIG`
is a development and testing aid only.

Operate on individual repository records identified by repository ID with bounded
processing and durable recovery. Adding one repository must not load or rewrite
the entire collection. Another contributor identity does not require another
record for the same repository. Any broad audits should be separate and
incremental, and any operator reconciliation must respect registry-accepted
requests. Indexed access should support individual operations where applicable.

Keep the CLI/service interface stable as the ecosystem grows, preserving repository
identity and user workflows when seeding infrastructure changes. Measure capacity
for registry records and repository storage/transfer separately. Ecosystem
growth expectations do not establish a numeric capacity promise for the MVP seed.

## Proposals and open decisions

The following are inputs to later design, not an approved implementation contract:

- **Automation:** settled in the [client contract](../../../contracts/weforge.md):
  the report, its error codes, exit statuses and interruption behavior.
- **Platforms:** tools are installed with WeForge and repaired by every `init`
  through one operation (`weforge tools`), and Radicle's artifact tools are
  verified by pinned digests checked against the upstream delegate's signed
  release. Distribution, platform minimums, service/startup mechanisms, and
  protected-key startup behavior using native protection options remain open.
