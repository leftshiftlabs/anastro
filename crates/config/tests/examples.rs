use anastro_config::{Config, OPERATOR_KEY_SENTINEL, Repo, validate, validate_nodes};
use anastro_iroh_transport::SecretKey;

fn examples() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

#[test]
fn example_repos_are_valid() {
    for name in [
        "prod",
        "single-node",
        "../nix/clusters/ha",
        "../nix/clusters/single",
    ] {
        let repo = Repo::load(examples().join(name)).unwrap();
        let mut cluster = repo.cluster_config().unwrap();
        assert_eq!(cluster.cluster.operator_keys, [OPERATOR_KEY_SENTINEL]);
        cluster.cluster.operator_keys = vec![SecretKey::generate().public().to_string()];
        let issues = validate(&cluster);
        assert!(issues.is_empty(), "{name}: {issues:?}");
        for node in repo.node_names().unwrap() {
            let mut cfg = repo.node_config(&node).unwrap();
            assert_eq!(cfg.cluster.operator_keys, [OPERATOR_KEY_SENTINEL]);
            cfg.cluster.operator_keys = vec![SecretKey::generate().public().to_string()];
            let issues = validate(&cfg);
            assert!(issues.is_empty(), "{name}/{node}: {issues:?}");
        }
    }
}

#[test]
fn published_operator_keys_are_rejected_in_every_format() {
    let issues = |key: &str| {
        let toml = format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\noperator_keys = [\"{key}\"]\n"
        );
        let cfg: Config = toml::from_str(&toml).unwrap();
        validate(&cfg)
    };
    for key in anastro_config::INSECURE_OPERATOR_KEYS {
        for variant in [key.to_string(), key.to_ascii_uppercase()] {
            let found = issues(&variant);
            assert_eq!(found.len(), 1, "{variant}: {found:?}");
            assert!(found[0].message.contains("publicly known test key"));
        }
        let spaced = format!(" {key} ");
        let found = issues(&spaced);
        assert_eq!(found.len(), 1, "{spaced:?}: {found:?}");
        assert!(found[0].message.contains("64 hex characters"));
    }
}

#[test]
fn a_generated_operator_key_is_valid() {
    let key = SecretKey::generate().public().to_string();
    let toml = format!(
        "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\noperator_keys = [\"{key}\"]\n"
    );
    let cfg: Config = toml::from_str(&toml).unwrap();
    assert!(validate(&cfg).is_empty());
}

#[test]
fn ml_dsa_keys_pin_signers_and_hybrid_needs_every_one() {
    let op = SecretKey::generate();
    let ci = SecretKey::generate();
    let ml = |k: &SecretKey| {
        anastro_pqsig::PqKey::from_ed25519_seed(&k.to_bytes())
            .public()
            .fingerprint()
            .to_string()
    };
    let cfg = |pins: &str, hybrid: bool| -> Config {
        toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\noperator_keys = [\"{}\"]\ndeploy_keys = [\"{}\"]\n{}[cluster.ml_dsa_keys]\n{pins}",
            op.public(),
            ci.public(),
            if hybrid { "" } else { "signatures = \"ed25519\"\n" },
        ))
        .unwrap()
    };
    // Hybrid by default, but only once a key is pinned: a cluster from before
    // pins has to be able to add them.
    let unpinned = cfg("", true);
    assert!(!unpinned.cluster.hybrid());
    assert!(validate(&unpinned).is_empty());
    let both = format!(
        "{} = \"{}\"\n{} = \"{}\"\n",
        op.public(),
        ml(&op),
        ci.public(),
        ml(&ci)
    );
    assert!(validate(&cfg(&both, true)).is_empty());
    let one = format!("{} = \"{}\"\n", op.public(), ml(&op));
    assert!(
        validate(&cfg(&one, false)).is_empty(),
        "pins are optional under ed25519"
    );
    let issues = validate(&cfg(&one, true));
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].message.contains(&ci.public().to_string()));

    let stranger = SecretKey::generate().public();
    let issues = validate(&cfg(&format!("{stranger} = \"{}\"\n", ml(&op)), false));
    assert!(issues[0].message.contains("not an operator or deploy key"));
    let issues = validate(&cfg(&format!("{} = \"abc\"\n", op.public()), false));
    assert!(issues[0].message.contains("fingerprint"));
}

