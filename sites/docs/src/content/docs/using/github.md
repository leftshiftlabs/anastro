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

The app and its installations are in the web UI under **Settings → GitHub**, and each project's
repositories are in its own settings; both are also in `anastroctl apps github` and `anastroctl project repo`.

## Register the app

A cluster admin does this once. In **Settings → GitHub**, **Create GitHub App** opens GitHub with
the app filled in (contents and pull requests read and write; checks, statuses and metadata read).
Name it, optionally pick the GitHub organization that owns it, confirm on GitHub, and you're sent
back with the app registered. From a terminal:

```sh
anastroctl apps github setup create [--github-org acme] [--administration]
anastroctl apps github setup status
```

An app you made by hand on GitHub works too: **Use an existing app** (or
`anastroctl apps github setup import`) takes its ID and private key, and for account links and webhooks
its client ID, client secret and webhook secret. Give it the callback URL the dialog shows.

To replace an app, including one you already deleted on GitHub, a cluster admin clicks **Remove**
beside the app in **Settings → GitHub**, or runs:

```sh
anastroctl apps github setup remove --yes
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
anastroctl apps github installation add
```

It prints the app's install link. On GitHub, pick the organization or account and the repositories;
GitHub then sends you back and the installation is linked to your org.

```sh
anastroctl apps github installation list         # the org's installations
anastroctl apps github installation unlink <installation> # the org's projects lose its repositories
```

GitHub sends you back to the cluster's public address, or to the web UI when the app was created
from it. When it can't (no public address, and the app was made with `anastroctl`), a cluster admin
links the installation: **Settings → GitHub** lists installations no org has, each with a
**Link to** button, or `anastroctl apps github installation link <installation>`.

## Give a project its repositories

A project owner picks repositories from the org's installations, read-only or read-write. In the
web UI, open the project's menu in the sidebar, choose **Project settings**, and under
**Repositories** use **Add repository**: it lists what the org's installations cover. If a
repository is missing, add it to the installation on GitHub. Or:

```sh
anastroctl project repo --project api available          # what the installations cover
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
Without host prefix enforcement, a token that can push can push to any branch, including the default one. Protect default branches
with a GitHub ruleset that lets the app push only under your branch prefix.
:::

The `gh` CLI in provisioned Linux and macOS machines uses the same broker. Run it from a repository, set `GH_REPO`,
or pass `--repo owner/name`. It gets a short-lived installation token for that repository in its
process environment and acts as the app. It does not save login credentials to the workspace.

## Link your GitHub account

Linking is optional but recommended. **Link GitHub account** in **Settings → Account**, or:

```sh
anastroctl apps github account link      # opens GitHub in a browser on this computer
anastroctl apps github account status    # the linked account and the name and email commits use
anastroctl apps github account email     # the emails commits can use, the current one marked
anastroctl apps github account email you@example.com   # use one of your verified GitHub emails
anastroctl apps github account email --noreply         # back to the no-reply address
anastroctl apps github account name "Your Name"        # a commit name other than your GitHub profile's
anastroctl apps github account name --profile          # back to your GitHub profile's name
anastroctl apps github account unlink
```

With your account linked, commits from your threads' machines carry your GitHub name, or one you
choose, and its no-reply email, or one of your verified GitHub emails if you pick one (in
**Settings → Account**, or with `anastroctl apps github account name` and `anastroctl apps github account email`). Verified
commits are made by GitHub as your account, so they show your GitHub profile instead. Pull
request actions from the UI are done as you, with your own GitHub permissions. If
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

Create a branch with `git anastro-branch [slug]`; without a slug it uses the thread or machine ID.
Ordinary commits get the org's trailers from the guest's commit-message hook.

Stage files with `git add`, push the branch once, then use `git anastro-commit 'Message'` or the
Diff panel's **Commit** button. By default, this creates a commit through GitHub's signed API as
your linked account, or the app. It checks the remote head and synchronizes local HEAD while
preserving unstaged changes. GitHub controls the signed identity; the author and committer
settings above apply to ordinary local commits. The org can select unsigned commits instead.
The signed file API supports regular files; use unsigned Git commits for executable files,
symlinks, submodules, or mode changes.

Operators can enable `[git] enforce_branch_prefix = true`. The host rejects every push ref outside
the org prefix. Guest credentials then have read-only contents access, and write credentials stay
in the broker. The proxy accepts pushes up to 64 MiB per request.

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

Signed GitHub webhooks refresh open PR panels. They arrive on the
[Cloudflare Tunnel](/operate/networking/#cloudflare-tunnel)'s hooks hostname, which the app
created with the tunnel on registers for webhooks; without them, panels refresh once per minute.
With the tunnel on, linking your GitHub account also comes back through that hostname, from any
browser: `anastroctl apps github account link` and the apps pick the result up over iroh.
Existing GitHub Apps must also subscribe to pull request reviews, pull request review comments,
and issue comments in their webhook settings to refresh conversations as those events arrive.
In **Code**, select a line in the gutter and choose **Post on GitHub**. Replies are available in
**Timeline**. Each action shows the GitHub identity it uses.

Use **Set stack order** in **Linked pull requests** to record the merge order, bottom to top.
Link every layer first, and make each PR target the preceding layer's branch. Merge refuses a
layer until its dependency has merged, then retargets it to the preceding PR's base. Anastro does
not rebase or force-push stack branches. Agents use `pull_request_stack` and `pull_request_comment`;
publishing a comment asks for approval in supervised threads.

## Next

- [Secrets](/using/secrets/): the other thing machines get from the project.
- The full design: [Git access and secrets](https://github.com/leftshiftlabs/anastro/blob/main/docs/spec.md#19-git-access-and-secrets) in the spec.
