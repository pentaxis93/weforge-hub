# WeForge CLI roadmap

WeForge CLI helps people and coding agents create repositories and bring existing
Git projects into Radicle collaboration. It handles local setup, supplies shared
collaboration guidance, and preserves the owner's history and unfinished work.
The [product specification](product-spec.md) defines the intended experience.

## Direction

Complete the production path for public creation and adoption through the
WeForge seed's registry. The CLI has a built-in production endpoint, and native
checks exercise the registry with disposable nodes. A live run against
`seed.weforge.build`, which has served the registry since 2026-09-26, has not
been made yet.

Make the complete setup experience available as an installable release. Release
distribution and the delivery target remain open. The current repository is
an implementation for local builds, not a published release.

Verify prerequisite installation and node lifecycle on real Ubuntu/Debian
x86_64 and ARM64 hosts and on WSL2. Login, protected key handling and WSL
shutdown/restart need those environments; development container and adapter
checks cannot establish platform support.

Keep the macOS support compiling. `cargo xtask check-macos` type-checks and
lints the command for Apple Silicon with every change, but the support has never
been run or qualified on a Mac. Its qualification, on Intel and Apple Silicon,
waits for macOS hosts, which WeForge does not have.

Keep setup understandable for newcomers and usable by agents. Validate generated
instructions in fresh Codex and Claude Code sessions and authorized clones as
platform coverage expands. Keep seed operations bounded per repository and
preserve repository identity as the seeding infrastructure grows.

Serve people who install WeForge only to download release artifacts, without
setting up a project. They have the tools but no identity or artifact daemon;
add a dedicated entry point when that need appears.

Verify the artifact daemon under systemd and WSL2 on real hosts, alongside the
node lifecycle verification above, and under launchd once macOS hosts exist.

## Implemented outcomes

These capabilities are present in source; none has been distributed as a release.

- Create a private project with Git history, collaboration files and verified local Radicle readiness.
- Reuse or set up prerequisites, native identity, Git attribution and the local node, with explicit management overrides.
- Install or repair the verified toolchain, including Radicle's artifact tools, with `weforge tools` or during setup, and keep the artifact daemon running with the node so release downloads work.
- Adopt an ordinary Git worktree privately while preserving history, remotes, staging and unfinished work.
- Append missing collaboration guidance safely, with an option to preserve every occupied scaffold path.
- Resume interrupted creation or adoption without duplicating setup, and report conflicts with recovery guidance.
- Share committed Radicle workflow guidance between Codex and Claude Code through generated instructions and a relative skill link.
- Create a public project through the registry, authenticate with the native identity and wait for the seed to verify its copy against the recorded initial commit.
- Adopt an ordinary Git worktree publicly through the registry with the same preservation rules as private adoption.
- Recover public setup after timeout or lost responses, retaining the recorded initial target and later user work.
- Remove a repository from the seed with `weforge remove`, leaving the local repository and other nodes' copies unchanged.
