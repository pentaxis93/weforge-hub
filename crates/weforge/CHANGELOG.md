# Changelog

Changes to the `weforge` command, newest first. The version describes the
command: before 1.0, a change that breaks the
[client contract](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/weforge.md)
raises the minor version.

## 0.1.0

Not yet released.

- `weforge init [DIRECTORY]` adds a project to WeForge: it runs
  `git init` and `rad init` where they are missing and registers the
  repository. Running it again resumes. A non-delegate is told when
  the repository has an add, removal or restore pending.
- `weforge remove` takes a repository off the WeForge seed.
- `weforge tools` installs or repairs the Radicle tools WeForge uses.
