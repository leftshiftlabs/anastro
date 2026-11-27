//! Rebalancing (§9.6 step 6): after a rollout, live-move machines,
//! `parallel` at a time per host, while a move leaves the hosts more even.
//!
//! A host's load is what placement counts against its memory ([`place`]
//! spreads machines by the memory they leave): the memory of the machines
//! that run on it or are on their way to it, as a share of its own. Hosts
//! are weighed within their migration group (a machine live-moves only
//! inside it), among the group's ready, uncordoned dedicated workers, or its
//! converged nodes if it has no workers. Placement prefers workers, so
//! machines aren't moved onto converged nodes beside them, and those on one
//! (a drained worker's, say) move to the workers first, whenever one takes
//! them.
//!
//! How even a group is: the sum over its hosts of each one's memory times
//! its load squared, which only a perfectly even group minimises. A machine
//! moves when that drops, to the host in its group it drops most for; with
//! hosts the same size, when the target with the machine ends below where
//! the source was. Every move lowers the sum, so a rebalance can't move
//! machines back and forth, and six equal machines on three equal hosts end
//! two apiece. The target must take it as any live move's target must (its
//! tolerations, the caps, the migration group and Cloud Hypervisor
//! versions). Moved are only machines that run, have a workspace (one
//! without can't move), aren't moving already, have no bash call under way
//! and haven't moved in this rebalance; from the most loaded host first, the
//! biggest that qualifies first. Each pass plans afresh from where machines
//! are, counting those under way as arrived, and asks the moves it may: none
//! to or from a host with `parallel` live moves under way.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use anastro_db::Db;
use anastro_db::machines::{self as db, DRAINING, LIVE_ATTEMPTS, Machine};
use serde::Serialize;
use uuid::Uuid;

use crate::place::{self, Candidate, Live, Need};
use crate::{Error, Options, Pass};

/// A host as a rebalance weighs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// Its room, as placement sees it.
    pub room: Candidate,
    /// Its memory.
    pub memory: i64,
    /// The memory of the machines that run on it or are on their way to it.
    pub load: i64,
}

/// A move a rebalance would ask for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Planned {
    pub machine: Uuid,
    pub name: String,
    pub from: Uuid,
    pub to: Uuid,
    pub from_node: String,
    pub to_node: String,
    pub memory_bytes: i64,
}

/// The host a machine's memory counts on: the one it's on its way to, or
/// the one it runs on.
pub fn counts_on(m: &Machine) -> Option<Uuid> {
    if let Some(to) = m.move_to
        && (m.move_attempt.is_some() || m.state == "pending" || (m.live_move() && m.move_named))
    {
        return Some(to);
    }
    m.host_id
        .filter(|_| matches!(m.state.as_str(), "starting" | "running"))
}

/// The hosts a rebalance may move machines between, with their loads.
pub fn hosts(listed: &[db::Host], converged_only: bool, running: &[Machine]) -> Vec<Host> {
    listed
        .iter()
        .filter_map(|h| {
            let memory = h.inventory()?.memory_bytes as i64;
            let room = Candidate::from_host(h, converged_only);
            let usable = room.ready
                && !h.cordoned
                && !room.taints.iter().any(|t| t == DRAINING)
                && !room.migration_group.is_empty()
                && memory > 0;
            usable.then(|| Host {
                load: running
                    .iter()
                    .filter(|m| counts_on(m) == Some(h.id))
                    .map(|m| m.memory_bytes)
                    .sum(),
                room,
                memory,
            })
        })
        .collect()
}

/// The moves that even out `hosts`, in order, from the `movable` machines
/// (each running on one of them).
pub fn plan(hosts: &[Host], movable: &[Machine]) -> Vec<Planned> {
    let mut hosts = hosts.to_vec();
    let mut left: Vec<&Machine> = movable.iter().collect();
    let mut out = Vec::new();
    while let Some(p) = next(&hosts, &left) {
        let need = need(
            left.iter().find(|m| m.id == p.machine).unwrap(),
            &hosts,
            p.from,
            p.to,
        );
        let mut rooms: Vec<Candidate> = hosts.iter().map(|h| h.room.clone()).collect();
        place::reserve(&mut rooms, p.to, &need);
        for (h, room) in hosts.iter_mut().zip(rooms) {
            h.room = room;
            if h.room.id == p.to {
                h.load += p.memory_bytes;
            }
            if h.room.id == p.from {
                h.load -= p.memory_bytes;
                h.room.free_cpus += need.cpus;
                h.room.free_memory += need.memory;
            }
        }
        left.retain(|m| m.id != p.machine);
        out.push(p);
    }
    out
}

