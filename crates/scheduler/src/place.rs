//! Where a machine goes (§2.3, §9.6): the hosts it fits on, then the best.
//!
//! A host is a candidate when it's ready, every taint it carries is one the
//! machine tolerates (`draining:NoSchedule` never is), and it has room: CPUs
//! and memory free among machines that run, disk among all it holds. Of
//! those, dedicated workers come before converged nodes, hosts that already
//! have the machine's environment before ones that would build it, the
//! host a stopped machine last ran on (its disk is there), and then the one
//! with the most memory left, so load spreads.
//!
//! A machine with a workspace resumes on any host from its head snapshot
//! (§14.2); one without is pinned to the host its files are on, and so is
//! one whose host still holds its branch's lease (it's still unmounting).
//! A machine that moves (§13.7) never goes back to the host it leaves, and
//! goes only to the host its move names, if it names one. A live move
//! (§9.6) goes only to a host in its host's migration group whose Cloud
//! Hypervisor is no older than its own and at most two versions newer, and
//! not to a host an attempt already failed to; of those, to the newest
//! Cloud Hypervisor first.

use std::cmp::Reverse;

use anastro_agent_proto::Environment;
use anastro_db::machines::{DRAINING, Host, Machine};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub capabilities: Vec<String>,
    pub used_capabilities: Vec<String>,
    pub free_slots: i64,
    pub id: Uuid,
    pub node: String,
    pub ready: bool,
    pub taints: Vec<String>,
    pub controlplane: bool,
    pub environments: Vec<String>,
    pub free_cpus: i64,
    pub free_memory: i64,
    pub free_disk: i64,
    /// Its CPU model and features, with its architecture (§9.6).
    pub migration_group: String,
    /// Its Cloud Hypervisor, as `cloud-hypervisor --version` says.
    pub hypervisor: String,
}

impl Candidate {
    pub fn from_host(h: &Host, converged_only: bool) -> Self {
        let inv = h.inventory();
        let (cpus, memory, disk) = inv.as_ref().map_or((0, 0, 0), |i| {
            (i.cpus as i64, i.memory_bytes as i64, i.disk_bytes as i64)
        });
        let (migration_group, hypervisor) = inv
            .as_ref()
            .map(|i| (i.migration_group.clone(), i.hypervisor.clone()))
            .unwrap_or_default();
        Self {
            capabilities: inv
                .as_ref()
                .map(|i| i.capabilities.clone())
                .unwrap_or_default(),
            used_capabilities: h.used_capabilities.clone(),
            free_slots: inv
                .as_ref()
                .and_then(|i| i.max_machines)
                .map_or(i64::MAX, |max| i64::from(max) - h.used_slots),
            id: h.id,
            node: h.node.clone(),
            ready: h.state == "ready",
            taints: h.effective_taints(converged_only),
            controlplane: h.controlplane,
            environments: inv.map(|i| i.environments).unwrap_or_default(),
            free_cpus: cpus - h.used_cpus,
            free_memory: memory - h.used_memory_bytes,
            free_disk: disk - h.used_disk_bytes,
            migration_group,
            hypervisor,
        }
    }

    /// It can take a live move from a host with this migration group and
    /// Cloud Hypervisor: the same group, and a version Cloud Hypervisor
    /// accepts migrations from (its own or one of its two previous).
    pub fn takes_live(&self, group: &str, hypervisor: &str) -> bool {
        if self.hypervisor.starts_with("tart ")
            || hypervisor.starts_with("tart ")
            || self.migration_group != group
            || group.is_empty()
        {
            return false;
        }
        match (version(hypervisor), version(&self.hypervisor)) {
            (Some(from), Some(to)) => to >= from && to.0 <= from.0 + 2,
            _ => self.hypervisor == hypervisor,
        }
    }
}

/// `cloud-hypervisor v54.0` → `(54, 0)`.
pub fn version(hypervisor: &str) -> Option<(u32, u32)> {
    let v = hypervisor.rsplit(['v', ' ']).next()?;
    let (major, minor) = v.split_once('.').unwrap_or((v, "0"));
    let minor: String = minor.chars().take_while(char::is_ascii_digit).collect();
    Some((major.parse().ok()?, minor.parse().unwrap_or(0)))
}

