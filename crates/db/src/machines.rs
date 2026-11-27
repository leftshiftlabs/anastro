//! Machines, hosts and bash runs (`machines` schema, §6.6, §14).
//!
//! `apid` writes what is asked for: a machine's desired state, bumping its
//! generation. Host agents report what runs through `apid`'s heartbeat, which
//! counts a report only for the generation it was reached for. `schedd`
//! places pending machines and reconciles hosts that fall silent. Every
//! change is an event in the same transaction (§6.7).

use std::collections::BTreeMap;

use anastro_agent_proto as proto;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Db, emit_event};

/// The most output a bash run keeps; the rest is dropped from the record
/// (still streamed to the caller).
pub const MAX_OUTPUT: usize = 1 << 20;

pub const DRAINING: &str = "draining:NoSchedule";
pub const TRUSTED_ONLY: &str = "controlplane:trusted-only";

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Machine {
    pub capabilities: Vec<String>,
    pub retained: bool,
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub owner_id: Uuid,
    pub creator_kind: String,
    pub creator_id: Uuid,
    pub thread_id: Option<Uuid>,
    pub state: String,
    pub desired_state: String,
    pub generation: i64,
    pub host_id: Option<Uuid>,
    pub host_node: Option<String>,
    pub environment: Value,
    pub cpus: i32,
    pub memory_bytes: i64,
    pub disk_bytes: i64,
    pub env: Value,
    pub tolerations: Vec<String>,
    pub ip: Option<String>,
    pub error: Option<String>,
    pub last_activity: Option<OffsetDateTime>,
    pub running_since: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub destroyed_at: Option<OffsetDateTime>,
    /// Its workspace and the branch it mounts (§13.11), with the
    /// workspace's org and the branch's head.
    pub workspace_id: Option<Uuid>,
    pub branch_id: Option<Uuid>,
    pub workspace_org: Option<Uuid>,
    pub head: Option<String>,
    /// A graceful move under way (§13.7): the host it leaves, and the one
    /// it goes to once `schedd` has found it (or the request named it),
    /// with their nodes.
    pub move_from: Option<Uuid>,
    pub move_to: Option<Uuid>,
    pub move_from_node: Option<String>,
    pub move_to_node: Option<String>,
    /// Why it hasn't left yet.
    pub move_waiting: Option<String>,
    /// Its place on the machines' network, the same on every host (§9.6).
    pub slot: Option<i32>,
    /// `live` or `graceful`.
    pub move_mode: Option<String>,
    /// The request named `move_to`.
    pub move_named: bool,
    /// It may fall back to a graceful move, or be stopped by a drain with no
    /// room for it.
    pub move_allow_stop: bool,
    /// The live attempt under way, and when it began.
    pub move_attempt: Option<Uuid>,
    pub move_attempt_at: Option<OffsetDateTime>,
    pub move_failures: i32,
    /// Hosts a live attempt failed to.
    pub move_avoid: Vec<Uuid>,
    pub move_max_pause_ms: Option<i32>,
    /// `{live, from, to, pause_ms, max_pause_ms, at}`.
    pub last_move: Option<Value>,
    /// When its workspace's oldest snapshot not yet Portable was sealed, as
    /// its host last reported it (§13.7).
    pub unportable_since: Option<OffsetDateTime>,
}

impl Machine {
    /// A live move is asked for, and hasn't given up.
    pub fn live_move(&self) -> bool {
        self.move_from.is_some() && self.move_mode.as_deref() == Some("live")
    }

    pub fn workspace(&self) -> Option<proto::WorkspaceSpec> {
        Some(proto::WorkspaceSpec {
            org: self.workspace_org?,
            workspace: self.workspace_id?,
            branch: self.branch_id?,
        })
    }

    fn spec(&self) -> proto::MachineSpec {
        proto::MachineSpec {
            capabilities: self.capabilities.clone(),
            name: self.name.clone(),
            cpus: self.cpus as u32,
            memory_bytes: self.memory_bytes as u64,
            disk_bytes: self.disk_bytes as u64,
            environment: serde_json::from_value(self.environment.clone())
                .unwrap_or(proto::Environment::Base),
            env: serde_json::from_value(self.env.clone()).unwrap_or_default(),
            workspace: self.workspace(),
            slot: self.slot.map(|s| s as u32),
        }
    }
}

macro_rules! machine {
    () => {
        "select m.id, m.project_id, m.name, m.owner_id, m.creator_kind, m.creator_id, \
    m.thread_id, m.state, m.desired_state, m.generation, m.host_id, h.node as host_node, \
    m.capabilities, m.retained, m.environment, m.cpus, m.memory_bytes, m.disk_bytes, m.env, m.tolerations, m.ip, m.error, \
    m.last_activity, m.running_since, m.created_at, m.updated_at, m.destroyed_at, \
    m.workspace_id, m.branch_id, w.org_id as workspace_org, b.head, \
    m.move_from, m.move_to, hf.node as move_from_node, ht.node as move_to_node, m.move_waiting, \
    m.slot, m.move_mode, m.move_named, m.move_allow_stop, m.move_attempt, m.move_attempt_at, \
    m.move_failures, m.move_avoid, m.move_max_pause_ms, m.last_move, m.unportable_since \
    from machines.machines m left join machines.hosts h on h.id = m.host_id \
    left join dwfs.workspaces w on w.id = m.workspace_id left join dwfs.branches b on b.id = m.branch_id \
    left join machines.hosts hf on hf.id = m.move_from left join machines.hosts ht on ht.id = m.move_to"
    };
}

/// Every column of a move, cleared: it ended.
macro_rules! clear_move {
    () => {
        "move_from = null, move_to = null, move_waiting = null, move_mode = null, \
         move_named = false, move_allow_stop = false, move_attempt = null, move_attempt_at = null, \
         move_failures = 0, move_avoid = '{}', move_max_pause_ms = null"
    };
}

#[derive(Debug, Clone)]
pub struct NewMachine {
    pub capabilities: Vec<String>,
    /// Made by the caller ([`Uuid::now_v7`]), which names the workspace
    /// after it.
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub owner_id: Uuid,
    pub creator_kind: &'static str,
    pub creator_id: Uuid,
    pub thread_id: Option<Uuid>,
    pub environment: proto::Environment,
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    pub env: BTreeMap<String, String>,
    pub tolerations: Vec<String>,
    /// Its workspace and branch, made in the same transaction (§13.11).
    pub workspace: Option<(Uuid, Uuid)>,
    /// The `Idempotency-Key` of the call making it: [`by_call`] finds it.
    pub call: Option<String>,
}

/// The name a machine gets when it's given none.
pub fn default_name(id: Uuid) -> String {
    format!("m-{}", &id.simple().to_string()[24..])
}

#[derive(Debug)]
pub enum Created {
    Created(Box<Machine>),
    NameTaken,
}

/// A new machine, pending until `schedd` places it.
pub async fn create(db: &Db, new: NewMachine, actor: &str) -> Result<Created, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let created = create_in(&mut tx, new, actor).await?;
    if matches!(created, Created::Created(_)) {
        tx.commit().await?;
    }
    Ok(created)
}

/// [`create`] in the caller's transaction, which made the machine's
/// workspace. On [`Created::NameTaken`] the caller rolls back.
pub async fn create_in(
    tx: &mut Transaction<'_, Postgres>,
    new: NewMachine,
    actor: &str,
) -> Result<Created, sqlx::Error> {
    let id = new.id;
    let inserted = sqlx::query(
        "insert into machines.machines (id, project_id, name, owner_id, creator_kind, creator_id, \
         thread_id, environment, cpus, memory_bytes, disk_bytes, env, tolerations, workspace_id, \
         branch_id, capabilities, created_call) values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17) \
         on conflict do nothing",
    )
    .bind(id)
    .bind(new.project_id)
    .bind(&new.name)
    .bind(new.owner_id)
    .bind(new.creator_kind)
    .bind(new.creator_id)
    .bind(new.thread_id)
    .bind(serde_json::to_value(&new.environment).expect("environment serializes"))
    .bind(new.cpus as i32)
    .bind(new.memory_bytes as i64)
    .bind(new.disk_bytes as i64)
    .bind(serde_json::to_value(&new.env).expect("env serializes"))
    .bind(&new.tolerations)
    .bind(new.workspace.map(|w| w.0))
    .bind(new.workspace.map(|w| w.1))
    .bind(&new.capabilities)
    .bind(&new.call)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Ok(Created::NameTaken);
    }
    give_slot(tx, id).await?;
    let machine = fetch(tx, id).await?.expect("just inserted");
    event(
        tx,
        "machine.created",
        &machine,
        json!({
            "actor": actor,
            "name": new.name,
            "owner": new.owner_id,
            "environment": machine.environment,
            "workspace": machine.workspace_id,
        }),
    )
    .await?;
    if let Some(thread) = new.thread_id {
        event(
            tx,
            "machine.attached",
            &machine,
            json!({ "actor": actor, "thread": thread }),
        )
        .await?;
    }
    Ok(Created::Created(Box::new(machine)))
}

/// The most machines the default network (a /16) has room for.
const SLOTS: i32 = 65533;

/// Give a machine that has none the lowest free place on the machines'
/// network: its address on every host (§9.6).
async fn give_slot(conn: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    // One at a time: two would find the same slot free.
    sqlx::query("select pg_advisory_xact_lock(hashtext('machines.slot'))")
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "update machines.machines set slot = (select s from generate_series(1, $2) s \
           where not exists (select from machines.machines o where o.slot = s and o.state <> 'destroyed') \
           order by s limit 1) \
         where id = $1 and slot is null",
    )
    .bind(id)
    .bind(SLOTS)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn fetch(conn: &mut PgConnection, id: Uuid) -> Result<Option<Machine>, sqlx::Error> {
    sqlx::query_as(concat!(machine!(), " where m.id = $1"))
        .bind(id)
        .fetch_optional(conn)
        .await
}

async fn lock(conn: &mut PgConnection, id: Uuid) -> Result<Option<Machine>, sqlx::Error> {
    sqlx::query_as(concat!(machine!(), " where m.id = $1 for update of m"))
        .bind(id)
        .fetch_optional(conn)
        .await
}

async fn event(
    tx: &mut Transaction<'_, Postgres>,
    type_: &str,
    machine: &Machine,
    mut payload: Value,
) -> Result<(), sqlx::Error> {
    payload["project"] = json!(machine.project_id);
    emit_event(
        &mut **tx,
        type_,
        &format!("machine:{}", machine.id),
        payload,
    )
    .await?;
    Ok(())
}

pub async fn get(db: &Db, id: Uuid) -> Result<Option<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    fetch(&mut conn, id).await
}

/// The machine `creator` made with the call `call`, destroyed or not.
pub async fn by_call(
    db: &Db,
    creator_kind: &str,
    creator_id: Uuid,
    call: &str,
) -> Result<Option<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        machine!(),
        " where m.creator_kind = $1 and m.creator_id = $2 and m.created_call = $3"
    ))
    .bind(creator_kind)
    .bind(creator_id)
    .bind(call)
    .fetch_optional(&mut *conn)
    .await
}

