# Changelog

Changes to the `weforge-conventions` crate, newest first. The crate follows
Cargo's reading of semantic versioning: before 1.0, a change that breaks a
dependant raises the minor version.

## 0.1.0

Not yet released.

- `Exit`: the three ordinary exits, 0, 1 and 2.
- `code::is_kebab`: the form of an error code.
- `output`: writers for a result, an event and a diagnostic, and `finish`,
  which fails a command whose result could not be written. A diagnostic's
  reason is made printable and each of its lines carries the program's prefix.
- `Stop`: observing SIGINT and SIGTERM, for services and commands.
- `Ending`: a command's ending by the signal that interrupted it, within a
  five-second budget.
- `Version` and `version!`: a program's version and the commit its build
  came from, read in the program's own package.
- `build::stamp`: records, from a program's build script, the commit its
  build came from and whether its tree was dirty.
