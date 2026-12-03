//! `anastroctl`: the CLI for working in a cluster and running one.

mod assistant;
mod auth;
mod boards;
mod bootstrap;
mod config;
mod connector;
mod drain;
mod etcd_pki;
mod fs;
mod fs_mount;
mod hardware;
mod inference;
mod init;
mod integrations;
mod linear;
mod machines;
mod mcp;
mod node;
mod notes;
mod orgs;
mod secret_store;
mod secrets;
mod storage;
mod terminal;
mod threads;
mod triggers;
mod users;

use std::path::PathBuf;
use std::process::ExitCode;

use anastro_config::Repo;
use anastroctl_lib::{remote, ui};
use clap::{Parser, Subcommand};
use remote::{As, Session};

#[derive(Parser)]
#[command(
    name = "anastroctl",
    version,
    about = "Work in an Anastro cluster, and run one"
)]
struct Cli {
    /// Client file listing clusters and their nodes (§5.5).
    #[arg(long, global = true, env = "ANASTROCONFIG", help_heading = GLOBAL_OPTIONS)]
    anastroconfig: Option<PathBuf>,

    /// Context in the client file (default: its `current`).
    #[arg(long, global = true, env = "ANASTRO_CONTEXT", help_heading = GLOBAL_OPTIONS)]
    context: Option<String>,

    /// The org to act in (default: the context's `org`, else your personal
    /// org), by name or ID (§18.8).
    #[arg(long, global = true, env = "ANASTRO_ORG", help_heading = GLOBAL_OPTIONS)]
    org: Option<String>,

    /// Act as the API key in this file instead of this device (§18.4). Or
    /// put the key itself in `ANASTRO_KEY`.
    #[arg(long, global = true, env = "ANASTRO_KEY_FILE", help_heading = GLOBAL_OPTIONS)]
    key_file: Option<PathBuf>,

    /// Config repo containing anastro.toml and nodes/.
    #[arg(
        long,
        short = 'C',
        global = true,
        default_value = ".",
        env = "ANASTRO_CONFIG_DIR",
        hide = true,
        help_heading = OPERATOR_OPTIONS
    )]
    dir: PathBuf,

    /// Key that signs configs (default: operator.key next to the client file).
    #[arg(
        long,
        global = true,
        env = "ANASTRO_OPERATOR_KEY",
        hide = true,
        help_heading = OPERATOR_OPTIONS
    )]
    operator_key: Option<PathBuf>,

    /// age identity that decrypts secrets.age (default: age.key next to the
    /// client file).
    #[arg(
        long,
        global = true,
        env = "ANASTRO_AGE_IDENTITY",
        hide = true,
        help_heading = OPERATOR_OPTIONS
    )]
    identity: Option<PathBuf>,

    /// Reach nodes with the operator key instead of this device's key. Nodes
    /// admit their config's operator keys as admins on the node API, so this
    /// works before anyone has logged in, or with the cluster's database down.
    #[arg(long, global = true, hide = true, help_heading = OPERATOR_OPTIONS)]
    as_operator: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

const GLOBAL_OPTIONS: &str = "Global options";
const OPERATOR_OPTIONS: &str = "Operator options";

/// The options only `cluster` and `node` commands use. They're taken
/// anywhere on the command line, and listed in those commands' help.
const OPERATOR_ARGS: [&str; 4] = ["dir", "operator_key", "identity", "as_operator"];

fn command() -> clap::Command {
    // A subcommand that has an argument of its own isn't given the root's
    // global one, so these copies are the ones its help lists.
    fn show(mut cmd: clap::Command, args: &[clap::Arg]) -> clap::Command {
        cmd = cmd.args(args.iter().cloned());
        let subs: Vec<String> = cmd
            .get_subcommands()
            .map(|s| s.get_name().to_owned())
            .collect();
        for sub in subs {
            cmd = cmd.mut_subcommand(sub, |c| show(c, args));
        }
        cmd
    }
    let mut cmd = <Cli as clap::CommandFactory>::command();
    let args: Vec<clap::Arg> = cmd
        .get_arguments()
        .filter(|a| OPERATOR_ARGS.contains(&a.get_id().as_str()))
        .map(|a| a.clone().hide(false))
        .collect();
    for sub in ["cluster", "node"] {
        cmd = cmd.mut_subcommand(sub, |c| show(c, &args));
    }
    // Keep spec references in full help, where there is room to explain them.
    fn short_help(mut cmd: clap::Command) -> clap::Command {
        if let Some(about) = cmd.get_about().cloned() {
            let mut short = about.to_string();
            while let Some(start) = short.find("(§") {
                let Some(end) = short[start..].find(')') else {
                    break;
                };
                short.replace_range(start..=start + end, "");
            }
            let short = short.replace(" .", ".").trim().to_owned();
            if short != about.to_string() {
                if cmd.get_long_about().is_none() {
                    cmd = cmd.long_about(about);
                }
                cmd = cmd.about(short);
            }
        }
        cmd.mut_subcommands(short_help)
    }
    short_help(cmd)
}

#[derive(Subcommand)]
enum Cmd {
    /// Ask the cluster to approve this device, and wait until a signed-in device does.
    /// Sign this device in (§18.3).
    ///
    /// With `--enroll`, redeem an invite, a recovery link or a sign-in link,
    /// and add its cluster to the client file. Without it, print this
    /// device's join string for a signed-in device to approve
    /// (`anastroctl account device approve`), and wait.
    Login {
        /// How this device appears in device lists (default: the hostname).
        #[arg(long)]
        name: Option<String>,
        /// An `anastro://enroll#…` link: an invite, a recovery link, or
        /// `anastroctl account device link`'s.
        #[arg(long, value_name = "LINK")]
        enroll: Option<String>,
        /// An invite's new user's name (default: the email).
        #[arg(long, requires = "enroll")]
        user_name: Option<String>,
        /// A cluster's tunnel hooks hostname (§11.5): add the cluster its
        /// signed well-known document describes, then wait for approval.
        #[arg(conflicts_with = "enroll")]
        hostname: Option<String>,
        /// The operator key the hostname's document must be signed by (at
        /// least its first 16 hex digits); without it, asked on a terminal.
        #[arg(long, requires = "hostname")]
        operator_key: Option<String>,
    },
    /// Who the cluster thinks this device is.
    Whoami,
    /// Open the web UI in your browser, signed in as you.
    ///
    /// Serves the cluster API on loopback, forwarded over iroh as this device
    /// (§15.1), only to the browser that opens the link it prints.
    Ui {
        /// Where to serve it (loopback, with port 0). Defaults to 127.0.0.1:0.
        #[arg(long)]
        listen: Option<std::net::SocketAddr>,
        /// Print the link instead of opening a browser.
        #[arg(long)]
        no_open: bool,
        /// Serve UI pages and HMR from this loopback Vite origin, with the API from the cluster.
        #[arg(long)]
        dev_url: Option<String>,
    },
    /// Your assistant: it watches your threads, remembers, and tells you what matters.
    Assistant {
        #[command(subcommand)]
        cmd: assistant::Cmd,
    },
    /// Threads: conversations with an agent that works on machines (§14).
    #[command(alias = "threads")]
    Thread {
        #[command(subcommand)]
        cmd: threads::ThreadCmd,
    },
    /// Boards: a project's shared columns of threads and drafts (docs/boards.md).
    Board(boards::BoardArgs),
    /// Triggers: schedules, webhooks and GitHub events that make cards and
    /// run threads.
    Trigger(Box<triggers::TriggerArgs>),
    /// Machines: sandboxes with their own workspace (§14.8).
    #[command(alias = "machines")]
    Machine {
        #[command(subcommand)]
        cmd: machines::MachineCmd,
    },
    /// Projects in the current org: members, repositories, secrets, notes.
    #[command(alias = "projects")]
    Project {
        #[command(subcommand)]
        cmd: orgs::ProjectCmd,
    },
    /// Orgs you belong to, and the current one: members, invites, service accounts.
    #[command(alias = "orgs")]
    Org {
        #[command(subcommand)]
        cmd: orgs::OrgCmd,
    },
    /// The cluster's users: disable them, set their cluster roles (cluster admins).
    #[command(alias = "user")]
    Users {
        #[command(subcommand)]
        cmd: users::UsersCmd,
    },
    /// The whole cluster's audit log, as `cluster audit` (§18.7).
    Audit(orgs::AuditArgs),
    /// Your devices and API keys.
    Account {
        #[command(subcommand)]
        cmd: AccountCmd,
    },
    /// Inference accounts, gateway tokens and the local gateway proxy (§17).
    Inference {
        #[command(subcommand)]
        cmd: inference::Cmd,
    },
    /// Apps connected to other services: GitHub and Linear.
    Apps {
        #[command(subcommand)]
        cmd: AppsCmd,
    },
    /// Anastro as an MCP server for a client on this device (§18.2).
    Mcp {
        #[command(subcommand)]
        cmd: mcp::Cmd,
    },
    /// The org's connectors: remote MCP servers threads use as tools, and
    /// your connection to each (§19.9).
    #[command(alias = "connectors")]
    Connector {
        #[command(subcommand)]
        cmd: connector::Cmd,
    },
    /// Run a cluster from its config repo: configs, secrets, upgrades, the database, hosts.
    Cluster {
        #[command(subcommand)]
        cmd: ClusterCmd,
    },
    /// Nodes: their status, services and logs, and resetting one.
    #[command(alias = "nodes")]
    Node {
        #[command(subcommand)]
        cmd: NodeCmd,
    },
    /// Raw cluster API calls over iroh.
    Api {
        #[command(subcommand)]
        cmd: ApiCmd,
    },
}