/// The machine called `name` in one of `projects`, if it still exists.
pub async fn find_by_name(
    db: &Db,
    projects: &[Uuid],
    name: &str,
) -> Result<Vec<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(machine!(), " where m.name = $1 and m.project_id = any($2) and m.state <> 'destroyed' order by m.created_at"
    ))
    .bind(name)
    .bind(projects)
    .fetch_all(&mut *conn)
    .await
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Only these projects.
    pub projects: Vec<Uuid>,
    pub state: Option<String>,
    pub attached: Option<bool>,
    pub thread: Option<Uuid>,
    /// Include destroyed machines.
    pub destroyed: bool,
    /// Only the machines working in this workspace.
    pub workspace: Option<Uuid>,
}

pub async fn list(db: &Db, filter: &Filter) -> Result<Vec<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        machine!(),
        " where m.project_id = any($1) \
           and ($2::text is null or m.state = $2) \
           and ($3::boolean is null or (m.thread_id is not null) = $3) \
           and ($4::uuid is null or m.thread_id = $4) \
           and ($5 or m.state <> 'destroyed') \
           and ($6::uuid is null or m.workspace_id = $6) \
         order by m.created_at"
    ))
    .bind(&filter.projects)
    .bind(&filter.state)
    .bind(filter.attached)
    .bind(filter.thread)
    .bind(filter.destroyed)
    .bind(filter.workspace)
    .fetch_all(&mut *conn)
    .await
}

/// What a lifecycle request did.
#[derive(Debug)]
pub enum Transition {
    Changed(Box<Machine>),
    /// Already there (or on its way): nothing changed.
    Unchanged(Box<Machine>),
    /// Not allowed from the machine's state.
    Conflict(String),
    NotFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    SpinDown,
    Resume,
    Destroy,
}

/// Spin down, resume or destroy (§14.2). The host converges on the new
/// desired state at its next heartbeat; a machine with no host takes it at once.
pub async fn request(
    db: &Db,
    id: Uuid,
    req: Request,
    actor: &str,
) -> Result<Transition, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let t = request_in(&mut tx, id, req, actor).await?;
    if matches!(t, Transition::Changed(_)) {
        tx.commit().await?;
    }
    Ok(t)
}

/// [`request`] in the caller's transaction, which commits it on
/// [`Transition::Changed`].
pub async fn request_in(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    req: Request,
    actor: &str,
) -> Result<Transition, sqlx::Error> {
    let Some(m) = lock(tx, id).await? else {
        return Ok(Transition::NotFound);
    };
    if m.desired_state == "destroyed" {
        return Ok(match req {
            Request::Destroy => Transition::Unchanged(Box::new(m)),
            _ => Transition::Conflict("the machine is destroyed".into()),
        });
    }
    if !matches!(req, Request::SpinDown) && sqlx::query_scalar::<_, bool>(
        "select exists(select from dwfs.workstation_mounts where machine_id=$1 and (expires_at>now() or (branch_id=$2 and closed_at is null and exists(select from dwfs.leases where workstation_mount_id=dwfs.workstation_mounts.id))))"
    ).bind(id).bind(m.branch_id).fetch_one(&mut **tx).await? {
        return Ok(Transition::Conflict("workspace needs workstation recovery; unmount it first".into()));
    }
    let (desired, state, type_) = match req {
        Request::SpinDown => {
            if m.desired_state == "stopped" {
                return Ok(Transition::Unchanged(Box::new(m)));
            }
            // A machine that never reached a host, or waits for room on its
            // own, has nothing to stop.
            let state = if m.state == "pending" || m.host_id.is_none() {
                "stopped"
            } else {
                m.state.as_str()
            };
            ("stopped", state.to_owned(), "machine.spin_down")
        }
        Request::Resume => {
            if m.desired_state == "running" && m.state != "failed" {
                return Ok(Transition::Unchanged(Box::new(m)));
            }
            ("running", "pending".to_owned(), "machine.resume")
        }
        Request::Destroy => {
            let state = if m.host_id.is_none() {
                "destroyed"
            } else {
                "destroying"
            };
            ("destroyed", state.to_owned(), "machine.destroy")
        }
    };
    // Any of these ends a move under way.
    sqlx::query(concat!(
        "update machines.machines set desired_state = $2, state = $3, generation = generation + 1, \
         error = null, updated_at = now(), ",
        clear_move!(),
        ", destroyed_at = case when $3 = 'destroyed' then now() end, \
         thread_id = case when $3 = 'destroyed' then null else thread_id end \
         where id = $1",
    ))
    .bind(id)
    .bind(desired)
    .bind(&state)
    .execute(&mut **tx)
    .await?;
    event(
        tx,
        type_,
        &m,
        json!({ "actor": actor, "from": m.state, "state": state }),
    )
    .await?;
    if state == "destroyed" {
        event(tx, "machine.destroyed", &m, json!({ "actor": actor })).await?;
    }
    let m = fetch(tx, id).await?.expect("locked");
    Ok(Transition::Changed(Box::new(m)))
}

/// How a machine is to move (§9.6, §13.7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MoveOptions {
    /// This host, or wherever `schedd` finds room.
    pub to: Option<Uuid>,
    /// Stop it and boot it on the new host, rather than live-move it.
    pub graceful: bool,
    /// A live move that fails twice falls back to a graceful one, and a
    /// drain with no room for it stops it (`--allow-stop`).
    pub allow_stop: bool,
}

/// A live move that failed this often gives up, holding its drain.
pub const LIVE_ATTEMPTS: i32 = 2;

/// Move a running machine off its host (§13.7): live by default, so it keeps
/// running (§9.6), or gracefully; to `to`, or wherever `schedd` finds room.
/// It keeps running where it is until there is a target for it; asking again
/// names another (or none), and tries a live move that gave up again.
pub async fn request_move(
    db: &Db,
    id: Uuid,
    opts: MoveOptions,
    actor: &str,
) -> Result<Transition, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(Transition::NotFound);
    };
    let t = start_move(&mut tx, m, opts, true, actor, "machine.move").await?;
    tx.commit().await?;
    Ok(t)
}

/// With `retry`, a move asked for again starts over; without (a drain
/// asking after its machines), one under way is left as it is.
async fn start_move(
    tx: &mut Transaction<'_, Postgres>,
    m: Machine,
    opts: MoveOptions,
    retry: bool,
    actor: &str,
    type_: &str,
) -> Result<Transition, sqlx::Error> {
    if let Err(why) = movable(&m) {
        return Ok(Transition::Conflict(why));
    }
    let unsupported_live = m.environment.get("kind").and_then(|v| v.as_str()) == Some("macos")
        || m.capabilities
            .iter()
            .any(|c| c.starts_with("gpu:") || c.starts_with("usb:"));
    if unsupported_live && !opts.graceful && !opts.allow_stop {
        return Ok(Transition::Conflict(
            "macOS and passthrough machines require a graceful move; use graceful or allow_stop"
                .into(),
        ));
    }
    let opts = MoveOptions {
        graceful: opts.graceful || unsupported_live,
        ..opts
    };
    let to = opts.to;
    // Already on its way: the handover has begun.
    if m.state == "pending" {
        return Ok(if to.is_none_or(|t| m.move_to == Some(t)) {
            Transition::Unchanged(Box::new(m))
        } else {
            Transition::Conflict("it's already leaving its host for another".into())
        });
    }
    if to.is_some() && to == m.host_id {
        return Ok(Transition::Conflict(format!(
            "it runs on {} already",
            m.host_node.as_deref().unwrap_or("that host")
        )));
    }
    let mode = if opts.graceful { "graceful" } else { "live" };
    let asked = m.move_from.is_some() && m.move_from == m.host_id;
    if m.move_attempt.is_some() && (opts.graceful || to.is_some_and(|t| m.move_to != Some(t))) {
        return Ok(Transition::Conflict(format!(
            "a live move to {} is under way",
            m.move_to_node.as_deref().unwrap_or("another host")
        )));
    }
    let same = m.move_mode.as_deref() == Some(mode)
        && m.move_named == to.is_some()
        && (to.is_none() || m.move_to == to)
        && m.move_allow_stop == opts.allow_stop
        && m.move_failures < LIVE_ATTEMPTS;
    let keep = asked && (m.move_attempt.is_some() || !retry || same);
    if keep && (!opts.allow_stop || m.move_allow_stop) {
        return Ok(Transition::Unchanged(Box::new(m)));
    }
    if keep {
        // Under way, and now it may also be stopped.
        sqlx::query("update machines.machines set move_allow_stop = true where id = $1")
            .bind(m.id)
            .execute(&mut **tx)
            .await?;
    } else {
        sqlx::query(
            "update machines.machines set move_from = host_id, move_to = $2, move_named = $2 is not null, \
             move_mode = $3, move_allow_stop = $4, move_attempt = null, move_attempt_at = null, \
             move_failures = 0, move_avoid = '{}', move_waiting = null, updated_at = now() where id = $1",
        )
        .bind(m.id)
        .bind(to)
        .bind(mode)
        .bind(opts.allow_stop)
        .execute(&mut **tx)
        .await?;
    }
    event(
        tx,
        type_,
        &m,
        json!({ "actor": actor, "from": m.host_id, "to": to, "mode": mode, "allow_stop": opts.allow_stop }),
    )
    .await?;
    let m = fetch(tx, m.id).await?.expect("locked");
    Ok(Transition::Changed(Box::new(m)))
}

/// Why a machine can't move gracefully, if it can't.
fn movable(m: &Machine) -> Result<(), String> {
    if m.desired_state != "running" {
        return Err(format!(
            "the machine is {}: a stopped machine resumes on whichever host has room",
            m.desired_state
        ));
    }
    if m.workspace_id.is_none() {
        return Err(
            "the machine has no workspace: its files are only on its host, so it can't move".into(),
        );
    }
    let moving = m.move_from.is_some() && m.state == "pending";
    if m.host_id.is_none() || !(moving || matches!(m.state.as_str(), "starting" | "running")) {
        return Err(format!(
            "the machine is {}: it moves once it runs on a host",
            m.state
        ));
    }
    Ok(())
}

/// A machine a drain can't move, and why.
#[derive(Debug, Clone)]
pub struct Unmovable {
    pub machine: Machine,
    pub why: String,
}

