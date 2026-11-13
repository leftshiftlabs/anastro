//! `secretd` over its socket, as `apid` reaches it, on real Postgres (`just
//! test`): values go in and come out, and Postgres holds only ciphertext.

use std::sync::Arc;

use anastro_api_types::secrets::{RevealSecret, RotateSecret, SetSecret};
use anastro_db::{Db, PgPool};
use anastro_secretd::client::Client;
use anastro_secretd::{Key, Secretd, serve};
use hyper::StatusCode;

fn kek(byte: &str) -> Key {
    Key::from_hex(&byte.repeat(32)).unwrap()
}

/// `secretd` with `kek` (and `previous`) on a socket in `dir`.
async fn start(
    pool: &PgPool,
    dir: &tempfile::TempDir,
    name: &str,
    kek: Key,
    previous: Option<Key>,
) -> (Arc<Secretd>, Client) {
    let socket = dir.path().join(name);
    let secretd = Secretd::new(Db::from(pool.clone()), kek, previous);
    tokio::spawn({
        let (socket, secretd) = (socket.clone(), secretd.clone());
        async move { serve(&socket, secretd).await.unwrap() }
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    (secretd, Client::new(socket))
}

fn set(path: &str, value: &str) -> SetSecret {
    SetSecret {
        path: path.into(),
        value: value.into(),
        consumers: Some(vec!["cloudflared".into()]),
    }
}

fn reveal(path: &str) -> RevealSecret {
    RevealSecret {
        path: path.into(),
        version: None,
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn set_rotate_reveal_remove(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let (_, c) = start(&pool, &dir, "s.sock", kek("07"), None).await;

    let s = c
        .set("user:a", &set("cloudflare/tunnel_token", "tok-1"))
        .await
        .unwrap();
    assert_eq!(
        (s.version, s.consumers.as_slice()),
        (1, &["cloudflared".to_owned()][..])
    );
    let v = c
        .reveal("user:a", &reveal("cloudflare/tunnel_token"))
        .await
        .unwrap();
    assert_eq!((v.version, v.value.as_str()), (1, "tok-1"));

    // Rotating with no value generates one; the version before stays.
    let r = c
        .rotate(
            "user:a",
            &RotateSecret {
                path: "cloudflare/tunnel_token".into(),
                value: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(r.version, 2);
    assert_eq!(r.consumers, ["cloudflared"], "kept");
    let new = c
        .reveal("user:a", &reveal("cloudflare/tunnel_token"))
        .await
        .unwrap();
    assert_eq!(new.value.len(), 64);
    let old = c
        .reveal(
            "user:a",
            &RevealSecret {
                path: "cloudflare/tunnel_token".into(),
                version: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(old.value, "tok-1");

    let listed = c.list().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].version, 2);

    // Postgres holds ciphertext only.
    let rows: Vec<(Vec<u8>, Vec<u8>)> =
        sqlx::query_as("select ciphertext, wrapped_dek from secrets.secrets")
            .fetch_all(&pool)
            .await
            .unwrap();
    for (ct, dek) in &rows {
        assert!(!ct.windows(5).any(|w| w == b"tok-1"));
        assert!(!ct.windows(32).any(|w| new.value.as_bytes() == w));
        assert_eq!(dek.len(), 1 + 24 + 32 + 16);
    }

    // Bad input, and what isn't there.
    for bad in ["Nope", "a//b", "", "../x"] {
        let e = c.set("user:a", &set(bad, "v")).await.unwrap_err();
        assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let e = c.set("user:a", &set("a/b", "")).await.unwrap_err();
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    let e = c.reveal("user:a", &reveal("no/such")).await.unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    let e = c
        .rotate(
            "user:a",
            &RotateSecret {
                path: "no/such".into(),
                value: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);

    c.remove("user:b", "cloudflare/tunnel_token").await.unwrap();
    let e = c
        .remove("user:b", "cloudflare/tunnel_token")
        .await
        .unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    assert!(c.list().await.unwrap().is_empty());

    // Every write, reveal and removal is an event, with who did it and no value.
    let events: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "select type, payload from core.events where type like 'secret.%' order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        types,
        [
            "secret.set",
            "secret.revealed",
            "secret.rotated",
            "secret.revealed",
            "secret.revealed",
            "secret.removed"
        ]
    );
    assert_eq!(events[5].1["by"], "user:b");
    let all = serde_json::to_string(&events).unwrap();
    assert!(!all.contains("tok-1") && !all.contains(&new.value));

    // A local consumer's read is recorded as the uid that connected.
    c.set("user:a", &set("app/x", "y")).await.unwrap();
    assert_eq!(c.read("app/x").await.unwrap().value, "y");
    let (by,): (String,) =
        sqlx::query_as("select payload->>'by' from core.events where type = 'secret.read'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(by.starts_with("uid:"), "{by}");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn another_kek_doesnt_open_and_a_rekey_moves_every_data_key(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let (_, old) = start(&pool, &dir, "old.sock", kek("01"), None).await;
    for i in 0..300 {
        old.set("user:a", &set(&format!("app/s{i}"), &format!("v{i}")))
            .await
            .unwrap();
    }

    // A node unsealed with another KEK only can't open them.
    let (_, other) = start(&pool, &dir, "other.sock", kek("02"), None).await;
    let e = other.reveal("user:a", &reveal("app/s1")).await.unwrap_err();
    assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(e.detail.contains("KEK"), "{}", e.detail);
    let st = other.rekey("user:a").await.unwrap();
    assert_eq!((st.rewrapped, st.remaining, st.previous), (0, 300, None));

    // With the old one as its previous KEK, it opens them and re-wraps them all.
    let (_, new) = start(&pool, &dir, "new.sock", kek("02"), Some(kek("01"))).await;
    assert_eq!(
        new.reveal("user:a", &reveal("app/s1")).await.unwrap().value,
        "v1"
    );
    let st = new.rekey("user:a").await.unwrap();
    assert_eq!((st.rewrapped, st.remaining), (300, 0));
    assert_eq!(st.kek, data_encoding::HEXLOWER.encode(&kek("02").id()));
    assert_eq!(
        st.previous,
        Some(data_encoding::HEXLOWER.encode(&kek("01").id()))
    );
    assert_eq!(
        other
            .reveal("user:a", &reveal("app/s299"))
            .await
            .unwrap()
            .value,
        "v299"
    );
    let e = old.reveal("user:a", &reveal("app/s1")).await.unwrap_err();
    assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(new.rekey("user:a").await.unwrap().rewrapped, 0, "done");
    let rekeyed: i64 =
        sqlx::query_scalar("select count(*) from core.events where type = 'secret.rekeyed'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rekeyed, 1);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn consumer_reload_is_serialized_across_nodes_and_recovers_after_expiry(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let (_, a) = start(&pool, &dir, "a.sock", kek("07"), None).await;
    let (_, b) = start(&pool, &dir, "b.sock", kek("07"), None).await;
    assert!(a.claim_consumer_rollout("node-a").await.unwrap());
    assert!(!b.claim_consumer_rollout("node-b").await.unwrap());
    b.release_consumer_rollout("node-b").await.unwrap();
    assert!(!b.claim_consumer_rollout("node-b").await.unwrap());
    a.release_consumer_rollout("node-a").await.unwrap();
    assert!(b.claim_consumer_rollout("node-b").await.unwrap());
    sqlx::query("update secrets.consumer_rollout set expires_at=now()-interval '1 second'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!b.pin_consumer_rollout("node-b").await.unwrap());
    assert!(a.claim_consumer_rollout("node-a").await.unwrap());
    assert!(a.pin_consumer_rollout("node-a").await.unwrap());
    assert!(a.claim_consumer_rollout("node-a").await.unwrap());
    let pinned: bool = sqlx::query_scalar(
        "select expires_at='infinity'::timestamptz from secrets.consumer_rollout",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        pinned,
        "retry must preserve the non-expiring restart reservation"
    );
    assert!(!b.claim_consumer_rollout("node-b").await.unwrap());
    a.release_consumer_rollout("node-a").await.unwrap();
    assert!(b.claim_consumer_rollout("node-b").await.unwrap());
}
