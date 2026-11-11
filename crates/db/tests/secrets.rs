//! The cluster secret store's rows (§8.2), on real Postgres (`just test`):
//! versions, consumers, events and rewrapping. Values are opaque here.

use anastro_db::Db;
use anastro_db::secrets::*;

fn sealed(v: i32) -> Sealed {
    Sealed {
        ciphertext: vec![v as u8; 4],
        wrapped_dek: vec![9; 4],
        kek_id: vec![1; 8],
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn versions_consumers_and_events(pool: sqlx::PgPool) {
    let db: Db = pool.clone().into();
    let consumers = ["apid".to_owned()];
    let a = put(&db, "app/a", Some(&consumers), "user:x", false, sealed)
        .await
        .unwrap();
    assert_eq!((a.version, a.consumers.clone()), (1, consumers.to_vec()));
    let b = put(&db, "app/a", None, "user:x", true, sealed)
        .await
        .unwrap();
    assert_eq!(b.version, 2);
    assert_eq!(b.consumers, consumers, "kept");
    assert_eq!(b.created_at, a.created_at);
    let c = put(&db, "app/a", Some(&[]), "user:x", true, sealed)
        .await
        .unwrap();
    assert_eq!(c.version, 3);
    assert!(c.consumers.is_empty());
    // The version before stays; older ones go.
    assert!(get(&db, "app/a", Some(1)).await.unwrap().is_none());
    assert_eq!(
        get(&db, "app/a", Some(2)).await.unwrap().unwrap().sealed,
        sealed(2)
    );
    let newest = get(&db, "app/a", None).await.unwrap().unwrap();
    assert_eq!((newest.entry.version, newest.sealed), (3, sealed(3)));

    put(&db, "app/b", None, "user:y", false, sealed)
        .await
        .unwrap();
    let listed = list(&db).await.unwrap();
    assert_eq!(
        listed
            .iter()
            .map(|e| (e.path.as_str(), e.version))
            .collect::<Vec<_>>(),
        [("app/a", 3), ("app/b", 1)]
    );

    record_read(&db, "app/a", 3, "user:x", true).await.unwrap();
    assert!(remove(&db, "app/a", "user:x").await.unwrap());
    assert!(!remove(&db, "app/a", "user:x").await.unwrap());
    assert!(get(&db, "app/a", None).await.unwrap().is_none());

    let events: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "select type, payload from core.events where subject = 'secret:app/a' order by id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let types: Vec<&str> = events.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        types,
        [
            "secret.set",
            "secret.rotated",
            "secret.rotated",
            "secret.revealed",
            "secret.removed"
        ]
    );
    assert_eq!(events[0].1["by"], "user:x");
    assert!(
        !events
            .iter()
            .any(|(_, p)| p.to_string().contains("ciphertext"))
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn rewrapping(pool: sqlx::PgPool) {
    let db: Db = pool.into();
    put(&db, "a/b", None, "t", false, sealed).await.unwrap();
    put(&db, "a/b", None, "t", true, sealed).await.unwrap();
    let (old, new) = ([1u8; 8], [2u8; 8]);
    let stale = wrapped_by(&db, &old, 10).await.unwrap();
    assert_eq!(stale.len(), 2);
    for (path, version, _) in &stale {
        assert!(
            rewrap(&db, path, *version, &old, &[7; 4], &new)
                .await
                .unwrap()
        );
        assert!(
            !rewrap(&db, path, *version, &old, &[7; 4], &new)
                .await
                .unwrap(),
            "already done"
        );
    }
    assert!(wrapped_by(&db, &old, 10).await.unwrap().is_empty());
    assert_eq!(wrapped_by(&db, &new, 10).await.unwrap().len(), 2);
    assert_eq!(kek_counts(&db).await.unwrap(), [(new.to_vec(), 2)]);
}
