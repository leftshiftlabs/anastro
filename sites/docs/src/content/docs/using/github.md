---
title: GitHub
description: Install the cluster's GitHub App for your org, give projects repositories, and work with pull requests from threads.
sidebar:
  order: 8
---

Machines reach GitHub through one **GitHub App** per cluster. Your org installs it on its GitHub
accounts, each project picks the repositories it uses, and machines get a token for one repository
at a time, minted when git asks and gone within the hour. No long-lived GitHub credential is ever in
a machine.

All of it is in the web UI under **Settings → GitHub**, and in `anastroctl github`.

## Register the app

A cluster admin does this once. In **Settings → GitHub**, **Create GitHub App** opens GitHub with
the app filled in (contents and pull requests read and write; checks, statuses and metadata read).
Name it, optionally pick the GitHub organization that owns it, confirm on GitHub, and you're sent
back with the app registered. From a terminal:

```sh
anastroctl github app create [--github-org acme] [--administration]
anastroctl github app status
```

An app you made by hand on GitHub works too: **Use an existing app** (or
`anastroctl github app import`) takes its ID and private key, and for account links and webhooks
its client ID, client secret and webhook secret. Give it the callback URL the dialog shows.

To replace an app, including one you already deleted on GitHub, a cluster admin clicks **Remove**
beside the app in **Settings → GitHub**, or runs:

```sh
anastroctl github app remove --yes
```

This clears the app from Anastro, including its installations, project repository connections,
linked GitHub accounts and saved tokens. You can then create or import another app. Removing it
from Anastro does not delete the app or repositories on GitHub. After replacing it, install the
new app for each org, add its repositories to projects, and link your account again.

## Install the app for your org

In **Settings → GitHub**, an org owner or admin clicks **Install on GitHub**, picks the organization
or account and its repositories, and GitHub sends them back with the installation linked to the
org. Or from a terminal:

```sh
anastroctl github installation add
```

It prints the app's install link. On GitHub, pick the organization or account and the repositories;
GitHub then sends you back and the installation is linked to your org.

```sh
anastroctl github installation list         # the org's installations
anastroctl github installation unlink <installation> # the org's projects lose its repositories
```

GitHub sends you back to the cluster's public address, or to the web UI when the app was created
from it. When it can't (no public address, and the app was made with `anastroctl`), a cluster admin
links the installation: **Settings → GitHub** lists installations no org has, each with a
**Link to** button, or `anastroctl github installation link <installation>`.

## Give a project its repositories

A project owner picks repositories from the org's installations, read-only or read-write, under
**Repositories** in **Settings → GitHub**, or:

```sh
anastroctl project repo --project api add acme/api --write
anastroctl project repo --project api add acme/docs
anastroctl project repo --project api                  # list them
anastroctl project repo --project api remove acme/docs # revokes the tokens minted for it
```

## Use git in a machine

Clone and push over HTTPS as you would anywhere; git asks Anastro for a token:

```sh
git clone https://github.com/acme/api
git push origin anastro/fix-auth-test
```

- Each token is for one repository and lasts at most an hour. It's never written into the
  workspace, so it isn't in any snapshot, rollback or fork.
- It can write when the project grants the repository read-write and the person the machine acts
  for is an editor there; a viewer gets read access. A repository the project doesn't have gets
  nothing.
- Every token minted is recorded in the audit log, with the machine, thread and person. Removing the
  repository from the project, or the person from it, revokes the tokens already minted.

:::caution
A token that can push can push to any branch, including the default one. Protect default branches
with a GitHub ruleset that lets the app push only under your branch prefix.
:::

:::note[Not yet]
The `gh` CLI in machines.
:::

## Link your GitHub account

Linking is optional but recommended. **Link GitHub account** in **Settings → Account**, or:

```sh
anastroctl github account link      # opens GitHub in a browser on this computer
anastroctl github account status    # the linked account and the email commits use
anastroctl github account email     # the emails commits can use, the current one marked
anastroctl github account email you@example.com   # use one of your verified GitHub emails
anastroctl github account email --noreply         # back to the no-reply address
anastroctl github account unlink
```

With your account linked, commits from your threads' machines carry your GitHub name and its
no-reply email, or one of your verified GitHub emails if you pick one (in **Settings → Account**
or with `github user email`), and pull request actions from the UI are done as you, with your own GitHub permissions. If
your operator turned on checking each person's own access, machines acting for you get only what
your GitHub account can reach.

## Commit identity and branches

The org's git settings decide who commits appear to come from. Org owners and admins change them
under **Commit identity and branches** in **Settings → GitHub**, or:

```sh
anastroctl org git          # show them
anastroctl org git --author user --committer bot --branch-prefix anastro/
anastroctl org git --trailer 'Co-authored-by: {user.name} <{user.github_email}>'
```

| Setting | Default | Options |
|---|---|---|
| `--author` | `user`: the person the machine acts for (their linked GitHub name and email), else the app's bot | `bot`, `fixed` (with `--author-name`, `--author-email`) |
| `--committer` | `bot` | `author` |
| `--branch-prefix` | `anastro/` | Any prefix |
| `--trailer` | None | Templates; `--no-trailers` clears them |

Machines get these as environment variables in every command and terminal: `GIT_AUTHOR_NAME`,
`GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`, `ANASTRO_GIT_BRANCH_PREFIX` and
`ANASTRO_GIT_TRAILERS`.

:::note[Not yet]
Nothing enforces the branch prefix or adds the trailers yet; they're there for the agent and your
scripts to use. Commits verified by GitHub (made through GitHub's API) aren't built either.
:::

## Pull requests on a thread

A thread's pull requests are the ones linked to it. A pull request is linked when:

- you link it in the right panel's **Linked pull requests** tab, by URL, `owner/name#12`, or `#12`
  when the project has one repository;
- the agent opens it with `pull_request_open`, from a branch it pushed (it asks first in supervised
  mode);
- the agent links one it opened another way.

Nothing is linked from pushes alone. The **Pull request** tab for each one has:

| Section | What's there |
|---|---|
| **Summary** | The description, checks, and a review form: **Comment**, **Approve** or **Request changes** |
| **Guide** | The agent's review guide, in reading order; **Write guide** asks the agent for one |
| **Timeline** | Commits, reviews and comments, each with **Add to chat** |
| **Code** | The changed files, with a **Viewed** tick when your GitHub account is linked |

Its main action is **Merge** (with the repository's merge methods), **Ready for review** for a draft,
or **Reopen**; **Close** and the rest are under **⋯**. The tab says who you'll act as: you, when your
GitHub account is linked, otherwise the app's bot, where the project has the repository read-write.
Editors can act; viewers can read.

:::note[Not yet]
Pull request status pushed from GitHub's webhooks
(the tabs read GitHub every minute while open), and inline review comments.
:::

## Next

- [Secrets](/using/secrets/): the other thing machines get from the project.
- The full design: [Git access and secrets](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#19-git-access-and-secrets) in the spec.
