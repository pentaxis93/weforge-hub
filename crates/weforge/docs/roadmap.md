# WeForge CLI roadmap

`weforge init` adds a project to WeForge by creating its Git and Radicle
layers where missing and registering the repository. Rerunning resumes;
project files, history and work in progress are preserved.
The [product specification](product-spec.md) defines the intended experience.

## Direction

Registration is for the projects of WeForge's operator and, later, of those
WeForge invites. Neither registration open to anyone nor an install that works
on a stranger's machine is intended, as weforge-commons
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records in
`docs/adr/0047-the-weforge-ecosystem-has-no-front-door-and-weforge-does-not-aim-at-mass-adoption.md`.
The registry still registers a public repository for any delegate who signs for
it, until a change here closes that path.

Verify `weforge init` registration with WeForge in production. The CLI has a
built-in production endpoint, and native checks exercise the registry with
disposable nodes. A live run against `seed.weforge.build`, which has served
the registry since 2026-09-26, has not been made yet.

Keep the macOS support compiling. `cargo xtask check-macos` type-checks and
lints the command for Apple Silicon with every change, but the support has never
been run or qualified on a Mac.

Keep initialization understandable and usable by coding tools.
Keep seed operations bounded per repository and preserve repository identity
as the seeding infrastructure grows.

Support release-artifact downloads without project setup. An installation has
the tools but need not have a Radicle profile or a running artifact daemon;
add a dedicated entry point when that need appears.

## Implemented outcomes

These capabilities are present in source. The command's first release, 0.1.0,
was published as signed archives on weforge.build on 2026-10-13, and the
[changelog](../../../CHANGELOG.md) records what each release contains.

- Add a project to WeForge with `weforge init`, creating the Git and Radicle layers where they are missing and registering the repository.
- Let a delegate register a repository already on Radicle.
- Resume by rerunning, without a setup record.
- Reuse or set up prerequisites, a native identity and the local node, with explicit management overrides.
- Install or repair the verified toolchain, including Radicle's artifact tools, with `weforge tools` or during initialization, and keep the artifact daemon running with the managed node so release downloads work.
- Attach a working copy to an already registered repository without delegate authority.
- Repair interrupted native Radicle creation from storage while retaining the RID and preserving signed repositories.
- Recover registration after timeout or lost responses by reading current registry status.
- Remove a repository from the seed with `weforge remove`, leaving the local repository and other nodes' copies unchanged.
- Read how WeForge sees a repository with `weforge status`: its registration, every name WeForge Pages serves or refuses, and every release file WeForge releases serves or refuses, each with the reason, from the status documents the seed advertises.
