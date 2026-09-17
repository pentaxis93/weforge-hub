---
name: weforge-radicle
description: Use when working with this repository's Radicle identity, issues, patches, reviews, integration, peer access, or synchronization.
---

# Radicle collaboration

Follow CONTRIBUTING.md and use native Radicle workflows. Run these examples
from the repository directory, replacing angle-bracket placeholders with
values discovered for the task. Consult `rad <command> --help` for options.

## Discover the repository

Read `git status --short --branch`, `git remote -v`, `rad .`, and
`rad inspect --identity`. Identify the repository ID, default branch,
visibility, and delegates. `rad self --did` identifies the active profile.
Preserve existing work when preparing a branch or checkout.

## Issues

Find issues with `rad issue` and read them with `rad issue show <issue-id>`.
Supply text directly when creating an issue or comment:

```sh
rad issue open --title '<title>' --description '<description>'
rad issue comment <issue-id> --message '<comment>'
```

Read back the issue to verify the requested change.

## Create and update patches

Prepare the intended commits on a contribution branch and run the project's
relevant checks. Open a patch with its title and description:

```sh
git push rad HEAD:refs/patches \
  -o patch.message='<title>' \
  -o patch.message='<description and verification>'
```

Record the returned patch ID. Inspect `rad patch show <patch-id>` and compare
its head commit with `git rev-parse HEAD`.

For further revisions, commit changes on the patch branch and push to that
patch's upstream. Check the upstream with `git branch -vv`; use
`rad patch set <patch-id>` to associate the current branch with an existing
patch. Supply `-o patch.message='<reason and verification>'` to avoid an editor.
An explicit non-rewritten update uses
`git push rad HEAD:refs/heads/patches/<patch-id>`.

Before replacing a revision after rewriting commits, record the currently
observed patch head and use it as the lease expectation:

```sh
observed=$(git rev-parse refs/remotes/rad/patches/<patch-id>)
git push \
  --force-with-lease=refs/heads/patches/<patch-id>:$observed \
  -o patch.message='<reason and verification>' \
  rad HEAD:refs/heads/patches/<patch-id>
```

Do not use an unqualified force. Verify that the patch ID is unchanged and
that the new revision head is the intended commit.

## Review and integrate

Use `rad patch show <patch-id>` to identify the revision and commit to review.
Inspect its diff and, when needed, check out that revision:

```sh
rad patch checkout <patch-id> --revision <revision-id>
```

Run the relevant checks on that commit. Submit the review with the revision
explicitly identified:

```sh
rad patch review <patch-id> --revision <revision-id> \
  --accept --message '<findings and verification>'
```

Use `--reject` for a rejection, or a message alone for a review without a
verdict. Always pass `--revision`: Radicle 1.10.3 selects the initial revision
when this option is omitted. Read back the patch from the reviewer's profile
and, before integration, from the delegate's profile to verify that the review
is attached to the selected revision.

When integrating as a delegate, bring the default branch up to date, merge
the exact reviewed commit using the project's merge policy, and run the
required checks. Use a separate Git worktree if the current checkout contains
unrelated work that must remain untouched. Push the resulting default branch
to `rad`. Verify the local Radicle branch head and the patch's merged state.

## Synchronize and share

`git push rad` writes to local Radicle storage. `rad sync` exchanges updates
with peers. After fetching peer updates, use Git fetch and merge operations
to bring the intended branch into the working copy. `rad remote add <nid>`
makes another contributor's refs available as a Git remote.

For a requested private share, a delegate proposes access:

```sh
rad id update --allow <peer-did> --title '<title>' \
  --description '<description>' --no-confirm
```

Verify that the effective identity includes the peer after the required
delegates have accepted the change. Connect to the relevant peer with
`rad node connect <nid>@<address>:<port>` as needed. The authorized peer can
clone with `rad clone <rid> --seed <source-nid>`.

Use `rad sync status` to inspect synchronization, but do not infer success from
the command's exit status alone: Radicle 1.10.3 can print a synchronization
error and still exit zero. Report the repository, issue or patch IDs, relevant
commits, checks, and remaining work. State where results were verified: the
working copy, local Radicle storage, or a named peer. A claim that a peer has a
particular commit requires readback using that peer's profile, for example
`git ls-remote rad refs/heads/<branch>` in its clone; a working-copy branch may
lag its local Radicle storage.
