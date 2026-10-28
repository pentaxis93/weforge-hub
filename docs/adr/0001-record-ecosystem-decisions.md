# 1. Record ecosystem decisions

Date: 2026-10-26

## Status

Superseded by weforge-commons ADR 0001 on 2026-10-27. That repository (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) is public; the decision it records is that ecosystem decisions live there, and this directory holds weforge's own decisions from ADR 0003 on. See weforge-commons ADR 0006.

## Context

WeForge is several repositories: this one, which holds the `weforge` command
and the seed's programs; the infrastructure repository that declares every
machine; the Method; and the agent services, each in a repository of its own.
Some decisions bind all of them at once: how a service reaches its machine,
what every repository must do before a change merges, which conventions a new
repository inherits. Each repository records its own decisions, and the Method
keeps its own ADR series, but a decision that reaches across repositories has
had no home. When its reason is written nowhere, a later change in any one
repository can undo it without anyone deciding to.

Michael Nygard's Architecture Decision Records (2011) are the established
open-source form, and WeForge Method already records its decisions in it: a
title, status, context, decision and consequences, with the date that
adr-tools adds, and rejected alternatives in the context where a reader
tempted to reopen the decision will look.

## Decision

Decisions that bind more than one WeForge repository are recorded as ADRs in
`docs/adr/` of this repository, in Nygard's format. A decision belongs here
when a change in any WeForge repository could contradict it: a rule every
repository follows, a contract between repositories, or a choice about how
WeForge's services are built, deployed or operated as a whole. A decision
contained in one repository stays in that repository.

Files are named `NNNN-kebab-title.md`, numbered in sequence and never reused.
A superseded record stays, marked superseded, with a link to the record that
replaces it.

## Consequences

A repository that makes a choice touching an ecosystem rule cites the record,
and a design that departs from one proposes a new record first. The Method's
own ADR series continues for decisions about the Method.