#[test]
fn ml_dsa_policy_needs_the_pinned_keys_signature() {
    let op = SecretKey::generate();
    let pq = anastro_pqsig::PqKey::from_ed25519_seed(&op.to_bytes());
    let signer = op.public().to_string();
    let pins = std::collections::BTreeMap::from([(
        signer.to_uppercase(),
        pq.public().fingerprint().to_string(),
    )]);
    let policy = anastro_config::MlDsaPolicy {
        keys: Some(&pins),
        required: false,
    };
    let key = pq.public().to_base64();
    let sig = anastro_pqsig::encode_signature(&pq.sign(b"m"));
    policy.check(&signer, Some((&key, &sig)), b"m").unwrap();
    assert!(policy.check(&signer, Some((&key, &sig)), b"n").is_err());
    let missing = policy.check(&signer, None, b"m").unwrap_err();
    assert!(missing.contains("only its Ed25519 signature"), "{missing}");
    let other = anastro_pqsig::PqKey::from_ed25519_seed(&[3; 32]);
    let other_sig = anastro_pqsig::encode_signature(&other.sign(b"m"));
    assert!(
        policy
            .check(
                &signer,
                Some((&other.public().to_base64(), &other_sig)),
                b"m"
            )
            .is_err(),
        "another key's valid signature"
    );

    let unpinned = SecretKey::generate().public().to_string();
    policy.check(&unpinned, None, b"m").unwrap();
    let required = anastro_config::MlDsaPolicy {
        required: true,
        ..policy
    };
    assert!(required.check(&unpinned, None, b"m").is_err());
}

#[test]
fn literal_secret_is_rejected() {
    let toml = r#"
        [cluster]
        name = "t"
        id = "c_1"
        control_plane = ["a"]
        [cloudflare]
        enabled = true
        credentials = "eyJhIjoiabc123"
    "#;
    let err = toml::from_str::<anastro_config::Config>(toml).unwrap_err();
    assert!(err.to_string().contains("not a literal value"), "{err}");
}

#[test]
fn cross_field_rules() {
    let toml = r#"
        [cluster]
        name = "t"
        id = "c_1"
        control_plane = ["a", "b"]
        [storage.one]
        provider = "r2"
        account_id = "x"
        bucket = "same"
        [backup]
        enabled = true
        store = "one"
        [backup.policy]
        base_backup = "daily"
        retain_full = 1
        pitr_window = "30d"
        [filesystem]
        enabled = true
        store = "one"
    "#;
    let cfg: anastro_config::Config = toml::from_str(toml).unwrap();
    let paths: Vec<_> = validate(&cfg).into_iter().map(|i| i.path).collect();
    assert_eq!(
        paths,
        [
            "cluster.control_plane",
            "filesystem.store",
            "filesystem.store",
            "backup.policy.pitr_window",
            "backup.policy.base_backup",
            "backup.store"
        ]
    );
}

