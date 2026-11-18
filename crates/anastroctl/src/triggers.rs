//! `anastroctl trigger`: a project's triggers (docs/board-automation.md §9):
//! schedules, webhooks and GitHub events that make a card, message a
//! thread or run a thread, acting as their creator.

use anastro_api_types::triggers::{
    FilterOp, GithubEvent, Trigger, TriggerAction, TriggerCreated, TriggerOn, TriggerRun,
    TriggerSecret, WebhookAuth,
};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::orgs::ProjectScope;
use crate::remote::Session;

#[derive(Args)]
pub struct TriggerArgs {
    #[command(flatten)]
    project: ProjectScope,
    /// Print the API's answer as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: TriggerCmd,
}

#[derive(Subcommand)]
pub enum TriggerCmd {
    /// The project's triggers.
    #[command(alias = "ls")]
    List,
    /// A trigger, and where to send its webhook.
    #[command(alias = "get")]
    Show {
        trigger: String,
    },
    /// Make a trigger, acting as you: what fires it, and what it does.
    Create {
        name: String,
        #[command(flatten)]
        spec: Spec,
    },
    /// Change a trigger: flags for what fires it or what it does replace that part.
    Edit {
        trigger: String,
        #[arg(long)]
        rename: Option<String>,
        /// Make its threads act as you from now on (recorded).
        #[arg(long)]
        take_over: bool,
        #[command(flatten)]
        spec: Spec,
    },
    Enable {
        trigger: String,
    },
    Disable {
        trigger: String,
    },
    /// Fire it now, with a test body for a webhook (JSON, or @file).
    Run {
        trigger: String,
        #[arg(long)]
        body: Option<String>,
    },
    /// Its runs of the last 30 days.
    Runs {
        trigger: String,
    },
    /// Give a webhook trigger a new secret, shown once.
    Secret {
        trigger: String,
    },
    #[command(alias = "delete")]
    Rm {
        trigger: String,
    },
}

#[derive(Args, Default)]
pub struct Spec {
    /// A cron expression (`0 9 * * 1-5`) or `every 15m`.
    #[arg(long, group = "on")]
    schedule: Option<String>,
    /// An IANA time zone for the schedule (UTC by default).
    #[arg(long)]
    tz: Option<String>,
    /// Fired by `POST https://<hooks hostname>/hooks/triggers/{id}`.
    #[arg(long, group = "on")]
    webhook: bool,
    /// Senders sign the body (`sha256=<hex>`) instead of sending the secret.
    #[arg(long)]
    hmac: bool,
    /// The header with the secret or signature.
    #[arg(long)]
    header: Option<String>,
    /// A body path holding a delivery ID, to drop repeats.
    #[arg(long)]
    delivery: Option<String>,
    /// Body conditions: `path=value`, `path!=value`, `path~value` (contains),
    /// `path=a|b` (one of), `path?` (exists). Values are JSON or text.
    #[arg(long = "filter")]
    filters: Vec<String>,
    /// A GitHub event on the project's repositories.
    #[arg(long, value_enum, group = "on")]
    github: Option<Event>,
    /// One repository (`owner/name`); all of the project's otherwise.
    #[arg(long)]
    repo: Option<String>,
    /// Pull requests into this base branch.
    #[arg(long)]
    base: Option<String>,
    /// Pull requests with all these labels.
    #[arg(long = "label")]
    labels: Vec<String>,
    /// By this GitHub login.
    #[arg(long)]
    author: Option<String>,
    /// Draft pull requests too.
    #[arg(long)]
    drafts: bool,
    /// For check-failed: only these checks.
    #[arg(long = "check")]
    checks: Vec<String>,
    /// For push: branches matching this (`*` any characters).
    #[arg(long)]
    branch: Option<String>,

