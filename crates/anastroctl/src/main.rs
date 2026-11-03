//! `anastroctl`: operator CLI.

use std::path::PathBuf;
use std::process::ExitCode;

use anastro_config::Repo;
use clap::{Parser, Subcommand};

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
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print the effective config for a node (anastro.toml ⊕ nodes/<name>.toml).
    Render {
        #[arg(short = 'n', long = "node")]
        node: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let repo = Repo::load(&cli.dir)?;
    match cli.cmd {
        Cmd::Validate => {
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
            for node in repo.node_names()? {
                report(&format!("nodes/{node}.toml"), repo.node_config(&node)?);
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
            let cfg = repo.node_config(&node)?;
            print!("{}", toml::to_string_pretty(&cfg)?);
            Ok(ExitCode::SUCCESS)
        }
    }
}