/// Drain a host (§9.6): cordon it, and move each machine it runs to
/// wherever `schedd` finds room, live unless `opts.graceful`. Returns the
/// machines still on it or on their way off, and those that can't move (a
/// live move that gave up among them). Asking again changes nothing but
/// reports how far it got, or allows stopping what's left.
pub async fn drain(
    db: &Db,
    host: Uuid,
    opts: MoveOptions,
    actor: &str,
) -> Result<(Vec<Machine>, Vec<Unmovable>), sqlx::Error> {
    cordon(db, host, true, actor).await?;
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // The host, then its machines by ID, as a heartbeat locks them: the
    // moves' references to the host would otherwise wait on a heartbeat
    // that waits on these machines.
    sqlx::query("select from machines.hosts where id = $1 for update")
        .bind(host)
        .execute(&mut *tx)
        .await?;
    let on: Vec<Machine> = sqlx::query_as(concat!(
        machine!(),
        " where m.host_id = $1 and m.desired_state = 'running' order by m.id for update of m"
    ))
    .bind(host)
    .fetch_all(&mut *tx)
    .await?;
    let (mut moving, mut stuck) = (Vec::new(), Vec::new());
    for m in on {
        if m.state == "pending" && m.move_from.is_none() {
            // Waiting for room on this host: it isn't running here.
            continue;
        }
        let to = m
            .move_to
            .filter(|_| m.move_from == Some(host) && (m.move_named || m.state == "pending"));
        let opts = MoveOptions { to, ..opts };
        match start_move(&mut tx, m.clone(), opts, false, actor, "machine.drain").await? {
            Transition::Changed(m) | Transition::Unchanged(m) => {
                if m.live_move() && m.move_failures >= LIVE_ATTEMPTS && !m.move_allow_stop {
                    let why = m.move_waiting.clone().unwrap_or_default();
                    stuck.push(Unmovable { machine: *m, why });
                } else {
                    moving.push(*m);
                }
            }
            Transition::Conflict(why) => stuck.push(Unmovable { machine: m, why }),
            Transition::NotFound => {}
        }
    }
    tx.commit().await?;
    Ok((moving, stuck))
}

/// Attach to a thread (§14.3). A machine another thread holds moves only with
/// `force`.
pub async fn attach(
    db: &Db,
    id: Uuid,
    thread: Uuid,
    force: bool,
    actor: &str,
) -> Result<Transition, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(Transition::NotFound);
    };
    if m.desired_state == "destroyed" {
        return Ok(Transition::Conflict("the machine is destroyed".into()));
    }
    match m.thread_id {
        Some(t) if t == thread => return Ok(Transition::Unchanged(Box::new(m))),
        Some(t) if !force => {
            return Ok(Transition::Conflict(format!(
                "attached to thread {t}; it must detach it first, or a project owner can force it"
            )));
        }
        _ => {}
    }
    set_thread(&mut tx, id, Some(thread)).await?;
    if let Some(previous) = m.thread_id {
        event(
            &mut tx,
            "machine.detached",
            &m,
            json!({ "actor": actor, "thread": previous, "forced": true }),
        )
        .await?;
    }
    event(
        &mut tx,
        "machine.attached",
        &m,
        json!({ "actor": actor, "thread": thread }),
    )
    .await?;
    let m = fetch(&mut tx, id).await?.expect("locked");
    tx.commit().await?;
    Ok(Transition::Changed(Box::new(m)))
}

pub async fn detach(db: &Db, id: Uuid, actor: &str) -> Result<Transition, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(Transition::NotFound);
    };
    let Some(thread) = m.thread_id else {
        return Ok(Transition::Unchanged(Box::new(m)));
    };
    set_thread(&mut tx, id, None).await?;
    event(
        &mut tx,
        "machine.detached",
        &m,
        json!({ "actor": actor, "thread": thread }),
    )
    .await?;
    let m = fetch(&mut tx, id).await?.expect("locked");
    tx.commit().await?;
    Ok(Transition::Changed(Box::new(m)))
}

async fn set_thread(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    thread: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query("update machines.machines set thread_id = $2, updated_at = now() where id = $1")
        .bind(id)
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Command, terminal or service activity seen by `apid`, for idle spin-down.
pub async fn touch(db: &Db, id: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update machines.machines set last_activity = now() where id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

// ---- Hosts ----

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Host {
    pub id: Uuid,
    pub node: String,
    pub endpoint_id: String,
    pub inventory: Value,
    /// From the node's config.
    pub taints: Vec<String>,
    pub cordoned: bool,
    pub free: Value,
    pub state: String,
    pub last_heartbeat: OffsetDateTime,
    pub registered_at: OffsetDateTime,
    /// The node also runs the control plane (§2.3).
    pub controlplane: bool,
    /// What the machines placed on it take: CPUs and memory of those that
    /// run or are about to, disk of all of them; and what machines moving
    /// to it take (§13.7).
    pub used_capabilities: Vec<String>,
    pub used_slots: i64,
    pub used_cpus: i64,
    pub used_memory_bytes: i64,
    pub used_disk_bytes: i64,
    pub machines: i64,
}

impl Host {
    pub fn inventory(&self) -> Option<proto::Inventory> {
        serde_json::from_value(self.inventory.clone()).ok()
    }

    /// The taints the scheduler sees: the config's, `draining:NoSchedule`
    /// while cordoned, and `controlplane:trusted-only` on a converged node
    /// while the cluster has dedicated workers for other machines (§2.3).
    pub fn effective_taints(&self, converged_only: bool) -> Vec<String> {
        let mut taints: Vec<String> = self.taints.clone();
        if self.controlplane && !converged_only && !taints.iter().any(|t| t == TRUSTED_ONLY) {
            taints.push(TRUSTED_ONLY.into());
        }
        if converged_only {
            taints.retain(|t| t != TRUSTED_ONLY);
        }
        if self.cordoned {
            taints.push(DRAINING.into());
        }
        taints
    }
}

macro_rules! host {
    () => {
        "select h.id, h.node, h.endpoint_id, h.inventory, h.taints, h.cordoned, h.free, \
    h.state, h.last_heartbeat, h.registered_at, \
    exists (select from auth.nodes n where n.name = h.node) as controlplane, \
    array(select distinct cap from machines.machines d cross join lateral unnest(d.capabilities) cap where (d.host_id = h.id and (d.state in ('starting', 'running', 'stopping', 'destroying') or (d.desired_state = 'running' and d.state <> 'pending'))) or (d.move_to = h.id and (d.state = 'pending' or d.move_attempt is not null))) as used_capabilities, \
    coalesce(u.slots, 0)::bigint as used_slots, coalesce(u.cpus, 0)::bigint as used_cpus, coalesce(u.memory, 0)::bigint as used_memory_bytes, \
    coalesce(u.disk, 0)::bigint as used_disk_bytes, coalesce(u.machines, 0)::bigint as machines \
    from machines.hosts h left join lateral ( \
      select count(*) filter (where m.state in ('starting', 'running', 'stopping', 'destroying') or (m.desired_state = 'running' and m.state <> 'pending') or m.host_id <> h.id) as slots, sum(m.cpus) filter (where m.state in ('starting', 'running', 'stopping', 'destroying') or (m.desired_state = 'running' and m.state <> 'pending') or m.host_id <> h.id) as cpus, \
             sum(m.memory_bytes) filter (where m.state in ('starting', 'running', 'stopping', 'destroying') or (m.desired_state = 'running' and m.state <> 'pending') or m.host_id <> h.id) as memory, \
             sum(m.disk_bytes) as disk, count(*) filter (where m.host_id = h.id) as machines \
      from machines.machines m where m.state <> 'destroyed' and (m.host_id = h.id \
        or (m.move_to = h.id and m.state = 'pending' and m.desired_state = 'running') \
        or (m.move_to = h.id and m.move_attempt is not null))) u on true"
    };
}

pub async fn list_hosts(db: &Db) -> Result<Vec<Host>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(host!(), " order by h.node"))
        .fetch_all(&mut *conn)
        .await
}

pub async fn get_host(db: &Db, id: Uuid) -> Result<Option<Host>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(host!(), " where h.id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

pub async fn host_by_node(db: &Db, node: &str) -> Result<Option<Host>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(host!(), " where h.node = $1"))
        .bind(node)
        .fetch_optional(&mut *conn)
        .await
}

/// No host is a dedicated worker: the control-plane nodes are all there is
/// to run machines, so they take any (§2.3). A one-node cluster is one.
pub async fn converged_only(db: &Db) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    let (workers,): (bool,) = sqlx::query_as(
        "select exists (select from machines.hosts h \
         where not exists (select from auth.nodes n where n.name = h.node))",
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(!workers)
}