/// What a live move of `m` from `from` to `to` needs of its target.
fn need(m: &Machine, hosts: &[Host], from: Uuid, to: Uuid) -> Need {
    let source = hosts.iter().find(|h| h.room.id == from).map(|h| &h.room);
    Need {
        live: Some(Live {
            migration_group: source
                .map(|s| s.migration_group.clone())
                .unwrap_or_default(),
            hypervisor: source.map(|s| s.hypervisor.clone()).unwrap_or_default(),
            tried: Vec::new(),
        }),
        ..Need::moving(m, from, Some(to))
    }
}

/// How `a`'s load compares with `b`'s, each a share of its memory.
fn heavier(a: &Host, b: &Host) -> Ordering {
    (i128::from(a.load) * i128::from(b.memory)).cmp(&(i128::from(b.load) * i128::from(a.memory)))
}

/// The best move now, if any.
fn next(hosts: &[Host], movable: &[&Machine]) -> Option<Planned> {
    let rooms: Vec<Candidate> = hosts.iter().map(|h| h.room.clone()).collect();
    let mut groups: Vec<&str> = hosts
        .iter()
        .map(|h| h.room.migration_group.as_str())
        .collect();
    groups.sort_unstable();
    groups.dedup();
    let mut best: Option<(&Host, bool, Planned)> = None;
    for group in groups {
        let mut members: Vec<&Host> = hosts
            .iter()
            .filter(|h| h.room.migration_group == group)
            .collect();
        // Beside workers, a converged node only gives its machines to them.
        let workers = members.iter().any(|h| !h.room.controlplane);
        let beside = |h: &Host| workers && h.room.controlplane;
        members.sort_by(|a, b| {
            beside(b)
                .cmp(&beside(a))
                .then_with(|| heavier(b, a))
                .then_with(|| a.room.node.cmp(&b.room.node))
        });
        'sources: for h in &members {
            let mut on: Vec<&&Machine> = movable
                .iter()
                .filter(|m| m.host_id == Some(h.room.id))
                .collect();
            on.sort_by(|a, b| {
                b.memory_bytes
                    .cmp(&a.memory_bytes)
                    .then(a.name.cmp(&b.name))
            });
            for m in on {
                let mem = i128::from(m.memory_bytes);
                // Moving m from h to t changes Σ load² / memory by
                // m · ((2t + m) / t's − (2h − m) / h's): it evens the group
                // out if that's negative, the more the lower the first term.
                let gain = |t: &Host| (2 * i128::from(t.load) + mem, i128::from(t.memory));
                let mut targets: Vec<&&Host> = members
                    .iter()
                    .filter(|t| t.room.id != h.room.id && !beside(t))
                    .collect();
                targets.sort_by(|a, b| {
                    let ((an, ad), (bn, bd)) = (gain(a), gain(b));
                    (an * bd)
                        .cmp(&(bn * ad))
                        .then_with(|| a.room.node.cmp(&b.room.node))
                });
                for t in targets {
                    let (tn, td) = gain(t);
                    if !beside(h)
                        && tn * i128::from(h.memory) >= (2 * i128::from(h.load) - mem) * td
                    {
                        break;
                    }
                    if place::place(&need(m, hosts, h.room.id, t.room.id), &rooms).is_ok() {
                        let p = Planned {
                            machine: m.id,
                            name: m.name.clone(),
                            from: h.room.id,
                            to: t.room.id,
                            from_node: h.room.node.clone(),
                            to_node: t.room.node.clone(),
                            memory_bytes: m.memory_bytes,
                        };
                        // Converged nodes beside workers first, then the
                        // most loaded source across groups.
                        let off = beside(h);
                        if best.as_ref().is_none_or(|(b, b_off, _)| {
                            off.cmp(b_off).then_with(|| heavier(h, b)).is_gt()
                        }) {
                            best = Some((h, off, p));
                        }
                        break 'sources;
                    }
                }
            }
        }
    }
    best.map(|(_, _, p)| p)
}