#[test]
fn storage_rules() {
    let issues = |storage: &str| -> Vec<String> {
        let toml =
            format!("[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n{storage}");
        let cfg: Config = toml::from_str(&toml).unwrap();
        validate(&cfg).into_iter().map(|i| i.path).collect()
    };
    let creds = "access_key_id = \"secret:s/a\"\nsecret_access_key = \"secret:s/b\"";
    assert_eq!(
        issues(&format!(
            "[storage.a]\nprovider = \"s3\"\nbucket = \"b\"\nprefix = \"x/\"\n{creds}\n[storage.b]\nprovider = \"s3\"\nbucket = \"b\"\nprefix = \"x/y/\"\n[storage.c]\nprovider = \"s3\"\nbucket = \"b\"\nprefix = \"z/\""
        )),
        ["storage.b"]
    );
    assert_eq!(
        issues(
            "[storage.a]\nprovider = \"local\"\npath = \"/var/lib/anastro-objects/a\"\n[storage.b]\nprovider = \"local\"\npath = \"/var/lib/anastro-objects/ab\""
        ),
        Vec::<String>::new()
    );
    assert_eq!(
        issues(
            "[storage.a]\nprovider = \"r2\"\naccount_id = \"x\"\nbucket = \"b\"\nprefix = \"pg\"\nendpoint = \"https://e\"\naccess_key_id = \"secret:s/a\""
        ),
        ["storage.a.endpoint", "storage.a.prefix", "storage.a"]
    );
    // A workspaces store must be able to mint runners' credentials.
    let fs = "[filesystem]\nenabled = true\nstore = \"w\"";
    assert_eq!(
        issues(&format!(
            "[storage.w]\nprovider = \"r2\"\naccount_id = \"x\"\nbucket = \"w\"\n{creds}\n{fs}"
        )),
        ["filesystem.store"]
    );
    assert!(
        issues(&format!(
            "[storage.w]\nprovider = \"r2\"\naccount_id = \"x\"\nbucket = \"w\"\n{creds}\ntemp_credentials = {{ api_token = \"secret:s/t\" }}\n{fs}"
        ))
        .is_empty()
    );
    assert_eq!(
        issues(&format!(
            "[storage.w]\nprovider = \"s3\"\nbucket = \"w\"\n{creds}\nsts_role_arn = \"arn:aws:iam::1:role/r\"\nread_only = true\n{fs}"
        )),
        ["filesystem.store"]
    );
}

#[test]
fn dwfs_needs_synchronous_replication() {
    let toml = |fs: bool| {
        format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\", \"b\", \"c\"]\n\
             [postgres]\nsynchronous = \"off\"\n[filesystem]\nenabled = {fs}\n"
        )
    };
    let issues = |fs| {
        let cfg: anastro_config::Config = toml::from_str(&toml(fs)).unwrap();
        validate(&cfg)
            .into_iter()
            .map(|i| i.path)
            .filter(|p| p == "postgres.synchronous")
            .count()
    };
    assert_eq!((issues(true), issues(false)), (1, 0));
}

#[test]
fn otlp_rules() {
    let issues = |observability: &str| -> Vec<String> {
        let toml = format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n[observability]\n{observability}"
        );
        let cfg: Config = toml::from_str(&toml).unwrap();
        validate(&cfg).into_iter().map(|i| i.path).collect()
    };
    assert!(
        issues(
            "otlp_endpoint = \"https://otel.example.com:4318\"\notlp_headers = { authorization = \"secret:observability/otlp_token\" }"
        )
        .is_empty()
    );
    assert_eq!(
        issues("otlp_endpoint = \"otel.example.com:4318\""),
        ["observability.otlp_endpoint"]
    );
    assert_eq!(
        issues("otlp_headers = { x-token = \"secret:observability/otlp_token\" }"),
        ["observability.otlp_headers"]
    );
    assert_eq!(
        issues(
            "otlp_endpoint = \"http://otel:4318\"\notlp_headers = { \"x token\" = \"secret:observability/otlp_token\" }"
        ),
        ["observability.otlp_headers.x token"]
    );
}

#[test]
fn node_file_wins_on_merge() {
    let mut base: toml::Table = "[postgres]\nmax_connections = 200\nmemory = \"auto\""
        .parse()
        .unwrap();
    anastro_config::merge(
        &mut base,
        "[postgres]\nmax_connections = 50".parse().unwrap(),
    );
    assert_eq!(base["postgres"]["max_connections"].as_integer(), Some(50));
    assert_eq!(base["postgres"]["memory"].as_str(), Some("auto"));
}

fn relay_node(name: &str, relay_url: Option<&str>, run_relay: bool) -> Config {
    let url = relay_url
        .map(|u| format!("[node.iroh]\nrelay_url = \"{u}\"\n"))
        .unwrap_or_default();
    toml::from_str(&format!(
        r#"
        [cluster]
        name = "t"
        id = "c_1"
        control_plane = ["a", "b", "c"]
        [network.private]
        cidr = "10.0.0.0/24"
        members = {{ a = "10.0.0.1", b = "10.0.0.2", c = "10.0.0.3" }}
        [iroh]
        run_relay = {run_relay}
        [node]
        name = "{name}"
        roles = ["controlplane"]
        install_disk = "/dev/vda"
        {url}
        "#
    ))
    .unwrap()
}