/// Record a host agent once its node vouched for it. A node keeps its host
/// ID across a new host agent key: its machines' disks are still there.
pub async fn register_host(
    db: &Db,
    node: &str,
    endpoint_id: &str,
    inventory: &proto::Inventory,
    taints: &[String],
) -> Result<Uuid, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // Lock before checking revocation so removal cannot race registration.
    sqlx::query("lock table machines.hosts in share row exclusive mode")
        .execute(&mut *tx)
        .await?;
    let revoked: bool = sqlx::query_scalar(
        "select exists (select from machines.removed_hosts where node = $1 or endpoint_id = $2)",
    )
    .bind(node)
    .bind(endpoint_id)
    .fetch_one(&mut *tx)
    .await?;
    if revoked {
        return Err(sqlx::Error::Protocol("host enrollment revoked".into()));
    }
    let previous: Option<(Uuid, String, String)> = sqlx::query_as(
        "select id, endpoint_id, state from machines.hosts where node = $1 for update",
    )
    .bind(node)
    .fetch_optional(&mut *tx)
    .await?;
    let inventory = serde_json::to_value(inventory).expect("inventory serializes");
    let id = match &previous {
        Some((id, _, _)) => {
            sqlx::query(
                "update machines.hosts set endpoint_id = $2, inventory = $3, taints = $4, \
                 state = 'ready', last_heartbeat = now(), updated_at = now() where id = $1",
            )
            .bind(id)
            .bind(endpoint_id)
            .bind(&inventory)
            .bind(taints)
            .execute(&mut *tx)
            .await?;
            *id
        }
        None => {
            let id = Uuid::now_v7();
            sqlx::query(
                "insert into machines.hosts (id, node, endpoint_id, inventory, taints) \
                 values ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(node)
            .bind(endpoint_id)
            .bind(&inventory)
            .bind(taints)
            .execute(&mut *tx)
            .await?;
            id
        }
    };
    emit_event(
        &mut *tx,
        "host.registered",
        &format!("host:{id}"),
        json!({
            "node": node,
            "endpoint_id": endpoint_id,
            "previous": previous.as_ref().map(|(_, e, _)| e),
            "inventory": inventory,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Endpoint IDs a host agent accepts `anastro/host/1` from: the control
/// plane's nodes (§5.2).
pub async fn trusted_endpoints(conn: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("select endpoint_id from auth.nodes order by name")
        .fetch_all(conn)
        .await
}

/// The endpoint a control-plane node registered (§11.4).
pub async fn node_endpoint(db: &Db, name: &str) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar("select endpoint_id from auth.nodes where name = $1")
        .bind(name)
        .fetch_optional(&mut *conn)
        .await
}

/// Host agents' endpoints, for the enrolled set (§11.4).
pub async fn host_endpoints(
    conn: &mut PgConnection,
) -> Result<Vec<(String, Uuid, String)>, sqlx::Error> {
    sqlx::query_as("select endpoint_id, id, node from machines.hosts")
        .fetch_all(conn)
        .await
}

#[derive(Debug)]
pub enum Beat {
    Ok(proto::HeartbeatResponse),
    /// No such host, or it registered another endpoint since.
    Unknown,
}

/// Record what a host runs and return what it should (level-triggered: the
/// full desired set every time).
pub async fn heartbeat(
    db: &Db,
    endpoint_id: &str,
    hb: &proto::Heartbeat,
    interval_secs: u64,
) -> Result<Beat, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let host: Option<(String, String)> =
        sqlx::query_as("select endpoint_id, state from machines.hosts where id = $1 for update")
            .bind(hb.host_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((endpoint, state)) = host else {
        return Ok(Beat::Unknown);
    };
    if endpoint != endpoint_id {
        return Ok(Beat::Unknown);
    }
    sqlx::query(
        "update machines.hosts set last_heartbeat = now(), state = 'ready', free = $2, \
         updated_at = case when state <> 'ready' then now() else updated_at end where id = $1",
    )
    .bind(hb.host_id)
    .bind(json!({
        "cpus": hb.free.cpus,
        "memory_bytes": hb.free.memory_bytes,
        "disk_bytes": hb.free.disk_bytes,
    }))
    .execute(&mut *tx)
    .await?;
    if state != "ready" {
        emit_event(
            &mut *tx,
            "host.recovered",
            &format!("host:{}", hb.host_id),
            json!({ "from": state }),
        )
        .await?;
    }

    // Its machines, and those live-moving here (§9.6).
    let machines: Vec<Machine> = sqlx::query_as(concat!(
        machine!(),
        " where m.host_id = $1 or (m.move_to = $1 and m.move_attempt is not null) \
         order by m.id for update of m"
    ))
    .bind(hb.host_id)
    .fetch_all(&mut *tx)
    .await?;
    for m in &machines {
        let here = m.host_id == Some(hb.host_id);
        if let Some(o) = hb.machines.iter().find(|o| o.machine_id == m.id) {
            let report = o
                .migration
                .as_ref()
                .filter(|r| m.move_attempt == Some(r.attempt));
            match report.map(|r| &r.outcome) {
                Some(proto::MigrationOutcome::Done { pause_ms }) => {
                    complete_live_move(&mut tx, m, *pause_ms).await?;
                    continue;
                }
                Some(proto::MigrationOutcome::Failed { error, restarted }) => {
                    fail_live_move(&mut tx, m, error, *restarted).await?;
                }
                None => {}
            }
            if here {
                observe(&mut tx, m, o).await?;
            }
        } else if here && m.desired_state == "destroyed" {
            // Gone from the host: destroyed.
            sqlx::query(
                "update machines.machines set state = 'destroyed', host_id = null, ip = null, \
                 destroyed_at = now(), updated_at = now() where id = $1",
            )
            .bind(m.id)
            .execute(&mut *tx)
            .await?;
            event(
                &mut tx,
                "machine.destroyed",
                m,
                json!({ "host": hb.host_id }),
            )
            .await?;
        }
    }

    let machines: Vec<Machine> = sqlx::query_as(concat!(
        machine!(),
        " where (m.host_id = $1 or (m.move_to = $1 and m.move_attempt is not null)) \
           and m.desired_state <> 'destroyed' order by m.created_at"
    ))
    .bind(hb.host_id)
    .fetch_all(&mut *tx)
    .await?;
    let peers: Vec<(Uuid, String, Value)> =
        sqlx::query_as("select id, endpoint_id, inventory from machines.hosts")
            .fetch_all(&mut *tx)
            .await?;
    let peer = |id: Option<Uuid>| peers.iter().find(|p| Some(p.0) == id);
    let mut desired = Vec::new();
    for m in &machines {
        let mut d = proto::DesiredMachine {
            machine_id: m.id,
            generation: m.generation as u64,
            // A machine waiting for room on its host keeps its disk there.
            state: if m.desired_state == "running" && m.state != "pending" {
                proto::DesiredState::Running
            } else {
                proto::DesiredState::Stopped
            },
            spec: m.spec(),
            migrate: None,
            incoming: None,
        };
        match m.move_attempt {
            Some(attempt) if m.host_id != Some(hb.host_id) => {
                let Some((_, from, _)) = peer(m.host_id) else {
                    continue;
                };
                d.state = proto::DesiredState::Running;
                d.incoming = Some(proto::MigrateIn {
                    attempt,
                    from: from.clone(),
                });
            }
            Some(attempt) => {
                if let Some((_, to, inventory)) = peer(m.move_to) {
                    d.migrate = Some(proto::MigrateOut {
                        attempt,
                        to: to.clone(),
                        addrs: serde_json::from_value::<proto::Inventory>(inventory.clone())
                            .map(|i| i.addrs)
                            .unwrap_or_default(),
                        max_pause_ms: m.move_max_pause_ms.unwrap_or(1000).max(0) as u64,
                    });
                }
            }
            None => {}
        }
        desired.push(d);
    }
    let trusted = trusted_endpoints(&mut tx).await?;
    tx.commit().await?;
    Ok(Beat::Ok(proto::HeartbeatResponse {
        desired,
        trusted,
        heartbeat_interval_secs: interval_secs,
        benchmark: None,
    }))
}

/// What to keep as `unportable_since` for a report of `lag` seconds: kept
/// as it was while within [`UNPORTABLE_SLACK`] of what the lag says, so a
/// steady lag reported every heartbeat isn't a write each time.
fn unportable_since(
    kept: Option<OffsetDateTime>,
    lag: Option<u64>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let reported = now - time::Duration::seconds(lag? as i64);
    match kept {
        Some(k) if (k - reported).abs() <= UNPORTABLE_SLACK => Some(k),
        _ => Some(reported),
    }
}

const UNPORTABLE_SLACK: time::Duration = time::Duration::seconds(30);

/// Take one machine's report. Only a report for the current generation
/// changes its state; any report counts as activity.
async fn observe(
    tx: &mut Transaction<'_, Postgres>,
    m: &Machine,
    o: &proto::ObservedMachine,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update machines.machines set last_activity = $2 \
         where id = $1 and $2 > coalesce(last_activity, '-infinity')",
    )
    .bind(m.id)
    .bind(o.last_activity)
    .execute(&mut **tx)
    .await?;
    let since = unportable_since(
        m.unportable_since,
        o.portability_lag_secs,
        OffsetDateTime::now_utc(),
    );
    if since != m.unportable_since {
        sqlx::query("update machines.machines set unportable_since = $2 where id = $1")
            .bind(m.id)
            .bind(since)
            .execute(&mut **tx)
            .await?;
    }
    if o.generation as i64 != m.generation || m.state == "destroying" || m.state == "pending" {
        return Ok(());
    }
    let state = match o.state {
        proto::ObservedState::Starting => "starting",
        proto::ObservedState::Running => "running",
        proto::ObservedState::Stopping => "stopping",
        proto::ObservedState::Stopped => "stopped",
        proto::ObservedState::Failed => "failed",
    };
    if state == m.state && o.ip == m.ip && o.error == m.error {
        return Ok(());
    }
    sqlx::query(
        "update machines.machines set state = $2, ip = $3, error = $4, updated_at = now(), \
         running_since = case when $2 = 'running' then coalesce(running_since, now()) end where id = $1",
    )
    .bind(m.id)
    .bind(state)
    .bind(&o.ip)
    .bind(&o.error)
    .execute(&mut **tx)
    .await?;
    if state != m.state {
        event(
            tx,
            &format!("machine.{state}"),
            m,
            json!({ "from": m.state, "host": m.host_id, "error": o.error }),
        )
        .await?;
    }
    Ok(())
}

pub async fn cordon(
    db: &Db,
    id: Uuid,
    cordoned: bool,
    actor: &str,
) -> Result<Option<bool>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let changed: Option<bool> = sqlx::query_scalar(
        "update machines.hosts h set cordoned = $2, updated_at = now() \
         from (select id, cordoned as before from machines.hosts where id = $1 for update) o \
         where h.id = o.id returning o.before <> $2",
    )
    .bind(id)
    .bind(cordoned)
    .fetch_optional(&mut *tx)
    .await?;
    if changed == Some(true) {
        emit_event(
            &mut *tx,
            if cordoned {
                "host.cordoned"
            } else {
                "host.uncordoned"
            },
            &format!("host:{id}"),
            json!({ "actor": actor }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(changed)
}

// ---- Scheduling and reconciling (schedd) ----

/// Machines waiting for a host, oldest first.
pub async fn pending(db: &Db, limit: i64) -> Result<Vec<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        machine!(),
        " where m.state = 'pending' and m.desired_state = 'running' order by m.created_at limit $1"
    ))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// Place a pending machine on `host`, if nothing changed it since it was read.
pub async fn assign(
    db: &Db,
    id: Uuid,
    generation: i64,
    host: Uuid,
    node: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(false);
    };
    if m.generation != generation || m.state != "pending" || m.desired_state != "running" {
        return Ok(false);
    }
    give_slot(&mut tx, id).await?;
    sqlx::query(concat!(
        "update machines.machines set host_id = $2, state = 'starting', generation = generation + 1, \
         error = null, updated_at = now(), ",
        clear_move!(),
        " where id = $1",
    ))
    .bind(id)
    .bind(host)
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        "machine.scheduled",
        &m,
        json!({ "host": host, "node": node, "previous_host": m.host_id }),
    )
    .await?;
    if let Some(from) = m.move_from {
        sqlx::query("update machines.machines set last_move = $2 where id = $1")
            .bind(id)
            .bind(json!({
                "live": false,
                "from": m.move_from_node,
                "to": node,
                "at": OffsetDateTime::now_utc().unix_timestamp(),
            }))
            .execute(&mut *tx)
            .await?;
        event(
            &mut tx,
            "machine.moved",
            &m,
            json!({ "from": from, "from_node": m.move_from_node, "host": host, "node": node, "head": m.head, "live": false }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The live moves (§9.6) that may begin: asked for, not under way, not given
/// up, of machines that run where they were asked to leave; oldest first.
/// And those under way, for `schedd` to time out.
pub async fn live_moves(db: &Db) -> Result<(Vec<Machine>, Vec<Machine>), sqlx::Error> {
    let mut conn = db.read().await?;
    let all: Vec<Machine> = sqlx::query_as(concat!(
        machine!(),
        " where m.move_from is not null and m.move_from = m.host_id and m.move_mode = 'live' \
           and m.desired_state = 'running' and m.state in ('starting', 'running') \
         order by m.updated_at"
    ))
    .fetch_all(&mut *conn)
    .await?;
    Ok(all.into_iter().partition(|m| m.move_attempt.is_none()))
}

/// Begin a live move's attempt to `to`, which has room (§9.6): both hosts'
/// next heartbeats carry it, the source's as `migrate`, the target's as
/// `incoming`. The machine runs on its host meanwhile.
pub async fn begin_live_move(
    db: &Db,
    id: Uuid,
    generation: i64,
    to: Uuid,
    node: &str,
    max_pause: std::time::Duration,
) -> Result<Option<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(None);
    };
    if m.generation != generation
        || !m.live_move()
        || m.move_from != m.host_id
        || m.move_attempt.is_some()
    {
        return Ok(None);
    }
    let attempt = Uuid::now_v7();
    sqlx::query(
        "update machines.machines set move_to = $2, move_attempt = $3, move_attempt_at = now(), \
         move_max_pause_ms = $4, move_waiting = null, updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(to)
    .bind(attempt)
    .bind(max_pause.as_millis().min(i32::MAX as u128) as i32)
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        "machine.live_moving",
        &m,
        json!({ "from": m.host_id, "from_node": m.host_node, "to": to, "to_node": node, "attempt": attempt, "try": m.move_failures + 1 }),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(attempt))
}

/// A live move's attempt succeeded: the machine runs on its target.
async fn complete_live_move(
    tx: &mut Transaction<'_, Postgres>,
    m: &Machine,
    pause_ms: Option<u64>,
) -> Result<(), sqlx::Error> {
    let to = m.move_to.expect("an attempt has a target");
    let max = m.move_max_pause_ms.map(i64::from);
    let over = matches!((pause_ms, max), (Some(p), Some(max)) if p as i64 > max);
    sqlx::query(concat!(
        "update machines.machines set host_id = move_to, generation = generation + 1, \
         error = null, updated_at = now(), last_move = $2, ",
        clear_move!(),
        " where id = $1",
    ))
    .bind(m.id)
    .bind(json!({
        "live": true,
        "from": m.host_node,
        "to": m.move_to_node,
        "pause_ms": pause_ms,
        "max_pause_ms": max,
        "at": OffsetDateTime::now_utc().unix_timestamp(),
    }))
    .execute(&mut **tx)
    .await?;
    event(
        tx,
        "machine.moved",
        m,
        json!({
            "from": m.host_id, "from_node": m.host_node, "host": to, "node": m.move_to_node,
            "live": true, "attempt": m.move_attempt, "pause_ms": pause_ms, "max_pause_ms": max,
            "over_max_pause": over,
        }),
    )
    .await?;
    if over {
        tracing::warn!(machine = %m.id, pause_ms, max_pause_ms = max, "a live move paused the machine longer than max_pause");
    }
    Ok(())
}

/// A live move's attempt failed (§9.6): the machine runs on its host still.
/// It's tried once more, on another host unless the move named one; after
/// that the move gives up and waits, or falls back to a graceful one if it
/// may stop the machine.
async fn fail_live_move(
    tx: &mut Transaction<'_, Postgres>,
    m: &Machine,
    error: &str,
    restarted: bool,
) -> Result<(), sqlx::Error> {
    let failures = m.move_failures + 1;
    let to = m.move_to_node.as_deref().unwrap_or("its target");
    let (mode, why) = if failures < LIVE_ATTEMPTS {
        (
            "live",
            format!("a live move to {to} failed ({error}): trying again"),
        )
    } else if m.move_allow_stop {
        (
            "graceful",
            format!("live moves failed ({error}): moving it gracefully"),
        )
    } else {
        (
            "live",
            format!(
                "it can't live-move ({error}); it keeps running here: allow stopping it to move it gracefully"
            ),
        )
    };
    sqlx::query(
        "update machines.machines set move_failures = $2, move_avoid = array_append(move_avoid, move_to), \
         move_to = case when move_named then move_to end, move_attempt = null, move_attempt_at = null, \
         move_mode = $3, move_waiting = $4, updated_at = now() where id = $1",
    )
    .bind(m.id)
    .bind(failures)
    .bind(mode)
    .bind(&why)
    .execute(&mut **tx)
    .await?;
    event(
        tx,
        "machine.move_failed",
        m,
        json!({
            "attempt": m.move_attempt, "from": m.host_id, "to": m.move_to, "to_node": m.move_to_node,
            "error": error, "restarted": restarted, "failures": failures, "then": mode,
        }),
    )
    .await?;
    Ok(())
}

/// Fail live attempts that ran past `timeout`, or whose target went away:
/// the hosts never said how they ended.
pub async fn expire_live_moves(
    db: &Db,
    timeout: std::time::Duration,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let stale: Vec<(Uuid, bool)> = sqlx::query_as(
        "select m.id, m.move_attempt_at < now() - make_interval(secs => $1) from machines.machines m \
         left join machines.hosts t on t.id = m.move_to \
         where m.move_attempt is not null \
           and (m.move_attempt_at < now() - make_interval(secs => $1) or t.state is distinct from 'ready') \
         for update of m skip locked",
    )
    .bind(timeout.as_secs_f64())
    .fetch_all(&mut *tx)
    .await?;
    let mut out = Vec::new();
    for (id, timed_out) in stale {
        let m = fetch(&mut tx, id).await?.expect("locked");
        let why = if timed_out {
            format!("it didn't finish within {}s", timeout.as_secs())
        } else {
            "its target isn't ready".to_owned()
        };
        fail_live_move(&mut tx, &m, &why, false).await?;
        out.push(id);
    }
    tx.commit().await?;
    Ok(out)
}

/// A live move that gave up, of a machine that may be stopped now (a drain
/// with `on_no_capacity = "stop"`): it moves gracefully instead.
pub async fn move_gracefully(db: &Db, id: Uuid, why: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(false);
    };
    if !m.live_move() || m.move_attempt.is_some() {
        return Ok(false);
    }
    sqlx::query(
        "update machines.machines set move_mode = 'graceful', move_allow_stop = true, \
         move_to = case when move_named then move_to end, move_waiting = $2, updated_at = now() \
         where id = $1",
    )
    .bind(id)
    .bind(why)
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        "machine.move_graceful",
        &m,
        json!({ "reason": why }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Stop a machine a drain that may stop it has no room for (§9.6): it
/// resumes wherever there's room on next use (§14.2).
pub async fn stop_unplaceable(db: &Db, id: Uuid, why: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(false);
    };
    if m.move_from.is_none() || m.move_from != m.host_id || m.move_attempt.is_some() {
        return Ok(false);
    }
    sqlx::query(concat!(
        "update machines.machines set desired_state = 'stopped', generation = generation + 1, \
         updated_at = now(), ",
        clear_move!(),
        " where id = $1",
    ))
    .bind(id)
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        "machine.spin_down",
        &m,
        json!({ "actor": "schedd", "reason": "drain", "detail": why }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Say why a pending machine waits, once.
pub async fn unschedulable(db: &Db, id: Uuid, why: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(());
    };
    if m.error.as_deref() == Some(why) || m.state != "pending" {
        return Ok(());
    }
    sqlx::query("update machines.machines set error = $2, updated_at = now() where id = $1")
        .bind(id)
        .bind(why)
        .execute(&mut *tx)
        .await?;
    event(
        &mut tx,
        "machine.unschedulable",
        &m,
        json!({ "reason": why }),
    )
    .await?;
    tx.commit().await
}

/// Machines asked to move gracefully that still run where they were (§13.7),
/// oldest first: `schedd` looks for a target for each.
pub async fn moves(db: &Db) -> Result<Vec<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        machine!(),
        " where m.move_from is not null and m.move_from = m.host_id \
           and m.move_mode is distinct from 'live' \
           and m.desired_state = 'running' and m.state in ('starting', 'running') \
         order by m.updated_at"
    ))
    .fetch_all(&mut *conn)
    .await
}

