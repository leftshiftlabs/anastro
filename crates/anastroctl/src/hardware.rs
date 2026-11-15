//! `anastroctl cluster hardware`: every node's hardware, health and
//! benchmark scores (§2.4).

use anastro_api_types::hardware::{BenchmarkState, NodeHardware};
use anastro_iroh_transport::Method;
use clap::Subcommand;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum HardwareCmd {
    /// Each node's CPU, memory, disks, health and scores against the
    /// cluster's median.
    #[command(alias = "ls")]
    List {
        /// Print the API's JSON, with every node's full report.
        #[arg(long)]
        json: bool,
    },
    /// One node's full report, as JSON.
    Show { node: String },
    /// Benchmark a node's CPU, memory and volumes (a minute or two).
    Benchmark {
        node: String,
        /// Even while machines run on it: they slow it, and it them.
        #[arg(long)]
        force: bool,
        /// Return once it's asked for, rather than once it's done.
        #[arg(long)]
        no_wait: bool,
    },
}

pub async fn run(session: &Session, cmd: HardwareCmd) -> anyhow::Result<()> {
    match cmd {
        HardwareCmd::List { json } => {
            let path = if json {
                "/v1/cluster/hardware?details=true"
            } else {
                "/v1/cluster/hardware"
            };
            let nodes: Vec<NodeHardware> = session.call(None, Method::GET, path, None).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&nodes)?);
                return Ok(());
            }
            for n in nodes {
                print(&n);
            }
        }
        HardwareCmd::Show { node } => {
            let n: NodeHardware = session
                .call(
                    None,
                    Method::GET,
                    &format!("/v1/cluster/nodes/{node}/hardware"),
                    None,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&n)?);
        }
        HardwareCmd::Benchmark {
            node,
            force,
            no_wait,
        } => {
            let path = format!("/v1/cluster/nodes/{node}/hardware");
            let asked: NodeHardware = session
                .call(
                    None,
                    Method::POST,
                    &format!("{path}/benchmark?force={force}"),
                    None,
                )
                .await?;
            let Some(at) = asked.benchmark_requested_at else {
                anyhow::bail!("{node}: the request wasn't recorded");
            };
            println!("{node}: benchmark asked for");
            if no_wait {
                return Ok(());
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
            let mut said = None;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let n: NodeHardware = session.call(None, Method::GET, &path, None).await?;
                let Some(r) = &n.report else { continue };
                let s = &r.benchmark_status;
                let taken = s.request.is_some_and(|t| t >= at);
                if taken && said != Some(s.state) {
                    said = Some(s.state);
                    if s.state == BenchmarkState::Running {
                        println!("{node}: running");
                    }
                }
                if taken && s.state != BenchmarkState::Running {
                    match s.state {
                        BenchmarkState::Refused | BenchmarkState::Failed => {
                            anyhow::bail!("{node}: {}", s.message.as_deref().unwrap_or("not run"))
                        }
                        _ => {
                            print(&n);
                            if let Some(m) = &s.message {
                                println!("  note: {m}");
                            }
                            return Ok(());
                        }
                    }
                }
                anyhow::ensure!(
                    std::time::Instant::now() < deadline,
                    "{node}: no result after 10 minutes"
                );
            }
        }
    }
    Ok(())
}

fn print(n: &NodeHardware) {
    let s = &n.summary;
    let health = serde_json::to_value(s.health)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    println!("{}  health {health}", n.node);
    println!("  cpu     {}", s.cpu);
    println!("  memory  {}", s.memory);
    for d in &s.disks {
        println!("  disk    {d}");
    }
    for g in &s.gpus {
        println!("  gpu     {g}");
    }
    for r in &s.health_reasons {
        println!("  !       {r}");
    }
    if s.benchmark_stale {
        println!("  scores  none: no benchmark of this hardware yet");
    } else if !s.scores.is_empty() {
        let scores: Vec<String> = s.scores.iter().map(|(k, v)| format!("{k} {v}")).collect();
        println!("  scores  {}", scores.join(", "));
    }
}
