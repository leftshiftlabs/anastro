//! Reset (§9.4): the node forgets its cluster (its config, secrets, etcd and
//! Postgres data, what `apid` kept) and reboots into maintenance mode, ready
//! for `anastroctl apply --maintenance`. It keeps its key, so it comes back
//! as the same endpoint; a full reset forgets that too, and has the next
//! boot make `/var` again, with a new key sealed to the TPM, as on a new
//! machine. In HA mode the node then rejoins like a replaced one: a new etcd
//! member, a copy of the database, its secrets from its peers.

use std::path::{Path, PathBuf};

use anastro_api_types::{Problem, ResetRequest, ResetResult};
use anastro_config::Config;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use tokio::process::Command;
use utoipa_axum::{router::OpenApiRouter, routes};

use super::backup::{internal, output};
use super::config::{member, reboot_soon};
use super::postgres::{self, Postgres};
use super::{NodeState, etcd, services};
use crate::ApiError;

/// What a reset erases.
pub struct Reset {
    /// The node's iroh key, kept unless the reset is full; its endpoint ID
    /// is next to it, with an `.id` extension.
    pub key: PathBuf,
    /// `machined`'s own directory on `/var`: everything in it but the key
    /// goes (the config, sealed secrets, Postgres and upgrade state).
    pub state_dir: PathBuf,
    /// Files, and directories whose contents go: the unsealed secrets, the
    /// services' data, what `apid` keeps.
    pub erase: Vec<PathBuf>,
}

impl Reset {
    /// Left by a reset in `state_dir` until the node takes a config over the
    /// maintenance API: an `ANASTROCFG` disk still attached holds the config
    /// it was told to forget, so it's ignored.
    pub fn marker(state_dir: &Path) -> PathBuf {
        state_dir.join("reset")
    }
}

pub fn router() -> OpenApiRouter<NodeState> {
    OpenApiRouter::new().routes(routes!(reset))
}

/// Make the node forget its cluster and reboot into maintenance mode. In HA
/// mode it first hands off the Postgres primary if it holds it, and refuses
/// if the other etcd members wouldn't keep quorum without it, unless `force`.
#[utoipa::path(
    post,
    path = "/v1/reset",
    tag = "system",
    operation_id = "reset",
    extensions(("x-roles" = json!(["cluster:admin"]))),
    request_body = ResetRequest,
    responses(
        (status = 200, description = "Erased; the node is rebooting into maintenance mode", body = ResetResult),
        (status = 409, description = "machined doesn't manage this node, the cluster would lose etcd quorum, or the primary can't be handed off", body = Problem),
    )
)]
async fn reset(
    State(state): State<NodeState>,
    Json(req): Json<ResetRequest>,
) -> Result<Json<ResetResult>, ApiError> {
    // A client that gives up mustn't leave the node half erased.
    tokio::spawn(run(state, req))
        .await
        .map_err(internal)?
        .map(Json)
}

fn conflict(msg: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, msg)
}