#[derive(Subcommand)]
enum AppsCmd {
    /// The cluster's GitHub App, its installations, and your linked account (§19.1).
    Github {
        #[command(subcommand)]
        cmd: integrations::GithubCmd,
    },
    /// The org's Linear workspaces, connected through their Linear apps.
    Linear {
        #[command(subcommand)]
        cmd: linear::LinearCmd,
    },
}

#[derive(Subcommand)]
enum AccountCmd {
    /// Your devices, and this one's identity.
    #[command(alias = "devices")]
    Device {
        #[command(subcommand)]
        cmd: DeviceCmd,
    },
    /// API keys for scripts and CI: yours, or a service account's (§18.4).
    #[command(alias = "keys")]
    Key {
        #[command(subcommand)]
        cmd: ApiKeyCmd,
    },
    /// Make every API key and token of yours issued so far stop working:
    /// your keys, personal inference tokens, and thread and machine tokens
    /// acting as you (running ones get new ones). Devices stay signed in.
    RevokeTokens {
        /// Yes, revoke them.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum ClusterCmd {
    /// Start a config repo: a single-node cluster from the quickstart's example.
    ///
    /// Writes anastro.toml and nodes/<node>.toml with this computer's operator
    /// key and age recipient (creating them if there are none), generates the
    /// cluster's secrets into secrets.age, and validates the result.
    Init {
        /// Where to write it (default: the current directory).
        path: Option<PathBuf>,
        /// The cluster's name (default: the directory's).
        #[arg(long)]
        name: Option<String>,
        /// The node's name.
        #[arg(long, default_value = "node1")]
        node: String,
        /// The LAN the node is on, as a CIDR (default: the example's 10.10.0.0/24).
        #[arg(long)]
        cidr: Option<String>,
    },
    /// Validate anastro.toml and every node file.
    Validate,
    /// A node's config: as the repo renders it, signed, or as the node runs it.
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Sign each node's config from the repo and apply it, one node at a time.
    Apply {
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
        /// Show what would change, and how, without applying.
        #[arg(long, conflicts_with = "maintenance")]
        dry_run: bool,
        /// Take changes that need a reboot: each node reboots into its config,
        /// one at a time, and the rollout waits for it to come back. A node
        /// with a host agent is drained first, its machines live-moved to
        /// other hosts, and uncordoned once it's back (§9.6).
        #[arg(long, conflicts_with = "maintenance")]
        reboot: bool,
        /// With --reboot: a machine that can't live-move off a node moves
        /// gracefully, and one with no room anywhere is stopped (it resumes
        /// on next use), rather than hold the rollout.
        #[arg(long, requires = "reboot")]
        allow_stop: bool,
        /// Give one node in maintenance mode its first config, reaching it by
        /// the ticket it prints on its console (§3.4).
        #[arg(long, value_name = "TICKET")]
        maintenance: Option<String>,
        /// Sign with this deploy key instead of the operator key, as CI does
        /// (§4.4): nodes take only upgrade and tuning changes it signs. Else
        /// ANASTRO_DEPLOY_KEY, the key as hex.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["maintenance", "plan_key"])]
        deploy_key: Option<PathBuf>,
        /// With --dry-run: read the running configs with this plan key, which
        /// signs nothing, for a plan on a pull request (§4.4). Else
        /// ANASTRO_PLAN_KEY, the key as hex.
        #[arg(
            long,
            value_name = "FILE",
            requires = "dry_run",
            conflicts_with = "maintenance"
        )]
        plan_key: Option<PathBuf>,
    },
    /// Bring the cluster up from the config repo (§9.1).
    ///
    /// Sends every node the secrets its config needs and applies it the
    /// config (a sealed node takes the config first, so it starts with it),
    /// and waits until every node is healthy. With --restore-from, then
    /// replaces the new cluster's database with one restored from the store's
    /// backups (§7.4), and takes a base backup.
    Bootstrap {
        /// Restore from this store's backups: the repo's backup.store.
        #[arg(long, value_name = "STORE")]
        restore_from: Option<String>,
        /// Recover to this moment (RFC 3339); default: the end of the archive.
        #[arg(long, value_parser = rfc3339, requires = "restore_from")]
        target_time: Option<time::OffsetDateTime>,
        /// The node that restores, and leads the restored cluster (default:
        /// the first in the context).
        #[arg(short = 'n', long = "node", requires = "restore_from")]
        node: Option<String>,
    },
    /// Send nodes the secrets their configs need, from secrets.age.
    ///
    /// A sealed node starts its services once it has them all.
    Unseal {
        /// Recover expired etcd peer identities after quorum is lost. Restart
        /// peers without quorum checks, preserving data and membership. Renew
        /// certificates first and send every peer; use only for recovery.
        #[arg(long)]
        recover_etcd: bool,
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
    },
    /// Move nodes to another OS image version, one at a time (§9.3).
    ///
    /// The Postgres leader goes last. Each node is drained of its machines
    /// first and uncordoned once it's back (§9.6). A node that doesn't get
    /// healthy on it falls back to the version before, and the rollout stops.
    Upgrade {
        /// A published release, e.g. v0.0.1. This checks the project's
        /// signature on the manifest of each node architecture's build and
        /// signs the manifest with the operator key; nodes then download the
        /// files it lists.
        #[arg(
            long,
            value_name = "TAG",
            value_parser = release_tag,
            conflicts_with_all = ["url", "version"]
        )]
        release: Option<String>,
        /// Where --release finds releases [default: https://releases.anastro.dev].
        #[arg(
            long,
            value_name = "URL",
            requires = "release",
            conflicts_with_all = ["url", "version"]
        )]
        releases_url: Option<String>,
        /// Where the release is: a directory with anastro_<version>.efi,
        /// anastro_<version>.store.raw, SHA256SUMS and SHA256SUMS.sig
        /// (`anastroctl cluster release sign`).
        #[arg(long, required_unless_present = "release", requires = "version")]
        url: Option<String>,
        /// The release's version, with --url.
        #[arg(long, required_unless_present = "release", requires = "url")]
        version: Option<String>,
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
        /// A machine that can't live-move off a node moves gracefully, and one
        /// with no room anywhere is stopped (it resumes on next use), rather
        /// than hold the rollout.
        #[arg(long)]
        allow_stop: bool,
        /// Roll out with this deploy key instead of the operator key, as CI
        /// does (§4.4); the release must still be signed by an operator key.
        /// Else ANASTRO_DEPLOY_KEY, the key as hex.
        #[arg(long, value_name = "FILE")]
        deploy_key: Option<PathBuf>,
    },
    /// OS image releases (§9.3).
    Release {
        #[command(subcommand)]
        cmd: ReleaseCmd,
    },
    /// Sign this device in as a cluster admin who lost every device (§18.3).
    ///
    /// For the first admin, by default. It reaches the cluster over iroh as
    /// the operator bundle's recovery key, and signs the request with it, so
    /// it works from any machine with the bundle, an identity for it and a
    /// client file naming the nodes.
    Recover {
        /// The bundle (default: the config repo's secrets.age).
        #[arg(long)]
        secrets: Option<PathBuf>,
        /// The admin, by name or ID.
        #[arg(long)]
        user: Option<String>,
        /// How this device appears in their device list (default: the hostname).
        #[arg(long)]
        name: Option<String>,
    },
    /// This machine's keys: the one that signs configs, and the one that opens the bundle.
    #[command(alias = "keys")]
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// The secrets bundle: secrets.age in the config repo (§8.2).
    Bundle {
        #[command(subcommand)]
        cmd: BundleCmd,
    },
    /// The cluster secret store in Postgres (§8.3), through secretd.
    #[command(alias = "secrets")]
    Secret {
        #[command(subcommand)]
        cmd: secret_store::StoreCmd,
    },
    /// The database cluster: members, switchover, major upgrades.
    Postgres {
        #[command(subcommand)]
        cmd: PostgresCmd,
    },
    /// Postgres backups (§7).
    Backup {
        #[command(subcommand)]
        cmd: BackupCmd,
    },
    /// The control plane's etcd cluster (§9.4).
    Etcd {
        #[command(subcommand)]
        cmd: EtcdCmd,
    },
    /// Object stores (§12).
    Storage {
        #[command(subcommand)]
        cmd: StorageCmd,
    },
    /// Every node's hardware, health and benchmarks (§2.4).
    Hardware {
        #[command(subcommand)]
        cmd: hardware::HardwareCmd,
    },
    /// Worker hosts: cordon, drain, rebalance (§9.6).
    #[command(alias = "hosts")]
    Host {
        #[command(subcommand)]
        cmd: machines::HostsCmd,
    },
    /// The workspace filesystem: GC, and reindexing after a restore (§13).
    Fs {
        #[command(subcommand)]
        cmd: fs::FsCmd,
    },
    /// The whole cluster's audit log, newest first (§18.7).
    ///
    /// For cluster admins; `org audit` is one org's.
    Audit(orgs::AuditArgs),
}

