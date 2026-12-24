# Publishing releases on WeForge

A project that builds binaries needs a place to put them: an address a
newcomer can fetch with `curl`, that never changes, and that does not add
megabytes to the repository's history with every release. WeForge's releases
service gives one to any repository registered on WeForge's seed. You publish
a release with Radicle's own release tool, Radicle Artifact. The service
fetches each file, checks it against the hash in your signed record and
serves it over HTTPS:

```text
https://releases.weforge.build/<project>/<version>/<file>
```

This guide is for a delegate of a registered repository who knows Radicle and
not WeForge. Registration is for the projects of WeForge's operator and those
WeForge invites. The guide covers turning the service on, publishing a
release, the addresses, what the service refuses and why, and how an
installer can check what it downloads.

## How it works

A release is a Radicle Artifact record bound to an annotated tag. Each file
in it is a name and a BLAKE3 content ID that a delegate signed. The record
holds no bytes: it says where they can be fetched, from a publisher's own
artifact node or from any `https://` address.

The releases service runs a Radicle node that seeds every repository that
turns the service on. Every five minutes it reads each repository's record,
fetches each file it accepts from the locations the record gives, computes
the file's content ID itself and serves the file only when that ID is the one
the record holds. It then adds its own address to the record as one more
location. From then on its copy is the durable one, and your machine can go
offline.

The service takes no upload and holds no credential of yours. Everything it
serves is something a delegate signed.

## Turning it on

Releases are on for a repository when, on its canonical default branch:

- `.weforge/config.toml` names WeForge's seed, which `weforge init` writes:

  ```toml
  [forge]
  seed = "seed.weforge.build"
  ```

- `.weforge/releases.toml` holds:

  ```toml
  enabled = true
  ```

The repository must also be registered on the seed. A missing
`releases.toml`, one without `enabled` and `enabled = false` all mean off.
Every other key in the file is reserved to the service. Commit the file and
push it; the service reads it at its next poll.

### Make your release tags canonical