#[test]
fn relay_rules() {
    let paths =
        |cfg: &Config| -> Vec<String> { validate(cfg).into_iter().map(|i| i.path).collect() };

    assert_eq!(paths(&relay_node("a", None, true)), ["node.iroh.relay_url"]);
    assert!(paths(&relay_node("a", Some("https://relay-1.example.com"), true)).is_empty());
    // Not run by the node and not a listed extra relay.
    assert_eq!(
        paths(&relay_node(
            "a",
            Some("https://elsewhere.example.com"),
            false
        )),
        ["node.iroh.relay_url"]
    );
    assert_eq!(
        paths(&relay_node("a", Some("relay-1.example.com"), true)),
        ["node.iroh.relay_url"]
    );

    let a = relay_node("a", Some("https://relay-1.example.com"), true);
    let b = relay_node("b", Some("https://relay-1.example.com"), true);
    let c = relay_node("c", Some("https://relay-3.example.com"), true);
    let issues = validate_nodes([("a", &a), ("b", &b), ("c", &c)]);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].message.contains("also used by a"), "{issues:?}");
}

#[test]
fn workers_learn_the_control_plane_relays() {
    let repo = Repo::load(examples().join("prod")).unwrap();
    let operator = SecretKey::generate().public().to_string();
    let mut w1 = repo.node_config("w1").unwrap();
    w1.cluster.operator_keys = vec![operator.clone()];
    assert_eq!(
        w1.iroh.control_plane_relays.get("cp2").map(String::as_str),
        Some("https://relay-2.anastro.example.com")
    );
    assert_eq!(w1.iroh.control_plane_relays.len(), 3);
    let mut stray = w1.clone();
    stray.node.as_mut().unwrap().iroh.relay_url = Some("https://elsewhere.example.com".into());
    assert_eq!(
        validate(&stray)
            .into_iter()
            .map(|i| i.path)
            .collect::<Vec<_>>(),
        ["node.iroh.relay_url"]
    );
    // A worker shares a control-plane node's relay without running it.
    let mut cp1 = repo.node_config("cp1").unwrap();
    cp1.cluster.operator_keys = vec![operator];
    assert!(validate_nodes([("cp1", &cp1), ("w1", &w1)]).is_empty());
}

#[test]
fn rendered_configs_round_trip() {
    for name in ["prod", "single-node"] {
        let repo = Repo::load(examples().join(name)).unwrap();
        for node in repo.node_names().unwrap() {
            let cfg = repo.node_config(&node).unwrap();
            let again: Config = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
            let changes = anastro_config::apply::diff(&cfg, &again);
            assert!(changes.is_empty(), "{name}/{node}: {changes:?}");
        }
    }
}

#[test]
fn empty_sections_mean_defaults() {
    let base = "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n";
    let bare: Config = toml::from_str(base).unwrap();
    let sections = [
        "api",
        "cloudflare",
        "iroh",
        "network",
        "postgres",
        "backup",
        "filesystem",
        "pidurable",
        "threads",
        "machines",
        "inference",
        "ui",
        "auth",
        "integrations",
        "secrets",
        "observability",
        "upgrade",
    ];
    for section in sections {
        // Some sections require their fields once present.
        let Ok(cfg) = toml::from_str::<Config>(&format!("{base}[{section}]\n")) else {
            continue;
        };
        let changes = anastro_config::apply::diff(&bare, &cfg);
        assert!(changes.is_empty(), "[{section}]: {changes:?}");
    }
}