/// Begin the handover to `to`, which has room: the machine is pending, so
/// its host checkpoints and stops it, unmounts its workspace and releases
/// the lease; `schedd` places it on `to` once no runner holds the branch.
pub async fn begin_move(
    db: &Db,
    id: Uuid,
    generation: i64,
    to: Uuid,
    node: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(false);
    };
    if m.generation != generation || m.move_from.is_none() || m.move_from != m.host_id {
        return Ok(false);
    }
    sqlx::query(
        "update machines.machines set state = 'pending', move_to = $2, move_waiting = null, \
         generation = generation + 1, updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        "machine.moving",
        &m,
        json!({ "from": m.host_id, "from_node": m.host_node, "to": to, "to_node": node }),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Say why a move waits, once.
pub async fn move_waits(db: &Db, id: Uuid, why: &str) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(());
    };
    if m.move_waiting.as_deref() == Some(why) || m.move_from.is_none() {
        return Ok(());
    }
    sqlx::query("update machines.machines set move_waiting = $2 where id = $1")
        .bind(id)
        .bind(why)
        .execute(&mut *tx)
        .await?;
    event(
        &mut tx,
        "machine.move_waiting",
        &m,
        json!({ "reason": why }),
    )
    .await?;
    tx.commit().await
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostChange {
    pub host: Uuid,
    pub node: String,
    pub state: &'static str,
    /// Machines moved off it (lost only).
    pub machines: Vec<Uuid>,
}

/// Hosts that stopped heartbeating (§6.7, §14.10). Past `unreachable` a host
/// is `unreachable` and its machines stay put; past `lost` it is `lost`: its
/// running machines go back to pending to be placed elsewhere, its stopped
/// ones lose their host (their disk was there), and the bash runs on them
/// are recorded as interrupted, never re-run. `schedd` then fences their
/// branches (§13.7). With no `lost`, no host is lost yet.
pub async fn expire_hosts(
    db: &Db,
    unreachable: std::time::Duration,
    lost: Option<std::time::Duration>,
) -> Result<Vec<HostChange>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let mut changes = Vec::new();
    let silent: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
        "select id, node, state, coalesce(last_heartbeat < now() - make_interval(secs => $2), false) from machines.hosts \
         where state <> 'lost' and last_heartbeat < now() - make_interval(secs => $1) for update",
    )
    .bind(unreachable.as_secs_f64())
    .bind(lost.map(|d| d.as_secs_f64()))
    .fetch_all(&mut *tx)
    .await?;
    // The only host's machines have nowhere else to go: they wait for it,
    // their disks and saved VMs with them (§9.6).
    let (nodes,): (i64,) = sqlx::query_as(
        "select count(*) from (select name from auth.nodes union select node from machines.hosts) n",
    )
    .fetch_one(&mut *tx)
    .await?;
    for (host, node, state, is_lost) in silent {
        let is_lost = is_lost && nodes > 1;
        let new = if is_lost { "lost" } else { "unreachable" };
        if new == state {
            continue;
        }
        sqlx::query("update machines.hosts set state = $2, updated_at = now() where id = $1")
            .bind(host)
            .bind(new)
            .execute(&mut *tx)
            .await?;
        let mut moved = Vec::new();
        if is_lost {
            moved = lose_machines(&mut tx, host).await?;
        }
        emit_event(
            &mut *tx,
            &format!("host.{new}"),
            &format!("host:{host}"),
            json!({ "node": node, "from": state, "machines": moved }),
        )
        .await?;
        changes.push(HostChange {
            host,
            node,
            state: new,
            machines: moved,
        });
    }
    tx.commit().await?;
    Ok(changes)
}