#[derive(Subcommand)]
enum NodeCmd {
    /// Registered control-plane nodes.
    #[command(alias = "ls")]
    List,
    /// Each node's health, version and alerts.
    ///
    /// As its machined sees it (the node API, so with apid or Postgres down
    /// too): its services, and in HA mode its etcd member and Postgres
    /// replication, which is what an upgrade waits for (§9.3). The API
    /// column is what its apid answers.
    Status {
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
    },
    /// The services each node runs, and their state.
    Services {
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
    },
    /// A service's journal on one node.
    Logs {
        service: String,
        #[arg(short = 'n', long = "node")]
        node: String,
        /// Keep printing new entries.
        #[arg(short, long)]
        follow: bool,
        /// How many past entries to print first.
        #[arg(long, default_value_t = 100)]
        lines: u32,
    },
    /// Restart a service on one node.
    Restart {
        /// A service from `anastroctl node services`: apid, postgres, etcd, relay.
        service: String,
        #[arg(short = 'n', long = "node")]
        node: String,
    },
    /// Make a node forget its cluster and reboot into maintenance mode (§9.4).
    ///
    /// It forgets its config, secrets, etcd and Postgres data and keeps its
    /// key, for `cluster apply -n <node> --maintenance <ticket>`. In HA mode
    /// it hands off the Postgres primary first, and rejoins like a replaced
    /// node.
    Reset {
        #[arg(short = 'n', long = "node")]
        node: String,
        /// Also forget its key and make /var again, with a new key sealed to
        /// the TPM: it comes back as a new machine would, as a new endpoint.
        #[arg(long)]
        full: bool,
        /// Reset it even if the other etcd members wouldn't keep quorum
        /// without it, or its Postgres primary can't be handed off.
        #[arg(long)]
        force: bool,
        /// Its machines are live-moved off it first (§9.6); one that can't
        /// moves gracefully, and one with no room anywhere is stopped.
        #[arg(long)]
        allow_stop: bool,
        /// Yes, erase it.
        #[arg(long)]
        yes: bool,
    },
    /// What a node in maintenance mode reports: disks and interfaces, for its node file.
    Inspect {
        /// The ticket the node prints on its console.
        ticket: String,
    },
}

