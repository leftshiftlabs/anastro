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
    let services: Vec<_> = state
        .services
        .iter()
        .filter(|(_, unit)| !super::services::held(unit, layout))
        .cloned()
        .collect();
    sync_from(
        &client,
        &state.node,
        &services,
        &layout.run_dir,
        &layout.unit_dir,
        &layout.secrets_dir,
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
    secrets_dir: &std::path::Path,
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
    let completed = root.join("rollout-completed");
    match std::fs::read_to_string(&completed) {
        Ok(owner) => {
            client.release_consumer_rollout(&owner).await?;
            std::fs::remove_file(&completed)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Include units that lost their last secret so their old credentials are removed too.
    for (_, unit) in services {
        if unit_dir
            .join(format!("{unit}.d"))
            .join("60-store.conf")
            .exists()
        {
            wanted.entry(unit.clone()).or_default();
        }
    }
    for (unit, mut secrets) in wanted {
        secrets.sort();
        let inherited = credential_sources(unit_dir, &unit)?;
        let manifest = serde_json::to_string(&(&secrets, &inherited))?;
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
            let mut sources = inherited.clone();
            let mut conf = String::from("[Service]\nLoadCredential=\n");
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
                let original = secrets_dir.join(path).display().to_string();
                let ids: Vec<String> = sources
                    .iter()
                    .filter(|(_, p)| **p == original)
                    .map(|(id, _)| id.clone())
                    .collect();
                if ids.is_empty() {
                    sources.insert(name.clone(), file.display().to_string());
                } else {
                    for id in ids {
                        sources.insert(id, file.display().to_string());
                    }
                }
                keep.push(name);
            }
            for (id, path) in sources {
                conf += &format!("LoadCredential={id}:{path}\n");
            }
            let dropin = unit_dir.join(format!("{unit}.d")).join("60-store.conf");
            std::fs::create_dir_all(dropin.parent().expect("parent"))?;
            anastro_iroh_transport::write_atomic(&dropin, conf.as_bytes(), 0o600)?;
            for entry in std::fs::read_dir(&dir)? {
                let entry = entry?;
                if !keep.iter().any(|n| entry.file_name() == n.as_str()) {
                    std::fs::remove_file(entry.path())?;
                }
            }
            anyhow::ensure!(
                client.pin_consumer_rollout(node).await?,
                "consumer rollout claim expired"
            );
            systemctl(command, &["daemon-reload"]).await?;
            systemctl(command, &["try-restart", &unit]).await?;
            // Record completion before the version marker, so a lost release
            // response cannot strand a pinned claim behind an unchanged marker.
            anastro_iroh_transport::write_atomic(&completed, node.as_bytes(), 0o600)?;
            anastro_iroh_transport::write_atomic(&marker, manifest.as_bytes(), 0o600)?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        // A failed or timed-out systemctl may leave a restart job in flight.
        // The pinned claim survives long jobs and process failure. Only the
        // owning node's successful retry or explicit recovery releases it.
        result?;
        client.release_consumer_rollout(node).await?;
        std::fs::remove_file(&completed)?;
    }
    Ok(())
}
fn credential_sources(
    unit_dir: &std::path::Path,
    unit: &str,
) -> anyhow::Result<BTreeMap<String, String>> {
    let dir = unit_dir.join(format!("{unit}.d"));
    let mut files = match std::fs::read_dir(dir) {
        Ok(files) => files
            .map(|f| f.map(|f| f.path()))
            .collect::<Result<Vec<_>, _>>()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e.into()),
    };
    files.sort();
    let mut credentials = BTreeMap::new();
    for file in files {
        if file.file_name().is_some_and(|n| n == "60-store.conf")
            || file.extension().is_none_or(|e| e != "conf")
        {
            continue;
        }
        for line in std::fs::read_to_string(file)?.lines() {
            if let Some(value) = line.strip_prefix("LoadCredential=") {
                if value.is_empty() {
                    credentials.clear();
                } else if let Some((id, path)) = value.split_once(':') {
                    credentials.insert(id.into(), path.into());
                }
            }
        }
    }
    Ok(credentials)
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
    use anastro_config::*;
    POSTGRES_HA.contains(&path)
        || INFERENCE.contains(&path)
        || [
            DWFS_ROOT_KEY,
            DWFS_PREVIOUS_ROOT_KEY,
            DWFS_LEASE_SIGNING_KEY,
            INTEGRATIONS_KEK,
            INTEGRATIONS_PREVIOUS_KEK,
            ONEPASSWORD_KEK,
            ONEPASSWORD_PREVIOUS_KEK,
            INFERENCE_PREVIOUS_KEK,
            SECRETS_KEK,
            SECRETS_PREVIOUS_KEK,
            RECOVERY_KEY,
            RECOVERY_PUBLIC_KEY,
            RECOVERY_ML_DSA_KEY,
        ]
        .contains(&path)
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
                    path: "integrations/password".into(),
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
        let bootstrap = dir.path().join("bootstrap");
        let base = units.join("anastro-apid.service.d");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("50-anastro-credentials.conf"),format!("[Service]\nLoadCredential=password:{}/integrations/password\nLoadCredential=other:{}/unrelated\n",bootstrap.display(),bootstrap.display())).unwrap();
        super::sync_from(
            &client, "node", &services, &run, &units, &bootstrap, &command,
        )
        .await
        .unwrap();
        let file = run.join("store-credentials/anastro-apid.service/store-integrations.password");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
        let dropin =
            std::fs::read_to_string(units.join("anastro-apid.service.d/60-store.conf")).unwrap();
        assert!(dropin.contains(&format!("LoadCredential=password:{}", file.display())));
        assert!(dropin.contains(&format!(
            "LoadCredential=other:{}/unrelated",
            bootstrap.display()
        )));
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            !units
                .join("anastro-schedd.service.d/60-store.conf")
                .exists()
        );
        super::sync_from(
            &client, "node", &services, &run, &units, &bootstrap, &command,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 2);
        assert!(client.claim_consumer_rollout("node").await.unwrap());
        assert!(client.pin_consumer_rollout("node").await.unwrap());
        let completed = run.join("store-credentials/rollout-completed");
        std::fs::write(&completed, "node").unwrap();
        super::sync_from(
            &client, "node", &services, &run, &units, &bootstrap, &command,
        )
        .await
        .unwrap();
        assert!(!completed.exists());
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 2);
        assert!(client.claim_consumer_rollout("other-node").await.unwrap());
        client.release_consumer_rollout("other-node").await.unwrap();
        client
            .rotate(
                "test",
                &RotateSecret {
                    path: "integrations/password".into(),
                    value: Some("second".into()),
                },
            )
            .await
            .unwrap();
        let marker = run.join("store-credentials/anastro-apid.service.versions");
        let previous_marker = std::fs::read(&marker).unwrap();
        std::fs::write(
            &command,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{escaped}'\n[ \"$1\" != try-restart ]\n"),
        )
        .unwrap();
        assert!(
            super::sync_from(
                &client, "node", &services, &run, &units, &bootstrap, &command,
            )
            .await
            .is_err()
        );
        assert_eq!(std::fs::read(&marker).unwrap(), previous_marker);
        assert!(
            !completed.exists(),
            "a failed restart has no completion receipt"
        );
        assert!(
            !client.claim_consumer_rollout("other-node").await.unwrap(),
            "failed reload keeps other nodes out until successful retry or operator recovery"
        );
        std::fs::write(
            &command,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{escaped}'\n"),
        )
        .unwrap();
        super::sync_from(
            &client, "node", &services, &run, &units, &bootstrap, &command,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second");
        client
            .remove("test", "integrations/password")
            .await
            .unwrap();
        super::sync_from(
            &client, "node", &services, &run, &units, &bootstrap, &command,
        )
        .await
        .unwrap();
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_to_string(log)
                .unwrap()
                .lines()
                .filter(|l| l.starts_with("try-restart"))
                .count(),
            4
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
        assert!(!super::bootstrap("integrations/password"));
        assert!(!super::bootstrap("dwfs/application_token"));
    }
}