    /// Make a card: `BOARD` or `BOARD/COLUMN` (the first column by default).
    #[arg(long, group = "action")]
    card: Option<String>,
    /// Message a thread (its ID), or `pr` for the pull request's thread.
    #[arg(long, group = "action")]
    message: Option<String>,
    /// Run a thread off the board.
    #[arg(long, group = "action")]
    run: bool,
    /// A template: `{{github.pr.title}}`, `{{webhook.body.x}}`, …
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    description: Option<String>,
    #[arg(long)]
    prompt: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    effort: Option<String>,
    /// For a run's thread (supervised by default).
    #[arg(long, value_enum)]
    access: Option<crate::boards::Access>,
    /// Runs at once; firings past it are skipped (1 by default).
    #[arg(long)]
    max_running: Option<i32>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Event {
    PullRequestOpened,
    CheckFailed,
    ReviewComment,
    Push,
}

/// `path=value` and the rest.
fn filter(s: &str) -> anyhow::Result<Value> {
    let value =
        |v: &str| serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.to_owned()));
    if let Some(path) = s.strip_suffix('?') {
        return Ok(json!({ "path": path, "op": "exists" }));
    }
    if let Some((path, v)) = s.split_once("!=") {
        return Ok(json!({ "path": path, "op": "ne", "value": value(v) }));
    }
    if let Some((path, v)) = s.split_once('~') {
        return Ok(json!({ "path": path, "op": "contains", "value": value(v) }));
    }
    if let Some((path, v)) = s.split_once('=') {
        if v.contains('|') {
            let any: Vec<Value> = v.split('|').map(value).collect();
            return Ok(json!({ "path": path, "op": "in", "value": any }));
        }
        return Ok(json!({ "path": path, "op": "eq", "value": value(v) }));
    }
    bail!("a filter is path=value, path!=value, path~value, path=a|b or path?")
}

impl Spec {
    fn on(&self) -> anyhow::Result<Option<Value>> {
        if let Some(s) = &self.schedule {
            return Ok(Some(strip_nulls(
                json!({ "kind": "schedule", "schedule": s, "tz": self.tz }),
            )));
        }
        if self.webhook {
            let filters = self
                .filters
                .iter()
                .map(|f| filter(f))
                .collect::<anyhow::Result<Vec<_>>>()?;
            return Ok(Some(strip_nulls(json!({
                "kind": "webhook",
                "auth": if self.hmac { "hmac" } else { "secret" },
                "header": self.header, "delivery": self.delivery, "filters": filters,
            }))));
        }
        if let Some(e) = self.github {
            let event = match e {
                Event::PullRequestOpened => "pull_request_opened",
                Event::CheckFailed => "check_failed",
                Event::ReviewComment => "review_comment",
                Event::Push => "push",
            };
            return Ok(Some(strip_nulls(json!({
                "kind": "github", "event": event, "repo": self.repo, "base": self.base,
                "labels": self.labels, "author": self.author, "drafts": self.drafts,
                "checks": self.checks, "branch": self.branch,
            }))));
        }
        Ok(None)
    }

    fn action(&self) -> anyhow::Result<Option<Value>> {
        let need = |v: &Option<String>, what: &str| {
            v.clone().with_context(|| format!("--{what} is needed"))
        };
        if let Some(card) = &self.card {
            let (board, column) = match card.split_once('/') {
                Some((b, c)) => (b, Some(c)),
                None => (card.as_str(), None),
            };
            return Ok(Some(strip_nulls(json!({
                "kind": "card", "board": board, "column": column,
                "title": need(&self.title, "title")?,
                "description": self.description.clone().unwrap_or_default(),
            }))));
        }
        if let Some(to) = &self.message {
            let prompt = need(&self.prompt, "prompt")?;
            return Ok(Some(if to == "pr" {
                json!({ "kind": "message", "pull_request_thread": true, "prompt": prompt })
            } else {
                let thread: Uuid = to
                    .parse()
                    .context("--message takes a thread's ID, or `pr`")?;
                json!({ "kind": "message", "thread": thread, "prompt": prompt })
            }));
        }
        if self.run {
            return Ok(Some(strip_nulls(json!({
                "kind": "run", "title": need(&self.title, "title")?, "prompt": need(&self.prompt, "prompt")?,
                "model": self.model, "effort": self.effort,
                "access": self.access.map(|a| match a {
                    crate::boards::Access::Full => "full",
                    crate::boards::Access::Supervised => "supervised",
                }),
            }))));
        }
        Ok(None)
    }
}

fn strip_nulls(mut v: Value) -> Value {
    if let Value::Object(m) = &mut v {
        m.retain(|_, x| !x.is_null() && x != &json!([]));
    }
    v
}

