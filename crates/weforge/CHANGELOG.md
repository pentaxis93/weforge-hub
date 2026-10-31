# Changelog

Changes to the `weforge` command, newest first. The version describes the
command: before 1.0, a change that breaks the
[client contract](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/weforge.md)
raises the minor version.

## 0.1.1

Not yet released.

- `weforge status [RID]` reports how WeForge sees a repository: whether the
  registry has it registered and, from the status document the seed
  advertises for WeForge Pages, every name Pages serves or refuses and why,
  with the steps that would change them. It needs no key and changes
  nothing. Its report adds `registered` and `services`.
- `init` writes `.weforge/config.toml`, naming the seed, on a delegate's
  run that ends ready. It keeps a file that names the same seed as it is,
  and keeps anything else at that path with a warning naming the reason.
- The command's tests find the system's Git, OpenSSH and shell tools on
  `PATH`, not in `/usr/bin` and `/bin`, so they pass on hosts such as NixOS
  that keep nothing there.

## 0.1.0

2026-10-13.

- `weforge init [DIRECTORY]` adds a project to WeForge: it runs
  `git init` and `rad init` where they are missing and registers the
  repository. Running it again resumes. A non-delegate is told when
  the repository has an add, removal or restore pending.
- `init` takes storage holding another identity's refs for a repository
  fetched from the network, never for an interrupted `rad init` to
  repair, even when this identity's signed refs are missing.
- `weforge remove` takes a repository off the WeForge seed.
- `weforge tools` installs or repairs the Radicle tools WeForge uses.
- `weforge --version` names the commit the command was built from:
  `weforge 0.1.0 (<commit>)`, with `-dirty` for a build from a tree with
  uncommitted changes.
- Before its first registry request, a command reads the seed's discovery
  document and stops with `incompatible-seed` when the seed does not serve
  `weforge-registry-v1`, saying whether to upgrade `weforge` or wait for
  the seed.
