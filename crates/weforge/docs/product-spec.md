# WeForge CLI product specification

This specification describes intended product behavior. Proposals and unresolved
decisions are identified separately. See the [README](../README.md) for current
implementation limits and the [roadmap](roadmap.md) for project direction.

## Audience and purpose

WeForge CLI creates a general-purpose repository or brings an existing Git
repository into WeForge, a peer-to-peer system using Radicle. Its primary human
audience includes people building with coding agents who have little coding
experience and may find Git intimidating. Coding agents also use the CLI directly.
The initial product has a narrow scope and completes the setup experience.

The CLI is written in Rust and distributed as a single executable with simple
installation. Setup handles required supporting tools and the local Radicle
node. Generated content directly supports Git/Radicle setup, WeForge integration,
and collaboration through the supported agents.

## Commands and starting conditions

| Command | Starting condition and result |
| --- | --- |
| `weforge new <name>` | Create a project directory, initialize Git, generate collaboration files and an initial commit, and complete Radicle and WeForge setup. An unrelated existing directory is an error. |
| `weforge init` | Set up an existing Git working tree while preserving its history and work. A directory without a Git repository is an error. |
| `weforge remove [RID]` | Target the current Radicle checkout or an explicit `rad:z…` repository ID. Ask `[y/N]` before deleting only the seed's copy; automation supplies `--yes`. The local repository and other nodes' copies stay unchanged. |
| `weforge tools` | Install or repair the Radicle tools WeForge uses: Radicle (`rad`, `radicle-node`, `git-remote-rad`), Radicle's artifact tools (`rad-artifact`, `rad-artifact-node`) and the Git and OpenSSH prerequisites. Compatible installed tools are reused and existing commands are never overwritten. It is safe to rerun, and the WeForge installer runs it. |

A repository initialized with Radicle before WeForge setup is an error for
`init`. Recognize interrupted WeForge setup as a separate case: rerunning `new`
from the same parent, or `init` inside the created repository, resumes that work.

Both setup commands automatically commit their setup changes. Provide an override for
users managing commits themselves. If a repository has no commits and automatic
commits are disabled, explain the missing initial-commit prerequisite and stop
before Radicle initialization.

## Setup experience

### Adaptive prerequisites, identity, and node

Inspect the environment and reuse suitable installed tools and configuration.
Install missing prerequisites by default. Explain consequential actions in
ordinary language and provide explicit overrides for people and agents managing
setup themselves.

Installing WeForge installs its tools, because they involve no choices. Choices
that depend on the user's intent — identity, key protection, login startup and
external management — are made during project setup, when that intent is known.

Reuse an existing Radicle identity, or guide creation when one is missing. Use
Radicle's native identity, keystore, and authentication behavior. New identities
use native passphrase-free creation by default; optional native protection remains
available. Preserve the protection of existing encrypted identities. Setup uses
the existing Radicle identity without requiring a separate WeForge account.

Reuse a running local node or start it when needed. Configure startup at login by
default, with an override for externally managed setups. Public setup configures
the connection to the WeForge seed. Installation and startup mechanisms remain
implementation choices.

### Git attribution

Reuse configured Git attribution, preserving each existing field independently.
Fill a missing commit name from the Radicle alias and a missing email field with
a non-deliverable identifier derived from the Radicle public key. Save these
defaults in repository-local Git configuration for subsequent commits.

Default setup does not prompt for an email address. Users can configure their own
address. The generated identifier supplies attribution without requiring a mailbox
or adding a personal email address to history; its exact format remains open.

### Visibility

Offer Public and Private with a brief access explanation and Public preselected.
Public is also the default for fresh automated setup. `--private` selects Private;
`--public` explicitly selects Public. These mutually exclusive flags supply the
choice directly and skip the visibility prompt. Resumption reuses the recorded
visibility when neither is supplied.

Public repositories are accessible to anyone. A private repository is private
from creation, with its creator as sole delegate and initial access belonging to
the creator. The creator chooses peers to authorize through native Radicle sharing.

## Collaboration content