/// What a live move needs of its target, beyond what any placement does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub migration_group: String,
    pub hypervisor: String,
    /// Hosts an attempt failed to.
    pub tried: Vec<Uuid>,
}

/// What a machine needs of a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub capabilities: Vec<String>,
    pub macos: bool,
    pub cpus: i64,
    pub memory: i64,
    pub disk: i64,
    pub tolerations: Vec<String>,
    pub environment: String,
    /// It must go here: its files are only on this host, or the host still
    /// holds its workspace's lease.
    pub pinned: Option<Uuid>,
    /// Its last host, preferred and needing no disk: its own disk is there.
    pub previous: Option<Uuid>,
    /// Never this host: the one it's moving off.
    pub avoid: Option<Uuid>,
    /// A live move's.
    pub live: Option<Live>,
}

impl Need {
    pub fn of(m: &Machine) -> Self {
        let environment = match serde_json::from_value::<Environment>(m.environment.clone()) {
            Ok(Environment::Nix { flake }) => flake,
            Ok(Environment::Macos) => "macos".into(),
            _ => "base".into(),
        };
        Self {
            capabilities: m.capabilities.clone(),
            macos: m.environment.get("kind").and_then(|k| k.as_str()) == Some("macos"),
            cpus: m.cpus.into(),
            memory: m.memory_bytes,
            disk: m.disk_bytes,
            tolerations: m.tolerations.clone(),
            environment,
            pinned: m.host_id.filter(|_| m.workspace_id.is_none()),
            previous: m.host_id,
            avoid: None,
            live: None,
        }
    }

    /// A machine moving off `from`, to `to` if its move names a host
    /// (§13.7): it needs no disk kept on `from`.
    pub fn moving(m: &Machine, from: Uuid, to: Option<Uuid>) -> Self {
        Self {
            pinned: to,
            previous: None,
            avoid: Some(from),
            ..Self::of(m)
        }
    }

    /// A machine live-moving off `from`, a host with this group and Cloud
    /// Hypervisor (§9.6). A move that names its target is tried there again;
    /// one that doesn't, elsewhere.
    pub fn live(m: &Machine, from: &Candidate) -> Self {
        let named = m.move_to.filter(|_| m.move_named);
        Self {
            live: Some(Live {
                migration_group: from.migration_group.clone(),
                hypervisor: from.hypervisor.clone(),
                tried: if named.is_some() {
                    Vec::new()
                } else {
                    m.move_avoid.clone()
                },
            }),
            ..Self::moving(m, from.id, named)
        }
    }

    /// The disk it needs on `host`: none on the one that has it already.
    pub fn disk_on(&self, host: Uuid) -> i64 {
        if self.previous == Some(host) {
            0
        } else {
            self.disk
        }
    }
}

