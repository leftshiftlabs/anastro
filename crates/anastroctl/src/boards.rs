//! `anastroctl board`: a project's boards (docs/boards.md): their columns
//! and steps, and cards moved through them.

use std::path::PathBuf;

use anastro_api_types::boards::{
    Board, BoardDetail, Card, CardChanged, Source, SourceFilter, StepState,
};
use anastro_api_types::threads::{ThreadStatus, WaitingOn};
use anastro_iroh_transport::Method;
use anyhow::{Context as _, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::orgs::ProjectScope;
use crate::remote::Session;

#[derive(Args)]
pub struct BoardArgs {
    #[command(flatten)]
    project: ProjectScope,
    /// Print the API's answer as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: BoardCmd,
}

#[derive(Subcommand)]
pub enum BoardCmd {
    /// The project's boards.
    #[command(alias = "ls")]
    List,
    /// Make a board, with a template's columns.
    Create {
        name: String,
        #[arg(long, value_enum, default_value = "simple")]
        template: Template,
    },
    /// A board's columns and their cards.
    #[command(alias = "get")]
    Show {
        board: String,
    },
    Rename {
        board: String,
        name: String,
    },
    /// Delete a board; its threads stay.
    #[command(alias = "delete")]
    Rm {
        board: String,
    },
    /// A board's columns and their steps.
    Column {
        #[command(subcommand)]
        cmd: ColumnCmd,
    },
    /// Cards: drafts and threads on a board.
    Card {
        #[command(subcommand)]
        cmd: CardCmd,
    },
    /// Sources: GitHub issues that become a board's cards.
    Source {
        #[command(subcommand)]
        cmd: SourceCmd,
    },
}

#[derive(Subcommand)]
pub enum SourceCmd {
    /// A board's sources, with when each last synced.
    #[command(alias = "ls")]
    List { board: String },
    /// Add a source: a repository's, or a Linear team's, open issues with all these labels.
    Add {
        board: String,
        /// `owner/name`, one of the project's repositories.
        #[arg(required_unless_present = "linear", conflicts_with = "linear")]
        repo: Option<String>,
        /// One of the project's Linear teams, by key or ID, instead.
        #[arg(long)]
        linear: Option<String>,
        #[arg(long, value_delimiter = ',')]
        labels: Vec<String>,
        /// A GitHub login, or a Linear assignee's email.
        #[arg(long)]
        assignee: Option<String>,
        /// Its number (GitHub).
        #[arg(long)]
        milestone: Option<u64>,
        /// Where its cards go; the first column by default.
        #[arg(long)]
        column: Option<String>,
        /// At most this many at work at once, in a column with a step (default 3).
        #[arg(long)]
        max_in_flight: Option<i32>,
        /// For the threads it starts (supervised by default).
        #[arg(long, value_enum)]
        access: Option<Access>,
    },
    /// Turn a source on or off, or change how many it runs at once.
    Edit {
        board: String,
        source: Uuid,
        #[arg(long)]
        enabled: Option<bool>,
        #[arg(long)]
        max_in_flight: Option<i32>,
    },
    /// Sync a source now.
    Sync { board: String, source: Uuid },
    /// Remove a source; its cards stay.
    #[command(alias = "delete")]
    Rm { board: String, source: Uuid },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Template {
    Simple,
    Pipeline,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Access {
    Full,
    Supervised,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Advance {
    Manual,
    WhenDone,
}

#[derive(Subcommand)]
pub enum ColumnCmd {
    /// Add a column, at the end unless `--position` says otherwise.
    Add {
        board: String,
        name: String,
        #[arg(long)]
        position: Option<i32>,
    },
    /// Rename or move a column, or set or remove its step.
    Edit {
        board: String,
        column: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        position: Option<i32>,
        /// The step's prompt: each card entering the column gets it in its thread.
        #[arg(long, conflicts_with_all = ["prompt_file", "no_step"])]
        prompt: Option<String>,
        #[arg(long, conflicts_with = "no_step")]
        prompt_file: Option<PathBuf>,
        /// Remove the step.
        #[arg(long)]
        no_step: bool,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// For threads the step starts.
        #[arg(long, value_enum)]
        access: Option<Access>,
        #[arg(long, value_enum)]
        advance: Option<Advance>,
    },
    /// Replace a column's workflow events from JSON, or restore legacy step behavior.
    Events {
        board: String,
        column: String,
        /// A JSON object with on_enter, on_exit, on_turn_start and on_turn_complete action lists.
        #[arg(long, required_unless_present = "off", conflicts_with = "off")]
        file: Option<PathBuf>,
        #[arg(long)]
        off: bool,
    },
    /// Set or remove a column's gate: its cards stay until approved.
    Gate {
        board: String,
        column: String,
        /// Who may approve, by name, comma-separated; any editor without it.
        #[arg(long, value_delimiter = ',')]
        approvers: Vec<String>,
        /// How many approvals it takes (default 1).
        #[arg(long)]
        required: Option<u32>,
        /// An agent review that runs first, with this prompt.
        #[arg(long, conflicts_with = "agent_prompt_file")]
        agent_prompt: Option<String>,
        #[arg(long)]
        agent_prompt_file: Option<PathBuf>,
        #[arg(long)]
        agent_model: Option<String>,
        #[arg(long)]
        agent_effort: Option<String>,
        /// Remove the gate.
        #[arg(long, conflicts_with_all = ["approvers", "required", "agent_prompt", "agent_prompt_file"])]
        off: bool,
    },
    /// Where a column's cards go when their thread's pull requests merge or close.
    Rules {
        board: String,
        column: String,
        /// A column of the board, or `none`.
        #[arg(long)]
        on_merged: Option<String>,
        /// A column of the board, or `none`.
        #[arg(long)]
        on_closed: Option<String>,
    },
    /// The Linear state a column moves its Linear cards' issues to, per team.
    LinearState {
        board: String,
        column: String,
        /// One of the project's Linear teams, by key or ID.
        team: String,
        /// A state of the team, by name; `none` for none.
        state: String,
    },
    /// Delete an empty column.
    #[command(alias = "delete")]
    Rm { board: String, column: String },
}

#[derive(Subcommand)]
pub enum CardCmd {
    /// Add a draft, or put a thread on the board with `--thread`.
    Add {
        board: String,
        title: Option<String>,
        #[arg(long, conflicts_with = "description_file")]
        description: Option<String>,
        #[arg(long)]
        description_file: Option<PathBuf>,
        /// The first column without one.
        #[arg(long)]
        column: Option<String>,
        #[arg(long, conflicts_with = "issue")]
        thread: Option<Uuid>,
        /// An issue to make it from: `owner/name#12`, or Linear's `ENG-42`.
        #[arg(long)]
        issue: Option<String>,
    },
    /// Close or reopen a card's GitHub issue, or move its Linear issue to a
    /// state (by name), as the app.
    Issue {
        board: String,
        card: String,
        /// `close` or `reopen`, or a Linear state.
        to: String,
    },
    /// Move a card, running the column's step.
    #[command(alias = "mv")]
    Move {
        board: String,
        card: String,
        column: String,
        #[arg(long)]
        position: Option<i32>,
        /// Past a gate it isn't approved at: project owners only, recorded.
        #[arg(long)]
        force: bool,
    },
    /// Approve a card at its column's gate, or ask for changes.
    Review {
        board: String,
        card: String,
        #[arg(
            long,
            conflicts_with = "request_changes",
            required_unless_present = "request_changes"
        )]
        approve: bool,
        /// With `-m`: what should change, sent to the card's thread.
        #[arg(long, requires = "message")]
        request_changes: bool,
        #[arg(short, long)]
        message: Option<String>,
    },
    /// Make a card wait for another card of the project's (`--remove` to stop).
    Depend {
        board: String,
        card: String,
        /// The card it waits for, on this board, or any card's ID.
        on: String,
        #[arg(long)]
        remove: bool,
    },
    /// Start a draft's thread.
    Start { board: String, card: String },
    Edit {
        board: String,
        card: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// Remove a card; its thread stays.
    #[command(alias = "delete")]
    Rm { board: String, card: String },
}

pub async fn run(session: &Session, org: Option<&str>, args: BoardArgs) -> anyhow::Result<()> {
    let project = crate::orgs::project_id(session, org, args.project.name(session)?).await?;
    boards(session, project, args).await.map_err(|e| {
        if format!("{e:#}").contains("boards are off") {
            e.context("boards are off for this project: an owner turns them on with `anastroctl project boards on`")
        } else {
            e
        }
    })
}

async fn boards(session: &Session, project: Uuid, args: BoardArgs) -> anyhow::Result<()> {
    let base = format!("/v1/projects/{project}/boards");
    let b = Boards {
        session,
        base: &base,
        json: args.json,
    };
    match args.cmd {
        BoardCmd::List => {
            let list: Vec<Board> = session.call(None, Method::GET, &base, None).await?;
            if b.json {
                return print_json(&list);
            }
            for board in list {
                let cols: Vec<String> = board
                    .columns
                    .iter()
                    .map(|c| format!("{} {}", c.name, c.cards))
                    .collect();
                println!("{}  {}  {}", board.id, board.name, cols.join(" · "));
            }
        }
        BoardCmd::Create { name, template } => {
            let d: BoardDetail = session
                .call(
                    None,
                    Method::POST,
                    &base,
                    Some(&json!({ "name": name, "template": match template {
                        Template::Simple => "simple",
                        Template::Pipeline => "pipeline",
                    } })),
                )
                .await?;
            b.show(&d)?;
        }
        BoardCmd::Show { board } => {
            let d = b.detail(&board).await?;
            b.show(&d)?;
        }
        BoardCmd::Rename { board, name } => {
            let id = b.id(&board).await?;
            let d: BoardDetail = session
                .call(
                    None,
                    Method::PATCH,
                    &format!("{base}/{id}"),
                    Some(&json!({ "name": name })),
                )
                .await?;
            b.show(&d)?;
        }
        BoardCmd::Rm { board } => {
            let id = b.id(&board).await?;
            let _: () = session
                .call(None, Method::DELETE, &format!("{base}/{id}"), None)
                .await?;
            println!("deleted {board}");
        }
        BoardCmd::Column { cmd } => b.column(cmd).await?,
        BoardCmd::Card { cmd } => b.card(cmd).await?,
        BoardCmd::Source { cmd } => b.source(cmd).await?,
    }
    Ok(())
}

struct Boards<'a> {
    session: &'a Session,
    base: &'a str,
    json: bool,
}

impl Boards<'_> {
    /// `/v1/projects/{project}`.
    fn project(&self) -> &str {
        self.base.trim_end_matches("/boards")
    }

    /// A board's ID, by its ID or name.
    async fn id(&self, key: &str) -> anyhow::Result<Uuid> {
        if let Ok(id) = key.parse() {
            return Ok(id);
        }
        let list: Vec<Board> = self
            .session
            .call(None, Method::GET, self.base, None)
            .await?;
        list.iter()
            .find(|b| b.name == key)
            .or_else(|| {
                let mut found = list.iter().filter(|b| b.name.eq_ignore_ascii_case(key));
                found.next().filter(|_| found.next().is_none())
            })
            .map(|b| b.id)
            .with_context(|| format!("no board {key:?} in the project"))
    }

    async fn detail(&self, key: &str) -> anyhow::Result<BoardDetail> {
        let id = self.id(key).await?;
        self.session
            .call(None, Method::GET, &format!("{}/{id}", self.base), None)
            .await
    }

    fn show(&self, d: &BoardDetail) -> anyhow::Result<()> {
        if self.json {
            return print_json(d);
        }
        println!("{}  {}", d.board.name, d.board.id);
        for c in &d.board.columns {
            let step = c.step.as_ref().map_or(String::new(), |s| {
                let mut tags = vec!["step".to_owned()];
                if let Some(m) = &s.model {
                    tags.push(m.clone());
                }
                if s.advance == anastro_api_types::boards::Advance::WhenDone {
                    tags.push("then next".into());
                }
                format!("  [{}]", tags.join(", "))
            });
            let gate = c.gate.as_ref().map_or(String::new(), |g| {
                let mut tags = vec![format!(
                    "gate: {} approval{}",
                    g.required,
                    if g.required == 1 { "" } else { "s" }
                )];
                if g.approvers.is_some() {
                    tags.push("named approvers".into());
                }
                if g.agent.is_some() {
                    tags.push("agent review first".into());
                }
                format!("  [{}]", tags.join(", "))
            });
            let name = |id: Option<Uuid>| {
                id.and_then(|i| d.board.columns.iter().find(|k| k.id == i))
                    .map(|k| k.name.clone())
            };
            let rules = match (name(c.on_merged), name(c.on_closed)) {
                (None, None) => String::new(),
                (m, cl) => format!(
                    "  [merged → {}, closed → {}]",
                    m.as_deref().unwrap_or("stay"),
                    cl.as_deref().unwrap_or("stay")
                ),
            };
            let step = format!("{step}{gate}{rules}");
            println!("\n{} ({}){step}", c.name, c.cards);
            for k in d.cards.iter().filter(|k| k.column == c.id) {
                println!("  {}", card_line(k));
                if let Some(why) = &k.blocked {
                    println!("      blocked: {why}");
                }
                let waiting: Vec<&str> = k
                    .depends_on
                    .iter()
                    .filter(|d| !d.done)
                    .map(|d| d.title.as_str())
                    .collect();
                if !waiting.is_empty() {
                    println!("      waits for: {}", waiting.join(", "));
                }
            }
        }
        Ok(())
    }

    fn changed(&self, c: &CardChanged) -> anyhow::Result<()> {
        if self.json {
            return print_json(c);
        }
        println!("{}", card_line(&c.card));
        if let Some(e) = &c.step_error {
            eprintln!("the column's step wasn't sent: {e}");
        }
        Ok(())
    }

    async fn column(&self, cmd: ColumnCmd) -> anyhow::Result<()> {
        match cmd {
            ColumnCmd::Add {
                board,
                name,
                position,
            } => {
                let id = self.id(&board).await?;
                let d: BoardDetail = self
                    .session
                    .call(
                        None,
                        Method::POST,
                        &format!("{}/{id}/columns", self.base),
                        Some(&json!({ "name": name, "position": position })),
                    )
                    .await?;
                self.show(&d)
            }
            ColumnCmd::Edit {
                board,
                column,
                name,
                position,
                prompt,
                prompt_file,
                no_step,
                model,
                effort,
                access,
                advance,
            } => {
                let d = self.detail(&board).await?;
                let col = column_of(&d, &column)?;
                let prompt = match prompt_file {
                    Some(f) => Some(
                        std::fs::read_to_string(&f)
                            .with_context(|| format!("reading {}", f.display()))?,
                    ),
                    None => prompt,
                };
                let mut body = json!({ "name": name, "position": position });
                if no_step {
                    body["step"] = Value::Null;
                } else if prompt.is_some()
                    || model.is_some()
                    || effort.is_some()
                    || access.is_some()
                    || advance.is_some()
                {
                    let current = d
                        .board
                        .columns
                        .iter()
                        .find(|c| c.id == col)
                        .and_then(|c| c.step.clone());
                    let mut step = match current {
                        Some(s) => serde_json::to_value(s)?,
                        None => json!({}),
                    };
                    if let Some(p) = prompt {
                        step["prompt"] = json!(p);
                    }
                    if step.get("prompt").is_none() {
                        bail!("a column without a step needs --prompt or --prompt-file");
                    }
                    if let Some(m) = model {
                        step["model"] = json!(m);
                    }
                    if let Some(e) = effort {
                        step["effort"] = json!(e);
                    }
                    if let Some(a) = access {
                        step["access"] = json!(match a {
                            Access::Full => "full",
                            Access::Supervised => "supervised",
                        });
                    }
                    if let Some(a) = advance {
                        step["advance"] = json!(match a {
                            Advance::Manual => "manual",
                            Advance::WhenDone => "when_done",
                        });
                    }
                    body["step"] = step;
                }
                let d: BoardDetail = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/columns/{col}", self.base, d.board.id),
                        Some(&strip_nulls(body)),
                    )
                    .await?;
                self.show(&d)
            }
            ColumnCmd::Events {
                board,
                column,
                file,
                off,
            } => {
                let d = self.detail(&board).await?;
                let col = column_of(&d, &column)?;
                let events = if off {
                    Value::Null
                } else {
                    let file = file.context("--file is required")?;
                    let events: anastro_api_types::boards::WorkflowEvents = serde_json::from_str(
                        &std::fs::read_to_string(&file)
                            .with_context(|| format!("reading {}", file.display()))?,
                    )
                    .context("parsing workflow events")?;
                    serde_json::to_value(events)?
                };
                let d: BoardDetail = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/columns/{col}", self.base, d.board.id),
                        Some(&json!({ "events": events })),
                    )
                    .await?;
                self.show(&d)
            }
            ColumnCmd::Gate {
                board,
                column,
                approvers,
                required,
                agent_prompt,
                agent_prompt_file,
                agent_model,
                agent_effort,
                off,
            } => {
                let d = self.detail(&board).await?;
                let col = column_of(&d, &column)?;
                let gate = if off {
                    Value::Null
                } else {
                    let mut g = json!({ "required": required.unwrap_or(1) });
                    if !approvers.is_empty() {
                        let members: Vec<Value> = self
                            .session
                            .call(
                                None,
                                Method::GET,
                                &format!("{}/members", self.project()),
                                None,
                            )
                            .await?;
                        let mut ids = Vec::new();
                        for name in &approvers {
                            let m = members
                                .iter()
                                .find(|m| {
                                    m["name"]
                                        .as_str()
                                        .is_some_and(|n| n.eq_ignore_ascii_case(name.trim()))
                                })
                                .with_context(|| format!("no member {name:?} of the project"))?;
                            ids.push(m["user_id"].clone());
                        }
                        g["approvers"] = json!(ids);
                    }
                    let prompt = match agent_prompt_file {
                        Some(f) => Some(
                            std::fs::read_to_string(&f)
                                .with_context(|| format!("reading {}", f.display()))?,
                        ),
                        None => agent_prompt,
                    };
                    if let Some(p) = prompt {
                        g["agent"] = strip_nulls(
                            json!({ "prompt": p, "model": agent_model, "effort": agent_effort }),
                        );
                    }
                    g
                };
                let d: BoardDetail = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/columns/{col}", self.base, d.board.id),
                        Some(&json!({ "gate": gate })),
                    )
                    .await?;
                self.show(&d)
            }
            ColumnCmd::Rules {
                board,
                column,
                on_merged,
                on_closed,
            } => {
                let d = self.detail(&board).await?;
                let col = column_of(&d, &column)?;
                let to = |v: Option<String>| -> anyhow::Result<Option<Value>> {
                    Ok(match v.as_deref() {
                        None => None,
                        Some("none") => Some(Value::Null),
                        Some(c) => Some(json!(column_of(&d, c)?)),
                    })
                };
                let mut body = json!({});
                if let Some(v) = to(on_merged)? {
                    body["on_merged"] = v;
                }
                if let Some(v) = to(on_closed)? {
                    body["on_closed"] = v;
                }
                let d: BoardDetail = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/columns/{col}", self.base, d.board.id),
                        Some(&body),
                    )
                    .await?;
                self.show(&d)
            }
            ColumnCmd::LinearState {
                board,
                column,
                team,
                state,
            } => {
                let d = self.detail(&board).await?;
                let col = column_of(&d, &column)?;
                let current = d
                    .board
                    .columns
                    .iter()
                    .find(|c| c.id == col)
                    .map(|c| c.linear_states.clone())
                    .unwrap_or_default();
                let teams: Vec<anastro_api_types::linear::LinearTeam> = self
                    .session
                    .call(
                        None,
                        Method::GET,
                        &format!("{}/linear-teams", self.project()),
                        None,
                    )
                    .await?;
                let t = teams
                    .iter()
                    .find(|t| t.id == team || t.key.eq_ignore_ascii_case(&team))
                    .with_context(|| format!("{team} isn't one of the project's Linear teams"))?;
                let mut states = current;
                if state == "none" {
                    states.remove(&t.id);
                } else {
                    states.insert(t.id.clone(), state);
                }
                let d: BoardDetail = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/columns/{col}", self.base, d.board.id),
                        Some(&json!({ "linear_states": states })),
                    )
                    .await?;
                self.show(&d)
            }
            ColumnCmd::Rm { board, column } => {
                let d = self.detail(&board).await?;
                let col = column_of(&d, &column)?;
                let _: () = self
                    .session
                    .call(
                        None,
                        Method::DELETE,
                        &format!("{}/{}/columns/{col}", self.base, d.board.id),
                        None,
                    )
                    .await?;
                println!("deleted {column}");
                Ok(())
            }
        }
    }

    async fn card(&self, cmd: CardCmd) -> anyhow::Result<()> {
        match cmd {
            CardCmd::Add {
                board,
                title,
                description,
                description_file,
                column,
                thread,
                issue,
            } => {
                let d = self.detail(&board).await?;
                let issue = issue
                    .map(|i| match i.rsplit_once('#') {
                        Some((repo, n)) => anyhow::Ok(
                            json!({ "kind": "github", "repo": repo, "number": n.parse::<u64>()? }),
                        ),
                        None if i.contains('-') => Ok(json!({ "kind": "linear", "issue": i })),
                        None => bail!("an issue is owner/name#12, or a Linear issue's ENG-42"),
                    })
                    .transpose()?;
                let column = column.map(|c| column_of(&d, &c)).transpose()?;
                let description = match description_file {
                    Some(f) => Some(
                        std::fs::read_to_string(&f)
                            .with_context(|| format!("reading {}", f.display()))?,
                    ),
                    None => description,
                };
                let c: CardChanged = self
                    .session
                    .call(
                        None,
                        Method::POST,
                        &format!("{}/{}/cards", self.base, d.board.id),
                        Some(&strip_nulls(json!({
                            "title": title,
                            "description": description,
                            "column": column,
                            "thread": thread,
                            "issue": issue,
                        }))),
                    )
                    .await?;
                self.changed(&c)
            }
            CardCmd::Move {
                board,
                card,
                column,
                position,
                force,
            } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let col = column_of(&d, &column)?;
                let mut body = strip_nulls(json!({ "column": col, "position": position }));
                if force {
                    body["force"] = json!(true);
                }
                let c: CardChanged = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/cards/{k}", self.base, d.board.id),
                        Some(&body),
                    )
                    .await?;
                self.changed(&c)
            }
            CardCmd::Review {
                board,
                card,
                approve,
                request_changes: _,
                message,
            } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let decision = if approve {
                    "approve"
                } else {
                    "request_changes"
                };
                let c: CardChanged = self
                    .session
                    .call(
                        None,
                        Method::POST,
                        &format!("{}/{}/cards/{k}/review", self.base, d.board.id),
                        Some(&json!({ "decision": decision, "comment": message.unwrap_or_default() })),
                    )
                    .await?;
                self.changed(&c)
            }
            CardCmd::Depend {
                board,
                card,
                on,
                remove,
            } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let on = match card_of(&d, &on) {
                    Ok(id) => id,
                    Err(e) => on.parse().map_err(|_| e)?,
                };
                let path = format!("{}/{}/cards/{k}/dependencies", self.base, d.board.id);
                let c: Card = if remove {
                    self.session
                        .call(None, Method::DELETE, &format!("{path}/{on}"), None)
                        .await?
                } else {
                    self.session
                        .call(None, Method::POST, &path, Some(&json!({ "on": on })))
                        .await?
                };
                if self.json {
                    return print_json(&c);
                }
                println!("{}", card_line(&c));
                Ok(())
            }
            CardCmd::Issue { board, card, to } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let linear = d
                    .cards
                    .iter()
                    .find(|c| c.id == k)
                    .and_then(|c| c.issue.as_ref())
                    .filter(|i| i.kind == "linear");
                let body = match linear {
                    Some(i) => {
                        let team = i.key.rsplit_once('-').map_or(i.key.as_str(), |(t, _)| t);
                        let states: Vec<anastro_api_types::linear::LinearState> = self
                            .session
                            .call(
                                None,
                                Method::GET,
                                &format!("{}/linear-teams/{team}/states", self.project()),
                                None,
                            )
                            .await?;
                        let st = states
                            .iter()
                            .find(|s| s.name.eq_ignore_ascii_case(&to) || s.id == to)
                            .with_context(|| {
                                let names: Vec<&str> =
                                    states.iter().map(|s| s.name.as_str()).collect();
                                format!("{team} has no state {to:?}: {}", names.join(", "))
                            })?;
                        json!({ "state": st.id })
                    }
                    None => match to.as_str() {
                        "close" => json!({ "open": false }),
                        "reopen" => json!({ "open": true }),
                        _ => bail!("a GitHub issue goes `close` or `reopen`"),
                    },
                };
                let c: Card = self
                    .session
                    .call(
                        None,
                        Method::POST,
                        &format!("{}/{}/cards/{k}/issue", self.base, d.board.id),
                        Some(&body),
                    )
                    .await?;
                if self.json {
                    return print_json(&c);
                }
                println!("{}", card_line(&c));
                Ok(())
            }
            CardCmd::Start { board, card } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let c: CardChanged = self
                    .session
                    .call(
                        None,
                        Method::POST,
                        &format!("{}/{}/cards/{k}/start", self.base, d.board.id),
                        None,
                    )
                    .await?;
                self.changed(&c)
            }
            CardCmd::Edit {
                board,
                card,
                title,
                description,
            } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let c: CardChanged = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{}/cards/{k}", self.base, d.board.id),
                        Some(&strip_nulls(
                            json!({ "title": title, "description": description }),
                        )),
                    )
                    .await?;
                self.changed(&c)
            }
            CardCmd::Rm { board, card } => {
                let d = self.detail(&board).await?;
                let k = card_of(&d, &card)?;
                let _: () = self
                    .session
                    .call(
                        None,
                        Method::DELETE,
                        &format!("{}/{}/cards/{k}", self.base, d.board.id),
                        None,
                    )
                    .await?;
                println!("removed {card}");
                Ok(())
            }
        }
    }
}

