//! Threads, thread tokens and checkpoint links (§14.5, §18.6), on real Postgres (`just test`).

use anastro_db::threads::{self, MachineAt, NewThread, ProjectRole};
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

/// A DWFS snapshot row for `name`, as checkpoint links must name one
/// (migration 0010); its ID is `name` in hex, padded to 64 digits.
async fn snapshot(pool: &PgPool, name: &str) -> String {
    let hex: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    let id = format!("{hex:0<64}");
    let org = Uuid::now_v7();
    sqlx::query(
        "with o as (insert into auth.orgs (id, name) values ($2, $3) returning id), \
              d as (insert into dwfs.orgs (org_id) select id from o returning org_id), \
              l as (insert into dwfs.lineages (id, org_id) select $2, org_id from d returning id, org_id), \
              w as (insert into dwfs.workspaces (id, org_id, lineage_id, name) \
                    select $2, org_id, id, 'ws' from l returning id, org_id, lineage_id) \
         insert into dwfs.snapshots (id, org_id, lineage_id, workspace_id, epoch, state, format_version, manifest_key) \
         select $1, org_id, lineage_id, id, 1, 'sealed', '1.0', 'k' from w",
    )
    .bind(&id)
    .bind(org)
    .bind(format!("org-{org}"))
    .execute(pool)
    .await
    .unwrap();
    id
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

async fn member(pool: &PgPool, project: Uuid, user: Uuid, role: &str) {
    sqlx::query(
        "insert into auth.project_members (project_id, user_id, role) values ($1, $2, $3) \
         on conflict (project_id, user_id) do update set role = excluded.role",
    )
    .bind(project)
    .bind(user)
    .bind(role)
    .execute(pool)
    .await
    .unwrap();
}

fn new(project_id: Uuid, user: Uuid) -> NewThread<'static> {
    NewThread {
        project_id,
        title: "Fix flaky auth test",
        user,
        access: "supervised",
        model: None,
        forked_from: None,
        side_of: None,
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn project_roles_come_from_memberships_and_org_ownership(pool: PgPool) {
    let db = Db::from(pool.clone());
    let owner = user(&pool, "owner").await;
    let alice = user(&pool, "alice").await;
    let bob = user(&pool, "bob").await;
    let p = project(&pool, owner).await;
    member(&pool, p, alice, "editor").await;

    assert_eq!(
        threads::project_role(&db, owner, p).await.unwrap(),
        Some(ProjectRole::Owner)
    );
    assert_eq!(
        threads::project_role(&db, alice, p).await.unwrap(),
        Some(ProjectRole::Editor)
    );
    assert_eq!(threads::project_role(&db, bob, p).await.unwrap(), None);
    assert_eq!(
        threads::project_role(&db, alice, Uuid::now_v7())
            .await
            .unwrap(),
        None
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn thread_tokens_act_as_the_user_while_they_may_edit(pool: PgPool) {
    let db = Db::from(pool.clone());
    let owner = user(&pool, "owner").await;
    let alice = user(&pool, "alice").await;
    let p = project(&pool, owner).await;
    member(&pool, p, alice, "editor").await;
    let t = threads::create(&db, new(p, alice)).await.unwrap();
    assert_eq!(t.acting_as, alice);
    assert_eq!(t.status, None, "the sidecar hasn't seen it yet");

    let (token, _) = threads::mint_token(&db, t.id).await.unwrap().unwrap();
    let identity = threads::identify_token(&db, &token).await.unwrap().unwrap();
    assert_eq!((identity.thread, identity.acting_as), (t.id, alice));
    assert_eq!(
        threads::identify_token(&db, "anth_nope").await.unwrap(),
        None
    );

    // Dropping to viewer stops the thread acting as alice.
    member(&pool, p, alice, "viewer").await;
    assert_eq!(threads::identify_token(&db, &token).await.unwrap(), None);
    member(&pool, p, alice, "editor").await;
    assert!(
        threads::identify_token(&db, &token)
            .await
            .unwrap()
            .is_some()
    );

    // A takeover revokes the old tokens; new ones act as the new user.
    assert!(threads::take_over(&db, t.id, owner).await.unwrap());
    assert_eq!(threads::identify_token(&db, &token).await.unwrap(), None);
    let (token, _) = threads::mint_token(&db, t.id).await.unwrap().unwrap();
    assert_eq!(
        threads::identify_token(&db, &token)
            .await
            .unwrap()
            .unwrap()
            .acting_as,
        owner
    );

    // Archived threads have no tokens and get none.
    assert!(threads::archive(&db, t.id, owner).await.unwrap());
    assert!(!threads::archive(&db, t.id, owner).await.unwrap());
    assert_eq!(threads::identify_token(&db, &token).await.unwrap(), None);
    assert_eq!(threads::mint_token(&db, t.id).await.unwrap(), None);
    assert!(
        threads::list(&db, p, threads::Listed::Active, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        threads::list(&db, p, threads::Listed::All, 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn machines_at_an_entry_follow_the_fork_chain(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let p = project(&pool, alice).await;
    let parent = threads::create(&db, new(p, alice)).await.unwrap();
    let child = threads::create(
        &db,
        NewThread {
            forked_from: Some((parent.id, Some(20))),
            side_of: None,
            ..new(p, alice)
        },
    )
    .await
    .unwrap();

    // One Pi session: conversation 1 (the parent), and 30, forked from it at entry 20.
    let session = Uuid::now_v7();
    sqlx::query("insert into pi.sessions (id) values ($1)")
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    for (id, record) in [
        (1, r#"{"id":1}"#),
        (30, r#"{"id":30,"parent":{"conversationId":1,"at":20}}"#),
    ] {
        sqlx::query("insert into pi.conversations (session_id, id, record) values ($1, $2, $3)")
            .bind(session)
            .bind(id as i64)
            .bind(record)
            .execute(&pool)
            .await
            .unwrap();
    }
    for (thread, conversation) in [(parent.id, 1i64), (child.id, 30)] {
        sqlx::query(
            "insert into pi.threads (thread_id, session_id, conversation_id, project_id, access) \
             values ($1, $2, $3, $4, 'full')",
        )
        .bind(thread)
        .bind(session)
        .bind(conversation)
        .bind(p)
        .execute(&pool)
        .await
        .unwrap();
    }

    // The child got copies of the parent's machines, a2 and b2.
    let (a, b, a2, b2) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let mut snaps = std::collections::HashMap::new();
    for name in ["a@10", "b@18", "a@25", "b@35"] {
        snaps.insert(snapshot(&pool, name).await, name);
    }
    let sid = |name: &str| snaps.iter().find(|(_, n)| **n == name).unwrap().0.clone();
    let mut conn = pool.acquire().await.unwrap();
    for (thread, conversation, entry, machine, snapshot) in [
        (parent.id, 1, 10, a, "a@10"),
        (parent.id, 1, 18, b, "b@18"),
        (parent.id, 1, 25, a, "a@25"), // after the fork point: not the child's
        (child.id, 30, 35, b2, "b@35"),
    ] {
        threads::link_checkpoint(
            &mut conn,
            thread,
            conversation,
            entry,
            machine,
            &sid(snapshot),
        )
        .await
        .unwrap();
    }
    // A retried call records nothing new.
    threads::link_checkpoint(&mut conn, parent.id, 1, 10, a, &sid("a@10"))
        .await
        .unwrap();

    let at = |thread, conversation, entry| {
        let db = db.clone();
        let snaps = snaps.clone();
        async move {
            let mut v = threads::machines_at(&db, thread, session, conversation, entry)
                .await
                .unwrap();
            v.sort_by_key(|m| snaps[&m.snapshot_id]);
            v.into_iter()
                .map(|m| (m.machine_id, snaps[&m.snapshot_id]))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(at(parent.id, 1, 9).await, []);
    assert_eq!(at(parent.id, 1, 19).await, [(a, "a@10"), (b, "b@18")]);
    assert_eq!(at(parent.id, 1, 40).await, [(a, "a@25"), (b, "b@18")]);
    // Before the fork has its copies' links, it has only its own.
    assert_eq!(at(child.id, 30, 40).await, [(b2, "b@35")]);

    // The fork takes the parent's links up to the fork point, for its copies.
    for _ in 0..2 {
        threads::copy_links(
            &db,
            parent.id,
            session,
            1,
            20,
            child.id,
            30,
            &[(a, a2), (b, b2)],
        )
        .await
        .unwrap();
    }
    assert_eq!(at(child.id, 30, 40).await, [(a2, "a@10"), (b2, "b@35")]);
    assert_eq!(at(child.id, 30, 34).await, [(a2, "a@10"), (b2, "b@18")]);
    assert_eq!(at(parent.id, 1, 40).await, [(a, "a@25"), (b, "b@18")]);
    let one = threads::machines_at(&db, child.id, session, 30, 12)
        .await
        .unwrap();
    assert_eq!(
        one,
        [MachineAt {
            machine_id: a2,
            snapshot_id: sid("a@10"),
            entry_id: 10
        }]
    );
}