/// The host for `need`, or why there's none.
pub fn place(need: &Need, hosts: &[Candidate]) -> Result<Uuid, String> {
    let hosts: Vec<&Candidate> = match need.pinned {
        Some(id) => hosts.iter().filter(|h| h.id == id).collect(),
        None => hosts.iter().collect(),
    };
    let hosts: Vec<&Candidate> = hosts
        .into_iter()
        .filter(|h| Some(h.id) != need.avoid)
        .collect();
    if hosts.is_empty() {
        return Err(match (need.pinned, need.avoid) {
            (Some(_), _) => "its host is gone".into(),
            (None, Some(_)) => "no other host is registered".into(),
            (None, None) => "no host is registered".into(),
        });
    }
    let ready: Vec<_> = hosts.iter().filter(|h| h.ready).collect();
    if ready.is_empty() {
        return Err("no host is ready".into());
    }
    let tolerated: Vec<_> = ready
        .iter()
        .filter(|h| {
            h.taints
                .iter()
                .all(|t| t != DRAINING && need.tolerations.contains(t))
        })
        .collect();
    if tolerated.is_empty() {
        let mut taints: Vec<&str> = ready
            .iter()
            .flat_map(|h| h.taints.iter().map(String::as_str))
            .collect();
        taints.sort_unstable();
        taints.dedup();
        return Err(format!(
            "every ready host has a taint it doesn't tolerate ({})",
            taints.join(", ")
        ));
    }
    let tolerated: Vec<_> = tolerated
        .into_iter()
        .filter(|h| {
            let macos = h.hypervisor.starts_with("tart ");
            macos == need.macos
                && need.capabilities.iter().all(|c| {
                    h.capabilities.contains(c)
                        && (!(c.starts_with("gpu:") || c.starts_with("usb:"))
                            || (!h.controlplane
                                && !h.used_capabilities.contains(c)
                                && need.live.is_none()))
                })
        })
        .collect();
    if tolerated.is_empty() {
        return Err("no ready host offers the required environment and capabilities, or a passthrough device is in use".into());
    }
    let tolerated: Vec<_> = match &need.live {
        None => tolerated,
        Some(live) => {
            // Another host than the one that failed, if there is one.
            let untried: Vec<_> = tolerated
                .iter()
                .filter(|h| !live.tried.contains(&h.id))
                .copied()
                .collect();
            let untried = if untried.is_empty() {
                tolerated
            } else {
                untried
            };
            let able: Vec<_> = untried
                .into_iter()
                .filter(|h| h.takes_live(&live.migration_group, &live.hypervisor))
                .collect();
            if able.is_empty() {
                return Err(format!(
                    "no other host can take it live: none has its host's CPU model and features \
                     and a Cloud Hypervisor that accepts {}",
                    live.hypervisor
                ));
            }
            able
        }
    };
    tolerated
        .iter()
        .filter(|h| {
            h.free_slots > 0
                && h.free_cpus >= need.cpus
                && h.free_memory >= need.memory
                && h.free_disk >= need.disk_on(h.id)
        })
        .min_by_key(|h| {
            (
                // A live move goes to the newest Cloud Hypervisor that takes
                // it: during a rollout, a host already upgraded, so the
                // machine moves forward once (§9.6).
                Reverse(need.live.as_ref().and_then(|_| version(&h.hypervisor))),
                h.controlplane,
                !h.environments.contains(&need.environment),
                need.previous != Some(h.id),
                Reverse(h.free_memory - need.memory),
                h.node.clone(),
            )
        })
        .map(|h| h.id)
        .ok_or_else(|| {
            format!(
                "no host has room for {} CPUs, {} MiB of memory and {} GiB of disk",
                need.cpus,
                need.memory >> 20,
                need.disk >> 30
            )
        })
}

/// Take what a placed machine uses off its host, for the rest of the pass.
pub fn reserve(hosts: &mut [Candidate], host: Uuid, need: &Need) {
    if let Some(h) = hosts.iter_mut().find(|h| h.id == host) {
        h.used_capabilities.extend(
            need.capabilities
                .iter()
                .filter(|c| c.starts_with("gpu:") || c.starts_with("usb:"))
                .cloned(),
        );
        h.free_slots -= 1;
        h.free_cpus -= need.cpus;
        h.free_memory -= need.memory;
        h.free_disk -= need.disk_on(host);
    }
}