/// Step 3's start (§9.6): the rebalance under way, if any, takes stock of
/// its moves and asks for the next.
pub async fn step(db: &Db, opts: &Options, out: &mut Pass) -> Result<(), Error> {
    let Some(r) = db::current_rebalance(db).await? else {
        return Ok(());
    };
    if r.after_rollout && !opts.rebalance {
        db::finish_rebalance(db, r.id, Some("[machines.drain] rebalance is off")).await?;
        return Ok(());
    }
    let mut listed = db::list_hosts(db).await?;
    let single = db::converged_only(db).await?;
    let mut running = db::running(db).await?;
    let asked = db::rebalance_moves(db, r.id).await?;
    let rooms: Vec<Candidate> = listed
        .iter()
        .map(|h| Candidate::from_host(h, single))
        .collect();

    // The moves it asked for: arrived, ended otherwise, or still on their way.
    let mut under_way = 0;
    let mut ended = false;
    for mv in asked.iter().filter(|mv| mv.state == "moving") {
        let m = running.iter().find(|m| m.id == mv.machine_id);
        let (moved, why, cancel) = match m {
            None => (false, "it stopped".to_owned(), false),
            Some(m) if m.move_from.is_none() && m.host_id == mv.to_host => {
                (true, String::new(), false)
            }
            Some(m) if m.move_from.is_none() => (false, "its move was called off".into(), false),
            Some(m)
                if m.move_to != mv.to_host
                    || !m.live_move()
                    || listed.iter().any(|h| Some(h.id) == m.host_id && h.cordoned) =>
            {
                (false, "another move took it over".into(), false)
            }
            Some(m) if m.move_attempt.is_none() && m.move_failures >= LIVE_ATTEMPTS => (
                false,
                m.move_waiting
                    .clone()
                    .unwrap_or_else(|| "its live moves failed".into()),
                true,
            ),
            Some(m) if m.move_attempt.is_none() => {
                let fits = rooms
                    .iter()
                    .find(|h| Some(h.id) == m.host_id)
                    .map(|source| place::place(&Need::live(m, source), &rooms));
                match fits {
                    Some(Ok(_)) => {
                        under_way += 1;
                        continue;
                    }
                    Some(Err(why)) => (false, why, true),
                    None => (false, "its host is gone".into(), true),
                }
            }
            Some(_) => {
                under_way += 1;
                continue;
            }
        };
        let why = (!moved).then_some(why);
        if db::end_rebalance_move(db, r.id, mv.machine_id, moved, why.as_deref(), cancel).await? {
            tracing::info!(rebalance = %r.id, machine = %mv.machine_id, name = mv.name, moved, why, "rebalance move ended");
            ended = true;
        } else {
            under_way += 1;
        }
    }
    if ended {
        // Called-off moves put their machines back where they run.
        listed = db::list_hosts(db).await?;
        running = db::running(db).await?;
    }

    let bash: HashSet<Uuid> = db::running_bash(db).await?.into_iter().collect();
    let involved: HashSet<Uuid> = asked.iter().map(|mv| mv.machine_id).collect();
    let weighed = hosts(&listed, single, &running);
    let movable: Vec<Machine> = running
        .iter()
        .filter(|m| {
            m.state == "running"
                && m.workspace_id.is_some()
                && m.move_from.is_none()
                && !bash.contains(&m.id)
                && !involved.contains(&m.id)
                && weighed.iter().any(|h| Some(h.room.id) == m.host_id)
        })
        .cloned()
        .collect();
    let planned = plan(&weighed, &movable);

    // Live moves at a time per host, either end: those under way, and those
    // asked for that name their target.
    let mut busy: HashMap<Uuid, u32> = HashMap::new();
    for m in running.iter().filter(|m| m.live_move()) {
        if let (Some(from), Some(to)) = (m.host_id, m.move_to)
            && (m.move_attempt.is_some() || m.move_named)
        {
            *busy.entry(from).or_default() += 1;
            *busy.entry(to).or_default() += 1;
        }
    }
    let parallel = opts.parallel.max(1);
    let mut held: HashSet<Uuid> = HashSet::new();
    let mut rest = Vec::new();
    for p in planned {
        let free = |h: Uuid| busy.get(&h).copied().unwrap_or(0) < parallel && !held.contains(&h);
        if free(p.from)
            && free(p.to)
            && db::rebalance_move(db, r.id, p.machine, p.from, p.to, &p.to_node).await?
        {
            tracing::info!(rebalance = %r.id, machine = %p.machine, name = p.name, from = p.from_node, to = p.to_node, "rebalancing");
            *busy.entry(p.from).or_default() += 1;
            *busy.entry(p.to).or_default() += 1;
            out.rebalancing.push((p.machine, p.to));
            under_way += 1;
        } else {
            // What comes after it in the plan may count on it.
            held.insert(p.from);
            held.insert(p.to);
            rest.push(p);
        }
    }
    if rest.is_empty() && under_way == 0 {
        db::finish_rebalance(db, r.id, None).await?;
        tracing::info!(rebalance = %r.id, "rebalanced");
    } else {
        db::plan_rebalance(db, r.id, &serde_json::to_value(&rest).unwrap_or_default()).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use time::OffsetDateTime;

    const GIB: i64 = 1 << 30;

    fn host(node: &str, group: &str, hypervisor: &str) -> Host {
        Host {
            room: Candidate {
                free_slots: i64::MAX,
                capabilities: Vec::new(),
                used_capabilities: Vec::new(),
                id: Uuid::new_v4(),
                node: node.into(),
                ready: true,
                taints: Vec::new(),
                controlplane: false,
                environments: vec!["base".into()],
                free_cpus: 64,
                free_memory: 64 * GIB,
                free_disk: 1000 * GIB,
                migration_group: group.into(),
                hypervisor: hypervisor.into(),
            },
            memory: 64 * GIB,
            load: 0,
        }
    }

    fn machine(name: &str, on: &mut Host, memory: i64) -> Machine {
        on.load += memory;
        on.room.free_memory -= memory;
        on.room.free_cpus -= 2;
        let now = OffsetDateTime::now_utc();
        Machine {
            capabilities: Vec::new(),
            retained: false,
            id: Uuid::new_v4(),
            project_id: Uuid::nil(),
            name: name.into(),
            owner_id: Uuid::nil(),
            creator_kind: "user".into(),
            creator_id: Uuid::nil(),
            thread_id: None,
            state: "running".into(),
            desired_state: "running".into(),
            generation: 1,
            host_id: Some(on.room.id),
            host_node: Some(on.room.node.clone()),
            environment: json!({ "kind": "base" }),
            cpus: 2,
            memory_bytes: memory,
            disk_bytes: 10 * GIB,
            env: json!({}),
            tolerations: Vec::new(),
            ip: None,
            error: None,
            last_activity: None,
            running_since: None,
            created_at: now,
            updated_at: now,
            destroyed_at: None,
            workspace_id: Some(Uuid::new_v4()),
            branch_id: Some(Uuid::new_v4()),
            workspace_org: None,
            head: None,
            move_from: None,
            move_to: None,
            move_from_node: None,
            move_to_node: None,
            move_waiting: None,
            slot: None,
            move_mode: None,
            move_named: false,
            move_allow_stop: false,
            move_attempt: None,
            move_attempt_at: None,
            move_failures: 0,
            move_avoid: Vec::new(),
            move_max_pause_ms: None,
            last_move: None,
            unportable_since: None,
        }
    }

    fn moves(p: &[Planned]) -> Vec<(&str, &str)> {
        p.iter()
            .map(|p| (p.from_node.as_str(), p.to_node.as_str()))
            .collect()
    }

    #[test]
    fn evens_out_fully() {
        let (mut a, b, c) = (
            host("a", "g", "v1"),
            host("b", "g", "v1"),
            host("c", "g", "v1"),
        );
        let ms: Vec<Machine> = (0..6)
            .map(|i| machine(&format!("m{i}"), &mut a, 4 * GIB))
            .collect();
        // 24 GiB over three hosts: two machines each.
        let p = plan(&[a, b, c], &ms);
        assert_eq!(moves(&p), [("a", "b"), ("a", "c"), ("a", "b"), ("a", "c")]);
    }

    #[test]
    fn a_balanced_cluster_moves_nothing() {
        let (mut a, mut b) = (host("a", "g", "v1"), host("b", "g", "v1"));
        let ms = vec![
            machine("m1", &mut a, 4 * GIB),
            machine("m2", &mut a, 4 * GIB),
            machine("m3", &mut b, 4 * GIB),
        ];
        assert!(plan(&[a.clone(), b.clone()], &ms).is_empty());
        // One machine on two hosts is as even as they get.
        let (mut a, b) = (host("a", "g", "v1"), host("b", "g", "v1"));
        let ms = vec![machine("m1", &mut a, 4 * GIB)];
        assert!(plan(&[a, b], &ms).is_empty());
    }

    #[test]
    fn weighs_hosts_by_their_memory() {
        let (mut big, mut small) = (host("big", "g", "v1"), host("small", "g", "v1"));
        small.memory = 16 * GIB;
        small.room.free_memory = 16 * GIB;
        // 16 of 64 GiB and 8 of 16: the small one is the loaded one, and
        // after two moves 20 of 64 and 4 of 16 are as even as they get.
        let mut ms: Vec<Machine> = (0..4)
            .map(|i| machine(&format!("b{i}"), &mut big, 4 * GIB))
            .collect();
        ms.extend((0..4).map(|i| machine(&format!("s{i}"), &mut small, 2 * GIB)));
        assert_eq!(
            moves(&plan(&[big, small], &ms)),
            [("small", "big"), ("small", "big")]
        );
    }

    #[test]
    fn stays_in_migration_groups_and_moves_forward_in_versions() {
        let (mut a, other) = (
            host("a", "g1", "cloud-hypervisor v54.0"),
            host("x", "g2", "cloud-hypervisor v54.0"),
        );
        let ms: Vec<Machine> = (0..4)
            .map(|i| machine(&format!("m{i}"), &mut a, 4 * GIB))
            .collect();
        assert!(
            plan(&[a.clone(), other], &ms).is_empty(),
            "no host in its group"
        );
        let older = host("old", "g1", "cloud-hypervisor v53.0");
        assert!(
            plan(&[a.clone(), older], &ms).is_empty(),
            "never back a version"
        );
        let newer = host("new", "g1", "cloud-hypervisor v55.0");
        assert_eq!(moves(&plan(&[a, newer], &ms)), [("a", "new"), ("a", "new")]);
    }

    #[test]
    fn needs_tolerations_and_room() {
        let (mut a, mut tainted) = (host("a", "g", "v1"), host("t", "g", "v1"));
        tainted.room.taints = vec!["gpu:NoSchedule".into()];
        let ms: Vec<Machine> = (0..4)
            .map(|i| machine(&format!("m{i}"), &mut a, 4 * GIB))
            .collect();
        assert!(plan(&[a.clone(), tainted.clone()], &ms).is_empty());
        let mut full = host("f", "g", "v1");
        full.room.free_cpus = 0;
        assert!(plan(&[a, full], &ms).is_empty());
    }

    #[test]
    fn converged_nodes_take_nothing_beside_workers() {
        let (mut w1, w2, mut cp) = (
            host("w1", "g", "v1"),
            host("w2", "g", "v1"),
            host("cp", "g", "v1"),
        );
        cp.room.controlplane = true;
        let ms: Vec<Machine> = (0..4)
            .map(|i| machine(&format!("m{i}"), &mut w1, 4 * GIB))
            .collect();
        assert_eq!(
            moves(&plan(&[w1, w2, cp], &ms)),
            [("w1", "w2"), ("w1", "w2")]
        );
    }

    #[test]
    fn converged_nodes_give_their_machines_to_workers() {
        let (w1, w2, mut cp) = (
            host("w1", "g", "v1"),
            host("w2", "g", "v1"),
            host("cp", "g", "v1"),
        );
        cp.room.controlplane = true;
        let ms: Vec<Machine> = (0..3)
            .map(|i| machine(&format!("m{i}"), &mut cp, 4 * GIB))
            .collect();
        assert_eq!(
            moves(&plan(&[w1.clone(), w2, cp.clone()], &ms)),
            [("cp", "w1"), ("cp", "w2"), ("cp", "w1")]
        );
        let mut full = w1;
        full.room.free_cpus = 0;
        assert!(
            plan(&[full, cp], &ms).is_empty(),
            "they stay while no worker takes them"
        );
    }
}
