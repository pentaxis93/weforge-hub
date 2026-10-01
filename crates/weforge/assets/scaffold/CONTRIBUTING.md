# Contributing

This project uses Radicle for issues and patches. Run these commands from
the project directory. `rad .` shows the repository ID.

## Issues

Use `rad issue` to list issues and `rad issue open` to report a problem or
propose a change.

## Changes

Create a branch with `git switch -c <branch-name>`, make your changes, and
run the relevant checks. Commit the files you intend to include, then open
a patch:

```sh
git push rad HEAD:refs/patches
```

Describe what changed and how you checked it in the editor that opens.
To update that patch, commit further changes on the same branch and run
`git push`. Use `rad patch` to list patches and `rad patch show <patch-id>`
to read a patch's details.

## Working with peers

Use `rad sync` to exchange repository updates with peers. For a private
repository, ask a maintainer to authorize your Radicle identity before cloning.

The [Radicle user guide](https://radicle.dev/guides/user) covers cloning,
reviewing patches, and merging contributions.
