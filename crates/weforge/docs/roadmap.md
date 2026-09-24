# WeForge CLI roadmap

WeForge CLI helps people and coding agents create repositories and bring existing
Git projects into Radicle collaboration. It handles local setup, supplies shared
collaboration guidance, and preserves the owner's history and unfinished work.
The [product specification](product-spec.md) defines the intended experience.

## Direction

Prove public setup for existing Git projects end to end. Public creation and
adoption work against an explicitly configured development seed service;
native receipt proof for adoption against the disposable service remains open.
Connecting either experience to the actual WeForge seed requires an
operator-supplied endpoint and deployment.

Make the complete setup experience available as an installable release. Release
distribution and the delivery target remain open. The current repository is
an implementation for local builds, not a published release.

Verify prerequisite installation and node lifecycle on real Ubuntu/Debian
x86_64 and ARM64, macOS Intel and Apple Silicon, and WSL2 hosts. Login, protected
key handling and WSL shutdown/restart need those environments; development
container and adapter checks cannot establish platform support.

Keep setup understandable for newcomers and usable by agents. Validate generated
instructions in fresh Codex and Claude Code sessions and authorized clones as
platform coverage expands. Keep seed operations bounded per repository and
preserve repository identity as the seeding infrastructure grows.

## Implemented outcomes

These capabilities are present in source; none has been distributed as a release.

- Create a private project with Git history, collaboration files and verified local Radicle readiness.
- Reuse or set up prerequisites, native identity, Git attribution and the local node, with explicit management overrides.
- Adopt an ordinary Git worktree privately while preserving history, remotes, staging and unfinished work.
- Append missing collaboration guidance safely, with an option to preserve every occupied scaffold path.
- Resume interrupted creation or adoption without duplicating setup, and report conflicts with recovery guidance.
- Share committed Radicle workflow guidance between Codex and Claude Code through generated instructions and a relative skill link.
- Create a public project against a development seed service, authenticate with the native identity and verify receipt of the original repository state.
- Adopt an ordinary Git worktree publicly against a development seed service with the same preservation rules as private adoption.
- Recover public setup after timeout or lost responses, retaining its first receipt and later user work.