fn print_json<T: serde::Serialize>(v: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn on_text(on: &TriggerOn) -> String {
    match on {
        TriggerOn::Schedule { schedule, tz } => match tz {
            Some(tz) => format!("schedule {schedule} ({tz})"),
            None => format!("schedule {schedule}"),
        },
        TriggerOn::Webhook { auth, filters, .. } => {
            let mut s = match auth {
                WebhookAuth::Secret => "webhook".to_owned(),
                WebhookAuth::Hmac => "webhook (hmac)".to_owned(),
            };
            for f in filters {
                let op = match f.op {
                    FilterOp::Eq => "=",
                    FilterOp::Ne => "!=",
                    FilterOp::In => " in ",
                    FilterOp::Exists => "?",
                    FilterOp::Contains => "~",
                };
                let v = f.value.as_ref().map(Value::to_string).unwrap_or_default();
                s.push_str(&format!(" {}{op}{v}", f.path));
            }
            s
        }
        TriggerOn::Github {
            event,
            repo,
            base,
            labels,
            branch,
            ..
        } => {
            let mut s = format!(
                "github {}",
                match event {
                    GithubEvent::PullRequestOpened => "pull-request-opened",
                    GithubEvent::CheckFailed => "check-failed",
                    GithubEvent::ReviewComment => "review-comment",
                    GithubEvent::Push => "push",
                }
            );
            if let Some(r) = repo {
                s.push_str(&format!(" on {r}"));
            }
            if let Some(b) = base {
                s.push_str(&format!(" into {b}"));
            }
            if let Some(b) = branch {
                s.push_str(&format!(" to {b}"));
            }
            if !labels.is_empty() {
                s.push_str(&format!(" [{}]", labels.join(", ")));
            }
            s
        }
    }
}

fn action_text(a: &TriggerAction) -> String {
    match a {
        TriggerAction::Card {
            board,
            column,
            title,
            ..
        } => match column {
            Some(c) => format!("card on {board}/{c}: {title}"),
            None => format!("card on {board}: {title}"),
        },
        TriggerAction::Message {
            thread: Some(t), ..
        } => format!("message thread {t}"),
        TriggerAction::Message { .. } => "message the pull request's thread".into(),
        TriggerAction::Run { title, .. } => format!("run a thread: {title}"),
    }
}

fn print_trigger(t: &Trigger) {
    let mut tags = Vec::new();
    if !t.enabled {
        tags.push("off".to_owned());
    }
    if let Some(n) = t.next_at {
        tags.push(format!("next {n}"));
    }
    if let Some(by) = &t.created_by {
        tags.push(format!("as {by}"));
    }
    println!(
        "{}  {}  {} → {}  {}",
        t.id,
        t.name,
        on_text(&t.on),
        action_text(&t.action),
        tags.join(", ")
    );
    if let Some(u) = &t.url {
        println!("  POST {u}");
    }
}

pub async fn run(session: &Session, org: Option<&str>, args: TriggerArgs) -> anyhow::Result<()> {
    let project = crate::orgs::project_id(session, org, args.project.name(session)?).await?;
    let base = format!("/v1/projects/{project}/triggers");
    let json_out = args.json;
    // The trigger's ID, by its ID or name.
    let id = |key: String| {
        let base = base.clone();
        async move {
            if let Ok(id) = key.parse::<Uuid>() {
                return anyhow::Ok(id);
            }
            let list: Vec<Trigger> = session.call(None, Method::GET, &base, None).await?;
            list.iter()
                .find(|t| t.name == key)
                .map(|t| t.id)
                .with_context(|| format!("no trigger {key:?} in the project"))
        }
    };
    let show = |t: &Trigger| {
        if json_out {
            print_json(t)
        } else {
            print_trigger(t);
            Ok(())
        }
    };
    let created = |c: &TriggerCreated| {
        if json_out {
            return print_json(c);
        }
        print_trigger(&c.trigger);
        if let Some(s) = &c.secret {
            println!("  secret (shown this once): {s}");
        }
        Ok(())
    };
    match args.cmd {
        TriggerCmd::List => {
            let list: Vec<Trigger> = session.call(None, Method::GET, &base, None).await?;
            if json_out {
                return print_json(&list);
            }
            for t in &list {
                print_trigger(t);
            }
        }
        TriggerCmd::Show { trigger } => {
            let id = id(trigger).await?;
            let t: Trigger = session
                .call(None, Method::GET, &format!("{base}/{id}"), None)
                .await?;
            show(&t)?;
        }
        TriggerCmd::Create { name, spec } => {
            let on = spec
                .on()?
                .context("what fires it? --schedule, --webhook or --github")?;
            let action = spec
                .action()?
                .context("what does it do? --card, --message or --run")?;
            let body = strip_nulls(json!({
                "name": name, "on": on, "action": action, "max_running": spec.max_running,
            }));
            let c: TriggerCreated = session.call(None, Method::POST, &base, Some(&body)).await?;
            created(&c)?;
        }
        TriggerCmd::Edit {
            trigger,
            rename,
            take_over,
            spec,
        } => {
            let id = id(trigger).await?;
            let body = strip_nulls(json!({
                "name": rename, "on": spec.on()?, "action": spec.action()?,
                "max_running": spec.max_running, "take_over": take_over,
            }));
            let c: TriggerCreated = session
                .call(None, Method::PATCH, &format!("{base}/{id}"), Some(&body))
                .await?;
            created(&c)?;
        }
        TriggerCmd::Enable { trigger } => {
            let id = id(trigger).await?;
            let c: TriggerCreated = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("{base}/{id}"),
                    Some(&json!({ "enabled": true })),
                )
                .await?;
            created(&c)?;
        }
        TriggerCmd::Disable { trigger } => {
            let id = id(trigger).await?;
            let c: TriggerCreated = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("{base}/{id}"),
                    Some(&json!({ "enabled": false })),
                )
                .await?;
            created(&c)?;
        }
        TriggerCmd::Run { trigger, body } => {
            let id = id(trigger).await?;
            let body: Option<Value> = match body {
                Some(b) => {
                    let text = match b.strip_prefix('@') {
                        Some(path) => std::fs::read_to_string(path)
                            .with_context(|| format!("reading {path}"))?,
                        None => b,
                    };
                    Some(serde_json::from_str(&text).context("--body is JSON")?)
                }
                None => None,
            };
            let r: TriggerRun = session
                .call(
                    None,
                    Method::POST,
                    &format!("{base}/{id}/run"),
                    Some(&strip_nulls(json!({ "body": body }))),
                )
                .await?;
            if json_out {
                return print_json(&r);
            }
            print_run(&r);
        }
        TriggerCmd::Runs { trigger } => {
            let id = id(trigger).await?;
            let runs: Vec<TriggerRun> = session
                .call(None, Method::GET, &format!("{base}/{id}/runs"), None)
                .await?;
            if json_out {
                return print_json(&runs);
            }
            for r in &runs {
                print_run(r);
            }
        }
        TriggerCmd::Secret { trigger } => {
            let id = id(trigger).await?;
            let s: TriggerSecret = session
                .call(None, Method::POST, &format!("{base}/{id}/secret"), None)
                .await?;
            if json_out {
                return print_json(&s);
            }
            println!("secret (shown this once): {}", s.secret);
        }
        TriggerCmd::Rm { trigger } => {
            let id = id(trigger.clone()).await?;
            let _: () = session
                .call(None, Method::DELETE, &format!("{base}/{id}"), None)
                .await?;
            println!("removed {trigger}");
        }
    }
    Ok(())
}