async fn lose_machines(
    tx: &mut Transaction<'_, Postgres>,
    host: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let machines: Vec<Machine> =
        sqlx::query_as(concat!(machine!(), " where m.host_id = $1 for update of m"))
            .bind(host)
            .fetch_all(&mut **tx)
            .await?;
    let mut moved = Vec::new();
    for m in &machines {
        let state = match m.desired_state.as_str() {
            "destroyed" => "destroyed",
            "running" => "pending",
            _ => "stopped",
        };
        // A machine with a workspace resumes elsewhere from its branch's
        // last Portable snapshot once `schedd` fences the lost writer
        // (§13.7); one without starts again from its environment.
        sqlx::query(concat!(
            "update machines.machines set host_id = null, state = $2, ip = null, \
             running_since = null, generation = generation + 1, error = 'host lost', updated_at = now(), ",
            clear_move!(),
            ", destroyed_at = case when $2 = 'destroyed' then now() end where id = $1",
        ))
        .bind(m.id)
        .bind(state)
        .execute(&mut **tx)
        .await?;
        let interrupted = sqlx::query(
            "update machines.bash_runs set status = 'interrupted', error = 'the machine''s host was lost', \
             finished_at = now() where machine_id = $1 and status = 'running'",
        )
        .bind(m.id)
        .execute(&mut **tx)
        .await?
        .rows_affected();
        event(
            tx,
            if state == "destroyed" {
                "machine.destroyed"
            } else {
                "machine.host_lost"
            },
            m,
            json!({ "host": host, "state": state, "interrupted_runs": interrupted }),
        )
        .await?;
        moved.push(m.id);
    }
    Ok(moved)
}

/// Spin down running machines with no command, terminal or service activity
/// for `idle` (§14.2), attached or not. A machine with a bash call under way
/// isn't idle.
pub async fn spin_down_idle(db: &Db, idle: std::time::Duration) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let idle_machines: Vec<Machine> = sqlx::query_as(concat!(machine!(), " where m.state = 'running' and m.desired_state = 'running' \
           and greatest(m.last_activity, m.running_since) < now() - make_interval(secs => $1) \
           and not exists (select from machines.bash_runs r where r.machine_id = m.id and r.status = 'running') \
         for update of m skip locked"
    ))
    .bind(idle.as_secs_f64())
    .fetch_all(&mut *tx)
    .await?;
    for m in &idle_machines {
        sqlx::query(
            "update machines.machines set desired_state = 'stopped', generation = generation + 1, \
             updated_at = now() where id = $1",
        )
        .bind(m.id)
        .execute(&mut *tx)
        .await?;
        event(
            &mut tx,
            "machine.spin_down",
            m,
            json!({ "actor": "schedd", "reason": "idle", "last_activity": m.last_activity }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(idle_machines.into_iter().map(|m| m.id).collect())
}

/// Machines a host was given but hasn't started within `timeout` fail, with
/// the reason; resuming one tries again.
pub async fn fail_stuck(db: &Db, timeout: std::time::Duration) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let stuck: Vec<Machine> = sqlx::query_as(concat!(
        machine!(),
        " where m.state = 'starting' and m.updated_at < now() - make_interval(secs => $1) \
         for update of m skip locked"
    ))
    .bind(timeout.as_secs_f64())
    .fetch_all(&mut *tx)
    .await?;
    for m in &stuck {
        sqlx::query(
            "update machines.machines set state = 'failed', error = $2, updated_at = now() where id = $1",
        )
        .bind(m.id)
        .bind(format!(
            "the host didn't start it within {}s",
            timeout.as_secs()
        ))
        .execute(&mut *tx)
        .await?;
        event(
            &mut tx,
            "machine.failed",
            m,
            json!({ "from": "starting", "host": m.host_id, "error": "start timed out" }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(stuck.into_iter().map(|m| m.id).collect())
}

// ---- Bash runs ----

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BashRun {
    pub id: Uuid,
    pub machine_id: Uuid,
    pub idempotency_key: String,
    pub command: String,
    pub commit: bool,
    pub status: String,
    pub host_id: Option<Uuid>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub output: String,
    pub error: Option<String>,
    pub started_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
    pub fs_before: Option<String>,
    pub fs_after: Option<String>,
    pub checkpoint_error: Option<String>,
}

#[derive(Debug)]
pub enum StartRun {
    Started(Uuid),
    /// A run with this key exists: its record, never a second run.
    Existing(Box<BashRun>),
}

/// Claim an idempotency key for a command on a machine (§14.9).
pub async fn start_run(
    db: &Db,
    machine: Uuid,
    key: &str,
    command: &str,
    commit: bool,
    host: Option<Uuid>,
    apid: Option<&str>,
) -> Result<StartRun, sqlx::Error> {
    let mut conn = db.write().await?;
    let id = Uuid::now_v7();
    let inserted = sqlx::query(
        "insert into machines.bash_runs (id, machine_id, idempotency_key, command, commit, host_id, apid_node) \
         values ($1, $2, $3, $4, $5, $6, $7) on conflict (machine_id, idempotency_key) do nothing",
    )
    .bind(id)
    .bind(machine)
    .bind(key)
    .bind(command)
    .bind(commit)
    .bind(host)
    .bind(apid)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if inserted == 1 {
        sqlx::query("update machines.machines set last_activity = now() where id = $1")
            .bind(machine)
            .execute(&mut *conn)
            .await?;
        return Ok(StartRun::Started(id));
    }
    let run = sqlx::query_as(
        "select * from machines.bash_runs where machine_id = $1 and idempotency_key = $2",
    )
    .bind(machine)
    .bind(key)
    .fetch_one(&mut *conn)
    .await?;
    Ok(StartRun::Existing(Box::new(run)))
}

/// The bash calls `apid` on `node` was running when it stopped, marked
/// interrupted as it starts again (§14.10): nothing else finishes their
/// records, and they're never run again. The commands themselves may have
/// run on to their end in the machine. Returns how many.
pub async fn interrupt_orphaned_runs(db: &Db, node: &str) -> Result<u64, sqlx::Error> {
    let mut conn = db.write().await?;
    let done = sqlx::query(
        "update machines.bash_runs set status = 'interrupted', finished_at = now(), \
         error = 'apid restarted while the command ran; it may have run on in the machine' \
         where apid_node = $1 and status = 'running'",
    )
    .bind(node)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    Ok(done)
}

/// A running command's output goes on through another host: its machine
/// live-moved there (§9.6).
pub async fn move_run(db: &Db, id: Uuid, host: Uuid) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query("update machines.bash_runs set host_id = $2 where id = $1 and status = 'running'")
        .bind(id)
        .bind(host)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

pub async fn find_run(
    db: &Db,
    machine: Uuid,
    key: &str,
) -> Result<Option<Box<BashRun>>, sqlx::Error> {
    let mut conn = db.read().await?;
    Ok(sqlx::query_as::<_, BashRun>(
        "select * from machines.bash_runs where machine_id = $1 and idempotency_key = $2",
    )
    .bind(machine)
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?
    .map(Box::new))
}

pub async fn get_run(db: &Db, id: Uuid) -> Result<Option<BashRun>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as("select * from machines.bash_runs where id = $1")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

#[derive(Debug, Clone, Default)]
pub struct RunResult {
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub output: String,
    pub error: Option<String>,
    /// The checkpoint a committing call took after it (§14.5).
    pub fs_before: Option<String>,
    pub fs_after: Option<String>,
    pub checkpoint_error: Option<String>,
}

/// Record how a run ended. A run already ended (the host was declared lost
/// meanwhile) keeps its first record.
pub async fn finish_run(db: &Db, id: Uuid, result: &RunResult) -> Result<(), sqlx::Error> {
    let mut output = result.output.as_str();
    if output.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output = &output[..end];
    }
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let machine: Option<Uuid> = sqlx::query_scalar(
        "update machines.bash_runs set status = $2, exit_code = $3, signal = $4, output = $5, \
         error = $6, fs_before = $7, fs_after = $8, checkpoint_error = $9, finished_at = now() \
         where id = $1 and status = 'running' returning machine_id",
    )
    .bind(id)
    .bind(if result.exited {
        "exited"
    } else {
        "interrupted"
    })
    .bind(result.exit_code)
    .bind(result.signal)
    .bind(output)
    .bind(&result.error)
    .bind(&result.fs_before)
    .bind(&result.fs_after)
    .bind(&result.checkpoint_error)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(machine) = machine {
        sqlx::query("update machines.machines set last_activity = now() where id = $1")
            .bind(machine)
            .execute(&mut *tx)
            .await?;
        emit_event(
            &mut *tx,
            "machine.bash",
            &format!("machine:{machine}"),
            json!({
                "run": id,
                "status": if result.exited { "exited" } else { "interrupted" },
                "exit_code": result.exit_code,
                "signal": result.signal,
                "fs_before": result.fs_before,
                "fs_after": result.fs_after,
            }),
        )
        .await?;
    }
    tx.commit().await
}

// ---- Workspaces (§13.11, §14.8) ----

/// Move the machine to another branch of its workspace (a restore, §14.8):
/// its host remounts at the next heartbeat. The old branch stays in its
/// history.
pub async fn set_branch(
    db: &Db,
    id: Uuid,
    branch: Uuid,
    actor: &str,
) -> Result<Transition, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(Transition::NotFound);
    };
    if m.desired_state == "destroyed" {
        return Ok(Transition::Conflict("the machine is destroyed".into()));
    }
    if sqlx::query_scalar::<_, bool>("select exists(select from dwfs.workstation_mounts where machine_id=$1 and expires_at>now())")
        .bind(id).fetch_one(&mut *tx).await? {
        return Ok(Transition::Conflict("workspace is reserved by a workstation; unmount it first".into()));
    }
    // A running machine restarts on its host to remount: until the host
    // reports it running on the new branch, it's starting, so a bash call
    // waits for it rather than reaching a VM on its way down.
    sqlx::query(
        "update machines.machines set branch_id = $2, generation = generation + 1, \
         state = case when state = 'running' then 'starting' else state end, \
         updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(branch)
    .execute(&mut *tx)
    .await?;
    event(
        &mut tx,
        "machine.restored",
        &m,
        json!({ "actor": actor, "from_branch": m.branch_id, "branch": branch, "from_head": m.head }),
    )
    .await?;
    let m = fetch(&mut tx, id).await?.expect("locked");
    tx.commit().await?;
    Ok(Transition::Changed(Box::new(m)))
}

/// A snapshot in a machine's history: committed on one of its workspace's
/// branches.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct HistoryEntry {
    pub id: String,
    pub parent: Option<String>,
    pub branch_id: Option<Uuid>,
    pub state: String,
    pub created_at: OffsetDateTime,
    pub committed_at: Option<OffsetDateTime>,
}

/// The machine's committed snapshots, newest first (§14.8): every branch of
/// its workspace, so what a restore left behind is still there.
pub async fn history(
    db: &Db,
    workspace: Uuid,
    limit: i64,
) -> Result<Vec<HistoryEntry>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select id, parent, branch_id, state, created_at, committed_at from dwfs.snapshots \
         where workspace_id = $1 and committed_at is not null \
         order by seq desc limit $2",
    )
    .bind(workspace)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// The workspace a snapshot was committed in, and the machines working in
