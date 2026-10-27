# 2. A service follows its trunk when four tests hold

Date: 2026-10-26

## Status

Moved to weforge-ecosystem ADR 0002 (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`, a private repository) on 2026-10-27, still in force. The text stays here because weforge is public and the rule is one outsiders may read; the moved copy is the record.

## Context

Every program a WeForge machine runs arrives in one of two ways. Either the
infrastructure repository pins it to a commit or package version and it
reaches the machine by a reviewed deploy, or it updates itself. Before this
record, the only programs that updated themselves were the coding-agent
harnesses, which change near-daily through their own updaters; everything
else, including WeForge's own services, was pinned.

For a service that changes every few days, the pin has a cost: a change
merged and reviewed in the service's own repository is not live until someone
bumps the pin and deploys. Each bump is a commit and a review in a second
repository for a change already reviewed in its own, and a restart of the
machine that runs it.
A nightly agent service such as the Gazette is designed to be upgraded
constantly, and more such services are coming. A pin keeps each of them on a
stale build between deploys, and a scheduled upgrade per service would grow
into a fleet of timers nobody wants to reason about.

Pinning was adopted for a reason that still stands for part of the fleet. A
pin makes what is running known from a reviewed commit and reproducible by
Nix, and a reviewed deploy is a gate a human can hold. The question is where
that reason applies and where it does not. The line cannot be drawn by what a
service does for its users, such as "agent services follow, request-serving
services pin"; the established sources draw it elsewhere, and agree on these
points:

- Pin what you do not own or cannot test yourself, and admit its changes by
  reviewed, automated bumps (Ford, Parsons, Kua and Sadalage, *Building
  Evolutionary Architectures*, "Remove Needless Variability" and "Mitigate
  External Change"; Renovate's dependency-pinning guidance).
- Following the trunk is for the deployable you build and test yourself, and
  is sound only when every commit on it is validated by automated means before
  it becomes a build (Newman, *Building Microservices*, "Continuous Delivery
  Versus Continuous Deployment"; DORA's continuous delivery and trunk-based
  development capabilities; Google SRE, "Release Engineering").
- Frequency is safe only with small, reversible changes and cheap rollback
  (DORA; AWS Well-Architected OPS05-BP09).
- Things with many consumers or one-way state get the slower treatment
  (Renovate's applications-versus-libraries rule; Cargo's note that a lockfile
  binds only the application).
- The machine adopts a change at a moment of the service's choosing, keeping
  the previous version for atomic rollback (Fedora CoreOS and Zincati update
  strategies; Talos upgrades).
- A human gate between a green build and production must be a business
  reason, never a stand-in for missing tests (Humble and Farley, *Continuous
  Delivery*; Fowler, "ContinuousDelivery").
- Deferred upgrades compound into systems nobody dares touch, and the cure is
  doing the painful thing more often until it is routine (Hohpe, *The Software
  Architect Elevator*, "If It Hurts, Do It More Often").

They disagree in one place. Some Google teams deploy every build that passes
its tests; Argo CD advises pinning production to a tag or commit, and Debian
runs a frozen stable release. The difference that matters here is whether
every commit on the branch was validated before it got there, which is the
first test below.

## Decision

A component follows its repository's trunk automatically when all four of
these hold. Otherwise it is pinned and moved by a reviewed change, unless it
is third-party software whose vendor's own updater is its validated channel;
such software updates through that updater.

1. **Owned and validated.** WeForge owns the repository, and every commit on
   its trunk passed the repository's automated checks before it became a
   build.
2. **The deployable itself.** Nothing else consumes it by version: no other
   program links it, calls a versioned interface of it or requires a
   particular version of it.
3. **Adopted atomically, reversibly, on the service's own clock.** A new build
   is installed beside the running one and switched in one step at a point the
   service chooses, where it has nothing in flight; the last good build is
   kept; no one-way data migration rides along.
4. **Failure visible and self-limiting.** A build that fails or a run that
   breaks is reported where the machine's other failures are, and further
   adoption halts until it is fixed.

Applied when this record was accepted: the Gazette, built from its
`gazette-works` repository, passes all four and follows. NixOS, the Radicle
node, the coding-agent harnesses and the Rust toolchain fail the first test.
The harnesses update through their vendors' own updaters; the rest stay
pinned and are bumped by review. The Radicle node serves the seed's requests,
but it stays pinned because it is not WeForge's code, not because it serves
requests. A
WeForge-owned service that serves requests, such as the Explorer, follows
once its repository runs checks before merge and it has an atomic switch.

The environment a service runs in (the machine, its system services and its
tools) is declared and pinned by the infrastructure repository, apart from
tools that update through their vendor's own updater. Only the service's own
code follows.

## Consequences

A repository whose service follows must run its checks before merge and keep
its trunk releasable; a merge is a deploy. The infrastructure repository
declares which services follow and how each is built and adopted, and needs
no change when one of them ships. A service that wants to follow but fails a
test is changed until it passes, for example by adding the checks or the
atomic switch, rather than being exempted. A later design that pins a service
passing all four tests departs from this record and proposes a new one.
