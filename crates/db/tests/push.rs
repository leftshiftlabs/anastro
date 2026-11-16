//! Phones' push tokens and the outbox a thread's run state fills (§15.7), on
//! real Postgres (`just test`).

use anastro_db::push;
use anastro_db::threads::{self, NewThread};
use anastro_db::{Db, PgPool};
use uuid::Uuid;

async fn user(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("insert into auth.users (id, name) values ($1, $2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn device(pool: &PgPool, user: Uuid, endpoint: &str) {
    sqlx::query("insert into auth.devices (endpoint_id, user_id, name) values ($1, $2, $1)")
        .bind(endpoint)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

/// An org with `owner` as its owner, and a project in it.
async fn project(pool: &PgPool, owner: Uuid) -> Uuid {
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(org)
        .bind(format!("org-{org}"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.org_members (org_id, user_id, role) values ($1, $2, 'owner')")
        .bind(org)
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'api')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    project
}

/// A thread the sidecar has, running.
async fn thread(pool: &PgPool, db: &Db, project: Uuid, user: Uuid) -> Uuid {
    let t = threads::create(
        db,
        NewThread {
            project_id: project,
            title: "Fix the build",
            user,
            access: "supervised",
            model: None,
            forked_from: None,
            side_of: None,
        },
    )
    .await
    .unwrap();
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access, status) \
         values ($1, $2, 1, $3, 'supervised', 'running')",
    )
    .bind(t.id)
    .bind(session)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    t.id
}

async fn set_status(pool: &PgPool, thread: Uuid, status: &str) {
    sqlx::query("update pi.threads set status = $2, updated_at = now() where thread_id = $1")
        .bind(thread)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
}

async fn queued(pool: &PgPool) -> Vec<(Uuid, String, String)> {
    sqlx::query_as("select thread_id, previous, status from threads.push_outbox order by id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn tokens_belong_to_active_device_keys(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let bob = user(&pool, "bob").await;
    device(&pool, alice, "phone").await;
    device(&pool, alice, "new-phone").await;

    assert!(
        push::set_token(&db, alice, "phone", "aa11", true)
            .await
            .unwrap()
    );
    assert!(
        !push::set_token(&db, bob, "phone", "bb22", false)
            .await
            .unwrap(),
        "not bob's device"
    );
    assert!(
        !push::set_token(&db, alice, "nope", "cc33", false)
            .await
            .unwrap()
    );
    let mine = push::devices(&db, alice).await.unwrap();
    assert_eq!(
        mine.iter()
            .map(|r| (r.endpoint_id.as_str(), r.token.as_str(), r.sandbox))
            .collect::<Vec<_>>(),
        [("phone", "aa11", true)]
    );

    // The same token under a new key (the app's key replaced) moves there.
    assert!(
        push::set_token(&db, alice, "new-phone", "aa11", false)
            .await
            .unwrap()
    );
    let mine = push::devices(&db, alice).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(
        (mine[0].endpoint_id.as_str(), mine[0].sandbox),
        ("new-phone", false)
    );

    // Revoking the device stops its pushes.
    sqlx::query("update auth.devices set revoked_at = now() where endpoint_id = 'new-phone'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(push::devices(&db, alice).await.unwrap().is_empty());

    assert!(
        push::set_token(&db, alice, "phone", "dd44", false)
            .await
            .unwrap()
    );
    assert!(!push::clear_token(&db, bob, "phone").await.unwrap());
    assert!(push::clear_token(&db, alice, "phone").await.unwrap());
    assert!(push::devices(&db, alice).await.unwrap().is_empty());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn run_state_changes_queue_pushes_for_people_with_phones(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let p = project(&pool, alice).await;
    let t = thread(&pool, &db, p, alice).await;

    // No phone: nothing queued.
    set_status(&pool, t, "waiting").await;
    assert!(queued(&pool).await.is_empty());

    device(&pool, alice, "phone").await;
    push::set_token(&db, alice, "phone", "aa11", false)
        .await
        .unwrap();
    set_status(&pool, t, "running").await;
    set_status(&pool, t, "waiting").await;
    set_status(&pool, t, "waiting").await;
    set_status(&pool, t, "running").await;
    set_status(&pool, t, "idle").await;
    set_status(&pool, t, "running").await;
    set_status(&pool, t, "failed").await;
    set_status(&pool, t, "archived").await;
    let s = |a: &str, b: &str| (t, a.to_owned(), b.to_owned());
    assert_eq!(
        queued(&pool).await,
        [
            s("waiting", "running"),
            s("running", "waiting"),
            s("waiting", "running"),
            s("running", "idle"),
            s("running", "failed"),
        ],
        "starting to run, or the same state again, isn't news"
    );

    let r = push::recipients(&db, t).await.unwrap();
    assert_eq!(
        r.iter().map(|r| r.token.as_str()).collect::<Vec<_>>(),
        ["aa11"]
    );

    // Taken in order, held while one apid sends them.
    let due = push::due(&db, 2).await.unwrap();
    assert_eq!(due.len(), 2);
    assert_eq!(due[0].status, "running");
    assert_eq!(push::due(&db, 10).await.unwrap().len(), 3);
    assert!(push::due(&db, 10).await.unwrap().is_empty());
    push::done(&db, due[0].id).await.unwrap();
    assert!(push::failed(&db, due[1].id).await.unwrap());
    assert_eq!(queued(&pool).await.len(), 4);
    sqlx::query("update threads.push_outbox set created_at = now() - interval '2 hours'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!push::failed(&db, due[1].id).await.unwrap(), "an hour old");
    assert_eq!(
        push::drop_older(&db, std::time::Duration::from_secs(600))
            .await
            .unwrap(),
        3
    );
    assert!(queued(&pool).await.is_empty());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn the_badge_counts_waiting_threads_people_can_see(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let bob = user(&pool, "bob").await;
    let p = project(&pool, alice).await;
    let t1 = thread(&pool, &db, p, alice).await;
    let t2 = thread(&pool, &db, p, alice).await;
    thread(&pool, &db, p, alice).await;
    set_status(&pool, t1, "waiting").await;
    set_status(&pool, t2, "waiting").await;
    assert_eq!(push::waiting(&db, alice).await.unwrap(), 2);
    assert_eq!(
        push::waiting(&db, bob).await.unwrap(),
        0,
        "not in the project"
    );
    threads::archive(&db, t2, alice).await.unwrap();
    assert_eq!(push::waiting(&db, alice).await.unwrap(), 1);

    // Someone who can't see the project any more isn't told of its threads.
    device(&pool, alice, "phone").await;
    push::set_token(&db, alice, "phone", "aa11", false)
        .await
        .unwrap();
    assert_eq!(push::recipients(&db, t1).await.unwrap().len(), 1);
    sqlx::query("delete from auth.org_members where user_id = $1")
        .bind(alice)
        .execute(&pool)
        .await
        .unwrap();
    assert!(push::recipients(&db, t1).await.unwrap().is_empty());
}
