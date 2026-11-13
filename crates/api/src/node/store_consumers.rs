//! Deliver cluster-store secrets as systemd credentials and reload consumers in a rolling order.
use super::{NodeState, services::Layout};
use anastro_secretd::client::Client;
use anyhow::Context;
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt};

pub async fn sync(state: &NodeState, layout: &Layout) -> anyhow::Result<()> {
    let client = Client::new("/run/anastro-secretd/secretd.sock");
    if !std::path::Path::new("/run/anastro-secretd/secretd.sock").exists() {
        return Ok(());
    }
    sync_from(
        &client,
        &state.node,
        &state.services,
        &layout.run_dir,
        &layout.unit_dir,
        std::path::Path::new("systemctl"),
    )
    .await
}

async fn sync_from(
    client: &Client,
    node: &str,
    services: &[(String, String)],
    run_dir: &std::path::Path,
    unit_dir: &std::path::Path,
    command: &std::path::Path,
) -> anyhow::Result<()> {
    let list = client.list().await?;
    let mut wanted: BTreeMap<String, Vec<(String, i32)>> = BTreeMap::new();
    for secret in list {
        // Bootstrap keys retain the bundle's recovery and unseal workflow.
        if bootstrap(&secret.path) {
            continue;
        }
        for consumer in secret.consumers {
            if let Some((_, unit)) = services
                .iter()
                .find(|(name, unit)| *name == consumer || *unit == consumer)
            {
                if matches!(
                    unit.as_str(),
                    "anastro-secretd.service"
                        | "anastro-keyd.service"
                        | "postgresql.service"
                        | "etcd.service"
                ) {
                    continue;
                }
                wanted
                    .entry(unit.clone())
                    .or_default()
                    .push((secret.path.clone(), secret.version));
            }
        }
    }
    let root = run_dir.join("store-credentials");
    std::fs::create_dir_all(&root)?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    // Include units that lost their last secret so their old credentials are removed too.
    for (_, unit) in services {
        if unit_dir.join(unit).join("60-store.conf").exists() {
            wanted.entry(unit.clone()).or_default();
        }
    }
    for (unit, mut secrets) in wanted {
        secrets.sort();
        let manifest = serde_json::to_string(&secrets)?;
        let marker = root.join(format!("{unit}.versions"));
        if std::fs::read_to_string(&marker).ok().as_deref() == Some(&manifest) {
            continue;
        }
        if !client.claim_consumer_rollout(node).await? {
            return Ok(());
        }
        let result = async {
            let dir = root.join(&unit);
            std::fs::create_dir_all(&dir)?;
            let mut conf = String::from("[Service]\n");
            let mut keep = Vec::new();
            for (path, version) in &secrets {
                let value = client.read(path).await?;
                anyhow::ensure!(
                    value.version == *version,
                    "secret changed during delivery; retrying"
                );
                let name = format!("store-{}", path.replace('/', "."));
                let file = dir.join(&name);
                anastro_iroh_transport::write_atomic(&file, value.value.as_bytes(), 0o600)?;
                conf += &format!("LoadCredential={name}:{}\n", file.display());
                keep.push(name);
            }
            let dropin = unit_dir.join(&unit).join("60-store.conf");
            std::fs::create_dir_all(dropin.parent().expect("parent"))?;
            anastro_iroh_transport::write_atomic(&dropin, conf.as_bytes(), 0o600)?;
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                if !keep.iter().any(|n| entry.file_name() == n.as_str()) {
                    std::fs::remove_file(entry.path())?;
                }
            }
            anyhow::ensure!(
                client.claim_consumer_rollout(node).await?,
                "consumer rollout claim expired"
            );
            systemctl(command, &["daemon-reload"]).await?;
            systemctl(command, &["try-restart", &unit]).await?;
            anastro_iroh_transport::write_atomic(&marker, manifest.as_bytes(), 0o600)?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let release = client.release_consumer_rollout(node).await;
        result?;
        release?;
    }
    Ok(())
}
async fn systemctl(command: &std::path::Path, args: &[&str]) -> anyhow::Result<()> {
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        tokio::process::Command::new(command).args(args).status(),
    )
    .await
    .context("systemd consumer reload timed out")??;
    anyhow::ensure!(status.success(), "systemctl {args:?} failed");
    Ok(())
}
fn bootstrap(path: &str) -> bool {
    [
        "postgres/",
        "dwfs/",
        "tokens/",
        "auth/",
        "inference/",
        "integrations/",
        "onepassword/",
        "secrets/",
    ]
    .iter()
    .any(|p| path.starts_with(p))
}
#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    #[sqlx::test(migrator = "anastro_db::MIGRATOR")]
    async fn delivers_rotations_only_to_consumers_and_removes_revoked_credentials(
        pool: anastro_db::PgPool,
    ) {
        use anastro_api_types::secrets::{RotateSecret, SetSecret};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("secretd.sock");
        let daemon = anastro_secretd::Secretd::new(
            anastro_db::Db::from(pool),
            anastro_secretd::Key::from_hex(&"07".repeat(32)).unwrap(),
            None,
        );
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, anastro_secretd::app(daemon))
                .await
                .unwrap();
        });
        let client = anastro_secretd::client::Client::new(&socket);
        client
            .set(
                "test",
                &SetSecret {
                    path: "app/password".into(),
                    value: "first".into(),
                    consumers: Some(vec!["apid".into()]),
                },
            )
            .await
            .unwrap();
        let command = dir.path().join("systemctl");
        let log = dir.path().join("calls");
        let escaped = log.display().to_string().replace('\'', "'\\''");
        std::fs::write(
            &command,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{escaped}'\n"),
        )
        .unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
        let services = vec![
            ("apid".into(), "anastro-apid.service".into()),
            ("schedd".into(), "anastro-schedd.service".into()),
        ];
        let run = dir.path().join("run");
        let units = dir.path().join("units");
        super::sync_from(&client, "node", &services, &run, &units, &command)
            .await
            .unwrap();
        let file = run.join("store-credentials/anastro-apid.service/store-app.password");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!units.join("anastro-schedd.service/60-store.conf").exists());
        super::sync_from(&client, "node", &services, &run, &units, &command)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 2);
        client
            .rotate(
                "test",
                &RotateSecret {
                    path: "app/password".into(),
                    value: Some("second".into()),
                },
            )
            .await
            .unwrap();
        super::sync_from(&client, "node", &services, &run, &units, &command)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
        client.remove("test", "app/password").await.unwrap();
        super::sync_from(&client, "node", &services, &run, &units, &command)
            .await
            .unwrap();
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_to_string(log)
                .unwrap()
                .lines()
                .filter(|l| l.starts_with("try-restart"))
                .count(),
            3
        );
        task.abort();
    }

    #[test]
    fn never_mirrors_bootstrap_keys() {
        for p in [
            "dwfs/root_key",
            "secrets/kek",
            "postgres/anastro",
            "tokens/signing_key",
        ] {
            assert!(super::bootstrap(p));
        }
        assert!(!super::bootstrap("app/password"));
    }
}