impl Boards<'_> {
    async fn source(&self, cmd: SourceCmd) -> anyhow::Result<()> {
        let sources = |board: Uuid| format!("{}/{board}/sources", self.base);
        match cmd {
            SourceCmd::List { board } => {
                let id = self.id(&board).await?;
                let list: Vec<Source> = self
                    .session
                    .call(None, Method::GET, &sources(id), None)
                    .await?;
                if self.json {
                    return print_json(&list);
                }
                for s in list {
                    print_source(&s);
                }
                Ok(())
            }
            SourceCmd::Add {
                board,
                repo,
                linear,
                labels,
                assignee,
                milestone,
                column,
                max_in_flight,
                access,
            } => {
                let d = self.detail(&board).await?;
                let column = column.map(|c| column_of(&d, &c)).transpose()?;
                let filter = match linear {
                    Some(team) => strip_nulls(json!({
                        "kind": "linear", "team": team, "labels": labels, "assignee": assignee,
                    })),
                    None => strip_nulls(json!({
                        "kind": "github", "repo": repo, "labels": labels,
                        "assignee": assignee, "milestone": milestone,
                    })),
                };
                let body = strip_nulls(json!({
                    "filter": filter,
                    "column": column,
                    "max_in_flight": max_in_flight,
                    "access": access.map(|a| match a { Access::Full => "full", Access::Supervised => "supervised" }),
                }));
                let s: Source = self
                    .session
                    .call(None, Method::POST, &sources(d.board.id), Some(&body))
                    .await?;
                if self.json {
                    return print_json(&s);
                }
                print_source(&s);
                Ok(())
            }
            SourceCmd::Edit {
                board,
                source,
                enabled,
                max_in_flight,
            } => {
                let id = self.id(&board).await?;
                let body =
                    strip_nulls(json!({ "enabled": enabled, "max_in_flight": max_in_flight }));
                let s: Source = self
                    .session
                    .call(
                        None,
                        Method::PATCH,
                        &format!("{}/{source}", sources(id)),
                        Some(&body),
                    )
                    .await?;
                if self.json {
                    return print_json(&s);
                }
                print_source(&s);
                Ok(())
            }
            SourceCmd::Sync { board, source } => {
                let id = self.id(&board).await?;
                let _: () = self
                    .session
                    .call(
                        None,
                        Method::POST,
                        &format!("{}/{source}/sync", sources(id)),
                        None,
                    )
                    .await?;
                println!("syncing {source}");
                Ok(())
            }
            SourceCmd::Rm { board, source } => {
                let id = self.id(&board).await?;
                let _: () = self
                    .session
                    .call(
                        None,
                        Method::DELETE,
                        &format!("{}/{source}", sources(id)),
                        None,
                    )
                    .await?;
                println!("removed {source}");
                Ok(())
            }
        }
    }
}

