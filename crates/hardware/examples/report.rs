//! Print this machine's hardware report: `cargo run -p anastro-hardware
//! --example report -- [--bench] [dir...]`, each dir a `system` volume.

use anastro_hardware::{RoleDir, bench, local};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let run = args.iter().any(|a| a == "--bench");
    let roles: Vec<RoleDir> = args
        .iter()
        .filter(|a| !a.starts_with("--"))
        .map(|d| RoleDir::new("system", d))
        .collect();
    let mut r = local("local", &roles).await;
    if run {
        r.benchmark =
            Some(bench::run(&r.fingerprint, r.facts.memory.total_bytes, &roles).await);
        r.benchmark_stale = false;
    }
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
    let s = anastro_hardware::summary(&r, Default::default());
    println!("{}", serde_json::to_string_pretty(&s).unwrap());
}