Generate a minimal README with the project name and contribution link, a compact
CONTRIBUTING guide covering issues, patches, and synchronization, brief agent
instructions, and a shared Radicle workflow skill. The agreed scaffold text is in
[scaffolding](scaffolding.md). The generated
[workflow skill](../assets/scaffold/weforge-radicle/SKILL.md) supplies detailed
procedures; [testing](testing.md) describes behavioral validation scenarios.

Support Codex and Claude Code by default, regardless of which agent the creator
has installed. Use this shared layout:

```text
AGENTS.md
CLAUDE.md
.agents/skills/weforge-radicle/SKILL.md
.claude/skills/weforge-radicle -> ../../.agents/skills/weforge-radicle
```

`CLAUDE.md` imports `AGENTS.md` using `@AGENTS.md`. The relative skill-directory
symlink points to committed content inside the repository. The shared skill uses
standard name and description metadata and portable instructions. It covers
repository discovery, issues, patch creation and updates, reviews, integration,
private sharing, synchronization, and verification of results.

### Preservation requirements

For `init`, leave an existing README unchanged. Automatically append the short
Radicle section to an existing CONTRIBUTING file and the workflow-skill reference
to existing agent instructions. Add the shared instruction import to CLAUDE.md
when needed. Create missing starter files and integration paths.

`--no-update-existing` preserves occupied scaffold files and integration paths,
while creating missing ones where possible. Report skipped guidance or integrations;
repository, identity, node, and applicable public seed setup otherwise continue.

Preserve existing history, unrelated content, and users' staged and unstaged work,
including edits within instruction files being extended. Setup commits contain
only intended setup additions. User changes retain their content and staging
state: pre-staged changes must neither enter the setup commit nor become silently
unstaged. Reruns must not duplicate guidance or overwrite differing skill content.

When an occupied path, conflicting edit, or unexpected state prevents safe setup,
identify the affected path or state and give an actionable recovery step. Preserve
user work and completed setup. The exact handling of unusual file types, ignored
paths, instruction overrides, and repository configuration needs implementation
planning against these preservation requirements.

## Platform targets

- Linux on x86_64 and ARM64.
- macOS on Intel and Apple Silicon. The macOS code is compile-checked for
  Apple Silicon with every change and has never been run or qualified on a Mac.
- Windows through WSL2 using the Linux environment; native Windows is deferred.

Support includes prerequisite installation and node lifecycle. Test WSL2 startup
and shutdown explicitly. Minimum OS versions, Linux service environments, tool
versions, and installation mechanisms remain to be selected and verified.

## Completion and recovery

Private setup completes when the local repository is usable and its private
visibility is verified. Public setup additionally waits for the WeForge seed to
verify its copy against the recorded initial commit on the creator's branch. An
accepted registry add or repository identity alone is insufficient.

Report readiness, path, repository ID, visibility, and useful next steps. When
setup remains incomplete, report that accurately, preserve completed work, and
provide a concrete resume command. Local work remains usable after a seed timeout.

Resume the same repository and registry target, retaining the setup's visibility,
identity, scaffolding choices, initial commit, and repository ID. Preserve edits
and commits made after interruption. Seed completion concerns the initial state
selected for that setup operation. Check the registry's status before requesting
remaining work, including after an accepted request's response is lost.

Recognize interrupted work even before Git or Radicle initialization has finished.
An existing directory is resumable by `new` only when it belongs to that interrupted
setup. Conflicting explicit options explain the recorded choice and produce an
error. Unexpected conflicting state must not be overwritten. A completed rerun
reports the existing ready repository without duplicate setup work. For a
completed public operation, it also reports the recorded confirmation and its
date without contacting the seed.

Allow three minutes per invocation for seed confirmation, retrying transient
connections during that period. `--timeout <duration>` changes the seed waiting
period, for example `--timeout 10m`. It does not limit prerequisite installation
or local setup; retries may choose a new duration. Incomplete setup exits
unsuccessfully and completed setup exits successfully. The full exit-code and
interruption contract remains proposed below.

### Compact walkthroughs

Exact progress wording and prompt details are illustrative.

