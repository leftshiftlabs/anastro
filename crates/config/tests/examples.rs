use anastro_config::{Repo, validate};

fn examples() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

#[test]
fn example_repos_are_valid() {
    for name in ["prod", "single-node"] {
        let repo = Repo::load(examples().join(name)).unwrap();
        let issues = validate(&repo.cluster_config().unwrap());
        assert!(issues.is_empty(), "{name}: {issues:?}");
        for node in repo.node_names().unwrap() {
            let cfg = repo.node_config(&node).unwrap();
            let issues = validate(&cfg);
            assert!(issues.is_empty(), "{name}/{node}: {issues:?}");
        }
    }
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
        tunnel_token = "eyJhIjoiabc123"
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
            "backup.policy.pitr_window"
        ]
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
