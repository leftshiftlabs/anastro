//! `anastroctl`: operator CLI.

mod auth;
mod bootstrap;
mod config;
mod drain;
mod fs;
mod inference;
mod integrations;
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

use std::path::PathBuf;
use std::process::ExitCode;

use anastro_config::Repo;
use anastroctl_lib::{remote, ui};
use clap::{Parser, Subcommand};
use remote::{As, Session};

#[derive(Parser)]
#[command(name = "anastroctl", version, about = "Anastro operator CLI")]
struct Cli {
    /// Config repo containing anastro.toml and nodes/.
    #[arg(
        long,
        short = 'C',
        global = true,
        default_value = ".",
        env = "ANASTRO_CONFIG_DIR"
    )]
    dir: PathBuf,

    /// Client file listing clusters and their nodes (§5.5).
    #[arg(long, global = true, env = "ANASTROCONFIG")]
    anastroconfig: Option<PathBuf>,

    /// Context in the client file (default: its `current`).
    #[arg(long, global = true, env = "ANASTRO_CONTEXT")]
    context: Option<String>,

    /// Key that signs configs (default: operator.key next to the client file).
    #[arg(long, global = true, env = "ANASTRO_OPERATOR_KEY")]
    operator_key: Option<PathBuf>,

    /// age identity that decrypts secrets.age (default: age.key next to the
    /// client file).
    #[arg(long, global = true, env = "ANASTRO_AGE_IDENTITY")]
    identity: Option<PathBuf>,

    /// Reach nodes with the operator key instead of this device's key. Nodes
    /// admit their config's operator keys as admins on the node API, so this
    /// works before anyone has logged in, or with the cluster's database down.
    #[arg(long, global = true)]
    as_operator: bool,

    /// The org to act in (default: the context's `org`, else your personal
    /// org), by name or ID (§18.8).
    #[arg(long, global = true, env = "ANASTRO_ORG")]
    org: Option<String>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Validate anastro.toml and every node file.
    Validate,
    /// Config operations.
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
    },
    /// What a node in maintenance mode reports: disks and interfaces, for its
    /// node file.
    Maintenance {
        /// The ticket the node prints on its console.
        ticket: String,
    },
    /// The secrets bundle, secrets.age in the config repo (§8.2), and the
    /// cluster secret store (`secret store`).
    Secret {
        #[command(subcommand)]
        cmd: SecretCmd,
    },
    /// Send nodes the secrets their configs need, from secrets.age. A sealed
    /// node starts its services once it has them all.
    Unseal {
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
    },
    /// Bring the cluster up from the config repo (§9.1): send every node the
    /// secrets its config needs and apply it the config (a sealed node takes
    /// the config first, so it starts with it), and wait until every node is
    /// healthy. With --restore-from, then replace the new cluster's database
    /// with one restored from the store's backups (§7.4), and take a base
    /// backup.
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
    /// The key that signs configs.
    OperatorKey {
        #[command(subcommand)]
        cmd: OperatorKeyCmd,
    },
    /// Health of each node, over iroh.
    Health {
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
    },
    /// Each node as its machined sees it (node API, so with apid or Postgres
    /// down too): its services, and in HA mode its etcd member and Postgres
    /// replication. What an upgrade waits for (§9.3).
    Status {
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
    },
    /// The workspace filesystem: GC and restores, diffs and reads of snapshots (§13).
    Fs {
        #[command(subcommand)]
        cmd: fs::FsCmd,
    },
    /// Raw cluster API calls over iroh.
    Api {
        #[command(subcommand)]
        cmd: ApiCmd,
    },
    /// This device's identity.
    Device {
        #[command(subcommand)]
        cmd: DeviceCmd,
    },
    /// Ask the cluster to approve this device, and wait until a signed-in device does.
    Login {
        /// How this device appears in device lists (default: the hostname).
        #[arg(long)]
        name: Option<String>,
    },
    /// Who the cluster thinks this device is.
    Whoami,
    /// Your devices.
    Devices {
        #[command(subcommand)]
        cmd: DevicesCmd,
    },
    /// Your signed-in browsers: sign one in by its code, list, sign out (§18.2).
    #[command(visible_alias = "session")]
    Sessions {
        #[command(subcommand)]
        cmd: SessionsCmd,
    },
    /// The web UI in your browser, signed in as you: the cluster API on
    /// loopback, forwarded over iroh as this device (§15.1). Serves only the
    /// browser that opens the link it prints.
    Ui {
        /// Where to serve it (loopback). Default: 127.0.0.1:7480, or the next
        /// port up that's free.
        #[arg(long)]
        listen: Option<std::net::SocketAddr>,
        /// Print the link instead of opening a browser.
        #[arg(long)]
        no_open: bool,
    },
    /// Your passkeys: list, rename, remove. Add them in the web UI (§18.2).
    #[command(visible_alias = "passkey")]
    Passkeys {
        #[command(subcommand)]
        cmd: PasskeysCmd,
    },
    /// Invite people to the current org, and recover users (§18.3).
    #[command(visible_alias = "user")]
    Users {
        #[command(subcommand)]
        cmd: UsersCmd,
    },
    /// The OIDC identities that sign you in (§18.2).
    #[command(visible_alias = "identity")]
    Identities {
        #[command(subcommand)]
        cmd: IdentitiesCmd,
    },
    /// API tokens for scripts and CI: yours, or a service account's (§18.2).
    #[command(visible_alias = "token")]
    Tokens {
        #[command(subcommand)]
        cmd: TokensCmd,
    },
    /// Get a cluster admin (the first, by default) who lost every passkey
    /// and device a recovery link, with the operator bundle's recovery key
    /// (§18.3). Works from any machine with the bundle and an identity for it.
    Recover {
        /// The bundle (default: the config repo's secrets.age).
        #[arg(long)]
        secrets: Option<PathBuf>,
        /// The admin, by name or ID.
        #[arg(long)]
        user: Option<String>,
    },
    /// Inference accounts, gateway tokens and the local gateway proxy (§17).
    Inference {
        #[command(subcommand)]
        cmd: inference::Cmd,
    },
    /// The cluster's GitHub App, installations, and your linked account (§19.1).
    Github {
        #[command(subcommand)]
        cmd: integrations::GithubCmd,
    },
    /// The org's git identity and branch policy (§19.2).
    Git {
        #[command(subcommand)]
        cmd: integrations::GitCmd,
    },
    /// Project secrets from 1Password: connections, bindings, approvals and
    /// agents' saves (§19.4–§19.7). Cluster secrets are `secret`.
    Secrets {
        #[command(subcommand)]
        cmd: integrations::SecretsCmd,
    },
    /// The org's remote MCP servers, and your connection to each (§19.9).
    Mcp {
        #[command(subcommand)]
        cmd: mcp::Cmd,
    },
    /// Registered control-plane nodes.
    Nodes,
    /// Orgs you belong to, and the current org's members (§18.8).
    #[command(visible_alias = "orgs")]
    Org {
        #[command(subcommand)]
        cmd: orgs::OrgCmd,
    },
    /// Projects in the current org, and their members.
    #[command(visible_alias = "projects")]
    Project {
        #[command(subcommand)]
        cmd: orgs::ProjectCmd,
    },
    /// Service accounts and their short-lived tokens (§18.4).
    #[command(name = "service-accounts", visible_alias = "service-account")]
    ServiceAccounts {
        #[command(subcommand)]
        cmd: orgs::ServiceAccountCmd,
    },
    /// anastrod version on each node.
    Version {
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
    /// Restart a service on one node.
    Restart {
        /// A service from `anastroctl services`: apid, postgres, etcd, relay.
        service: String,
        #[arg(short = 'n', long = "node")]
        node: String,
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
    /// Move nodes to another OS image version, one at a time, the Postgres
    /// leader last (§9.3). Each is drained of its machines first and
    /// uncordoned once it's back (§9.6). A node that doesn't get healthy on it
    /// falls back to the version before, and the rollout stops.
    Upgrade {
        /// Where the release is: a directory with anastro_<version>.efi,
        /// anastro_<version>.store.raw, SHA256SUMS and SHA256SUMS.sig
        /// (`anastroctl release sign`).
        #[arg(long)]
        url: String,
        #[arg(long)]
        version: String,
        /// Only these nodes (default: all in the context).
        #[arg(short = 'n', long = "node")]
        nodes: Vec<String>,
        /// A machine that can't live-move off a node moves gracefully, and one
        /// with no room anywhere is stopped (it resumes on next use), rather
        /// than hold the rollout.
        #[arg(long)]
        allow_stop: bool,
    },
    /// Make a node forget its cluster (its config, secrets, etcd and Postgres
    /// data) and reboot into maintenance mode, keeping its key, for
    /// `apply -n <node> --maintenance <ticket>` (§9.4). In HA mode it hands
    /// off the Postgres primary first, and rejoins like a replaced node.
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
    /// OS image releases (§9.3).
    Release {
        #[command(subcommand)]
        cmd: ReleaseCmd,
    },
    /// The database cluster.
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
    /// Machines: sandboxes with their own workspace (§14.8).
    #[command(visible_alias = "machines")]
    Machine {
        #[command(subcommand)]
        cmd: machines::MachineCmd,
    },
    /// Run a command in a machine, resuming it if it's stopped, and exit
    /// with its code.
    Bash {
        /// The machine's ID or name.
        machine: String,
        /// Run as `bash -lc <cmd>`.
        cmd: String,
        /// Don't checkpoint the machine's workspace after it. A committing
        /// call prints the head before and after (`fs_before`, `fs_after`)
        /// on stderr.
        #[arg(long)]
        no_commit: bool,
        /// Retrying with the same key returns the first run's result and
        /// never runs the command again.
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// A login shell in a running machine (§15.3). Piped input is sent as
    /// it is, and the output printed until the shell exits.
    Terminal {
        /// The machine's ID or name.
        machine: String,
    },
    /// Worker hosts (§9.6).
    Hosts {
        #[command(subcommand)]
        cmd: machines::HostsCmd,
    },
    /// Threads: conversations with an agent that works on machines (§14).
    #[command(visible_alias = "threads")]
    Thread {
        #[command(subcommand)]
        cmd: threads::ThreadCmd,
    },
}

#[derive(Subcommand)]
enum StorageCmd {
    /// Put, get, range-get, list and delete a probe object from a node, and
    /// check the store's clock. For the workspaces store, also mint runners'
    /// credentials and a presigned PUT, and prove neither can delete,
    /// overwrite or leave its org's prefix (§12.3).
    Test {
        store: String,
        /// Node to test from (default: the first that answers).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Copy every object to another store, verified by BLAKE3, then point
    /// the config's features at it and keep the old one read-only.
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
    /// Remove a node's member, for a node that won't come back, so it no
    /// longer counts towards quorum. A node that does come back with its data
    /// gone joins as a new member on its own.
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
    /// Restore the newest base backup into a scratch instance on a node and
    /// check it against the live database (§7.3); fails if a check does.
    Verify {
        /// Node to verify on (default: a replica, else the primary).
        #[arg(short = 'n', long = "node")]
        node: Option<String>,
    },
    /// Replace the cluster's database with one restored from the backups
    /// store (§7.4), on this node. In a Patroni cluster every node is held
    /// while it restores, then copies the restored database from it.
    Restore {
        #[arg(short = 'n', long = "node")]
        node: String,
        /// Recover to this moment (RFC 3339); default: the end of the archive.
        #[arg(long, value_parser = rfc3339)]
        target_time: Option<time::OffsetDateTime>,
    },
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
    /// Move to a new Postgres major online, blue/green (§6.5): on every node
    /// of a Patroni cluster.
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
enum DevicesCmd {
    /// List your devices.
    List,
    /// Approve a device waiting in `anastroctl login`, as one of yours.
    Approve {
        /// The code `anastroctl login` printed, e.g. KQ7-4MZ.
        code: String,
        /// The device stops working after this many days.
        #[arg(long)]
        expires_in_days: Option<u16>,
    },
    /// Revoke one of your devices, by name or endpoint ID prefix.
    Revoke { device: String },
    /// Show a QR code that signs a phone's Anastro app in as you: once,
    /// within ten minutes. Waits for the phone to connect.
    ConnectPhone {
        /// What to call it among your devices.
        #[arg(long, default_value = "Anastro app")]
        name: String,
        /// Print the code's anastro://enroll link instead, and don't wait.
        #[arg(long)]
        link: bool,
    },
}

#[derive(Subcommand)]
enum SessionsCmd {
    /// Sign in the browser showing this code, as you.
    Approve {
        /// The code the web UI shows, e.g. KQ7-4MZ.
        code: String,
    },
    /// List your signed-in browsers.
    List,
    /// Sign a browser out, by its session ID.
    Revoke { id: String },
}

#[derive(Subcommand)]
enum PasskeysCmd {
    /// List your passkeys.
    List,
    /// Rename one, by its ID.
    Rename { id: String, name: String },
    /// Remove one, by its ID.
    Remove { id: String },
}

#[derive(Subcommand)]
enum UsersCmd {
    /// Invite someone by email to the current org: prints the link to send them.
    Invite {
        email: String,
        /// Their org role: owner (if you are one), admin, member or viewer.
        #[arg(long)]
        role: Option<String>,
        /// A project of the org to add them to.
        #[arg(long)]
        project: Option<String>,
        /// Their role there: owner, editor or viewer.
        #[arg(long)]
        project_role: Option<String>,
    },
    /// The current org's pending invites.
    Invites,
    /// Withdraw a pending invite, by its ID.
    Uninvite { id: String },
    /// A recovery link for a user who lost every passkey and device.
    Recover { user: String },
}

#[derive(Subcommand)]
enum TokensCmd {
    /// Make a token; prints it, once.
    Create {
        /// What it's for.
        #[arg(long)]
        name: Option<String>,
        /// Only this project of the current org (repeat for more).
        #[arg(long = "project")]
        projects: Vec<String>,
        /// Only this operation, by ID, or `read` for every GET (repeat for more).
        #[arg(long = "scope")]
        scopes: Vec<String>,
        /// How long it lasts (`30d`, `12h`), at most [auth] api_token_max_ttl.
        #[arg(long)]
        ttl: String,
        #[command(flatten)]
        owner: TokenOwnerArgs,
    },
    /// List live tokens.
    List {
        #[command(flatten)]
        owner: TokenOwnerArgs,
    },
    /// Revoke one, by its ID.
    Revoke {
        id: String,
        #[command(flatten)]
        owner: TokenOwnerArgs,
    },
}

#[derive(clap::Args)]
struct TokenOwnerArgs {
    /// A service account's tokens rather than yours, by name.
    #[arg(long)]
    service_account: Option<String>,
    /// The service account's project, if it belongs to one.
    #[arg(long, requires = "service_account")]
    sa_project: Option<String>,
}

#[derive(Subcommand)]
enum IdentitiesCmd {
    /// List your linked OIDC identities.
    List,
    /// Unlink one, by its ID.
    Unlink { id: String },
}

#[derive(Subcommand)]
enum DeviceCmd {
    /// Print this device's endpoint ID (creating its key if needed), for enrollment.
    Id,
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
enum SecretCmd {
    /// Print this age identity's recipient (creating the identity if needed),
    /// for [secrets] recipients.
    Identity,
    /// Generate the cluster's own Postgres passwords, DWFS keys, inference
    /// keys and recovery key the bundle lacks.
    Init,
    /// Set a secret, from stdin or a prompt.
    Set { path: String },
    /// Secret paths in the bundle. Never values.
    Ls,
    /// Remove a secret.
    Rm { path: String },
    /// Rotate the cluster KEK (§8.3): a new one in the bundle, sent to every
    /// node, every data key re-wrapped with it, and the old one dropped.
    Rekey {
        /// The KEK (the only key this rotates).
        #[arg(long, required = true)]
        kek: bool,
    },
    /// The cluster secret store in Postgres (§8.3), through secretd. The
    /// commands above edit the bundle.
    Store {
        #[command(subcommand)]
        cmd: secret_store::StoreCmd,
    },
}

#[derive(Subcommand)]
enum ReleaseCmd {
    /// Sign a release directory's SHA256SUMS with the operator key, into
    /// SHA256SUMS.sig. Nodes upgrade only to releases signed by one of their
    /// cluster.operator_keys.
    Sign { dir: PathBuf },
}

#[derive(Subcommand)]
enum OperatorKeyCmd {
    /// Print the operator key's public half (creating the key if needed), for
    /// cluster.operator_keys.
    Id,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let client_file = cli
        .anastroconfig
        .clone()
        .unwrap_or_else(remote::default_path);
    let operator_key_path = cli
        .operator_key
        .clone()
        .unwrap_or_else(|| client_file.with_file_name("operator.key"));
    let identity_path = cli
        .identity
        .clone()
        .unwrap_or_else(|| client_file.with_file_name("age.key"));
    let open = async |as_operator: bool| {
        let who = if as_operator {
            As::Operator(Box::new(config::operator_key(&operator_key_path)?))
        } else {
            As::Device
        };
        Session::open(&client_file, cli.context.as_deref(), who).await
    };
    match cli.cmd {
        Cmd::Validate => {
            let repo = Repo::load(&cli.dir)?;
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
            for issue in anastro_config::validate_nodes(nodes.iter().map(|(n, c)| (n.as_str(), c)))
            {
                failed = true;
                println!("error {issue}");
            }
            Ok(if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Cmd::Config {
            cmd: ConfigCmd::Render { node },
        } => {
            let cfg = Repo::load(&cli.dir)?.node_config(&node)?;
            print!("{}", toml::to_string_pretty(&cfg)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::OperatorKey {
            cmd: OperatorKeyCmd::Id,
        } => {
            println!(
                "{}",
                anastro_iroh_transport::load_or_create_key(&operator_key_path)?.public()
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Secret {
            cmd: SecretCmd::Identity,
        } => {
            println!("{}", secrets::identity_recipient(&identity_path)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Secret {
            cmd: SecretCmd::Store { cmd },
        } => {
            let session = open(cli.as_operator).await?;
            let result = secret_store::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Secret {
            cmd: SecretCmd::Rekey { .. },
        } => {
            let repo = Repo::load(&cli.dir)?;
            let id = secrets::identity(&identity_path)?;
            let operator = open(true).await?;
            let device = open(cli.as_operator).await?;
            let result = secret_store::rekey(&operator, &device, &repo, &id).await;
            operator.close().await;
            device.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Secret { cmd } => {
            let repo = Repo::load(&cli.dir)?;
            let id = secrets::identity(&identity_path)?;
            let mut bundle = secrets::load(&repo, &id)?;
            match cmd {
                SecretCmd::Identity | SecretCmd::Store { .. } | SecretCmd::Rekey { .. } => {
                    unreachable!()
                }
                SecretCmd::Init => {
                    let added = secrets::init(&mut bundle)?;
                    if added.is_empty() {
                        println!("nothing to add");
                        return Ok(ExitCode::SUCCESS);
                    }
                    for path in added {
                        println!("generated {path}");
                    }
                }
                SecretCmd::Set { path } => {
                    secrets::check_path(&path)?;
                    let value = secrets::read_value(&path)?;
                    bundle.insert(path, value);
                }
                SecretCmd::Ls => {
                    for path in bundle.keys() {
                        println!("{path}");
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                SecretCmd::Rm { path } => {
                    if bundle.remove(&path).is_none() {
                        anyhow::bail!("{} has no {path}", secrets::BUNDLE);
                    }
                }
            }
            secrets::save(&repo, &bundle)?;
            eprintln!("wrote {}; commit it", secrets::BUNDLE);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Upgrade {
            url,
            version,
            nodes,
            allow_stop,
        } => {
            // Upgrading takes an admin; the operator key is one on every node.
            let session = open(true).await?;
            let result = config::upgrade(&session, &nodes, &url, &version, allow_stop).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Reset {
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
            let session = open(true).await?;
            let result = node::reset(&session, &node, full, force, allow_stop).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Release {
            cmd: ReleaseCmd::Sign { dir },
        } => {
            config::sign_release(&config::operator_key(&operator_key_path)?, &dir)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Unseal { nodes } => {
            let repo = Repo::load(&cli.dir)?;
            let bundle = secrets::load(&repo, &secrets::identity(&identity_path)?)?;
            let session = open(true).await?;
            let result = secrets::unseal(&session, &repo, &bundle, &nodes).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Bootstrap {
            restore_from,
            target_time,
            node,
        } => {
            let repo = Repo::load(&cli.dir)?;
            let bundle = secrets::load(&repo, &secrets::identity(&identity_path)?)?;
            let key = config::operator_key(&operator_key_path)?;
            let restore = restore_from.map(|store| bootstrap::Restore {
                store,
                node,
                target_time,
            });
            let session = open(true).await?;
            let device = remote::device_key(&client_file)?.public();
            let result = bootstrap::run(&session, &repo, &key, &bundle, restore, device).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Maintenance { ticket } => {
            config::maintenance_info(config::operator_key(&operator_key_path)?, &ticket).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Apply {
            nodes,
            maintenance: Some(ticket),
            ..
        } => {
            let [node] = &nodes[..] else {
                anyhow::bail!("--maintenance applies to one node: pass it with -n");
            };
            let repo = Repo::load(&cli.dir)?;
            let key = config::operator_key(&operator_key_path)?;
            // The other nodes, as the client file knows them, if there is one.
            let peers = remote::load_context(&client_file, cli.context.as_deref())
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
        Cmd::Apply {
            nodes,
            dry_run,
            reboot,
            allow_stop,
            ..
        } => {
            let repo = Repo::load(&cli.dir)?;
            let key = config::operator_key(&operator_key_path)?;
            // Applying takes the operator key anyway, and nodes admit it as an
            // admin: a cluster can be configured before anyone has logged in.
            let session = open(true).await?;
            let result =
                config::apply(&session, &repo, &key, &nodes, dry_run, reboot, allow_stop).await;
            session.close().await;
            Ok(if result? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Config {
            cmd:
                ConfigCmd::Sign {
                    node,
                    output,
                    issued_at,
                },
        } => {
            let repo = Repo::load(&cli.dir)?;
            let key = config::operator_key(&operator_key_path)?;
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
        Cmd::Config {
            cmd: ConfigCmd::Get { node },
        } => {
            let session = open(cli.as_operator).await?;
            let result = config::get(&session, &node).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Device { cmd: DeviceCmd::Id } => {
            println!("{}", remote::device_key(&client_file)?.public());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Login { name } => {
            auth::login(&client_file, cli.context.as_deref(), name).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Version { .. } | Cmd::Services { .. } => {
            let session = open(cli.as_operator).await?;
            let ok = match &cli.cmd {
                Cmd::Version { nodes } => node::version(&session, nodes).await,
                Cmd::Services { nodes } => node::services(&session, nodes).await,
                _ => unreachable!(),
            };
            session.close().await;
            Ok(if ok? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Restart { .. }
        | Cmd::Logs { .. }
        | Cmd::Postgres { .. }
        | Cmd::Backup { .. }
        | Cmd::Etcd { .. } => {
            let session = open(cli.as_operator).await?;
            let result = match cli.cmd {
                Cmd::Restart { service, node } => node::restart(&session, &node, &service).await,
                Cmd::Logs {
                    service,
                    node,
                    follow,
                    lines,
                } => node::logs(&session, &node, &service, lines, follow).await,
                Cmd::Postgres {
                    cmd: PostgresCmd::Status { node },
                } => node::postgres_status(&session, node.as_deref()).await,
                Cmd::Postgres {
                    cmd: PostgresCmd::Upgrade { cmd },
                } => node::pg_upgrade(&session, cmd.into()).await,
                Cmd::Postgres {
                    cmd: PostgresCmd::Switchover { to, node },
                } => node::switchover(&session, node.as_deref(), to).await,
                Cmd::Backup {
                    cmd: BackupCmd::Status { node },
                } => node::backup_status(&session, node.as_deref()).await,
                Cmd::Backup {
                    cmd: BackupCmd::Now,
                } => node::backup_now(&session).await,
                Cmd::Etcd {
                    cmd: EtcdCmd::Members { node },
                } => node::etcd_members(&session, node.as_deref()).await,
                Cmd::Etcd {
                    cmd: EtcdCmd::RemoveMember { name },
                } => node::etcd_remove_member(&session, &name).await,
                Cmd::Backup {
                    cmd: BackupCmd::Verify { node },
                } => node::verify(&session, node).await,
                Cmd::Backup {
                    cmd: BackupCmd::Restore { node, target_time },
                } => node::restore(&session, &node, target_time).await,
                _ => unreachable!(),
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Sessions { cmd } => {
            let session = open(cli.as_operator).await?;
            let result = match cmd {
                SessionsCmd::Approve { code } => auth::approve_session(&session, &code).await,
                SessionsCmd::List => auth::list_sessions(&session).await,
                SessionsCmd::Revoke { id } => auth::revoke_session(&session, &id).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Passkeys { cmd } => {
            let session = open(cli.as_operator).await?;
            let result = match cmd {
                PasskeysCmd::List => auth::list_passkeys(&session).await,
                PasskeysCmd::Rename { id, name } => {
                    auth::rename_passkey(&session, &id, &name).await
                }
                PasskeysCmd::Remove { id } => auth::remove_passkey(&session, &id).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Users { cmd } => {
            let session = open(cli.as_operator).await?;
            let org = cli.org.as_deref();
            let result = match cmd {
                UsersCmd::Invite {
                    email,
                    role,
                    project,
                    project_role,
                } => {
                    auth::invite(
                        &session,
                        org,
                        &email,
                        role.as_deref(),
                        project.as_deref(),
                        project_role.as_deref(),
                    )
                    .await
                }
                UsersCmd::Invites => auth::list_invites(&session, org).await,
                UsersCmd::Uninvite { id } => auth::revoke_invite(&session, org, &id).await,
                UsersCmd::Recover { user } => auth::recover(&session, &user).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Tokens { cmd } => {
            let session = open(cli.as_operator).await?;
            let org = cli.org.as_deref();
            fn owner<'a>(org: Option<&'a str>, o: &'a TokenOwnerArgs) -> auth::TokenOwner<'a> {
                auth::TokenOwner {
                    org,
                    service_account: o.service_account.as_deref(),
                    project: o.sa_project.as_deref(),
                }
            }
            let result = match &cmd {
                TokensCmd::Create {
                    name,
                    projects,
                    scopes,
                    ttl,
                    owner: o,
                } => {
                    auth::create_token(
                        &session,
                        owner(org, o),
                        name.as_deref(),
                        projects,
                        scopes,
                        ttl,
                    )
                    .await
                }
                TokensCmd::List { owner: o } => auth::list_tokens(&session, owner(org, o)).await,
                TokensCmd::Revoke { id, owner: o } => {
                    auth::revoke_token(&session, owner(org, o), id).await
                }
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Recover { secrets, user } => {
            let path = match secrets {
                Some(p) => p,
                None => Repo::load(&cli.dir)?.root.join(secrets::BUNDLE),
            };
            let bundle = secrets::load_file(&path, &secrets::identity(&identity_path)?)?;
            let seed = anyhow::Context::with_context(
                bundle.get(anastro_config::RECOVERY_KEY),
                || {
                    format!(
                        "{} has no {}: add one with `anastroctl secret init`, then `anastroctl unseal`",
                        path.display(),
                        anastro_config::RECOVERY_KEY
                    )
                },
            )?;
            let key = secrets::recovery_key(seed)?;
            auth::operator_recover(&client_file, cli.context.as_deref(), &key, user.as_deref())
                .await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Identities { cmd } => {
            let session = open(cli.as_operator).await?;
            let result = match cmd {
                IdentitiesCmd::List => auth::list_identities(&session).await,
                IdentitiesCmd::Unlink { id } => auth::unlink_identity(&session, &id).await,
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Whoami | Cmd::Devices { .. } | Cmd::Nodes => {
            let session = open(cli.as_operator).await?;
            let result = match cli.cmd {
                Cmd::Whoami => auth::whoami(&session).await,
                Cmd::Nodes => auth::nodes(&session).await,
                Cmd::Devices {
                    cmd: DevicesCmd::List,
                } => auth::list_devices(&session).await,
                Cmd::Devices {
                    cmd:
                        DevicesCmd::Approve {
                            code,
                            expires_in_days,
                        },
                } => auth::approve(&session, &code, expires_in_days).await,
                Cmd::Devices {
                    cmd: DevicesCmd::Revoke { device },
                } => auth::revoke(&session, &device).await,
                Cmd::Devices {
                    cmd: DevicesCmd::ConnectPhone { name, link },
                } => {
                    let context = match cli.context.clone() {
                        Some(c) => c,
                        None => remote::contexts(&client_file)?
                            .1
                            .unwrap_or_else(|| "cluster".to_owned()),
                    };
                    auth::connect_phone(&session, &context, &name, link).await
                }
                _ => unreachable!(),
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Ui { listen, no_open } => {
            ui::ui(&client_file, cli.context.as_deref(), listen, !no_open).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Inference {
            cmd: inference::Cmd::Proxy { listen, org },
        } => {
            inference::proxy(&client_file, cli.context.as_deref(), listen, org).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Inference { cmd } => {
            let session = open(cli.as_operator).await?;
            let result = inference::run(&session, cmd).await;
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Github { .. } | Cmd::Git { .. } | Cmd::Secrets { .. } | Cmd::Mcp { .. } => {
            let session = open(cli.as_operator).await?;
            let org = cli.org.as_deref();
            let result = match cli.cmd {
                Cmd::Github { cmd } => integrations::github(&session, org, cmd).await,
                Cmd::Git { cmd } => integrations::git(&session, org, cmd).await,
                Cmd::Secrets { cmd } => integrations::secrets(&session, org, cmd).await,
                Cmd::Mcp { cmd } => mcp::run(&session, org, cmd).await,
                _ => unreachable!(),
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Org { .. } | Cmd::Project { .. } | Cmd::ServiceAccounts { .. } => {
            let session = open(cli.as_operator).await?;
            let org = cli.org.as_deref();
            let result = match cli.cmd {
                Cmd::Org { cmd } => orgs::org_cmd(&session, org, cmd).await,
                Cmd::Project { cmd } => orgs::project_cmd(&session, org, cmd).await,
                Cmd::ServiceAccounts { cmd } => orgs::service_account_cmd(&session, org, cmd).await,
                _ => unreachable!(),
            };
            session.close().await;
            result.map(|()| ExitCode::SUCCESS)
        }
        Cmd::Storage { cmd } => {
            let session = open(cli.as_operator).await?;
            let result = match cmd {
                StorageCmd::Test { store, node } => {
                    storage::test(&session, node.as_deref(), &store).await
                }
                StorageCmd::Migrate { store, to, node } => {
                    let repo = Repo::load(&cli.dir)?;
                    storage::migrate(&session, &repo, node.as_deref(), &store, &to)
                        .await
                        .map(|()| true)
                }
            };
            session.close().await;
            result.map(|ok| {
                if ok {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            })
        }
        Cmd::Fs { cmd } => {
            let session = open(cli.as_operator).await?;
            fs::run(&session, cmd).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Machine { .. } | Cmd::Hosts { .. } | Cmd::Bash { .. } | Cmd::Terminal { .. } => {
            let session = open(cli.as_operator).await?;
            let result = match cli.cmd {
                Cmd::Machine { cmd } => machines::machine(&session, cli.org.as_deref(), cmd)
                    .await
                    .map(|()| ExitCode::SUCCESS),
                Cmd::Hosts { cmd } => machines::hosts(&session, cmd)
                    .await
                    .map(|()| ExitCode::SUCCESS),
                Cmd::Bash {
                    machine,
                    cmd,
                    no_commit,
                    idempotency_key,
                } => machines::bash(&session, &machine, &cmd, !no_commit, idempotency_key).await,
                Cmd::Terminal { machine } => terminal::terminal(&session, &machine).await,
                _ => unreachable!(),
            };
            session.close().await;
            result
        }
        Cmd::Thread { cmd } => {
            let session = open(cli.as_operator).await?;
            let result = threads::run(&session, cli.org.as_deref(), cmd).await;
            session.close().await;
            result
        }
        Cmd::Health { nodes } => {
            let session = open(cli.as_operator).await?;
            let nodes = session.nodes(&nodes)?;
            let checks = nodes.iter().map(|node| async {
                let client = session
                    .client(node, anastro_iroh_transport::API_ALPN)
                    .await?;
                client.get("/healthz").await
            });
            let results = futures::future::join_all(checks).await;
            let mut ok = true;
            for (node, result) in nodes.iter().zip(results) {
                match result {
                    Ok(resp) => {
                        ok &= resp.status().is_success();
                        let state = if resp.status().is_success() {
                            "ok"
                        } else {
                            "degraded"
                        };
                        println!(
                            "{:<8} {:<9} {}",
                            node.name,
                            state,
                            String::from_utf8_lossy(resp.body())
                        );
                    }
                    Err(e) => {
                        ok = false;
                        println!("{:<8} {:<9} {e:#}", node.name, "error");
                    }
                }
            }
            session.close().await;
            Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Status { nodes } => {
            let session = open(cli.as_operator).await?;
            let nodes = session.nodes(&nodes)?;
            let checks = nodes.iter().map(|node| async {
                let client = session
                    .client(node, anastro_iroh_transport::NODE_ALPN)
                    .await?;
                let resp = client.get("/v1/health").await?;
                anyhow::Ok(serde_json::from_slice::<anastro_api_types::NodeHealth>(
                    resp.body(),
                )?)
            });
            let results = futures::future::join_all(checks).await;
            let mut ok = true;
            for (node, result) in nodes.iter().zip(results) {
                match result {
                    Ok(h) => {
                        if h.failing.is_empty() {
                            println!("{:<8} ok", node.name);
                        } else {
                            ok = false;
                            println!("{:<8} degraded: {}", node.name, h.failing.join(", "));
                        }
                        for a in &h.alerts {
                            println!("  alert {}: {}", a.name, a.detail);
                        }
                    }
                    Err(e) => {
                        ok = false;
                        println!("{:<8} error: {e:#}", node.name);
                    }
                }
            }
            session.close().await;
            Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Api {
            cmd: ApiCmd::Get { path, node },
        } => {
            let session = open(cli.as_operator).await?;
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