#[test]
fn package_firewall_rules() {
    let issues = |section: &str| -> Vec<String> {
        let toml = format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n[machines]\nidle_spin_down = \"15m\"\ndestroy_after_archive = \"7d\"\n[machines.package_firewall]\n{section}"
        );
        let cfg: Config = toml::from_str(&toml).unwrap();
        validate(&cfg).into_iter().map(|i| i.path).collect()
    };
    let bare: Config =
        toml::from_str("[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n").unwrap();
    let pf = &bare.machines.package_firewall;
    assert!(pf.enabled);
    assert_eq!(pf.cooldown, "1d");
    assert_eq!(pf.upstream.npm, "https://registry.npmjs.org/");
    assert!(issues("cooldown = \"0s\"\ncooldown_exempt = [\"@myorg/*\", \"requests\"]\n[machines.package_firewall.upstream]\nnpm = \"https://socket.example/npm/\"").is_empty());
    assert_eq!(
        issues("cooldown = \"a while\""),
        ["machines.package_firewall.cooldown"]
    );
    assert_eq!(
        issues("cooldown_exempt = [\"*lodash\", \"\"]"),
        [
            "machines.package_firewall.cooldown_exempt",
            "machines.package_firewall.cooldown_exempt"
        ]
    );
    assert_eq!(
        issues(
            "[machines.package_firewall.upstream]\nnpm = \"https://socket.example/npm\"\npypi = \"ftp://x/\""
        ),
        [
            "machines.package_firewall.upstream.npm",
            "machines.package_firewall.upstream.pypi"
        ]
    );
}

#[test]
fn upgrade_durations() {
    let cfg = |window: &str| -> Config {
        toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n[postgres.upgrade]\nmax_write_pause = \"5s\"\nrollback_window = \"{window}\"\nauto_cutover = false"
        ))
        .unwrap()
    };
    let ok = cfg("90s");
    assert!(validate(&ok).is_empty());
    assert_eq!(
        ok.postgres.upgrade.rollback_window(),
        Some(std::time::Duration::from_secs(90))
    );
    let paths: Vec<_> = validate(&cfg("a day"))
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert_eq!(paths, ["postgres.upgrade.rollback_window"]);
}

#[test]
fn release_download_limits_have_hard_upper_bounds() {
    let parse = || -> Config {
        toml::from_str("[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n").unwrap()
    };
    assert!(validate(&parse()).is_empty());
    let partial: Config = toml::from_str(
        "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n\
         [upgrade.download]\nmax_redirects = 0\n",
    )
    .unwrap();
    assert_eq!(partial.upgrade.download.max_redirects, 0);
    assert_eq!(partial.upgrade.download.max_concurrent, 2);
    assert!(validate(&partial).is_empty());

    let rejected = |path: &str, change: fn(&mut Config)| {
        let mut cfg = parse();
        change(&mut cfg);
        assert!(
            validate(&cfg).iter().any(|issue| issue.path == path),
            "{path} should be rejected"
        );
    };
    rejected("upgrade.download.max_artifact_bytes", |cfg| {
        cfg.upgrade.download.max_artifact_bytes = (64_u64 << 30) + 1;
    });
    rejected("upgrade.download.max_release_bytes", |cfg| {
        cfg.upgrade.download.max_release_bytes = (128_u64 << 30) + 1;
    });
    rejected("upgrade.download.total_timeout", |cfg| {
        cfg.upgrade.download.total_timeout = "5h".into();
    });
    rejected("upgrade.download.max_redirects", |cfg| {
        cfg.upgrade.download.max_redirects = 6;
    });
    rejected("upgrade.download.max_concurrent", |cfg| {
        cfg.upgrade.download.max_concurrent = 0;
    });
}