fn print_source(s: &Source) {
    let (what, labels) = match &s.filter {
        SourceFilter::Github { repo, labels, .. } => (format!("github {repo}"), labels),
        SourceFilter::Linear { team, labels, .. } => (format!("linear {team}"), labels),
    };
    let labels = if labels.is_empty() {
        String::new()
    } else {
        format!(" [{}]", labels.join(", "))
    };
    let state = match (&s.error, s.enabled) {
        (Some(e), _) => format!("failing: {e}"),
        (None, false) => "off".into(),
        (None, true) => s
            .synced_at
            .map_or("not synced yet".into(), |t| format!("synced {t}")),
    };
    println!(
        "{}  {what}{labels}  at most {} at once  {state}",
        s.id, s.max_in_flight
    );
}

fn print_json<T: serde::Serialize>(v: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn strip_nulls(mut v: Value) -> Value {
    if let Value::Object(m) = &mut v {
        m.retain(|_, v| !v.is_null());
    }
    v
}

/// A column by its ID or name (case doesn't matter).
pub fn column_of(d: &BoardDetail, key: &str) -> anyhow::Result<Uuid> {
    d.board
        .columns
        .iter()
        .find(|c| c.id.to_string() == key || c.name.eq_ignore_ascii_case(key))
        .map(|c| c.id)
        .with_context(|| {
            let names: Vec<&str> = d.board.columns.iter().map(|c| c.name.as_str()).collect();
            format!("no column {key:?}; the board has {}", names.join(", "))
        })
}

/// A card by its ID, a unique start or end of it (`show` prints the last
/// eight characters: a v7 ID's first ones are its time), or its exact title.
pub fn card_of(d: &BoardDetail, key: &str) -> anyhow::Result<Uuid> {
    if let Some(c) = d.cards.iter().find(|c| c.id.to_string() == key) {
        return Ok(c.id);
    }
    let by_prefix: Vec<&Card> = d
        .cards
        .iter()
        .filter(|c| {
            let id = c.id.to_string();
            key.len() >= 4 && (id.starts_with(key) || id.ends_with(key))
        })
        .collect();
    let by_title: Vec<&Card> = d.cards.iter().filter(|c| c.title == key).collect();
    match (by_prefix.as_slice(), by_title.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one.id),
        ([], []) => bail!("no card {key:?} on the board"),
        _ => bail!("{key:?} names more than one card; use its ID"),
    }
}