/// Give back what [`reserve`] took: a moving machine's target counts it
/// already (§13.7), until it's placed there.
pub fn unreserve(hosts: &mut [Candidate], host: Uuid, need: &Need) {
    if let Some(h) = hosts.iter_mut().find(|h| h.id == host) {
        h.used_capabilities
            .retain(|c| !need.capabilities.contains(c));
        h.free_slots = h.free_slots.saturating_add(1);
        h.free_cpus += need.cpus;
        h.free_memory += need.memory;
        h.free_disk += need.disk_on(host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: i64 = 1 << 30;

    fn host(node: &str) -> Candidate {
        Candidate {
            free_slots: i64::MAX,
            capabilities: Vec::new(),
            used_capabilities: Vec::new(),
            id: Uuid::new_v4(),
            node: node.into(),
            ready: true,
            taints: Vec::new(),
            controlplane: false,
            environments: vec!["base".into()],
            free_cpus: 8,
            free_memory: 32 * GIB,
            free_disk: 500 * GIB,
            migration_group: "g1".into(),
            hypervisor: "cloud-hypervisor v54.0".into(),
        }
    }

    fn need() -> Need {
        Need {
            capabilities: Vec::new(),
            macos: false,
            cpus: 2,
            memory: 4 * GIB,
            disk: 20 * GIB,
            tolerations: Vec::new(),
            environment: "base".into(),
            pinned: None,
            previous: None,
            avoid: None,
            live: None,
        }
    }

    #[test]
    fn places_macos_by_capability_and_reserves_passthrough_exclusively() {
        let mut linux = host("linux");
        linux.capabilities = vec!["gpu:cuda".into(), "usb:lab".into()];
        let mut mac = host("mac");
        mac.hypervisor = "tart 2.30".into();
        mac.capabilities = vec!["macos".into(), "xcode".into()];
        let mut need = need();
        need.macos = true;
        need.capabilities = vec!["xcode".into()];
        assert_eq!(place(&need, &[linux.clone(), mac.clone()]).unwrap(), mac.id);
        assert!(!mac.takes_live(&mac.migration_group, &mac.hypervisor));
        need.macos = false;
        need.capabilities = vec!["gpu:cuda".into()];
        let mut hosts = vec![linux.clone(), mac];
        assert_eq!(place(&need, &hosts).unwrap(), linux.id);
        reserve(&mut hosts, linux.id, &need);
        assert!(place(&need, &hosts).unwrap_err().contains("capabilities"));
        unreserve(&mut hosts, linux.id, &need);
        assert_eq!(place(&need, &hosts).unwrap(), linux.id);
        hosts[0].controlplane = true;
        assert!(place(&need, &hosts).is_err());
    }

    #[test]
    fn live_moves_stay_in_their_group_and_never_go_back_in_versions() {
        let from = host("w1");
        let live = |tried: Vec<Uuid>| Need {
            avoid: Some(from.id),
            live: Some(Live {
                migration_group: from.migration_group.clone(),
                hypervisor: from.hypervisor.clone(),
                tried,
            }),
            ..need()
        };
        let other_cpu = Candidate {
            migration_group: "g2".into(),
            free_memory: 64 * GIB,
            ..host("w2")
        };
        let older = Candidate {
            hypervisor: "cloud-hypervisor v53.0".into(),
            ..host("w3")
        };
        let too_new = Candidate {
            hypervisor: "cloud-hypervisor v57.0".into(),
            ..host("w4")
        };
        let newer = Candidate {
            hypervisor: "cloud-hypervisor v56.1".into(),
            free_memory: 8 * GIB,
            ..host("w5")
        };
        let same = host("w6");
        let hosts = [
            from.clone(),
            other_cpu.clone(),
            older.clone(),
            too_new.clone(),
            newer.clone(),
            same.clone(),
        ];
        assert_eq!(
            place(&live(vec![]), &hosts),
            Ok(newer.id),
            "the newest Cloud Hypervisor, before the most room left"
        );
        assert_eq!(
            place(&live(vec![newer.id]), &hosts),
            Ok(same.id),
            "another try elsewhere"
        );
        let err = place(&live(vec![same.id, newer.id]), &hosts).unwrap_err();
        assert!(err.contains("can take it live"), "{err}");
        assert_eq!(
            place(&live(vec![same.id]), &[from.clone(), same.clone()]),
            Ok(same.id),
            "the only other host, tried again"
        );
        // A graceful move goes anywhere with room.
        let graceful = Need {
            avoid: Some(from.id),
            ..need()
        };
        assert_eq!(
            place(&graceful, &[from, other_cpu.clone()]),
            Ok(other_cpu.id)
        );

        assert_eq!(version("cloud-hypervisor v54.0"), Some((54, 0)));
        assert_eq!(version("cloud-hypervisor v48.1-dirty"), Some((48, 1)));
        assert_eq!(version("fake"), None);
    }

    #[test]
    fn a_move_never_goes_back() {
        let a = Candidate {
            free_memory: 64 * GIB,
            ..host("w1")
        };
        let b = host("w2");
        let off_a = Need {
            avoid: Some(a.id),
            ..need()
        };
        assert_eq!(place(&off_a, &[a.clone(), b.clone()]), Ok(b.id));
        assert_eq!(
            place(&off_a, std::slice::from_ref(&a)).unwrap_err(),
            "no other host is registered"
        );
        let to_b = Need {
            pinned: Some(b.id),
            ..off_a.clone()
        };
        let mut full = b.clone();
        full.free_cpus = 0;
        assert!(place(&to_b, &[a, full]).unwrap_err().contains("room"));
    }

    #[test]
    fn prefers_dedicated_workers_then_room() {
        let mut cp = host("cp1");
        cp.controlplane = true;
        cp.free_memory = 64 * GIB;
        let small = Candidate {
            free_memory: 8 * GIB,
            ..host("w1")
        };
        let big = host("w2");
        let hosts = [cp.clone(), small, big.clone()];
        assert_eq!(place(&need(), &hosts), Ok(big.id));
        // Only the converged node left: it takes machines when nothing else can.
        assert_eq!(place(&need(), &[cp.clone()]), Ok(cp.id));
    }

    #[test]
    fn taints_need_tolerations_and_draining_takes_nothing() {
        let mut cp = host("cp1");
        cp.taints = vec!["controlplane:trusted-only".into()];
        assert!(place(&need(), &[cp.clone()]).unwrap_err().contains("taint"));
        let trusted = Need {
            tolerations: vec!["controlplane:trusted-only".into()],
            ..need()
        };
        assert_eq!(place(&trusted, &[cp.clone()]), Ok(cp.id));

        let mut cordoned = host("w1");
        cordoned.taints = vec![DRAINING.into()];
        let anything = Need {
            tolerations: vec![DRAINING.into()],
            ..need()
        };
        assert!(place(&anything, &[cordoned]).is_err());
    }

    #[test]
    fn capacity_and_readiness() {
        let mut full = host("w1");
        full.free_cpus = 1;
        let mut down = host("w2");
        down.ready = false;
        assert!(
            place(&need(), &[full.clone()])
                .unwrap_err()
                .contains("room")
        );
        assert_eq!(
            place(&need(), &[down.clone()]).unwrap_err(),
            "no host is ready"
        );
        assert_eq!(place(&need(), &[]).unwrap_err(), "no host is registered");

        let mut hosts = vec![host("w3")];
        let id = hosts[0].id;
        for _ in 0..4 {
            assert_eq!(place(&need(), &hosts), Ok(id));
            reserve(&mut hosts, id, &need());
        }
        assert!(
            place(&need(), &hosts).is_err(),
            "8 CPUs hold four 2-CPU machines"
        );
    }

    #[test]
    fn pinned_machines_wait_for_their_host() {
        let a = host("w1");
        let b = host("w2");
        let pinned = Need {
            pinned: Some(a.id),
            previous: Some(a.id),
            ..need()
        };
        assert_eq!(place(&pinned, &[a.clone(), b.clone()]), Ok(a.id));
        let mut full = a.clone();
        full.free_memory = 0;
        assert!(place(&pinned, &[full, b]).is_err());
    }

    #[test]
    fn stopped_machines_with_workspaces_prefer_their_last_host() {
        let mut a = host("w1");
        a.free_disk = 0;
        let b = host("w2");
        let back = Need {
            previous: Some(a.id),
            ..need()
        };
        assert_eq!(
            place(&back, &[a.clone(), b.clone()]),
            Ok(a.id),
            "its disk is there"
        );
        a.free_memory = 0;
        assert_eq!(place(&back, &[a, b.clone()]), Ok(b.id), "and anywhere else");
    }

    #[test]
    fn prefers_hosts_with_the_environment() {
        let mut builds = host("w1");
        builds.environments.clear();
        builds.free_memory = 64 * GIB;
        let has = host("w2");
        assert_eq!(place(&need(), &[builds, has.clone()]), Ok(has.id));
    }
}