#[test]
fn auth_rules() {
    let base = "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n";
    let parse = |auth: &str| -> Config { toml::from_str(&format!("{base}{auth}")).unwrap() };
    let issues = |auth: &str| -> Vec<String> {
        validate(&parse(auth)).into_iter().map(|i| i.path).collect()
    };
    let defaults = parse("[auth]\n");
    assert_eq!(defaults.auth.api_key_max_ttl().as_secs(), 90 * 86400);
    let cfg = parse("[auth]\napi_key_max_ttl = \"30d\"\n");
    assert_eq!(cfg.auth.api_key_max_ttl().as_secs(), 30 * 86400);
    assert_eq!(
        issues("[auth]\napi_key_max_ttl = \"10s\"\n"),
        ["auth.api_key_max_ttl"]
    );
    // Every control-plane node wants the recovery key's public half (§18.3).
    assert!(
        anastro_config::wanted_secrets(&defaults).contains(anastro_config::RECOVERY_PUBLIC_KEY)
    );

    // Browser sign-in's settings are gone, and say so.
    let dir = std::env::temp_dir().join(format!("anastro-removed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (extra, key) in [
        ("[auth]\npasskeys = true\n", "auth.passkeys"),
        ("[[auth.oidc]]\nname = \"okta\"\n", "auth.oidc"),
        (
            "[api]\nui_hostname = \"ui.example.com\"\n",
            "api.ui_hostname",
        ),
        (
            "[api]\npublic_hostname = \"a.example.com\"\n",
            "api.public_hostname",
        ),
        ("[cloudflare]\nroutes = []\n", "cloudflare.routes"),
    ] {
        std::fs::write(dir.join("anastro.toml"), format!("{base}{extra}")).unwrap();
        let err = Repo::load(&dir)
            .unwrap()
            .cluster_config()
            .unwrap_err()
            .to_string();
        assert!(err.contains(&format!("{key} was removed")), "{err}");
    }
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn passthrough_configuration_rejects_converged_and_raw_usb_assignments() {
    let repo = Repo::load(examples().join("single-node")).unwrap();
    let mut cfg = repo.node_config("node1").unwrap();
    cfg.cluster.operator_keys = vec![SecretKey::generate().public().to_string()];
    let worker = cfg
        .node
        .as_mut()
        .unwrap()
        .worker
        .get_or_insert_with(Default::default);
    worker
        .devices
        .insert("usb:lab".into(), "/dev/bus/usb/001/002".into());
    let issues = validate(&cfg);
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("dedicated worker"))
    );
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("PCI") || i.message.contains("/sys/bus/pci"))
    );
    cfg.node.as_mut().unwrap().roles = vec![anastro_config::Role::Worker];
    cfg.node
        .as_mut()
        .unwrap()
        .worker
        .as_mut()
        .unwrap()
        .devices
        .insert("usb:lab".into(), "/sys/bus/pci/devices/0000:01:00.0".into());
    let issues = validate(&cfg);
    assert!(
        !issues.iter().any(|i| i.path == "node.worker.devices"),
        "{issues:?}"
    );
}