async fn run(state: NodeState, req: ResetRequest) -> Result<ResetResult, ApiError> {
    let reset = state
        .reset
        .as_deref()
        .ok_or_else(|| conflict("machined doesn't manage this node, so it can't reset it"))?;
    let _applying = state.config.applying.lock().await;
    let mut actions = Vec::new();
    if let Some(cfg) = state.config.config().filter(services::ha) {
        match quorum(&cfg, &state.node).await {
            Ok(()) => {}
            Err(why) if req.force => actions.push(format!("{why}; resetting it anyway")),
            Err(why) => return Err(conflict(format!("{why}; pass --force to reset it anyway"))),
        }
    }
    if let Postgres::Patroni { url, http } = &state.postgres {
        match hand_off(url, http).await {
            Ok(Some(done)) => actions.push(done),
            Ok(None) => {}
            Err(why) if req.force => actions.push(format!("{why}; its replicas fail over")),
            Err(why) => return Err(conflict(format!("{why}; pass --force to reset it anyway"))),
        }
    }
    tracing::warn!(full = req.full, "resetting the node");
    // Not the relay: the reply may go out through it. It keeps nothing.
    let stopping: Vec<&(String, String)> = state
        .services
        .iter()
        .filter(|(_, u)| u != services::RELAY)
        .collect();
    if !stopping.is_empty() {
        output(
            Command::new("systemctl")
                .arg("stop")
                .args(stopping.iter().map(|(_, u)| u)),
        )
        .await?;
        let names: Vec<&str> = stopping.iter().map(|(n, _)| n.as_str()).collect();
        actions.push(format!("stopped {}", names.join(", ")));
    }
    let endpoint_id = std::fs::read_to_string(reset.key.with_extension("id"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|_| !req.full);
    // The config goes with the rest of the state directory. The one in
    // memory stays until the reboot: dropping it would revoke the operator
    // key this request came with before the reply is out.
    erase(reset, req.full).map_err(internal)?;
    actions.push(if req.full {
        "erased its config, secrets, key, etcd and Postgres data".into()
    } else {
        "erased its config, secrets, etcd and Postgres data; kept its key".into()
    });
    if req.full {
        match var_partition(
            &std::fs::read_to_string("/proc/self/mountinfo").map_err(internal)?,
            Path::new("/sys"),
        ) {
            Some(part) => {
                drop_var(&part).await?;
                actions.push(format!(
                    "erased /var's key slots and dropped its partition ({}): the next boot makes it again",
                    part.dev.display()
                ));
            }
            None => actions.push("/var isn't an encrypted partition of its own: it stays".into()),
        }
    } else {
        std::fs::write(Reset::marker(&reset.state_dir), "").map_err(internal)?;
    }
    actions.push("rebooting into maintenance mode".into());
    tracing::warn!("reset: rebooting into maintenance mode");
    reboot_soon();
    Ok(ResetResult {
        node: state.node.clone(),
        endpoint_id,
        actions,
        rebooting: true,
    })
}

/// The other etcd members keep quorum without this node's: enough of them
/// are healthy. Asks this node's etcd for the members, or a peer's.
async fn quorum(cfg: &Config, node: &str) -> Result<(), String> {
    let peers = etcd::peers(cfg);
    let mine = peers
        .iter()
        .find(|(n, _)| n == node)
        .map(|(_, a)| format!("http://{a}:2380"));
    let http = etcd::http();
    let urls = std::iter::once(etcd::LOCAL.to_owned()).chain(
        peers
            .iter()
            .filter(|(n, _)| n != node)
            .map(|(_, a)| format!("http://{a}:2379")),
    );
    let mut members = None;
    for url in urls {
        if let Ok(m) = etcd::list(&http, &url).await {
            members = Some(m);
            break;
        }
    }
    let members = etcd::named(
        &members.ok_or("no etcd member answers, so its quorum can't be checked")?,
        &peers,
    );
    let mut healthy = 0;
    let others = members
        .iter()
        .filter(|m| m.name != node && !mine.as_ref().is_some_and(|u| m.peer_urls.contains(u)));
    for m in others {
        for url in &m.client_urls {
            if etcd::healthy(&http, url).await {
                healthy += 1;
                break;
            }
        }
    }
    keeps_quorum(members.len(), healthy).map_err(|need| {
        format!(
            "resetting {node} would leave etcd without quorum: {healthy} other members are healthy, and {need} of {} must be",
            members.len()
        )
    })
}

/// With `members` in the cluster, `healthy` others are enough for quorum, or
/// how many it takes.
fn keeps_quorum(members: usize, healthy: usize) -> Result<(), usize> {
    let need = members / 2 + 1;
    if healthy >= need { Ok(()) } else { Err(need) }
}

/// Switch over if this node's Postgres is the primary. A Patroni that
/// doesn't answer leads nothing.
async fn hand_off(url: &str, http: &reqwest::Client) -> Result<Option<String>, String> {
    let Ok(me) = member(url, http).await else {
        return Ok(None);
    };
    if !matches!(me["role"].as_str(), Some("primary" | "master")) {
        return Ok(None);
    }
    let name = me["patroni"]["name"].as_str().unwrap_or_default();
    match postgres::switchover(url, http, name, None).await {
        Ok(to) => Ok(Some(format!(
            "switched over from {name} to {}",
            to.as_deref().unwrap_or("a standby")
        ))),
        Err(e) => Err(format!(
            "couldn't hand off the Postgres primary: {}",
            e.detail.unwrap_or_default()
        )),
    }
}

/// Erase what the node keeps of its cluster.
fn erase(reset: &Reset, full: bool) -> std::io::Result<()> {
    let id = reset.key.with_extension("id");
    clear(&reset.state_dir, |p| !full && (p == reset.key || p == id))?;
    if full {
        remove(&reset.key)?;
        remove(&id)?;
    }
    for path in &reset.erase {
        clear(path, |_| false)?;
    }
    Ok(())
}

/// A file, or a directory's contents but those `keep` says.
fn clear(path: &Path, keep: impl Fn(&Path) -> bool) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            for entry in std::fs::read_dir(path)? {
                let p = entry?.path();
                if !keep(&p) {
                    remove(&p)?;
                }
            }
            Ok(())
        }
        Ok(_) => remove(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn remove(path: &Path) -> std::io::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// `/var`'s partition, under its LUKS volume.
#[derive(Debug, PartialEq)]
struct VarPartition {
    /// The partition, `/dev/vda6`.
    dev: PathBuf,
    /// The disk it's on, `/dev/vda`.
    disk: PathBuf,
    number: u32,
}

/// `/var`'s partition, if `/var` is a LUKS volume on one (the image's
/// `STATE`), from `/proc/self/mountinfo` and sysfs.
fn var_partition(mountinfo: &str, sys: &Path) -> Option<VarPartition> {
    let devno = mountinfo.lines().find_map(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        (f.get(4) == Some(&"/var")).then(|| f.get(2).map(|d| d.to_string()))?
    })?;
    let dm = sys.join("dev/block").join(&devno);
    let uuid = std::fs::read_to_string(dm.join("dm/uuid")).ok()?;
    if !uuid.starts_with("CRYPT-LUKS") {
        return None;
    }
    let mut slaves = std::fs::read_dir(dm.join("slaves")).ok()?.flatten();
    let part = slaves.next()?.file_name().to_string_lossy().into_owned();
    if slaves.next().is_some() {
        return None;
    }
    let class = sys.join("class/block").join(&part);
    let number = std::fs::read_to_string(class.join("partition"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let disk = std::fs::canonicalize(&class).ok()?;
    let disk = disk.parent()?.file_name()?.to_string_lossy().into_owned();
    Some(VarPartition {
        dev: Path::new("/dev").join(part),
        disk: Path::new("/dev").join(disk),
        number,
    })
}

/// Destroy `/var`'s key slots, so what's on it can't be read again, and drop
/// its partition from the partition table, so the next boot's systemd-repart
/// makes it anew, as on the first boot. The running system keeps the volume
/// open until it reboots.
async fn drop_var(part: &VarPartition) -> Result<(), ApiError> {
    output(
        Command::new("cryptsetup")
            .args(["erase", "--batch-mode"])
            .arg(&part.dev),
    )
    .await?;
    output(
        Command::new("sfdisk")
            .args(["--no-reread", "--no-tell-kernel", "--delete"])
            .arg(&part.disk)
            .arg(part.number.to_string()),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("anastro-reset-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn erases_all_but_the_key() {
        let dir = tmp("erase");
        let state = dir.join("anastro-node");
        let etcd = dir.join("etcd");
        std::fs::create_dir_all(state.join("secrets")).unwrap();
        std::fs::create_dir_all(etcd.join("member/wal")).unwrap();
        for f in [
            "iroh.key",
            "iroh.id",
            "config.json",
            "postgres.json",
            "secrets/a.cred",
        ] {
            std::fs::write(state.join(f), "x").unwrap();
        }
        std::fs::write(dir.join("admin"), "x").unwrap();
        let reset = Reset {
            key: state.join("iroh.key"),
            state_dir: state.clone(),
            erase: vec![etcd.clone(), dir.join("admin"), dir.join("missing")],
        };
        erase(&reset, false).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(&state)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["iroh.id", "iroh.key"]);
        // Directories stay, empty: their owners and modes with them.
        assert!(etcd.is_dir() && std::fs::read_dir(&etcd).unwrap().next().is_none());
        assert!(!dir.join("admin").exists());

        erase(&reset, true).unwrap();
        assert!(std::fs::read_dir(&state).unwrap().next().is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn quorum_without_this_member() {
        assert_eq!(keeps_quorum(3, 2), Ok(()));
        assert_eq!(keeps_quorum(3, 1), Err(2));
        assert_eq!(keeps_quorum(5, 3), Ok(()));
        assert_eq!(keeps_quorum(1, 0), Err(1));
    }

    #[test]
    fn finds_the_partition_under_var() {
        let sys = tmp("sys");
        let dm = sys.join("dev/block/253:1");
        std::fs::create_dir_all(dm.join("dm")).unwrap();
        std::fs::create_dir_all(dm.join("slaves/vda6")).unwrap();
        std::fs::write(dm.join("dm/uuid"), "CRYPT-LUKS2-0123-var\n").unwrap();
        let part = sys.join("devices/pci0/virtio1/block/vda/vda6");
        std::fs::create_dir_all(&part).unwrap();
        std::fs::write(part.join("partition"), "6\n").unwrap();
        std::fs::create_dir_all(sys.join("class/block")).unwrap();
        std::os::unix::fs::symlink(&part, sys.join("class/block/vda6")).unwrap();
        let mountinfo = "22 1 0:21 / / rw - tmpfs tmpfs rw\n\
                         40 22 253:1 / /var rw,nodev,nosuid - ext4 /dev/mapper/var rw\n";
        assert_eq!(
            var_partition(mountinfo, &sys),
            Some(VarPartition {
                dev: "/dev/vda6".into(),
                disk: "/dev/vda".into(),
                number: 6,
            })
        );
        // On the root's tmpfs, as on the installer: nothing to drop.
        assert_eq!(
            var_partition("22 1 0:21 / / rw - tmpfs tmpfs rw\n", &sys),
            None
        );
        std::fs::write(dm.join("dm/uuid"), "CRYPT-VERITY-0123-usr\n").unwrap();
        assert_eq!(var_partition(mountinfo, &sys), None);
        std::fs::remove_dir_all(sys).ok();
    }
}