Radicle Artifact attaches a release to a tag by name only when the tag is a
[canonical reference](https://radicle.garden/blog/canonical-references-in-radicle):
a reference the repository's identity says the delegates agree on. The
service reads versions only from canonical tags, so the identity needs a rule
for them. Read the identity's present rules first with `rad inspect --identity`,
since `rad id update --payload` replaces the whole `rules` object: where the
identity has none under `xyz.radicle.crefs`, propose the rule once with

```sh
rad id update --title "Make release tags canonical" \
  --payload xyz.radicle.crefs rules '{"refs/tags/*": {"allow": "delegates", "threshold": 1}}'
```

and where it has some, give the existing rules together with this one in the
JSON object, or they are removed.

With `threshold` 1, a tag any one delegate pushes is canonical. Where the
repository's identity needs more than one delegate's signature, the rule takes
effect once enough delegates accept the proposal with `rad id accept`. A tag
pushed before the rule took effect never becomes canonical; push a new one.

The rule makes the tag, and so which commit is the version, the delegates'
statement. That is what gives a version its meaning on the service.

## Publishing a release

`rad-artifact` is Radicle Artifact's command, which `weforge tools` installs.
A delegate publishes from their own machine. For version `0.1.0`:

1. Tag the commit with an annotated tag and push it:

   ```sh
   git tag -a v0.1.0 -m "0.1.0"
   git push rad v0.1.0
   ```

   The tag may be named `v0.1.0`, `0.1.0` or `releases/0.1.0`. The version is
   a [semantic version](https://semver.org/) without build metadata: `0.1.0`,
   or `0.2.0-rc.1` for a candidate.

2. Build the files into a directory of their own, here `dist/`.

3. Write the release's `version` file and sign it, as
   [Checking a download](#checking-a-download) describes. It goes beside
   `dist/`, not in it, since it lists the files in `dist/`.

4. Register every file against the tag, `version` and `version.sig` included:

   ```sh
   for file in dist/* version version.sig; do
     rad-artifact register "$file" --revision v0.1.0 -n "$(basename "$file")"
   done
   ```

   The first `register` creates the release. Each records the file's content
   ID, its name and its size, which the service needs before it fetches
   anything.

5. Make the bytes fetchable, in either of two ways. Seed them from your own
   artifact node, which also adds its location to the record, and keep it
   running until the service has them:

   ```sh
   rad-artifact node start
   for file in dist/* version version.sig; do rad-artifact seed "$file"; done
   ```

   Or put the files at any `https://` address and add each address to the
   record:

   ```sh
   rad-artifact location add --revision v0.1.0 \
     --cid "$(rad-artifact cid dist/my-tool-linux-x86_64)" \
     https://example.com/my-tool/0.1.0/my-tool-linux-x86_64
   ```

The service notices the release at its next poll, within five minutes. A small
release is served within about ten minutes; a large one takes its transfer
time longer.

Register a release whole before you make any of its bytes fetchable. `latest`
moves to a version only when every file registered for it is served, folders
and withdrawn files aside, so a file added later to the latest version holds
`latest` back until it arrives.

## Addresses

| Address | Answer |
| --- | --- |
| `https://releases.weforge.build/<project>/<version>/<file>` | The file |
| `https://releases.weforge.build/<project>/latest/<file>` | A redirect (302) to the same file in the latest version |
| `https://releases.weforge.build/status/rad:<id>.json` | The repository's status document |
| `https://releases.weforge.build/` | What the service is, and where this guide is |

`<project>` is the repository's ID without `rad:`, with its case kept, such as
`z3V6mdzcLjXgLXF8PJ9e7HXZFkLJw`, or the label the repository holds on WeForge
Pages, such as `prayer-wheel` ([Labels](#labels)). `<version>` has no `v`.
`<file>` is the file's name in the record.

A file's address and bytes never change. The bytes are fixed by the record's
content ID, and the service fixes the name: a file is served under the name it
had when first served, and a later rename in the record is noted and ignored.
Once served, a version and name belong to those bytes for good. If the file is
withdrawn or leaves the record, the address answers 404 and never serves other
bytes. A file registered by mistake is mended with a new version.

**Latest** is the highest final version, by semantic-version precedence, whose
every registered file is served, other than a folder, which the service never
serves, and a withdrawn file. A candidate never moves it. Neither does a final
version that is still being fetched, or one with a file the service refused:
an installer that follows `latest` must not land on a version that lacks its
platform's file. A withdrawn file does not hold a version back, so withdrawing
a platform's file from the latest version leaves `latest` there, without that
file; publish a new version to replace it. A project with no complete final
version answers 404 under `latest`.

The service answers `GET` and `HEAD` and lists no directory. A file is sent as
`application/octet-stream` with `Content-Disposition: attachment`, so that a
release cannot become a web page on the service's host, and with its content
ID as its `ETag`. Files and redirects may be cached for five minutes, one
poll, so a cache lets go of a withdrawn file as soon as the service does.

## What the service serves and refuses

The service serves a file when all of these hold:

- **The project is on**, as [Turning it on](#turning-it-on) describes.
- **A delegate made the release and registered the file.** A release or file
  from any other key is not taken.
- **The release's tag is canonical and names a version.** The version comes
  from the canonical reference's name, never from the name written inside the
  tag. One tag under two names that give the same version, such as `v0.1.0`
  and `releases/0.1.0`, is that version. A tag whose names give two versions
  is refused, and so is a version two different tags give.
- **It is a single file with a plain name.** Radicle Artifact's folders
  travel peer to peer only and are not served. A name is 1 to 128 letters,
  digits, `.`, `_`, `+` and `-`, starting with a letter or digit.
- **Its name is free.** Other bytes under a version and name the service has
  served are refused.
- **Its size is stated and fits.** `rad-artifact register` records the size
  when it registers from a path; a file registered by `--cid` alone has none
  and is refused. Bytes whose length differs from the stated size are
  discarded.
- **Nobody who counts withdrew it** ([Withdrawing a file](#withdrawing-a-file)).
- **The bytes match the record's content ID**, which the service computes
  itself.

Each refusal is a line in the repository's status document with its reason,
and none is a fault of the service. A file the service has refused before
fetching anything is `skipped`; bytes that arrived and did not match the
record are `failed`, and the service tries that file again only from a
location it has not tried. A release the service does not take at all, bound
to a commit alone or to a tag that is not canonical or not a version, is
listed in the document's notes as `release <id>: <reason>`, so that a release
made before the canonical-reference rule shows up rather than leaving the
document empty.

A few reasons read as follows:

| Reason | What it means |
| --- | --- |
| `the project's <n> MiB are full` | The project's quota, 1024 MiB unless raised, is reached ([Quotas](#quotas-and-retention)) |
| `withdrawn by <did>: <reason>` | A delegate or the file's author redacted the content in this version |
| `the content ID is not a BLAKE3 file or folder` | The record holds a content ID the service cannot check |
| `the bytes from <url> were <n> bytes, not <size>` | The address gave bytes of another length than the record states |
| `release <id> could not be read` | The service's reading of the record failed; it keeps what it serves for the repository as it was |

A file the service cannot fetch yet stays `pending` with the last attempt's
reason. After a failed attempt the service waits five minutes before trying
that location again, then fifteen, then an hour, then six hours between
attempts. A location new to the record is tried at once.

## Quotas and retention

A file may be at most 256 MiB, and the files served for one project at most
1 GiB together. Signatures and candidates count; one content under several
names or versions counts once. New files are admitted final releases first,
the highest version first, while they fit, so that a project with a long
history has its newest release served first. Nothing served is evicted to make
room. To free room, delete an old release or a spent candidate from the record
with `rad-artifact delete`. To ask for a larger quota, open an issue on
weforge-infra (`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`), which runs the service,
naming the repository and the room it needs.

Final releases are served for as long as the project is on and the record
holds them. A candidate is removed 30 days after the final release of its
version is first served complete; a candidate whose final never comes stays,
within the quota.

A file that leaves the record without a withdrawal, because its release was
deleted, its author is no longer a delegate or its tag is no longer canonical,
is taken down after the service has read it absent for an hour, and kept
unserved for up to 30 days. Restore it while it is kept and it is served again
without a new fetch. A project that turns the service off, or leaves the seed,
stops being served at the next poll, and its files are kept the same way.

Kept files do not count toward the quota, and they never stand in a new file's
way: when the project or the service's store needs their room, the oldest go
first, before their 30 days. Keep a file's source until it is served again,
since once its kept copy is gone a restored release is fetched anew.

## Withdrawing a file

To withdraw a file that must not be used, redact it in the record:

```sh
rad-artifact redact v0.1.0 --cid <cid> -m "built from the wrong commit"
```

A redaction by a delegate or by the file's author counts; anyone else's is
ignored. A redaction in any release of a version withdraws that content from
the whole version. The service stops serving the file at the first poll after
its node has the redaction, and deletes it.

A withdrawal is for good. Radicle Artifact makes a redaction permanent unless
the delegate who made it deletes the release that carries it, and the service
keeps every withdrawal it has read even then: the address stays 404, and the
content is refused under any other name in that version. A redaction is for a
file that must not be used, not for making room. To replace a file, publish a
new version.

## What one delegate can do

The tag is the delegates' statement under the canonical-reference rule's
threshold. The files are not: as Radicle Artifact defines trust, any one
delegate can make a release for a canonical tag, add a file to any release at
any time, an old final release included, and withdraw any file for good. A
repository with several delegates accepts this from each of them.

When two delegates each make a release for one tag, the service takes their
files together. Where they give one name to different bytes, the bytes already
served keep the name and the other is refused; where neither is served yet,
both are refused until the delegates agree.

## Checking a download

A newcomer with `curl` and OpenSSH cannot read Radicle's signed record, so the
proof that reaches them is a signature file. A Radicle key is an ordinary
Ed25519 SSH key: a delegate signs with `ssh-keygen -Y sign`, and an installer
that carries the delegates' public keys checks with `ssh-keygen -Y verify`.
The service neither makes nor checks these signatures, and cannot forge one,
since it holds no delegate's key.

The convention is one signed file per release, `version`, published with its
signature as `version.sig`. It has three kinds of line, each ending in a line
feed, in this order: `rid rad:<id>`, then `version <version>`, then one line
per other file of the release, `<sha256>  <name>` with two spaces, as
`sha256sum` writes it, sorted by name. `version` and `version.sig` are not
listed in it.

```text
rid rad:z3V6mdzcLjXgLXF8PJ9e7HXZFkLJw
version 0.1.0
0f3c…  my-tool-linux-arm64
9b21…  my-tool-linux-x86_64
```

Write it from `dist/` and sign it with your Radicle key, under a namespace that
names the repository:

```sh
rid=rad:z3V6mdzcLjXgLXF8PJ9e7HXZFkLJw
{
  printf 'rid %s\nversion %s\n' "$rid" 0.1.0
  (cd dist && sha256sum -- * | LC_ALL=C sort -k 2)
} > version
ssh-keygen -Y sign -f ~/.radicle/keys/radicle -n "weforge-release:$rid" version
```

`ssh-keygen` asks for the key's passphrase, if it has one, and writes
`version.sig` beside `version`. `rad self --ssh-key` prints your public key in
the form an installer carries.

An installer for the project:

1. Follows `latest/version` once, and takes everything else, `version.sig`
   first, from the version's own address, so that a release published between
   two requests cannot mix two versions.
2. Verifies `version.sig` against the delegates' keys it carries, as an
   allowed signers file with one line per delegate, a principal such as
   `alice` followed by the key `rad self --ssh-key` printed:

   ```sh
   ssh-keygen -Y verify -f allowed_signers -I <principal> \
     -n "weforge-release:rad:<id>" -s version.sig < version
   ```

3. Checks that the `rid` line names its own project and that the `version`
   line names the version the redirect landed on.
4. Checks each download against the line for its name:

   ```sh
   tail -n +3 version | sha256sum -c --ignore-missing
   ```

Were the service compromised, these steps still catch one signed file served
under another file's name, since a signature covers bytes and the line covers
the name; another project's release served as this one's, since a delegate
uses one key in every repository and the `rid` line and the namespace say
which project a signature was made for; and a redirect to one version with
another version's files.

They do not catch everything:

- **An old release served as the latest.** An old `version` file's signature
  never expires, so a newcomer who knows no earlier version cannot tell that
  a newer one exists, or that the one served was since withdrawn. An installer
  can refuse a version below a floor it carries, and that is all.
- **A file withheld.** Nothing detects it but its absence.
- **The installer itself.** A newcomer who pipes an installer from the service
  into a shell trusts the service for that first run, whatever the installer
  checks afterward, as they would trust any host. A project that wants more
  gives its users the installer, or its signature and the keys, from a place
  of its own.

Anyone with Radicle's tools has a stronger check:
`rad-artifact verify <file>` tests a downloaded file against the record
itself, withdrawals included.

## Labels

A repository that holds a label on WeForge Pages can be addressed by it:
`https://releases.weforge.build/prayer-wheel/latest/version`. The label is
Pages' to grant, and the repository has it only while Pages is on for it and
it holds the label there; a project without a Pages site uses its ID. Where a
first segment is both a label and the ID of a repository that is on, the ID
wins. `status`, `gh` and `github` are never a project, so a label of one of
those names is not an address here.

A label is a convenience, and the ID is the address to publish. A project that
lets its label go, or turns Pages off, frees it for another repository, whose
files would then answer at the old label's addresses. Use the repository's ID
in any installer command your project prints, such as:

```sh
curl -fsSL https://releases.weforge.build/z3V6mdzcLjXgLXF8PJ9e7HXZFkLJw/latest/install.sh
```

## Reading the status

The service publishes one status document per repository at
`https://releases.weforge.build/status/rad:<id>.json`, under the
[service status contract](../contracts/service-status.md). It holds whether
the repository turns the service on, the latest version, each held version
and why, each version's files with their state and reason, the bytes served
against the quota, and the notes.

`weforge status` reports the same document, with a step for each file not
served, once the seed's discovery document advertises the releases service:

```text
$ weforge status
…
WeForge releases: declared, as of 2026-11-28T18:20:11Z
  latest: 0.1.0
  held 0.2.0: linux-arm64 is pending
  0.1.0 version serving
  0.2.0 linux-arm64 pending: https://example.com/linux-arm64 answered HTTP 503
  12582912 of 1073741824 bytes used
```

Until the seed advertises the service, read the document at its address.