#[test]
fn garage_store_rules() {
    let issues = |cp: &str, rest: &str| -> Vec<String> {
        let toml = format!("[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [{cp}]\n{rest}");
        let cfg: Config = toml::from_str(&toml).unwrap();
        validate(&cfg).into_iter().map(|i| i.path).collect()
    };
    let fs = "[filesystem]\nenabled = true\nstore = \"w\"";
    // No endpoint, bucket or credentials: Anastro makes them.
    assert!(
        issues(
            "\"a\"",
            &format!("[storage.w]\nprovider = \"garage\"\n{fs}")
        )
        .is_empty()
    );
    assert_eq!(
        issues(
            "\"a\"",
            &format!(
                "[storage.w]\nprovider = \"garage\"\nbucket = \"b\"\naccess_key_id = \"secret:s/a\"\nreplication = 9\n{fs}"
            )
        ),
        [
            "storage.w.bucket",
            "storage.w.access_key_id",
            "storage.w.replication"
        ]
    );
    assert_eq!(
        issues("\"a\"", "[storage.Bad_Name]\nprovider = \"garage\""),
        ["storage.Bad_Name"]
    );
    assert_eq!(
        issues(
            "\"a\"",
            "[storage.w]\nprovider = \"s3\"\nbucket = \"w\"\nreplication = 2\norg_quota_bytes = 20"
        ),
        ["storage.w.replication", "storage.w.org_quota_bytes"]
    );
    assert_eq!(
        issues(
            "\"a\"",
            "[storage.w]\nprovider = \"garage\"\norg_quota_bytes = 0"
        ),
        ["storage.w.org_quota_bytes"]
    );
    let configured: Config = toml::from_str(
        "[cluster]\nname='t'\nid='c_1'\ncontrol_plane=['a']\n[storage.w]\nprovider='garage'\norg_quota_bytes=1234",
    )
    .unwrap();
    assert_eq!(configured.storage["w"].org_quota_bytes(), 1234);
    // One at a time; an unused one, before workspaces move onto it, is fine.
    assert_eq!(
        issues(
            "\"a\"",
            "[storage.g1]\nprovider = \"garage\"\n[storage.g2]\nprovider = \"garage\""
        ),
        ["storage"]
    );
    let unused = "[storage.g]\nprovider = \"garage\"\n[storage.r]\nprovider = \"r2\"\naccount_id = \"x\"\nbucket = \"b\"";
    assert!(issues("\"a\"", unused).is_empty());
    let cfg: Config = toml::from_str(&format!(
        "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n{unused}\n[filesystem]\nenabled = true\nstore = \"r\""
    ))
    .unwrap();
    assert_eq!(anastro_config::garage_store(&cfg), Some("g"));
    // Workspaces only: backups can't live in the cluster they'd restore.
    assert_eq!(
        issues(
            "\"a\"",
            "[storage.w]\nprovider = \"garage\"\n[backup]\nenabled = true\nstore = \"w\""
        ),
        ["backup.store"]
    );

    let node = |cp: &str, roles: &str, storage: &str| {
        issues(
            cp,
            &format!(
                "[storage.w]\nprovider = \"garage\"\n{fs}\n[node]\nname = \"s1\"\nroles = [{roles}]\ninstall_disk = \"/dev/vda\"\n[node.storage]\n{storage}"
            ),
        )
    };
    assert!(
        node(
            "\"a\"",
            "\"storage\"",
            "zone = \"rack-a\"\ncapacity = \"80%\""
        )
        .is_empty()
    );
    assert!(node("\"a\"", "\"storage\"", "capacity = \"500GiB\"").is_empty());
    assert_eq!(
        node("\"a\"", "\"worker\"", "zone = \"rack-a\""),
        ["node.storage.zone"]
    );
    assert_eq!(
        node("\"a\"", "\"storage\"", "capacity = \"lots\""),
        ["node.storage.capacity"]
    );
    let multi = node("\"a\", \"b\", \"c\"", "\"storage\"", "zone = \"rack-a\"");
    assert_eq!(
        multi
            .iter()
            .filter(|p| p.starts_with("node."))
            .collect::<Vec<_>>(),
        ["node.storage.objects_disk"]
    );
}

#[test]
fn garage_replication_needs_as_many_storage_nodes() {
    let node = |name: &str, roles: &str, zone: Option<&str>, replication: u8| -> Config {
        let zone = zone.map(|z| format!("zone = \"{z}\"")).unwrap_or_default();
        toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"cp1\"]\n\
             [storage.w]\nprovider = \"garage\"\nreplication = {replication}\n\
             [filesystem]\nenabled = true\nstore = \"w\"\n\
             [node]\nname = \"{name}\"\nroles = [{roles}]\ninstall_disk = \"/dev/vda\"\n\
             [node.storage]\nobjects_disk = \"/dev/vdb\"\n{zone}\n"
        ))
        .unwrap()
    };
    let messages = |nodes: &[(&str, &Config)]| -> Vec<String> {
        validate_nodes(nodes.iter().copied())
            .into_iter()
            .map(|i| format!("{}: {}", i.path, i.message))
            .collect()
    };
    let c = node("cp1", "\"controlplane\"", None, 2);
    assert_eq!(
        messages(&[("cp1", &c)]),
        ["storage.w: no node has the storage role"]
    );
    let (s1, s2) = (
        node("s1", "\"storage\"", Some("mini1"), 3),
        node("s2", "\"storage\"", Some("mini2"), 3),
    );
    assert_eq!(
        messages(&[("s1", &s1), ("s2", &s2)]),
        ["storage.w: replication = 3 but there are 2 storage node(s)"]
    );
    // Three nodes on two machines: three copies, spread over both.
    let (s1, s2, s3) = (
        node("s1", "\"storage\"", Some("mini1"), 3),
        node("s2", "\"storage\", \"controlplane\"", Some("mini1"), 3),
        node("s3", "\"storage\"", Some("mini2"), 3),
    );
    assert!(messages(&[("s1", &s1), ("s2", &s2), ("s3", &s3)]).is_empty());
}