fn print_run(r: &TriggerRun) {
    let outcome = serde_json::to_value(r.outcome)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let mut line = format!("{}  {}  {outcome}", r.at, r.fired_by);
    if let Some(c) = r.card {
        line.push_str(&format!("  card {c}"));
    }
    if let Some(t) = r.thread {
        line.push_str(&format!("  thread {t}"));
    }
    if let Some(e) = &r.error {
        line.push_str(&format!("  {e}"));
    }
    println!("{line}");
}

#[cfg(test)]
mod tests {
    use super::filter;
    use serde_json::json;

    #[test]
    fn filters_parse() {
        assert_eq!(
            filter("action=opened").unwrap(),
            json!({"path": "action", "op": "eq", "value": "opened"})
        );
        assert_eq!(
            filter("n!=3").unwrap(),
            json!({"path": "n", "op": "ne", "value": 3})
        );
        assert_eq!(
            filter("labels~bug").unwrap(),
            json!({"path": "labels", "op": "contains", "value": "bug"})
        );
        assert_eq!(
            filter("a=x|y").unwrap(),
            json!({"path": "a", "op": "in", "value": ["x", "y"]})
        );
        assert_eq!(
            filter("pr.id?").unwrap(),
            json!({"path": "pr.id", "op": "exists"})
        );
        assert!(filter("nothing").is_err());
    }
}