/// `<last 8 of id>  <title>  (<status>)`, as `show` lists a card.
fn card_line(c: &Card) -> String {
    let mut tags = vec![];
    match &c.thread {
        None => tags.push("draft".to_owned()),
        Some(t) => {
            let s = match (t.status, t.waiting_on) {
                (ThreadStatus::Waiting, Some(WaitingOn::Approval)) => "approval",
                (ThreadStatus::Waiting, Some(WaitingOn::Question)) => "input",
                (ThreadStatus::Starting, _) => "starting",
                (ThreadStatus::Idle, _) => "idle",
                (ThreadStatus::Running, _) => "working",
                (ThreadStatus::Waiting, _) => "waiting",
                (ThreadStatus::Failed, _) => "failed",
                (ThreadStatus::Archived, _) => "archived",
            };
            tags.push(s.to_owned());
        }
    }
    match c.step {
        Some(StepState::Sent | StepState::Running) => tags.push("step running".into()),
        Some(StepState::Done) => tags.push("step done".into()),
        None => {}
    }
    if c.blocked.is_some() {
        tags.push("blocked".into());
    }
    if let Some(i) = &c.issue {
        tags.push(if i.closed {
            format!("{} closed", i.key)
        } else {
            i.key.clone()
        });
    }
    if c.queued {
        tags.push("queued".into());
    }
    if let Some(r) = &c.review {
        use anastro_api_types::boards::ReviewState;
        tags.push(match r.state {
            ReviewState::Agent => "agent reviewing".into(),
            ReviewState::Pending => format!("review {}/{}", r.approvals, r.required),
            ReviewState::Approved => "approved".into(),
            ReviewState::ChangesRequested => "changes requested".into(),
        });
    }
    for p in &c.pull_requests {
        use anastro_api_types::boards::{CardChecks, CardPullState};
        let state = match p.state {
            Some(CardPullState::Draft) => " draft",
            Some(CardPullState::Open) => " open",
            Some(CardPullState::Merged) => " merged",
            Some(CardPullState::Closed) => " closed",
            None => "",
        };
        let checks = match p.checks {
            Some(CardChecks::Passing) => ", checks passing",
            Some(CardChecks::Failing) => ", checks failing",
            Some(CardChecks::Pending) => ", checks pending",
            None => "",
        };
        tags.push(format!("{}#{}{state}{checks}", p.repo, p.number));
    }
    if c.depends_on.iter().any(|d| !d.done) {
        tags.push("waiting".into());
    }
    let id = c.id.to_string();
    let thread = c
        .thread
        .as_ref()
        .map_or(String::new(), |t| format!("  thread {}", t.id));
    format!(
        "{}  {}  ({}){thread}",
        &id[id.len() - 8..],
        c.title,
        tags.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail() -> BoardDetail {
        serde_json::from_value(json!({
            "board": {
                "id": "0196f000-0000-7000-8000-000000000001",
                "project": "0196f000-0000-7000-8000-000000000002",
                "name": "Work",
                "columns": [
                    { "id": "0196f000-0000-7000-8000-0000000000c1", "name": "Backlog", "position": 0, "cards": 2 },
                    { "id": "0196f000-0000-7000-8000-0000000000c2", "name": "In progress", "position": 1, "cards": 0 },
                ],
                "created_at": "2026-11-16T00:00:00Z",
                "updated_at": "2026-11-16T00:00:00Z",
            },
            "cards": [
                { "id": "0196f000-0000-7000-8000-00000000aaa1", "column": "0196f000-0000-7000-8000-0000000000c1",
                  "position": 0, "title": "Docs", "description": "", "created_at": "2026-11-16T00:00:00Z", "updated_at": "2026-11-16T00:00:00Z" },
                { "id": "0196f000-0000-7000-8000-00000000bbb2", "column": "0196f000-0000-7000-8000-0000000000c1",
                  "position": 1, "title": "Docs", "description": "", "created_at": "2026-11-16T00:00:00Z", "updated_at": "2026-11-16T00:00:00Z" },
            ],
        }))
        .unwrap()
    }

    #[test]
    fn columns_by_name_any_case_or_id() {
        let d = detail();
        let doing: Uuid = "0196f000-0000-7000-8000-0000000000c2".parse().unwrap();
        assert_eq!(column_of(&d, "in progress").unwrap(), doing);
        assert_eq!(column_of(&d, &doing.to_string()).unwrap(), doing);
        assert!(
            column_of(&d, "Done")
                .unwrap_err()
                .to_string()
                .contains("Backlog, In progress")
        );
    }

    #[test]
    fn cards_by_id_its_ends_or_a_unique_title() {
        let d = detail();
        let a: Uuid = "0196f000-0000-7000-8000-00000000aaa1".parse().unwrap();
        assert_eq!(card_of(&d, "0000aaa1").unwrap(), a);
        assert_eq!(card_of(&d, &a.to_string()).unwrap(), a);
        // Both start alike (a v7 ID's time), and share a title.
        assert!(card_of(&d, "0196f000").is_err());
        assert!(card_of(&d, "Docs").is_err());
        assert!(card_of(&d, "nothing").is_err());
    }
}