#[test]
fn cloudflare_tunnels_route_their_own_hostnames() {
    let issues = |extra: &str| -> Vec<String> {
        let cfg: Config = toml::from_str(&format!(
            "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n{extra}"
        ))
        .unwrap();
        validate(&cfg)
            .into_iter()
            .filter(|i| i.path.contains("cloudflare") || i.path.contains("relay_url"))
            .map(|i| i.path)
            .collect()
    };
    assert_eq!(
        issues("[cloudflare]\nenabled = true"),
        [
            "cloudflare.tunnel_id",
            "cloudflare.credentials",
            "cloudflare.hooks_hostname"
        ]
    );
    let on = "[cloudflare]\nenabled = true\ntunnel_id = \"6ff42ae2-765d-4adf-8112-31c55c1551ef\"\ncredentials = \"secret:cloudflare/tunnel_credentials\"\nhooks_hostname = \"hooks.example.com\"\n";
    assert!(issues(on).is_empty());
    assert_eq!(
        issues(&on.replace("\"hooks.example.com", "\"https://hooks.example.com")),
        ["cloudflare.hooks_hostname"]
    );
    // Each relay on its own https hostname, apart from hooks and each other.
    let relays =
        |a: &str, b: &str| format!("{on}[iroh.control_plane_relays]\na = \"{a}\"\nb = \"{b}\"\n");
    assert!(
        issues(&relays(
            "https://relay-1.example.com",
            "https://relay-2.example.com"
        ))
        .is_empty()
    );
    assert_eq!(
        issues(&relays(
            "https://relay-1.example.com",
            "https://relay-1.example.com"
        )),
        ["nodes/b.toml: node.iroh.relay_url"]
    );
    assert_eq!(
        issues(&relays("http://10.0.0.1:3340", "https://hooks.example.com")),
        [
            "nodes/a.toml: node.iroh.relay_url",
            "nodes/b.toml: node.iroh.relay_url"
        ]
    );
    // Off, nothing is required, credentials included.
    let off: Config = toml::from_str(
        "[cluster]\nname = \"t\"\nid = \"c_1\"\ncontrol_plane = [\"a\"]\n[cloudflare]\ncredentials = \"secret:cloudflare/tunnel_credentials\"",
    )
    .unwrap();
    assert!(!anastro_config::required_secrets(&off).contains("cloudflare/tunnel_credentials"));
}

/// A config a release-20 node stored still loads after the upgrade, with the
/// settings since removed dropped; the repo's own files still refuse them.
#[test]
fn configs_nodes_stored_before_removals_still_load() {
    let repo = Repo::load(examples().join("single-node")).unwrap();
    let node = repo.node_names().unwrap().remove(0);
    let cfg = repo.node_config(&node).unwrap();
    let mut stored: toml::Table = toml::from_str(&toml::to_string(&cfg).unwrap()).unwrap();
    let old: toml::Table = toml::from_str(
        r#"
        [api]
        [auth]
        passkeys = true
        session_idle = "2h"
        session_max = "7d"
        step_up = "5m"
        api_token_max_ttl = "90d"
        trusted_proxies = []
        oidc = []
        [auth.cloudflare_access]
        enabled = false
        team_domain = ""
        [cloudflare]
        enabled = false
        routes = []
        healthz_watchdog = true
        "#,
    )
    .unwrap();
    anastro_config::merge(&mut stored, old);
    let text = toml::to_string(&stored).unwrap();
    assert!(
        toml::from_str::<Config>(&text).is_err(),
        "strict parsing refuses it"
    );
    let loaded = anastro_config::from_stored(&text).unwrap();
    assert_eq!(loaded.cluster.id, cfg.cluster.id);

    let dir = std::env::temp_dir().join(format!("anastro-stored-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("anastro.toml"),
        "[api]\npublic_hostname = \"a.example.com\"\n",
    )
    .unwrap();
    let err = Repo::load(&dir).unwrap().cluster_config().unwrap_err();
    assert!(err.to_string().contains("was removed"), "{err}");
    std::fs::remove_dir_all(dir).ok();
}
