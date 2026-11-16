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
send it yourself. Whoever opens it registers a passkey, or signs in with one of the cluster's
identity providers, and joins the org (and the project, if you named one, as an `editor` by
default). Only owners can invite owners.

To add someone who already has an account, use `anastroctl org member add <user> --role member`.
If your operator set up an identity provider with automatic sign-up, people from its allowed
domains can also join without an invite.

## Your sign-in credentials

| Credential | Add | Manage |
|---|---|---|
| Passkeys | **Settings → Account → Passkeys → Add a passkey** | `anastroctl account passkey list`, `rename <id> <name>`, `delete <id>` |
| Identity provider accounts | **Settings → Account → Sign-in identities → Link** *provider* | `anastroctl account identity list`, `unlink <id>` |
| Devices running `anastroctl` | `anastroctl login`, or a link ([The CLI](/using/cli/#sign-in-this-device)) | `anastroctl account device list`, `revoke <device>` |
| Browser sessions | Signing in | **Settings → Devices & sessions**, `anastroctl account session list`, `revoke <id>` |

Removing a passkey, unlinking an identity, approving a device and sending invites are sensitive:
they ask you to confirm with a passkey or your identity provider if you haven't in the last few
minutes.

## Recover an account

If you've lost every device, ask a cluster admin to issue a recovery link:

```sh
anastroctl org member recover <user>
```

Org ownership alone does not permit account recovery. The link is single-use and valid for
24 hours. Open it in the Anastro app, or with `anastroctl login --enroll '<link>'`: it signs that
device in as you, and your other devices stay as they were. A cluster admin who has lost everything recovers with the operator's
secrets bundle instead ([Running a cluster](/operate/overview/)).

## Service accounts

A service account is a non-human member for automation, such as CI. It belongs to the org with an
org role, or to one project with a project role:

```sh
anastroctl org service-account create ci --project api --role editor
anastroctl org service-account token ci --project api --ttl 1h       # up to 24h, printed once
anastroctl account token create --service-account ci --sa-project api --ttl 30d --name github-actions
anastroctl org service-account revoke-tokens ci --project api
anastroctl org service-account delete ci --project api
```

Whoever manages it issues its tokens; a service account can't mint its own. Send either kind as
`Authorization: Bearer <token>` to the cluster's HTTPS API. For tokens of your own, see
[The CLI](/using/cli/#tokens-for-scripts-and-ci).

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
anastroctl org audit --since 2026-11-01T00:00:00Z
anastroctl org audit --user alice --action org.member.added
anastroctl org audit --project api --limit 200
```

:::note[Not yet]
The audit log in the web UI.
:::

## Next

- [Inference](/using/inference/): link the org's model accounts.
- The full design: [Users and authorization](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#18-users-and-authorization) in the spec.
