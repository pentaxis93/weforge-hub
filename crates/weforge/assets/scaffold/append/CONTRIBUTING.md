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
