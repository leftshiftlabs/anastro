---
title: Teams and access
description: Orgs, projects and roles, inviting people, sign-in credentials, service accounts and the audit log.
sidebar:
  order: 6
---

Access in Anastro comes from two levels of membership: an **org** holds people, projects and
integrations (model accounts, GitHub, 1Password, MCP servers), and a **project** holds threads and
machines. This page covers who can do what, and how to bring people and automation in.

## Orgs

Everyone gets a **personal org** of their own when their account is created; only they are in it.
To work with others, create a shared org, which you own:

```sh
anastroctl org create acme
anastroctl org list                  # your orgs and your role in each
anastroctl --org acme org member list # who's in it
```

The sidebar's org menu lets you create an org and switch between your orgs.
**Settings → General** under the org name manages its name and membership actions.
`anastroctl` picks the org as [The CLI](/using/cli/#pick-an-org) describes. You can rename or
delete an org you manage (`org rename`, `org delete`), and leave any org (`org leave`), as long as
it keeps an owner.

## Roles

| Org role | Can |
|---|---|
| `owner` | Everything in the org, including making other owners |
| `admin` | Manage members, invites, service accounts and projects; link model accounts, MCP servers and 1Password |
| `member` | Create projects; use the projects they're in |
| `viewer` | Read the projects they're in |

| Project role | Can |
|---|---|
| `owner` | Manage members and settings; add "always allow" rules; delete the project |
| `editor` | Start and steer threads, approve, roll back and fork, use machines and terminals |
| `viewer` | Read threads, diffs, logs and files; no steering, terminals or approvals |

Org owners and admins act as owners of every project in their org, without being members.

## Projects

Any org member can create a project and becomes its owner: **New project** in the sidebar, or

```sh
anastroctl project create api
anastroctl project member --project api add alice --role editor
anastroctl project member --project api set-role alice viewer
anastroctl project member --project api remove alice
```

A project's members must be members of its org. Removing someone from the org removes them from its
projects.

In the web UI, a project's members are under **Members** in its settings (its menu in the sidebar →
**Project settings**), where owners add org members, change roles and remove people.

## Invite people

Org owners and admins invite by email, from **Settings → Members → Invites** or the CLI:

```sh
anastroctl org invite create alice@example.com --role member --project api --project-role editor
anastroctl org invite list           # pending ones
anastroctl org invite delete <id>
```

An invite is a single-use link, valid for 7 days. Anastro doesn't send email: copy the link and
send it yourself. Whoever redeems it (`anastroctl login --enroll <link>`, or the desktop and phone
apps) signs in that device and joins the org (and the project, if you named one, as an `editor` by
default). Only owners can invite owners.

To add someone who already has an account, use `anastroctl org member add <user> --role member`.

## Your devices

| Credential | Add | Manage |
|---|---|---|
| Devices running `anastroctl` | `anastroctl login`, or a link ([The CLI](/using/cli/#sign-in-this-device)) | `anastroctl account device list`, `revoke <device>` |

Approving a device and sending invites are sensitive: they work only from a device, never with an
API key.

## Recover an account

If you've lost every device, ask a cluster admin to issue a recovery link:

```sh
anastroctl org member recover <user>
```

Org ownership alone does not permit account recovery. The link is single-use and valid for
24 hours. Open it in the Anastro app, or with `anastroctl login --enroll '<link>'`: it signs that
device in as you, and your other devices stay as they were. A cluster admin who has lost everything recovers with the operator's
secrets bundle instead ([Running a cluster](/operate/overview/)).

## Disable a user

Cluster admins list everyone in the cluster, disable and enable people, and set cluster roles, in
**Ops → Users** or the CLI:

```sh
anastroctl users list                     # --disabled for only the disabled ones
anastroctl users disable alice
anastroctl users enable alice
anastroctl users set-role alice cluster:admin   # or cluster:operator, cluster:viewer, none
```

A disabled user keeps their history, memberships, devices and keys, but none of them authenticates:
open connections close and their threads pause. Enabling them brings their devices back, but not
the API keys and tokens they had: they make new keys. Their paused threads wait for someone to
resume them. You can't disable yourself, and the cluster
always keeps one enabled cluster admin. Disabling, enabling and role changes are sensitive: they work
only from a device.

## Service accounts

A service account is a non-human member for automation, such as CI. It belongs to the org with an
org role, or to one project with a project role:

```sh
anastroctl org service-account create ci --project api --role editor
anastroctl account key create --service-account ci --sa-project api --ttl 30d --name github-actions
anastroctl org service-account revoke-keys ci --project api       # every key it was given so far
anastroctl org service-account delete ci --project api
```

Whoever manages it gives it API keys; a service account can't give itself one. Run `anastroctl`
with the key in `ANASTRO_KEY`. For keys of your own, see
[The CLI](/using/cli/#keys-for-scripts-and-ci).

## Agents act as you

A thread acts as the person who started it (or who [took it over](/using/threads/#take-over-a-thread)),
and a machine as its thread's person, or its owner when it's unattached. That decides which projects,
repositories and secrets they can use. They can never do more than that person, and never approve
their own calls, change membership or link accounts. If that person loses access to the project,
the thread pauses durably and its credentials are fenced. Restoring access does not silently
restart work; an authorized person resumes it.

## Audit log

Every change and every refused request by a signed-in person is recorded. Org owners and admins can
read the org's log:

```sh
anastroctl org audit --since 2026-11-01T00:00:00Z --until 2026-11-08T00:00:00Z
anastroctl org audit --user alice --action org.member.added
anastroctl org audit --acting-as alice --decision deny   # what agents did for alice, refused
anastroctl org audit --project api --limit 200
```

Cluster admins read the whole cluster's with the same filters, including changes to users and
cluster roles (`user.disabled`, `user.enabled`, `user.cluster_role_changed`):

```sh
anastroctl cluster audit --action user.disabled   # or just `anastroctl audit`
```

Each record says who acted and, when an agent acted for someone, who: a thread's requests are
recorded with the person it acts as, and a model's tool calls through `anastroctl mcp serve` with
your user and `via mcp`. In the web UI, **Ops → Audit** shows the same log, the org's for its
owners and admins and the whole cluster's for cluster admins, with the same filters.

## Next

- [Inference](/using/inference/): link the org's model accounts.
- The full design: [Users and authorization](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#18-users-and-authorization) in the spec.