| Starting point | Interaction and observable result |
| --- | --- |
| Newcomer without prerequisites | Run `weforge new my-project`; setup installs missing tools, creates an identity, supplies missing Git attribution, starts the node and configures login startup. Accept Public. Receive starter files, an initial commit, repository ID, and confirmation that the seed obtained the intended initial state. Next step: `cd my-project`. |
| Existing project with documentation and dirty work | Run `weforge init`. Keep README, append collaboration guidance, and add missing integration paths. The setup commit includes only setup additions; existing history and application/instruction edits retain their staging state. The existing-files override preserves occupied paths and reports skipped integration. |
| Private project | Run `weforge new my-project --private`. Reuse suitable tools and identity; create the same scaffold and a private repository. Report `Ready: my-project`, `Visibility: Private`, and its ID once local readiness is verified. The creator controls later sharing. |
| Lost public connection | After local setup, report that seed confirmation could not be obtained within `3m`, that local work can continue, and that `weforge new my-project` resumes setup. A rerun or `weforge init` inside `my-project` reuses the same ID and registry target and reports readiness after confirming the recorded initial state. |

### Observable acceptance conditions

1. Exercise both commands at their valid starting points and verify errors for
   `init` outside a Git repository, unrelated existing directories for `new`,
   and pre-existing Radicle setup.
   Distinguish these from interrupted WeForge operations.
2. Verify reuse and missing-prerequisite defaults, each explicit override, native
   identity protection, and independent preservation of Git attribution fields.
3. Verify Public defaults in interactive and automated use, explicit visibility
   selection, private visibility from creation, and creator-controlled access.
4. Inspect commit contents, staged changes, and working changes before and after
   `init`, including mixed staged/unstaged instruction edits and unrelated untracked
   files. Check existing-file overrides, collisions, and duplicate-free reruns.
5. Interrupt local setup and public setup, lose a seed acknowledgement, and resume
   after subsequent user work. Verify the same intended repository and initial
   state, preserved user work, and one registration. Conflicts identify recovery
   actions without overwriting unexpected changes.
6. Verify local private readiness and public initial-state confirmation separately.
   Exercise timeout, transient retries, and a changed timeout on resumption.
7. Verify setup and node lifecycle on each supported platform. Verify instruction
   and skill discovery and relevant invocation in fresh Codex and Claude Code
   sessions and fresh clones, including WSL2. Record tested versions and exercise
   the collaboration scenarios in [testing](testing.md).

## Seed integration dependency and growth

Public setup uses the WeForge seed's registry, the defined interface for adding
and removing individual repositories and reading their status. Its contract is
this repository's [registry API contract](../../../contracts/registry-api.md).
The seed verifies its copy against the recorded initial commit before the CLI
reports public readiness. Radicle handles repository transfer and native
authorization; the creator's node must be able to connect to the seed.
Configurable alternative endpoints have not been established as an MVP
requirement; `WEFORGE_REGISTRY_CONFIG` is a development and testing aid only.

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

- **Automation:** proposed `--json` runs without prompts, emits one final versioned
  result on stdout, and puts plain progress/diagnostics on stderr. Proposed fields
  cover completion, known repository details, stable error codes, explanations,
  and resume working directory/argument array. Proposed exits are 0 for completion,
  1 for failure/incomplete setup, 2 for invalid or missing input, and 130 for handled
  interruption. The schema, input validation boundaries, required identity inputs,
  and interruption behavior need definition. Public remains the agreed default.
- **Other inputs and defaults:** override capabilities are requirements; spellings
  such as `--no-install`, `--no-commit`, `--no-startup`, `--external-node`, and
  `--alias` remain proposals. Alias fallback, branch selection, exact prompts,
  and nonstandard-installation handling remain open. The generated Git email
  `<native-public-key>@users.weforge.invalid` is a candidate format.
- **Local setup:** determine file-collision behavior, recovery representation,
  concurrency handling, native initialization, and interaction with hooks, filters,
  and signing while satisfying preservation and recovery requirements.
- **Platforms:** tools are installed with WeForge and repaired by every setup
  through one operation (`weforge tools`), and Radicle's artifact tools are
  verified by pinned digests checked against the upstream delegate's signed
  release. Distribution, platform minimums, service/startup mechanisms, and
  protected-key startup behavior using native protection options remain open.
