# Collaboration scaffolding

The [product specification](product-spec.md) governs this scaffold.
The following text defines the README, contribution guide, and agent instructions.
Command examples describe generated guidance and do not establish new CLI requirements.
In the README example, `my-project` is the project name supplied to `weforge new`.

## README.md

```markdown
# my-project

See [CONTRIBUTING.md](CONTRIBUTING.md) for issues and contributions.
```

## CONTRIBUTING.md

````markdown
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
````

## AGENTS.md

```markdown
# Agent instructions

This project uses Radicle for issues and patches. Follow CONTRIBUTING.md.

For repository discovery, issues, patches, reviews, merging, and synchronization,
use the weforge-radicle skill at .agents/skills/weforge-radicle/SKILL.md.
```

## CLAUDE.md

```markdown
@AGENTS.md
```

These files direct both supported agents to the shared workflow skill. Codex
reads AGENTS.md as project instructions; Claude Code imports it through
CLAUDE.md. The skill supplies the procedures for collaboration tasks.

The generated [Radicle workflow skill](../assets/scaffold/weforge-radicle/SKILL.md)
supplies the detailed procedures.

## Additions to existing files

Append the following section to an existing CONTRIBUTING.md:

````markdown
## Radicle

This project uses Radicle for issues and patches. Run `rad .` from the project
directory to find its repository ID. Use `rad issue` to list issues and
`rad issue open` to create one.

Commit your contribution on a branch and open a patch with:

```sh
git push rad HEAD:refs/patches
```

Further commits on that branch update the patch through `git push`.
Use `rad patch` to list patches and `rad sync` to synchronize with peers.
See the [Radicle user guide](https://radicle.dev/guides/user) for details.
````

Append the following section to an existing AGENTS.md:

```markdown
## Radicle

This project uses Radicle for issues and patches. Follow CONTRIBUTING.md.

For repository discovery, issues, patches, reviews, merging, and synchronization,
use the weforge-radicle skill at .agents/skills/weforge-radicle/SKILL.md.
```

Append `@AGENTS.md` to an existing CLAUDE.md when the shared instructions are
not already included. The
[product preservation requirements](product-spec.md#preservation-requirements)
govern existing content, collisions, and staging state.