/// it (destroyed ones too), for deciding who may fork or restore it.
pub async fn snapshot_workspace(
    db: &Db,
    snapshot: &str,
) -> Result<Option<(Uuid, Uuid, Vec<Uuid>)>, sqlx::Error> {
    let mut conn = db.read().await?;
    let row: Option<(Uuid, Uuid)> =
        sqlx::query_as("select workspace_id, org_id from dwfs.snapshots where id = $1")
            .bind(snapshot)
            .fetch_optional(&mut *conn)
            .await?;
    let Some((workspace, org)) = row else {
        return Ok(None);
    };
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "select distinct project_id from machines.machines where workspace_id = $1",
    )
    .bind(workspace)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some((workspace, org, projects)))
}

/// Workspaces whose machines sit on a host that holds no grant for them:
/// `(workspace, host endpoint)`, for `schedd` to grant RW (§13.10). A live
/// move's target needs one too: it takes the lease in the move's pause.
pub async fn missing_grants(db: &Db) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select distinct m.workspace_id, h.endpoint_id from machines.machines m \
         join machines.hosts h on h.id = m.host_id or (h.id = m.move_to and m.move_attempt is not null) \
         where m.workspace_id is not null and m.state <> 'destroyed' \
           and not exists (select from dwfs.grants g where g.workspace_id = m.workspace_id \
                           and g.runner = h.endpoint_id and g.mode = 'rw' \
                           and g.revoked_at is null \
                           and (g.expires_at is null or g.expires_at > now()))",
    )
    .fetch_all(&mut *conn)
    .await
}

/// Grants held by runners that aren't the host of the workspace's machine
/// (or its live move's target) any more: `(workspace, runner)`, for `schedd`
/// to revoke. An RO grant for reading snapshots (§13.11) stays until it
/// expires.
pub async fn stale_grants(db: &Db) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select g.workspace_id, g.runner from dwfs.grants g \
         join machines.machines m on m.workspace_id = g.workspace_id \
         left join machines.hosts h on h.id = m.host_id \
         left join machines.hosts t on t.id = m.move_to and m.move_attempt is not null \
         where h.endpoint_id is distinct from g.runner and t.endpoint_id is distinct from g.runner \
           and g.revoked_at is null \
           and not (g.mode = 'ro' and g.expires_at > now()) \
           and not exists (select from dwfs.leases l where l.workspace_id = g.workspace_id \
                           and l.runner = g.runner and l.released_at is null and l.expires_at > now())",
    )
    .fetch_all(&mut *conn)
    .await
}

/// Branches of destroyed machines' workspaces that are still retention
/// roots, for `schedd` to retire (§13.11).
pub async fn retirable_branches(db: &Db) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select b.id from machines.machines m join dwfs.branches b on b.workspace_id = m.workspace_id \
         where m.state = 'destroyed' and b.retired_at is null",
    )
    .fetch_all(&mut *conn)
    .await
}

/// The runner holding a live RW lease on the branch, if any.
pub async fn branch_writer(db: &Db, branch: Uuid) -> Result<Option<String>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select runner from dwfs.leases where branch_id = $1 and mode = 'rw' \
         and released_at is null and expires_at > now() order by epoch desc limit 1",
    )
    .bind(branch)
    .fetch_optional(&mut *conn)
    .await
}

/// Writers a placed machine's new host must not share its branch with:
/// unreleased, unexpired leases on the branch held by another runner
/// (`(branch, runner)`). A lost host's lease is fenced this way (§13.7). A
/// live move's target holds the lease before the move is recorded (§9.6).
pub async fn foreign_writers(db: &Db) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select distinct l.branch_id, l.runner from machines.machines m \
         join machines.hosts h on h.id = m.host_id \
         left join machines.hosts t on t.id = m.move_to and m.move_attempt is not null \
         join dwfs.leases l on l.branch_id = m.branch_id \
         where m.state in ('starting', 'running') and l.mode = 'rw' \
           and l.released_at is null and l.expires_at > now() and l.runner <> h.endpoint_id \
           and l.runner is distinct from t.endpoint_id",
    )
    .fetch_all(&mut *conn)
    .await
}

// ---- Rebalancing (§9.6) ----

/// A rebalance: `schedd` live-moves machines until no host's load is more
/// than one machine's share above the mean.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Rebalance {
    pub id: Uuid,
    pub requested_by: String,
    /// A rollout asked for it: nothing moves with `[machines.drain]
    /// rebalance = false`.
    pub after_rollout: bool,
    pub requested_at: OffsetDateTime,
    pub finished_at: Option<OffsetDateTime>,
    /// The moves still to ask for, as `schedd` last planned them.
    pub planned: Value,
    /// Why it ended without moving anything, if it did.
    pub note: Option<String>,
}

/// A move a rebalance asked for.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RebalanceMove {
    pub machine_id: Uuid,
    pub name: String,
    pub from_host: Option<Uuid>,
    pub to_host: Option<Uuid>,
    pub from_node: String,
    pub to_node: String,
    pub memory_bytes: i64,
    /// `moving`, `moved` or `skipped`.
    pub state: String,
    pub why: Option<String>,
}

macro_rules! rebalance {
    () => {
        "select id, requested_by, after_rollout, requested_at, finished_at, planned, note \
         from machines.rebalances"
    };
}

/// Ask for a rebalance, or get the one under way: there's one at a time. One
/// a rollout asked for that an operator asks for again runs whatever the
/// config says.
pub async fn request_rebalance(
    db: &Db,
    after_rollout: bool,
    actor: &str,
) -> Result<Rebalance, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let id = Uuid::now_v7();
    let inserted = sqlx::query(
        "insert into machines.rebalances (id, requested_by, after_rollout) values ($1, $2, $3) \
         on conflict ((true)) where finished_at is null do nothing",
    )
    .bind(id)
    .bind(actor)
    .bind(after_rollout)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted == 1 {
        emit_event(
            &mut *tx,
            "hosts.rebalance",
            &format!("rebalance:{id}"),
            json!({ "actor": actor, "after_rollout": after_rollout }),
        )
        .await?;
    } else if !after_rollout {
        sqlx::query(
            "update machines.rebalances set after_rollout = false where finished_at is null",
        )
        .execute(&mut *tx)
        .await?;
    }
    let r = sqlx::query_as(concat!(rebalance!(), " where finished_at is null"))
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(r)
}

pub async fn get_rebalance(db: &Db, id: Uuid) -> Result<Option<Rebalance>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(rebalance!(), " where id = $1"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
}

/// The rebalance under way, if any.
pub async fn current_rebalance(db: &Db) -> Result<Option<Rebalance>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(rebalance!(), " where finished_at is null"))
        .fetch_optional(&mut *conn)
        .await
}

/// The moves a rebalance asked for, in the order it asked.
pub async fn rebalance_moves(db: &Db, id: Uuid) -> Result<Vec<RebalanceMove>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select r.machine_id, m.name, r.from_host, r.to_host, r.from_node, r.to_node, \
         r.memory_bytes, r.state, r.why from machines.rebalance_moves r \
         join machines.machines m on m.id = r.machine_id \
         where r.rebalance_id = $1 order by r.asked_at, m.name",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await
}

/// What's left to ask for, as `schedd` planned it this pass.
pub async fn plan_rebalance(db: &Db, id: Uuid, planned: &Value) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update machines.rebalances set planned = $2 \
         where id = $1 and finished_at is null and planned is distinct from $2",
    )
    .bind(id)
    .bind(planned)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Nothing is left to move, or nothing may (`note` says why).
pub async fn finish_rebalance(db: &Db, id: Uuid, note: Option<&str>) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let done = sqlx::query(
        "update machines.rebalances set finished_at = now(), planned = '[]', note = $2 \
         where id = $1 and finished_at is null",
    )
    .bind(id)
    .bind(note)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if done {
        let (moved, skipped): (i64, i64) = sqlx::query_as(
            "select count(*) filter (where state = 'moved'), count(*) filter (where state = 'skipped') \
             from machines.rebalance_moves where rebalance_id = $1",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        emit_event(
            &mut *tx,
            "hosts.rebalanced",
            &format!("rebalance:{id}"),
            json!({ "moved": moved, "skipped": skipped, "note": note }),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(done)
}

/// Machines that run, or are on their way to a host, for `schedd` to weigh
/// hosts' loads by.
pub async fn running(db: &Db) -> Result<Vec<Machine>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(concat!(
        machine!(),
        " where m.desired_state = 'running' and m.state <> 'destroyed' \
           and (m.host_id is not null or m.move_to is not null) order by m.created_at"
    ))
    .fetch_all(&mut *conn)
    .await
}

/// Machines with a bash call under way (§14.9).
pub async fn running_bash(db: &Db) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select distinct machine_id from machines.bash_runs where status = 'running'",
    )
    .fetch_all(&mut *conn)
    .await
}

/// Ask a rebalance's move of a machine running on `from`: live, to `to`, as
/// `Machine.Move` does (§13.7). Not of one that's moving already, has moved
/// in this rebalance, or has a bash call under way.
pub async fn rebalance_move(
    db: &Db,
    rebalance: Uuid,
    id: Uuid,
    from: Uuid,
    to: Uuid,
    to_node: &str,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(false);
    };
    let (open, asked, bash): (bool, bool, bool) = sqlx::query_as(
        "select exists (select from machines.rebalances where id = $1 and finished_at is null), \
                exists (select from machines.rebalance_moves where rebalance_id = $1 and machine_id = $2), \
                exists (select from machines.bash_runs where machine_id = $2 and status = 'running')",
    )
    .bind(rebalance)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !open
        || asked
        || bash
        || m.host_id != Some(from)
        || m.move_from.is_some()
        || m.state != "running"
    {
        return Ok(false);
    }
    let opts = MoveOptions {
        to: Some(to),
        graceful: false,
        allow_stop: false,
    };
    let from_node = m.host_node.clone().unwrap_or_default();
    let memory = m.memory_bytes;
    if !matches!(
        start_move(&mut tx, m, opts, true, "schedd", "machine.rebalance").await?,
        Transition::Changed(_)
    ) {
        return Ok(false);
    }
    sqlx::query(
        "insert into machines.rebalance_moves \
         (rebalance_id, machine_id, from_host, to_host, from_node, to_node, memory_bytes, state) \
         values ($1, $2, $3, $4, $5, $6, $7, 'moving')",
    )
    .bind(rebalance)
    .bind(id)
    .bind(from)
    .bind(to)
    .bind(from_node)
    .bind(to_node)
    .bind(memory)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// A rebalance's move ended: `moved`, or `skipped` and why. With `cancel`,