#[derive(Subcommand)]
enum StorageCmd {
    /// Check a store from a node: put, get, list and delete a probe object.
    ///
    /// Also range-gets it and checks the store's clock. For the workspaces
    /// store, also mints runners' credentials and a presigned PUT, and proves
    /// neither can delete, overwrite or leave its org's prefix (§12.3).
    Test {
        store: String,
        /// Node to test from (default: the first that answers).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Copy every object to another store, verified by BLAKE3.
    ///
    /// Then points the config's features at it and keeps the old one
    /// read-only.
    Migrate {
        store: String,
        #[arg(long)]
        to: String,
        /// Node to copy on: for a `local` store, the one that holds it.
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
}

#[derive(Subcommand)]
enum EtcdCmd {
    /// The cluster's members.
    Members {
        /// Node to ask (default: the first that answers).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Remove a node's member, for a node that won't come back.
    ///
    /// It no longer counts towards quorum. A node that does come back with
    /// its data gone joins as a new member on its own.
    RemoveMember { name: String },
}

#[derive(Subcommand)]
enum BackupCmd {
    /// Base backups in the store, and WAL archiving on the primary.
    Status {
        /// Node to ask (default: the first that answers).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Take a base backup now, on the Postgres primary.
    Now,
    /// Restore the newest base backup into a scratch instance and check it (§7.3).
    ///
    /// It's checked against the live database; fails if a check does.
    Verify {
        /// Node to verify on (default: a replica, else the primary).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Replace the cluster's database with one restored from the backups store (§7.4).
    ///
    /// On this node. In a Patroni cluster every node is held while it
    /// restores, then copies the restored database from it.
    Restore {
        #[arg(short = 'n', long = "node")]
        node: String,
        /// Recover to this moment (RFC 3339); default: the end of the archive.
        #[arg(long, value_parser = rfc3339)]
        target_time: Option<time::OffsetDateTime>,
    },
}

fn release_tag(s: &str) -> Result<String, String> {
    config::release_tag_version(s)
        .map(|_| s.to_owned())
        .map_err(|e| e.to_string())
}

fn rfc3339(s: &str) -> Result<time::OffsetDateTime, String> {
    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
        .map_err(|e| format!("not an RFC 3339 time: {e}"))
}

#[derive(Subcommand)]
enum PostgresCmd {
    /// Members, roles and replication lag.
    Status {
        /// Node to ask (default: the first that answers).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Move the primary to another member without losing writes.
    Switchover {
        /// The member to promote (default: Patroni picks a sync standby).
        #[arg(long)]
        to: Option<String>,
        /// Node to ask (default: the first that answers).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Move to a new Postgres major online, blue/green (§6.5).
    ///
    /// On every node of a Patroni cluster.
    Upgrade {
        #[command(subcommand)]
        cmd: PgUpgradeCmd,
    },
}

#[derive(Subcommand)]
enum PgUpgradeCmd {
    /// What would stop an upgrade to this major.
    Plan {
        #[arg(long)]
        to: u32,
    },
    /// Build the new major beside the running one and replicate into it.
    Start {
        #[arg(long)]
        to: u32,
    },
    /// How far the new major has got.
    Status,
    /// Move writes to the new major.
    Cutover,
    /// Move writes back to the old major, losing nothing written since.
    Rollback,
    /// Drop the old major.
    Finish,
    /// Before cutover: drop the new major.
    Abort,
}

#[derive(Subcommand)]
enum DeviceCmd {
    /// Print this device's endpoint ID (creating its key if needed), for enrollment.
    Id,
    /// List your devices.
    #[command(alias = "ls")]
    List,
    /// Approve a device by its key, as one of yours: the join string
    /// `anastroctl login` prints, or an endpoint ID (`account device id`).
    #[command(alias = "enroll")]
    Approve {
        /// `anastro-device:<endpoint ID>?name=…`, or the bare endpoint ID.
        device: String,
        /// How it appears in your device list (default: the name it suggests).
        #[arg(long)]
        name: Option<String>,
        /// The device stops working after this many days.
        #[arg(long)]
        expires_in_days: Option<u16>,
    },
    /// Print a one-time sign-in link for a new device of yours: for
    /// `anastroctl login --enroll`, the desktop app or a phone. It works once,
    /// within ten minutes.
    Link {
        /// What to call it among your devices.
        #[arg(long, default_value = "new device")]
        name: String,
    },
    /// Revoke one of your devices, by name or endpoint ID prefix.
    Revoke { device: String },
    /// Show a QR code that signs a phone's Anastro app in as you.
    ///
    /// It works once, within ten minutes. Waits for the phone to connect.
    ConnectPhone {
        /// What to call it among your devices.
        #[arg(long, default_value = "Anastro app")]
        name: String,
        /// Print the code's anastro://enroll link instead, and don't wait.
        #[arg(long)]
        link: bool,
    },
    /// Send a test notification to each of your phones, to check the
    /// cluster's APNs key ([push.apns]) and that the app registered.
    TestPush,
}

#[derive(Subcommand)]
enum ApiKeyCmd {
    /// Make a key pair here and register its public key; prints the secret,
    /// once. Use it with `ANASTRO_KEY` or `--key-file`.
    Create {
        /// What it's for.
        #[arg(long)]
        name: Option<String>,
        /// Only this project of the current org (repeat for more).
        #[arg(short = 'p', long = "project")]
        projects: Vec<String>,
        /// Only this operation, by ID, or `read` for every GET (repeat for more).
        #[arg(long = "scope")]
        scopes: Vec<String>,
        /// How long it lasts (`30d`, `12h`), at most [auth] api_key_max_ttl.
        #[arg(long)]
        ttl: String,
        /// Register this public key (an endpoint ID) instead, made elsewhere;
        /// no secret is printed.
        #[arg(long, conflicts_with = "out")]
        public_key: Option<String>,
        /// Write the secret to this new file (mode 0600) instead of printing it.
        #[arg(long)]
        out: Option<PathBuf>,
        #[command(flatten)]
        owner: KeyOwnerArgs,
    },
    /// List live keys.
    #[command(alias = "ls")]
    List {
        #[command(flatten)]
        owner: KeyOwnerArgs,
    },
    /// Revoke one, by its ID.
    Revoke {
        id: String,
        #[command(flatten)]
        owner: KeyOwnerArgs,
    },
}

#[derive(clap::Args)]
struct KeyOwnerArgs {
    /// A service account's keys rather than yours, by name.
    #[arg(long)]
    service_account: Option<String>,
    /// The service account's project, if it belongs to one.
    #[arg(long, requires = "service_account")]
    sa_project: Option<String>,
}

#[derive(Subcommand)]
enum ApiCmd {
    /// GET a path and print the response body.
    Get {
        path: String,
        /// Node to ask (default: the first in the context).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print the effective config for a node (anastro.toml ⊕ nodes/<name>.toml).
    Render {
        #[arg(short = 'n', long = "node")]
        node: String,
    },
    /// Sign a node's config, for an ANASTROCFG disk (§4.4) or later `apply`.
    Sign {
        #[arg(short = 'n', long = "node")]
        node: String,
        /// Write here instead of stdout.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Seconds since the epoch (default: now). Nodes refuse configs issued
        /// before the one they run.
        #[arg(long)]
        issued_at: Option<i64>,
    },
    /// Print the config a node runs.
    Get {
        #[arg(short = 'n', long = "node")]
        node: String,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Print the operator key's public half, for cluster.operator_keys.
    ///
    /// The key is created if there isn't one.
    Operator {
        /// Print its cluster.ml_dsa_keys entry instead: the fingerprint of
        /// the ML-DSA-65 key derived from it, which signs beside it (§4.4).
        #[arg(long)]
        ml_dsa: bool,
    },
    /// Print this age identity's recipient, for [secrets] recipients.
    ///
    /// The identity is created if there isn't one.
    Age,
    /// Print a deploy key's public half, for cluster.deploy_keys (§4.4).
    ///
    /// CI applies configs with it, changing only upgrades and tuning. The key
    /// is created if there isn't one.
    Deploy {
        /// Where the key is (default: deploy.key next to the client file).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Print the key itself, as hex, for CI's secret store
        /// (ANASTRO_DEPLOY_KEY).
        #[arg(long)]
        secret: bool,
        /// Print its cluster.ml_dsa_keys entry instead (§4.4).
        #[arg(long, conflicts_with = "secret")]
        ml_dsa: bool,
    },
    /// Print a plan key's public half, for cluster.plan_keys (§4.4).
    ///
    /// It reads nodes' running configs for `apply --dry-run` plans, and signs
    /// nothing. The key is created if there isn't one.
    Plan {
        /// Where the key is (default: plan.key next to the client file).
        #[arg(long)]
        file: Option<PathBuf>,
        /// Print the key itself, as hex, for CI's secret store
        /// (ANASTRO_PLAN_KEY).
        #[arg(long)]
        secret: bool,
    },
}

#[derive(Subcommand)]
enum BundleCmd {
    /// Generate the cluster's own secrets the bundle lacks.
    ///
    /// Postgres passwords, DWFS keys, inference keys and the recovery key.
    Init,
    /// Renew etcd peer certificates under the cluster CA. Unseal each node afterwards.
    RenewEtcd,
    /// Roll the etcd CA in stages; unseal every node between stages.
    EtcdCa {
        #[arg(value_parser = ["prepare", "activate", "finish"])]
        phase: String,
    },
    /// Rotate every Garage credential and advance its anti-replay generation.
    ///
    /// Commit the bundle, then unseal all storage nodes promptly. Garage S3
    /// keys overlap for at most five minutes; RPC rotation can briefly pause
    /// replicated writes until a quorum has the new secret.
    RotateGarage,
    /// Re-encrypt the bundle to [secrets] recipients as they are now.
    ///
    /// After replacing a recipient, e.g. a classical one with its post-quantum
    /// successor from `cluster key age`. The old ciphertext stays in the
    /// repo's history: rotate the cluster's keys afterwards (§8.2).
    Rewrap,
    /// Set a secret, from stdin or a prompt.
    Set { path: String },
    /// Secret paths in the bundle. Never values.
    #[command(alias = "ls")]
    List,
    /// Remove a secret.
    #[command(alias = "rm")]
    Delete { path: String },
    /// Rotate one of the cluster's keys (§8.7, §13.13).
    ///
    /// A new one in the bundle, sent to every node that holds it with the
    /// old one beside it, every data key re-wrapped with it, and the old one
    /// dropped. Run again after a failure, it goes on with the rotation the
    /// bundle shows started.
    #[command(group(clap::ArgGroup::new("key").required(true).multiple(false)))]
    Rekey {
        /// The cluster secret store's KEK (`secrets/kek`).
        #[arg(long, group = "key")]
        kek: bool,
        /// Rewrap org KEKs with a new DWFS root, keeping every workspace readable.
        #[arg(long, group = "key")]
        dwfs_root: bool,
        /// `apid`'s key for integration credentials (`integrations/kek`):
        /// GitHub, MCP servers, Linear, git tokens, queued saves and triggers.
        #[arg(long, group = "key")]
        integrations: bool,
        /// `opd`'s key for 1Password service account tokens (`onepassword/kek`).
        #[arg(long, group = "key")]
        onepassword: bool,
        /// The key for inference account credentials (`inference/kek`).
        #[arg(long, group = "key")]
        inference: bool,
    },
}

#[derive(Subcommand)]
enum ReleaseCmd {
    /// Sign a release directory's SHA256SUMS with the operator key.
    ///
    /// Into SHA256SUMS.sig. Nodes upgrade only to releases signed by one of
    /// their cluster.operator_keys.
    Sign {
        release_dir: PathBuf,
        /// Configured production Secure Boot db certificate.
        #[arg(long, env = "ANASTRO_SECURE_BOOT_CERTIFICATE")]
        secure_boot_certificate: PathBuf,
        /// Configured production TPM PCR policy public key.
        #[arg(long, env = "ANASTRO_PCR_PUBLIC_KEY")]
        pcr_public_key: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    // aws-lc-rs for every TLS client, with the post-quantum hybrid key
    // exchange first. rustls can't pick one on its own: iroh-relay's server
    // feature also compiles in ring.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cli = match <Cli as clap::FromArgMatches>::from_arg_matches(&command().get_matches()) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    match run(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Where a command's keys and cluster are, from the global options.
struct Ctx {
    client_file: PathBuf,
    context: Option<String>,
    org: Option<String>,
    key_file: Option<PathBuf>,
    dir: PathBuf,
    operator_key: PathBuf,
    identity: PathBuf,
    as_operator: bool,
}

/// Generates the cluster's own secrets `bundle` lacks, printing each. False if
/// there were none to add.
fn bundle_init(repo: &Repo, bundle: &mut secrets::Bundle) -> anyhow::Result<bool> {
    let mut added: Vec<String> = secrets::init(bundle)?
        .into_iter()
        .map(str::to_owned)
        .collect();
    added.extend(etcd_pki::provision(repo, bundle, false)?);
    added.extend(secrets::init_garage(repo, bundle)?);
    for path in &added {
        println!("generated {path}");
    }
    Ok(!added.is_empty())
}

/// Validates anastro.toml and every node file, printing each. False if any
/// failed.
fn validate(repo: &Repo) -> anyhow::Result<bool> {
    let mut failed = false;
    let mut report = |label: &str, cfg: anastro_config::Config| {
        let issues = anastro_config::validate(&cfg);
        if issues.is_empty() {
            println!("ok    {label}");
        } else {
            failed = true;
            for issue in issues {
                println!("error {label}: {issue}");
            }
        }
    };
    report("anastro.toml", repo.cluster_config()?);
    let mut nodes = Vec::new();
    for node in repo.node_names()? {
        let cfg = repo.node_config(&node)?;
        report(&format!("nodes/{node}.toml"), cfg.clone());
        nodes.push((node, cfg));
    }
    for issue in anastro_config::validate_nodes(nodes.iter().map(|(n, c)| (n.as_str(), c))) {
        failed = true;
        println!("error {issue}");
    }
    Ok(!failed)
}

impl Ctx {
    async fn open(&self, as_operator: bool) -> anyhow::Result<Session> {
        let who = if as_operator {
            As::Operator(Box::new(config::operator_key(&self.operator_key)?))
        } else if let Some(key) = remote::api_key(self.key_file.as_deref())? {
            As::Key(Box::new(key))
        } else {
            As::Device
        };
        Session::open(&self.client_file, self.context.as_deref(), who).await
    }

    /// As this device, or with --as-operator as the operator.
    async fn session(&self) -> anyhow::Result<Session> {
        self.open(self.as_operator).await
    }

    fn org(&self) -> Option<&str> {
        self.org.as_deref()
    }

    fn context(&self) -> Option<&str> {
        self.context.as_deref()
    }
}

fn exit(ok: bool) -> ExitCode {
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let client_file = cli.anastroconfig.unwrap_or_else(remote::default_path);
    let ctx = Ctx {
        operator_key: cli
            .operator_key
            .unwrap_or_else(|| client_file.with_file_name("operator.key")),
        identity: cli
            .identity
            .unwrap_or_else(|| client_file.with_file_name("age.key")),
        client_file,
        context: cli.context,
        org: cli.org,
        key_file: cli.key_file,
        dir: cli.dir,
        as_operator: cli.as_operator,
    };
    match cli.cmd {
        Cmd::Login {
            name,
            enroll,
            user_name,
            hostname,
            operator_key,
        } => {
            let added = match hostname {
                Some(h) => Some(
                    auth::add_by_hostname(
                        &ctx.client_file,
                        ctx.context(),
                        &h,
                        operator_key.as_deref(),
                    )
                    .await?,
                ),
                None => None,
            };
            auth::login(
                &ctx.client_file,
                added.as_deref().or(ctx.context()),
                name,
                enroll.as_deref(),
                user_name.as_deref(),
            )
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Whoami => {
            let session = ctx.session().await?;
            let result = auth::whoami(&session).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Ui {
            listen,
            no_open,
            dev_url,
        } => {
            ui::ui(
                &ctx.client_file,
                ctx.context(),
                listen,
                !no_open,
                dev_url.as_deref(),
            )
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Assistant { cmd } => {
            let session = ctx.session().await?;
            let result = assistant::run(&session, ctx.org(), cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Thread { cmd } => {
            let session = ctx.session().await?;
            let result = threads::run(&session, ctx.org(), cmd).await;
            session.close().await;
            result
        }
        Cmd::Board(args) => {
            let session = ctx.session().await?;
            let result = boards::run(&session, ctx.org(), args).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Trigger(args) => {
            let session = ctx.session().await?;
            let result = triggers::run(&session, ctx.org(), *args).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Machine { cmd } => {
            let session = ctx.session().await?;
            let result = match cmd {
                machines::MachineCmd::Exec {
                    machine,
                    cmd,
                    no_commit,
                    idempotency_key,
                } => machines::bash(&session, &machine, &cmd, !no_commit, idempotency_key).await,
                machines::MachineCmd::Shell { machine } => {
                    terminal::terminal(&session, &machine).await
                }
                machines::MachineCmd::Fs(cmd) => {
                    fs::browse(&session, cmd).await.map(|()| ExitCode::SUCCESS)
                }
                cmd => machines::machine(&session, ctx.org(), cmd)
                    .await
                    .map(|()| ExitCode::SUCCESS),
            };
            session.close().await;
            result
        }
        Cmd::Project { cmd } => {
            let session = ctx.session().await?;
            let result = orgs::project_cmd(&session, ctx.org(), cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Org { cmd } => {
            let session = ctx.session().await?;
            let result = orgs::org_cmd(&session, ctx.org(), cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Users { cmd } => {
            let session = ctx.session().await?;
            let result = users::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Audit(args) => cluster(&ctx, ClusterCmd::Audit(args)).await,
        Cmd::Account {
            cmd: AccountCmd::Device { cmd: DeviceCmd::Id },
        } => {
            println!("{}", remote::device_key(&ctx.client_file)?.public());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Account { cmd } => {
            let session = ctx.session().await?;
            let result = account(&ctx, &session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Inference {
            cmd:
                inference::Cmd::Proxy {
                    listen,
                    org,
                    credential_file,
                },
        } => {
            inference::proxy(
                &ctx.client_file,
                ctx.context(),
                listen,
                org,
                credential_file,
            )
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Inference { cmd } => {
            let session = ctx.session().await?;
            let result = inference::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Apps { cmd } => {
            let session = ctx.session().await?;
            let result = match cmd {
                AppsCmd::Github { cmd } => integrations::github(&session, ctx.org(), cmd).await,
                AppsCmd::Linear { cmd } => linear::run(&session, ctx.org(), cmd).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Mcp { cmd } => {
            let session = ctx.session().await?;
            let result = mcp::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Connector { cmd } => {
            let session = ctx.session().await?;
            let result = connector::run(&session, ctx.org(), cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Cluster { cmd } => cluster(&ctx, cmd).await,
        Cmd::Node { cmd } => node_cmd(&ctx, cmd).await,
        Cmd::Api {
            cmd: ApiCmd::Get { path, node },
        } => {
            let session = ctx.session().await?;
            let names: Vec<String> = node.into_iter().collect();
            let node = session
                .nodes(&names)?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow::anyhow!("context has no nodes"))?;
            let resp = session
                .client(&node, anastro_iroh_transport::API_ALPN)
                .await?
                .get(&path)
                .await?;
            println!("{}", String::from_utf8_lossy(resp.body()));
            session.close().await;
            Ok(if resp.status().is_success() {
                ExitCode::SUCCESS
            } else {
                eprintln!("{}", resp.status());
                ExitCode::FAILURE
            })
        }
    }
}

async fn account(ctx: &Ctx, session: &Session, cmd: AccountCmd) -> anyhow::Result<()> {
    match cmd {
        AccountCmd::Device { cmd } => match cmd {
            DeviceCmd::Id => unreachable!("needs no session"),
            DeviceCmd::List => auth::list_devices(session).await,
            DeviceCmd::Approve {
                device,
                name,
                expires_in_days,
            } => auth::approve(session, &device, name.as_deref(), expires_in_days).await,
            DeviceCmd::Link { name } => {
                let context = session.context().name.clone();
                auth::device_link(session, &context, &name).await
            }
            DeviceCmd::Revoke { device } => auth::revoke(session, &device).await,
            DeviceCmd::ConnectPhone { name, link } => {
                let context = match ctx.context.clone() {
                    Some(c) => c,
                    None => remote::contexts(&ctx.client_file)?
                        .1
                        .unwrap_or_else(|| "cluster".to_owned()),
                };
                auth::connect_phone(session, &context, &name, link).await
            }
            DeviceCmd::TestPush => {
                let results: Vec<anastro_api_types::PushTestResult> = session
                    .call(
                        None,
                        anastro_iroh_transport::Method::POST,
                        "/v1/auth/devices/push/test",
                        None,
                    )
                    .await?;
                if results.is_empty() {
                    println!(
                        "None of your devices takes notifications: open the app on your phone."
                    );
                }
                for r in results {
                    match r.error {
                        None => println!("{}: sent", r.name),
                        Some(why) => println!("{}: not sent: {why}", r.name),
                    }
                }
                Ok(())
            }
        },
        AccountCmd::RevokeTokens { yes } => {
            if !yes {
                anyhow::bail!(
                    "this revokes every API key and token you have; pass --yes to revoke them"
                );
            }
            let _: () = session
                .call(
                    None,
                    anastro_iroh_transport::Method::POST,
                    "/v1/auth/revoke-tokens",
                    None,
                )
                .await?;
            println!("revoked your API keys and tokens issued so far");
            Ok(())
        }
        AccountCmd::Key { cmd } => {
            let org = ctx.org();
            fn owner<'a>(org: Option<&'a str>, o: &'a KeyOwnerArgs) -> auth::KeyOwner<'a> {
                auth::KeyOwner {
                    org,
                    service_account: o.service_account.as_deref(),
                    project: o.sa_project.as_deref(),
                }
            }
            match &cmd {
                ApiKeyCmd::Create {
                    name,
                    projects,
                    scopes,
                    ttl,
                    public_key,
                    out,
                    owner: o,
                } => {
                    auth::create_key(
                        session,
                        owner(org, o),
                        auth::NewKey {
                            name: name.as_deref(),
                            projects,
                            scopes,
                            ttl,
                            public_key: public_key.as_deref(),
                            out: out.as_deref(),
                        },
                    )
                    .await
                }
                ApiKeyCmd::List { owner: o } => auth::list_keys(session, owner(org, o)).await,
                ApiKeyCmd::Revoke { id, owner: o } => {
                    auth::revoke_key(session, owner(org, o), id).await
                }
            }
        }
    }
}

async fn cluster(ctx: &Ctx, cmd: ClusterCmd) -> anyhow::Result<ExitCode> {
    match cmd {
        ClusterCmd::Init {
            path,
            name,
            node,
            cidr,
        } => {
            let dir = path.unwrap_or_else(|| ctx.dir.clone());
            let operator = config::load_or_create_operator_key(&ctx.operator_key)?;
            init::write(init::Init {
                dir: &dir,
                name,
                node: node.clone(),
                cidr,
                operator_public: operator.public().to_string(),
                operator_ml_dsa: config::ml_dsa_fingerprint(&operator),
                recipient: secrets::identity_recipient(&ctx.identity)?,
            })?;
            let repo = Repo::load(&dir)?;
            let mut bundle = secrets::load(&repo, &secrets::identity(&ctx.identity)?)?;
            bundle_init(&repo, &mut bundle)?;
            secrets::save(&repo, &bundle)?;
            println!(
                "wrote anastro.toml, nodes/{node}.toml and {} in {}",
                secrets::BUNDLE,
                dir.display()
            );
            if !validate(&repo)? {
                return Ok(ExitCode::FAILURE);
            }
            println!(
                "\nNext: set [network.private] cidr if it isn't your LAN, then boot the node from the\n\
                 installer and follow https://docs.anastro.dev/start/quickstart/#3-install-the-node.\n\
                 Keep {} safe: the operator key controls the cluster, and the age identity\n\
                 is the only way to open {}.",
                ctx.operator_key
                    .parent()
                    .unwrap_or(&ctx.operator_key)
                    .display(),
                secrets::BUNDLE
            );
            Ok(ExitCode::SUCCESS)
        }
        ClusterCmd::Validate => Ok(exit(validate(&Repo::load(&ctx.dir)?)?)),
        ClusterCmd::Config { cmd } => match cmd {
            ConfigCmd::Render { node } => {
                let cfg = Repo::load(&ctx.dir)?.node_config(&node)?;
                print!("{}", toml::to_string_pretty(&cfg)?);
                Ok(ExitCode::SUCCESS)
            }
            ConfigCmd::Sign {
                node,
                output,
                issued_at,
            } => {
                let repo = Repo::load(&ctx.dir)?;
                let key = config::operator_key(&ctx.operator_key)?;
                let issued_at =
                    issued_at.unwrap_or_else(|| time::OffsetDateTime::now_utc().unix_timestamp());
                let json = serde_json::to_string_pretty(&config::sign_node(
                    &repo,
                    &key,
                    &node,
                    issued_at,
                    &Default::default(),
                )?)?;
                match output {
                    Some(path) => std::fs::write(&path, json + "\n")?,
                    None => println!("{json}"),
                }
                Ok(ExitCode::SUCCESS)
            }
            ConfigCmd::Get { node } => {
                let session = ctx.session().await?;
                let result = config::get(&session, &node).await;
                session.close().await;
                result.map(|()| ExitCode::SUCCESS)
            }
        },
        ClusterCmd::Apply {
            nodes,
            maintenance: Some(ticket),
            ..
        } => {
            let [node] = &nodes[..] else {
                anyhow::bail!("--maintenance applies to one node: pass it with -n");
            };
            let repo = Repo::load(&ctx.dir)?;
            let key = config::operator_key(&ctx.operator_key)?;
            // The other nodes, as the client file knows them, if there is one.
            let peers = remote::load_context(&ctx.client_file, ctx.context())
                .map(|c| {
                    c.nodes
                        .into_iter()
                        .map(|n| (n.name, n.node_id.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            config::apply_maintenance(&repo, key, node, &ticket, peers).await?;
            Ok(ExitCode::SUCCESS)
        }
        ClusterCmd::Apply {
            nodes,
            dry_run,
            reboot,
            allow_stop,
            deploy_key,
            plan_key,
            ..
        } => {
            let repo = Repo::load(&ctx.dir)?;
            // CI's keys (§4.4): a plan key only reads, for a plan; a deploy
            // key signs within the deploy allowlist.
            if dry_run && let Some(key) = config::ci_key(plan_key.as_deref(), "ANASTRO_PLAN_KEY")? {
                let session =
                    Session::open(&ctx.client_file, ctx.context(), As::Operator(Box::new(key)))
                        .await?;
                let result = config::plan(&session, &repo, &nodes).await;
                session.close().await;
                return Ok(exit(result?));
            }
            let key = match config::ci_key(deploy_key.as_deref(), "ANASTRO_DEPLOY_KEY")? {
                Some(key) => key,
                None => config::operator_key(&ctx.operator_key)?,
            };
            // Applying takes the signing key anyway, and nodes admit it: a
            // cluster can be configured before anyone has logged in.
            let session = Session::open(
                &ctx.client_file,
                ctx.context(),
                As::Operator(Box::new(key.clone())),
            )
            .await?;
            let result =
                config::apply(&session, &repo, &key, &nodes, dry_run, reboot, allow_stop).await;
            session.close().await;
            Ok(exit(result?))
        }
        ClusterCmd::Bootstrap {
            restore_from,
            target_time,
            node,
        } => {
            let repo = Repo::load(&ctx.dir)?;
            let bundle = secrets::load(&repo, &secrets::identity(&ctx.identity)?)?;
            let key = config::operator_key(&ctx.operator_key)?;
            let restore = restore_from.map(|store| bootstrap::Restore {
                store,
                node,
                target_time,
            });
            let session = ctx.open(true).await?;
            let device = remote::device_key(&ctx.client_file)?.public();
            let result = bootstrap::run(&session, &repo, &key, &bundle, restore, device).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Unseal {
            nodes,
            recover_etcd,
        } => {
            let repo = Repo::load(&ctx.dir)?;
            let bundle = secrets::load(&repo, &secrets::identity(&ctx.identity)?)?;
            let session = ctx.open(true).await?;
            let result =
                secrets::unseal_with_recovery(&session, &repo, &bundle, &nodes, recover_etcd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Upgrade {
            release,
            releases_url,
            url,
            version,
            nodes,
            allow_stop,
            deploy_key,
        } => {
            let (source, version) = match (release, url, version) {
                (Some(tag), _, _) => {
                    let version = config::release_tag_version(&tag)?.to_owned();
                    // Nodes take only releases one of their operator keys
                    // signed, so this signs the published release's manifest.
                    let source = config::UpgradeSource::Release {
                        tag,
                        releases_url: releases_url
                            .unwrap_or_else(|| config::RELEASES_URL.to_owned()),
                        key: Box::new(config::operator_key(&ctx.operator_key)?),
                    };
                    (source, version)
                }
                (None, Some(url), Some(version)) => (config::UpgradeSource::Url(url), version),
                _ => unreachable!("clap requires --release or --url and --version"),
            };
            // Upgrading takes an admin, which the operator key is on every
            // node, or a deploy key, which may roll out signed releases.
            let session = match config::ci_key(deploy_key.as_deref(), "ANASTRO_DEPLOY_KEY")? {
                Some(key) => {
                    Session::open(&ctx.client_file, ctx.context(), As::Operator(Box::new(key)))
                        .await?
                }
                None => ctx.open(true).await?,
            };
            let result = config::upgrade(&session, &nodes, &source, &version, allow_stop).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Release {
            cmd:
                ReleaseCmd::Sign {
                    release_dir: dir,
                    secure_boot_certificate,
                    pcr_public_key,
                },
        } => {
            config::sign_release_from_operator_key(
                &ctx.operator_key,
                &dir,
                &secure_boot_certificate,
                &pcr_public_key,
            )?;
            Ok(ExitCode::SUCCESS)
        }
        ClusterCmd::Recover {
            secrets,
            user,
            name,
        } => {
            let path = match secrets {
                Some(p) => p,
                None => Repo::load(&ctx.dir)?.root.join(secrets::BUNDLE),
            };
            let bundle = secrets::load_file(&path, &secrets::identity(&ctx.identity)?)?;
            let seed = anyhow::Context::with_context(
                bundle.get(anastro_config::RECOVERY_KEY),
                || {
                    format!(
                        "{} has no {}: add one with `anastroctl cluster bundle init`, then `anastroctl cluster unseal`",
                        path.display(),
                        anastro_config::RECOVERY_KEY
                    )
                },
            )?;
            let key = secrets::recovery_key(seed)?;
            auth::operator_recover(&ctx.client_file, ctx.context(), &key, user.as_deref(), name)
                .await?;
            Ok(ExitCode::SUCCESS)
        }
        ClusterCmd::Key { cmd } => {
            match cmd {
                KeyCmd::Operator { ml_dsa } => {
                    let key = config::load_or_create_operator_key(&ctx.operator_key)?;
                    if ml_dsa {
                        println!("{}", config::ml_dsa_entry(&key));
                    } else {
                        println!("{}", key.public());
                    }
                }
                KeyCmd::Age => println!("{}", secrets::identity_recipient(&ctx.identity)?),
                KeyCmd::Deploy {
                    file,
                    secret,
                    ml_dsa,
                } => config::ci_key_command(
                    &file.unwrap_or_else(|| ctx.client_file.with_file_name("deploy.key")),
                    secret,
                    ml_dsa,
                )?,
                KeyCmd::Plan { file, secret } => config::ci_key_command(
                    &file.unwrap_or_else(|| ctx.client_file.with_file_name("plan.key")),
                    secret,
                    false,
                )?,
            }
            Ok(ExitCode::SUCCESS)
        }
        ClusterCmd::Bundle {
            cmd:
                BundleCmd::Rekey {
                    kek: _,
                    dwfs_root,
                    integrations,
                    onepassword,
                    inference,
                },
        } => {
            use secret_store::Rotation;
            let which = if dwfs_root {
                Rotation::DwfsRoot
            } else if integrations {
                Rotation::Integrations
            } else if onepassword {
                Rotation::Onepassword
            } else if inference {
                Rotation::Inference
            } else {
                Rotation::Kek
            };
            let repo = Repo::load(&ctx.dir)?;
            let id = secrets::identity(&ctx.identity)?;
            let operator = ctx.open(true).await?;
            let device = ctx.session().await?;
            let result = secret_store::rekey(&operator, &device, &repo, &id, which).await;
            operator.close().await;
            device.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Bundle { cmd } => {
            let repo = Repo::load(&ctx.dir)?;
            let id = secrets::identity(&ctx.identity)?;
            let mut bundle = secrets::load(&repo, &id)?;
            match cmd {
                BundleCmd::Rekey { .. } => unreachable!(),
                BundleCmd::Init => {
                    if !bundle_init(&repo, &mut bundle)? {
                        println!("nothing to add");
                        return Ok(ExitCode::SUCCESS);
                    }
                }
                BundleCmd::RenewEtcd => {
                    etcd_pki::provision(&repo, &mut bundle, true)?;
                }
                BundleCmd::EtcdCa { phase } => {
                    etcd_pki::rotate_ca(&repo, &mut bundle, &phase)?;
                }
                BundleCmd::RotateGarage => {
                    for path in secrets::rotate_garage(&repo, &mut bundle)? {
                        println!("rotated {path}");
                    }
                }
                BundleCmd::Rewrap => {}
                BundleCmd::Set { path } => {
                    secrets::check_path(&path)?;
                    let value = secrets::read_value(&path)?;
                    bundle.insert(path, value);
                }
                BundleCmd::List => {
                    for path in bundle.keys() {
                        println!("{path}");
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                BundleCmd::Delete { path } => {
                    if bundle.remove(&path).is_none() {
                        anyhow::bail!("{} has no {path}", secrets::BUNDLE);
                    }
                }
            }
            secrets::save(&repo, &bundle)?;
            eprintln!("wrote {}; commit it", secrets::BUNDLE);
            Ok(ExitCode::SUCCESS)
        }
        ClusterCmd::Secret { cmd } => {
            let session = ctx.session().await?;
            let result = secret_store::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Postgres { cmd } => {
            let session = ctx.session().await?;
            let result = match cmd {
                PostgresCmd::Status { node } => {
                    node::postgres_status(&session, node.as_deref()).await
                }
                PostgresCmd::Switchover { to, node } => {
                    node::switchover(&session, node.as_deref(), to).await
                }
                PostgresCmd::Upgrade { cmd } => node::pg_upgrade(&session, cmd.into()).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Backup { cmd } => {
            let session = ctx.session().await?;
            let result = match cmd {
                BackupCmd::Status { node } => node::backup_status(&session, node.as_deref()).await,
                BackupCmd::Now => node::backup_now(&session).await,
                BackupCmd::Verify { node } => node::verify(&session, node).await,
                BackupCmd::Restore { node, target_time } => {
                    node::restore(&session, &node, target_time).await
                }
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Etcd { cmd } => {
            let session = ctx.session().await?;
            let result = match cmd {
                EtcdCmd::Members { node } => node::etcd_members(&session, node.as_deref()).await,
                EtcdCmd::RemoveMember { name } => node::etcd_remove_member(&session, &name).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Storage { cmd } => {
            let session = ctx.session().await?;
            let result = match cmd {
                StorageCmd::Test { store, node } => {
                    storage::test(&session, node.as_deref(), &store).await
                }
                StorageCmd::Migrate { store, to, node } => {
                    let repo = Repo::load(&ctx.dir)?;
                    storage::migrate(&session, &repo, node.as_deref(), &store, &to)
                        .await
                        .map(|()| true)
                }
            };
            session.close().await;
            result.map(exit)
        }
        ClusterCmd::Hardware { cmd } => {
            let session = ctx.session().await?;
            let result = hardware::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Host { cmd } => {
            let session = ctx.session().await?;
            let result = machines::hosts(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Fs { cmd } => {
            let session = ctx.session().await?;
            let result = fs::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        ClusterCmd::Audit(args) => {
            let session = ctx.session().await?;
            let scope = orgs::AuditScope::Cluster { org: ctx.org() };
            let result = orgs::audit(&session, scope, args).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
    }
}

async fn node_cmd(ctx: &Ctx, cmd: NodeCmd) -> anyhow::Result<ExitCode> {
    match cmd {
        NodeCmd::Inspect { ticket } => {
            config::maintenance_info(config::operator_key(&ctx.operator_key)?, &ticket).await?;
            Ok(ExitCode::SUCCESS)
        }
        NodeCmd::Reset {
            node,
            full,
            force,
            allow_stop,
            yes,
        } => {
            if !yes {
                anyhow::bail!(
                    "this erases {node}'s config, secrets, etcd and Postgres data{}; pass --yes to reset it",
                    if full { ", and its key" } else { "" }
                );
            }
            // Like applying a first config after it, it takes the operator key.
            let session = ctx.open(true).await?;
            let result = node::reset(&session, &node, full, force, allow_stop).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        cmd => {
            let session = ctx.session().await?;
            let result = match cmd {
                NodeCmd::Inspect { .. } | NodeCmd::Reset { .. } => unreachable!(),
                NodeCmd::List => auth::nodes(&session).await.map(|()| true),
                NodeCmd::Status { nodes } => node::status(&session, &nodes).await,
                NodeCmd::Services { nodes } => node::services(&session, &nodes).await,
                NodeCmd::Logs {
                    service,
                    node,
                    follow,
                    lines,
                } => node::logs(&session, &node, &service, lines, follow)
                    .await
                    .map(|()| true),
                NodeCmd::Restart { service, node } => node::restart(&session, &node, &service)
                    .await
                    .map(|()| true),
            };
            session.close().await;
            result.map(exit)
        }
    }
}

impl From<PgUpgradeCmd> for node::PgUpgrade {
    fn from(c: PgUpgradeCmd) -> Self {
        match c {
            PgUpgradeCmd::Plan { to } => Self::Plan(to),
            PgUpgradeCmd::Start { to } => Self::Start(to),
            PgUpgradeCmd::Status => Self::Status,
            PgUpgradeCmd::Cutover => Self::Cutover,
            PgUpgradeCmd::Rollback => Self::Rollback,
            PgUpgradeCmd::Finish => Self::Finish,
            PgUpgradeCmd::Abort => Self::Abort,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;

    fn parse(args: &[&str]) -> Cli {
        let matches = command().try_get_matches_from(args).unwrap();
        Cli::from_arg_matches(&matches).unwrap()
    }

    #[tokio::test]
    async fn cluster_validate_exit_code_matches_config_validity() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = include_str!("../../../examples/single-node/anastro.toml")
            .replace(anastro_config::OPERATOR_KEY_SENTINEL, &"ab".repeat(32));
        let node = include_str!("../../../examples/single-node/nodes/node1.toml");
        std::fs::create_dir(dir.path().join("nodes")).unwrap();
        for (cluster, node, expected) in [
            (cluster.clone(), node.to_owned(), ExitCode::SUCCESS),
            (
                cluster.replace("control_plane = [\"node1\"]", "control_plane = []"),
                node.to_owned(),
                ExitCode::FAILURE,
            ),
            (
                cluster,
                format!("{node}\n[cluster]\ncontrol_plane = []\n"),
                ExitCode::FAILURE,
            ),
        ] {
            std::fs::write(dir.path().join("anastro.toml"), cluster).unwrap();
            std::fs::write(dir.path().join("nodes/node1.toml"), node).unwrap();
            let cli = parse(&[
                "anastroctl",
                "-C",
                dir.path().to_str().unwrap(),
                "cluster",
                "validate",
            ]);
            assert_eq!(run(cli).await.unwrap(), expected);
        }
    }

    #[test]
    fn upgrade_takes_a_release_or_a_url_and_version() {
        let upgrade = |args: &[&str]| {
            let mut all = vec!["anastroctl", "cluster", "upgrade"];
            all.extend(args);
            command().try_get_matches_from(all).map(|_| ())
        };
        upgrade(&["--release", "v0.2.0"]).unwrap();
        upgrade(&["--release", "v0.2.0", "--releases-url", "http://mirror"]).unwrap();
        upgrade(&["--url", "https://r/", "--version", "0.2.0"]).unwrap();
        for bad in [
            &[][..],
            &["--release", "0.2.0"],
            &["--release", "v0.2"],
            &["--release", "v0.2.0", "--url", "https://r/"],
            &["--release", "v0.2.0", "--version", "0.2.0"],
            &["--url", "https://r/"],
            &["--version", "0.2.0"],
            &["--releases-url", "http://mirror"],
            &[
                "--releases-url",
                "http://mirror",
                "--url",
                "https://r/",
                "--version",
                "1",
            ],
        ] {
            assert!(upgrade(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_command_tree_is_sound() {
        super::command().debug_assert();
        assert_eq!(super::command().get_subcommands().count(), 20);
    }

    #[test]
    fn operator_options_work_at_every_depth() {
        for args in [
            vec![
                "anastroctl",
                "-C",
                "/repo",
                "--operator-key",
                "/key",
                "cluster",
                "release",
                "sign",
                "/release",
                "--secure-boot-certificate",
                "/db.crt",
                "--pcr-public-key",
                "/pcr.pem",
            ],
            vec![
                "anastroctl",
                "cluster",
                "-C",
                "/repo",
                "release",
                "--operator-key",
                "/key",
                "sign",
                "/release",
                "--secure-boot-certificate",
                "/db.crt",
                "--pcr-public-key",
                "/pcr.pem",
            ],
            vec![
                "anastroctl",
                "cluster",
                "release",
                "sign",
                "/release",
                "-C",
                "/repo",
                "--operator-key",
                "/key",
                "--secure-boot-certificate",
                "/db.crt",
                "--pcr-public-key",
                "/pcr.pem",
            ],
        ] {
            let cli = parse(&args);
            assert_eq!(cli.dir, PathBuf::from("/repo"));
            assert_eq!(cli.operator_key, Some(PathBuf::from("/key")));
            assert!(matches!(cli.cmd, Cmd::Cluster { cmd: ClusterCmd::Release {
                cmd: ReleaseCmd::Sign { release_dir, .. }
            }} if release_dir.as_path() == std::path::Path::new("/release")));
        }
    }

    #[test]
    fn daily_work_help_hides_operator_options() {
        for args in [
            vec!["anastroctl", "--help"],
            vec!["anastroctl", "thread", "send", "--help"],
        ] {
            let help = command()
                .try_get_matches_from(args)
                .unwrap_err()
                .to_string();
            assert!(help.contains("--context"));
            assert!(!help.contains("--operator-key"));
            assert!(!help.contains("--as-operator"));
            if help.starts_with("Work in") {
                let commands = help
                    .split("Commands:")
                    .nth(1)
                    .unwrap()
                    .split("Options:")
                    .next()
                    .unwrap();
                assert!(!commands.contains('§'));
            }
        }
        for args in [
            vec!["anastroctl", "cluster", "--help"],
            vec!["anastroctl", "node", "status", "--help"],
        ] {
            let help = command()
                .try_get_matches_from(args)
                .unwrap_err()
                .to_string();
            assert!(help.contains("--operator-key"));
            assert!(help.contains("--as-operator"));
        }
    }

    #[test]
    fn project_scope_can_follow_nested_verbs() {
        for args in [
            vec![
                "anastroctl",
                "project",
                "member",
                "list",
                "--project",
                "api",
            ],
            vec![
                "anastroctl",
                "project",
                "member",
                "--project",
                "api",
                "list",
            ],
            vec![
                "anastroctl",
                "project",
                "secret",
                "bind",
                "KEY",
                "op://v/i/f",
                "--project",
                "api",
            ],
            vec![
                "anastroctl",
                "project",
                "set",
                "--project",
                "api",
                "--machine-tokens",
                "false",
            ],
        ] {
            parse(&args);
        }
    }

    #[test]
    fn moved_workflows_parse() {
        parse(&["anastroctl", "thread", "create", "Explain this"]);
        parse(&[
            "anastroctl",
            "thread",
            "create",
            "--one-off",
            "Explain this",
        ]);
        parse(&["anastroctl", "thread", "list", "--one-off"]);
        assert!(
            command()
                .try_get_matches_from([
                    "anastroctl",
                    "thread",
                    "create",
                    "--one-off",
                    "--project",
                    "api"
                ])
                .is_err()
        );
        let id = "00000000-0000-0000-0000-000000000001";
        for args in [
            vec!["anastroctl", "account", "device", "id"],
            vec!["anastroctl", "org", "invite", "create", "user@example.com"],
            vec!["anastroctl", "inference", "account", "add", "openai"],
            vec!["anastroctl", "inference", "token", "create", "--ttl", "1h"],
            vec!["anastroctl", "apps", "github", "installation", "list"],
            vec!["anastroctl", "apps", "github", "setup", "status"],
            vec!["anastroctl", "apps", "linear", "teams", "acme"],
            vec!["anastroctl", "machine", "exec", "vm", "exit 7"],
            vec!["anastroctl", "machine", "diff", "snapshot1", "snapshot2"],
            vec![
                "anastroctl",
                "thread",
                "set",
                id,
                "--title",
                "New title",
                "--pinned",
                "false",
                "--wake",
            ],
        ] {
            parse(&args);
        }
        assert!(
            command()
                .try_get_matches_from([
                    "anastroctl",
                    "thread",
                    "set",
                    id,
                    "--snooze",
                    "1h",
                    "--wake"
                ])
                .is_err()
        );
        assert!(
            command()
                .try_get_matches_from(["anastroctl", "thread", "set", id])
                .is_err()
        );
        parse(&["anastroctl", "thread", "set", id, "--pinned", "--settled"]);
    }

    #[test]
    fn users_and_cluster_audit_parse() {
        for args in [
            vec!["anastroctl", "users", "list", "--disabled"],
            vec!["anastroctl", "users", "disable", "bob"],
            vec!["anastroctl", "users", "enable", "bob"],
            vec!["anastroctl", "users", "set-role", "bob", "cluster:admin"],
            vec!["anastroctl", "users", "set-role", "bob", "viewer"],
            vec!["anastroctl", "users", "set-role", "bob", "none"],
            vec![
                "anastroctl",
                "cluster",
                "audit",
                "--user",
                "bob",
                "--limit",
                "5",
            ],
            vec!["anastroctl", "audit", "--action", "user.disabled"],
        ] {
            parse(&args);
        }
        assert!(
            command()
                .try_get_matches_from(["anastroctl", "users", "set-role", "bob", "owner"])
                .is_err()
        );
    }
}
