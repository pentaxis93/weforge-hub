# Changelog

Changes to the `observatory` program, newest first. The version describes
the program: before 1.0, a change that breaks the
[observatory contract](../../contracts/observatory.md) raises the minor
version.

## 0.1.2

Not yet released.

- Builds in one seed release with `registry` 0.1.2, which takes
  `weforge-registry-api` 0.2.0.

## 0.1.1

2026-10-14.

- Builds with the 0.1.0 releases of `weforge-conventions` and
  `weforge-registry-api`.

## 0.1.0

2026-10-12.

- `stats`: counts the identities, repositories, issues, commits, patches and
  releases of the registered repositories and publishes them as one JSON
  file, replaced whole.
- `--version`: the version line, with the commit the build came from.