/// the machine's move is called off too, unless an attempt is under way:
/// it keeps running where it is.
pub async fn end_rebalance_move(
    db: &Db,
    rebalance: Uuid,
    id: Uuid,
    moved: bool,
    why: Option<&str>,
    cancel: bool,
) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let m = lock(&mut tx, id).await?;
    if let Some(m) = m.filter(|_| cancel && !moved) {
        if m.move_attempt.is_some() {
            return Ok(false);
        }
        if m.move_from.is_some() && m.move_from == m.host_id && m.state != "pending" {
            sqlx::query(concat!(
                "update machines.machines set updated_at = now(), ",
                clear_move!(),
                " where id = $1"
            ))
            .bind(id)
            .execute(&mut *tx)
            .await?;
            event(
                &mut tx,
                "machine.move_cancelled",
                &m,
                json!({ "actor": "schedd", "reason": "rebalance", "detail": why }),
            )
            .await?;
        }
    }
    let ended = sqlx::query(
        "update machines.rebalance_moves set state = $3, why = $4, ended_at = now() \
         where rebalance_id = $1 and machine_id = $2 and state = 'moving'",
    )
    .bind(rebalance)
    .bind(id)
    .bind(if moved { "moved" } else { "skipped" })
    .bind(why)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    tx.commit().await?;
    Ok(ended)
}

/// A removed worker cannot enroll again until a cluster admin admits it.
pub async fn enrollment_revoked(db: &Db, node: &str, endpoint: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select exists (select from machines.removed_hosts where node = $1 or endpoint_id = $2)",
    )
    .bind(node)
    .bind(endpoint)
    .fetch_one(&mut *conn)
    .await
}

/// Read revocations from the primary: a lagging replica must never refresh a
/// relay's admission snapshot with a pre-removal view.
pub async fn removed_host_endpoints(db: &Db) -> Result<Vec<(String, String)>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query_as("select node, endpoint_id from machines.removed_hosts order by node")
        .fetch_all(&mut *conn)
        .await
}

/// Remove an empty, cordoned worker. Locks exclude placements, heartbeats,
/// registrations and new/renewed leases until revocation commits. Never fence
/// a live runner or discard the only copy of a machine's disk.
pub async fn remove_host(
    db: &Db,
    id: Uuid,
    detach_stopped: bool,
    actor: &str,
) -> Result<Result<(), String>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    sqlx::query(
        "lock table machines.hosts, machines.machines, dwfs.grants in share row exclusive mode",
    )
    .execute(&mut *tx)
    .await?;
    let h: Option<(String, String, bool)> = sqlx::query_as(
        "select node, endpoint_id, cordoned from machines.hosts where id = $1 for update",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((node, endpoint, cordoned)) = h else {
        return Ok(Err("host no longer exists".into()));
    };
    if !cordoned {
        return Ok(Err("cordon and drain the host before removing it".into()));
    }
    let unsafe_machines: i64 = sqlx::query_scalar(
        "select count(*) from machines.machines where (host_id = $1 or move_from = $1 or move_to = $1) \
         and state <> 'destroyed' and not ($2 and host_id = $1 and state = 'stopped' \
         and desired_state = 'stopped' and workspace_id is not null and branch_id is not null and move_from is null and move_to is null)")
        .bind(id).bind(detach_stopped).fetch_one(&mut *tx).await?;
    if unsafe_machines != 0 {
        return Ok(Err(format!(
            "{unsafe_machines} machines still own this host or have moves involving it; finish draining first. Checkpointed stopped machines require detach_stopped; local disks cannot be detached"
        )));
    }
    // Drain outstanding grant readers before locking leases. An AcquireLease
    // holds its grant FOR SHARE while inserting a lease, so reversing these
    // locks could deadlock with that acquisition.
    sqlx::query("delete from dwfs.grants where runner = $1")
        .bind(&endpoint)
        .execute(&mut *tx)
        .await?;
    sqlx::query("lock table dwfs.leases in share row exclusive mode")
        .execute(&mut *tx)
        .await?;
    let leases: i64 = sqlx::query_scalar("select count(*) from dwfs.leases where runner = $1 and released_at is null and expires_at > now()")
        .bind(&endpoint).fetch_one(&mut *tx).await?;
    if leases != 0 {
        return Ok(Err(format!(
            "{leases} live filesystem leases remain; stop the runner and wait for release or expiry"
        )));
    }
    // A stopped runner can still own the only copy of a sealed checkpoint.
    // Detaching it would let the scheduler resume elsewhere and abandon that
    // copy. An empty branch needs no upload; every nonempty head must be portable.
    let local_heads: i64 = sqlx::query_scalar(
        "select count(*) from machines.machines m \
         join dwfs.branches b on b.id = m.branch_id \
         join dwfs.snapshots s on s.id = b.head \
         where m.host_id = $1 and m.state <> 'destroyed' \
         and (s.portable_at is null or s.state <> 'portable')",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if local_heads != 0 {
        return Ok(Err(format!(
            "{local_heads} filesystem checkpoints are not portable; finish uploading them before removing the host"
        )));
    }
    sqlx::query(
        "insert into machines.removed_hosts (node, endpoint_id, removed_by) values ($1, $2, $3)",
    )
    .bind(&node)
    .bind(&endpoint)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from machines.hosts where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    emit_event(&mut *tx, "host.removed", &format!("host:{id}"), json!({"node": node, "endpoint_id": endpoint, "detach_stopped": detach_stopped, "by": actor})).await?;
    tx.commit().await?;
    Ok(Ok(()))
}

pub async fn admit_host(db: &Db, node: &str, actor: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let removed = sqlx::query("delete from machines.removed_hosts where node = $1")
        .bind(node)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        != 0;
    if removed {
        emit_event(
            &mut *tx,
            "host.admitted",
            &format!("node:{node}"),
            json!({"by": actor}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(removed)
}

/// Keep a thread-created machine beyond archive expiry. Serialized with expiry.
pub async fn retain(db: &Db, id: Uuid, retained: bool, actor: &str) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    let Some(m) = lock(&mut tx, id).await? else {
        return Ok(false);
    };
    if m.desired_state == "destroyed" {
        return Ok(false);
    }
    sqlx::query("update machines.machines set retained = $2, updated_at = now() where id = $1")
        .bind(id)
        .bind(retained)
        .execute(&mut *tx)
        .await?;
    event(
        &mut tx,
        "machine.retention",
        &m,
        json!({"actor": actor, "retained": retained}),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Thread-created machines only. A new attachment, retention, a snapshot pin,
/// or unarchiving the creator protects them. The normal destroy transition
/// leaves the host responsible for its final checkpoint and unmount.
pub async fn destroy_archived(
    db: &Db,
    after: std::time::Duration,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.write().await?;
    let mut tx = conn.begin().await?;
    // Reconcile archives made by older nodes too. Those archives did not
    // detach/stop machines, so expiry cannot rely on the API event alone.
    let archived: Vec<Uuid> = sqlx::query_scalar(
        "select t.id from threads.threads t where t.archived_at is not null \
         and exists (select from machines.machines m where m.thread_id = t.id) \
         order by t.id for update of t skip locked",
    )
    .fetch_all(&mut *tx)
    .await?;
    for thread in archived {
        archive_thread_machines(&mut tx, thread, "schedd:archived").await?;
    }

    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select m.id from machines.machines m join threads.threads t on t.id = m.creator_id \
         where m.creator_kind = 'thread' and t.archived_at < now() - make_interval(secs => $1) \
         and not m.retained and m.thread_id is null and m.desired_state <> 'destroyed' \
         and not exists (select from dwfs.pins p join dwfs.snapshots s on s.id = p.snapshot_id \
           where s.workspace_id = m.workspace_id or p.snapshot_id = (select head from dwfs.branches where id = m.branch_id)) \
         order by m.id for update of m, t skip locked",
    )
    .bind(after.as_secs_f64())
    .fetch_all(&mut *tx)
    .await?;
    let mut destroyed = Vec::new();
    for id in ids {
        // A pin may have committed while SELECT was waiting for this machine
        // lock. Recheck with a fresh statement snapshot under the same lock
        // the pins trigger takes, before making destruction irreversible.
        let pinned: bool = sqlx::query_scalar(
            "select exists (select from machines.machines m left join dwfs.branches b on b.id = m.branch_id \
             join dwfs.pins p on true join dwfs.snapshots s on s.id = p.snapshot_id \
             where m.id = $1 and (m.workspace_id = s.workspace_id or b.head = p.snapshot_id))",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !pinned
            && matches!(
                request_in(&mut tx, id, Request::Destroy, "schedd:archive_expired").await?,
                Transition::Changed(_)
            )
        {
            destroyed.push(id);
        }
    }
    tx.commit().await?;
    Ok(destroyed)
}

pub(crate) async fn archive_thread_machines(
    tx: &mut Transaction<'_, Postgres>,
    thread: Uuid,
    actor: &str,
) -> Result<(), sqlx::Error> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select id from machines.machines where thread_id = $1 order by id for update",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?;
    for id in ids {
        if let Some(m) = fetch(tx, id).await? {
            set_thread(tx, id, None).await?;
            event(
                tx,
                "machine.detached",
                &m,
                json!({"actor": actor, "thread": thread, "reason": "archived"}),
            )
            .await?;
            request_in(tx, id, Request::SpinDown, actor).await?;
        }
    }
    Ok(())
}

/// What the package firewall refused for a machine, from its host agent:
/// the machine's `machine.package_refused` event.
pub async fn package_refused(
    db: &Db,
    machine: Uuid,
    project: Uuid,
    mut payload: Value,
) -> Result<(), sqlx::Error> {
    payload["project"] = json!(project);
    let mut conn = db.write().await?;
    emit_event(
        &mut *conn,
        "machine.package_refused",
        &format!("machine:{machine}"),
        payload,
    )
    .await?;
    Ok(())
}

/// The machine's package refusals, newest first: when each was recorded,
/// and what its host agent said.
pub async fn package_refusals(
    db: &Db,
    machine: Uuid,
    limit: i64,
) -> Result<Vec<(OffsetDateTime, Value)>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select created_at, payload from core.events \
         where subject = $1 and type = 'machine.package_refused' \
         order by id desc limit $2",
    )
    .bind(format!("machine:{machine}"))
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unportable_since_moves_only_past_the_slack() {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
        let at = |secs: i64| Some(now - time::Duration::seconds(secs));
        assert_eq!(unportable_since(None, None, now), None);
        assert_eq!(unportable_since(at(60), None, now), None, "all Portable");
        assert_eq!(unportable_since(None, Some(60), now), at(60));
        assert_eq!(unportable_since(at(60), Some(75), now), at(60), "kept");
        assert_eq!(unportable_since(at(60), Some(5), now), at(5), "caught up");
    }
}
