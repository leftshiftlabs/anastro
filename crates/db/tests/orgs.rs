//! Needs Postgres: `just db-up`, then DATABASE_URL (set by `just test`).

use anastro_db::orgs::{self, Created, Delete, Remove, SetMember, Viewer};
use anastro_db::{Db, PgPool, auth};
use uuid::Uuid;

async fn user(pool: &PgPool, name: &str) -> Uuid {
    let mut tx = pool.begin().await.unwrap();
    let id = auth::create_user(&mut tx, name, None).await.unwrap();
    tx.commit().await.unwrap();
    id
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn one_off_scopes_are_reused_and_owned_by_their_user(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let bob = user(&pool, "bob").await;
    let org = orgs::find_org(&db, "alice").await.unwrap().unwrap().id;
    let (first, second) = tokio::join!(
        orgs::one_off_project(&db, org, alice, "user:alice"),
        orgs::one_off_project(&db, org, alice, "user:alice"),
    );
    let first = first.unwrap();
    assert_eq!(first, second.unwrap());
    assert_eq!(first.one_off_for, Some(alice));
    assert_eq!(
        orgs::project_role(&db, first.id, alice)
            .await
            .unwrap()
            .as_deref(),
        Some("owner")
    );
    let count: i64 = sqlx::query_scalar(
        "select count(*) from core.events where type = 'project.created' and subject = $1",
    )
    .bind(format!("project:{}", first.id))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "concurrent opens create one scope and one event");
    assert!(
        orgs::visible_projects(&db, Viewer::User(bob), None)
            .await
            .unwrap()
            .is_empty()
    );
    let other_org = orgs::find_org(&db, "bob").await.unwrap().unwrap().id;
    let other = orgs::one_off_project(&db, other_org, bob, "user:bob")
        .await
        .unwrap();
    assert_ne!(other.id, first.id);
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn every_user_gets_a_personal_org(pool: PgPool) {
    let db = Db::from(pool.clone());
    assert!(auth::bootstrap_admin(&db, "admin", "dev-1").await.unwrap());
    let alice = user(&pool, "Alice Smith").await;
    // A shared org already has the name the next user's would get.
    let Created::Created(_) = orgs::create_org(&db, "bob", alice).await.unwrap() else {
        panic!("not created");
    };
    let bob = user(&pool, "bob").await;

    let mine = orgs::user_orgs(&db, alice).await.unwrap();
    assert_eq!(mine[0].0.name, "alice-smith");
    assert_eq!(mine[0].0.personal_of, Some(alice));
    assert_eq!(mine[0].1, "owner");
    let theirs = orgs::user_orgs(&db, bob).await.unwrap();
    assert_eq!(theirs.len(), 1);
    assert!(theirs[0].0.name.starts_with("bob-"), "{}", theirs[0].0.name);

    let admin = orgs::find_org(&db, "admin").await.unwrap().unwrap();
    assert!(admin.personal_of.is_some());
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn orgs_keep_an_owner(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let bob = user(&pool, "bob").await;
    let Created::Created(org) = orgs::create_org(&db, "acme", alice).await.unwrap() else {
        panic!("not created");
    };
    assert_eq!(
        orgs::create_org(&db, "acme", bob).await.unwrap(),
        Created::NameTaken
    );

    let by = "user:test";
    assert_eq!(
        orgs::set_org_member(&db, org.id, bob, "member", by)
            .await
            .unwrap(),
        SetMember::Added
    );
    assert_eq!(
        orgs::set_org_member(&db, org.id, alice, "admin", by)
            .await
            .unwrap(),
        SetMember::LastOwner
    );
    assert_eq!(
        orgs::remove_org_member(&db, org.id, alice, by)
            .await
            .unwrap(),
        Remove::LastOwner
    );
    assert_eq!(
        orgs::set_org_member(&db, org.id, bob, "owner", by)
            .await
            .unwrap(),
        SetMember::Changed {
            from: "member".into()
        }
    );
    assert_eq!(
        orgs::remove_org_member(&db, org.id, alice, by)
            .await
            .unwrap(),
        Remove::Removed
    );
    let members = orgs::org_members(&db, org.id).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].name, "bob");

    // Personal orgs have their owner alone, and go with them.
    let personal = orgs::find_org(&db, "alice").await.unwrap().unwrap();
    assert_eq!(
        orgs::set_org_member(&db, personal.id, bob, "member", by)
            .await
            .unwrap(),
        SetMember::Personal
    );
    assert_eq!(
        orgs::delete_org(&db, personal.id, by).await.unwrap(),
        Delete::Personal
    );
    assert_eq!(
        orgs::delete_org(&db, org.id, by).await.unwrap(),
        Delete::Deleted
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn projects_and_who_sees_them(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let bob = user(&pool, "bob").await;
    let carol = user(&pool, "carol").await;
    let by = "user:test";
    let Created::Created(org) = orgs::create_org(&db, "acme", alice).await.unwrap() else {
        panic!("not created");
    };
    orgs::set_org_member(&db, org.id, bob, "member", by)
        .await
        .unwrap();
    let Created::Created(api) = orgs::create_project(&db, org.id, "api", None, Some(bob), by)
        .await
        .unwrap()
    else {
        panic!("not created");
    };
    let Created::Created(web) = orgs::create_project(&db, org.id, "web", None, None, by)
        .await
        .unwrap()
    else {
        panic!("not created");
    };
    assert_eq!(
        orgs::project_role(&db, api.id, bob)
            .await
            .unwrap()
            .as_deref(),
        Some("owner")
    );
    let names = |ps: Vec<orgs::Project>| ps.into_iter().map(|p| p.name).collect::<Vec<_>>();
    assert_eq!(
        names(
            orgs::visible_projects(&db, Viewer::User(alice), None)
                .await
                .unwrap()
        ),
        ["api", "web"],
        "org owners see every project"
    );
    assert_eq!(
        names(
            orgs::visible_projects(&db, Viewer::User(bob), None)
                .await
                .unwrap()
        ),
        ["api"]
    );
    assert!(
        orgs::visible_projects(&db, Viewer::User(carol), None)
            .await
            .unwrap()
            .is_empty()
    );

    assert_eq!(
        orgs::set_project_member(&db, web.id, carol, "viewer", by)
            .await
            .unwrap(),
        SetMember::NotInOrg
    );
    assert_eq!(
        orgs::set_project_member(&db, web.id, bob, "editor", by)
            .await
            .unwrap(),
        SetMember::Added
    );
    // Leaving the org leaves its projects.
    orgs::remove_org_member(&db, org.id, bob, by).await.unwrap();
    assert!(
        orgs::visible_projects(&db, Viewer::User(bob), None)
            .await
            .unwrap()
            .is_empty()
    );

    let Created::Created(sa) =
        orgs::create_service_account(&db, org.id, Some(api.id), "ci", "editor", Some(alice), by)
            .await
            .unwrap()
    else {
        panic!("not created");
    };
    assert_eq!(
        names(
            orgs::visible_projects(
                &db,
                Viewer::ServiceAccount {
                    org: org.id,
                    project: sa.project_id,
                    role: &sa.role
                },
                None
            )
            .await
            .unwrap()
        ),
        ["api"]
    );
    assert_eq!(
        orgs::create_service_account(&db, org.id, Some(api.id), "ci", "viewer", None, by)
            .await
            .unwrap(),
        Created::NameTaken
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn service_account_keys_expire_and_revoke(pool: PgPool) {
    use anastro_db::api_keys::{self, NewKey, Owner};
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let by = "user:test";
    let org = orgs::find_org(&db, "alice").await.unwrap().unwrap();
    let Created::Created(sa) =
        orgs::create_service_account(&db, org.id, None, "deploy", "member", Some(alice), by)
            .await
            .unwrap()
    else {
        panic!("not created");
    };
    let soon = time::OffsetDateTime::now_utc() + time::Duration::minutes(5);
    let key = |endpoint: &'static str| NewKey {
        owner: Owner::ServiceAccount(sa.id),
        name: "ci",
        endpoint_id: endpoint,
        projects: None,
        scopes: &[],
        expires_at: soon,
        created_by: Some(alice),
        org: Some(org.id),
    };
    let live = |endpoint: &'static str| {
        let db = db.clone();
        async move {
            let mut conn = db.read().await.unwrap();
            api_keys::by_endpoint(&mut conn, endpoint).await.unwrap()
        }
    };
    let first = api_keys::create(&db, &key("live")).await.unwrap();
    assert_eq!(live("live").await, Some(first));
    assert!(matches!(
        api_keys::create(&db, &key("live")).await,
        Err(api_keys::CreateError::Taken)
    ));
    sqlx::query("update auth.api_keys set expires_at = now() - interval '1 second' where id = $1")
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(live("live").await, None);
    assert_eq!(live("nope").await, None);

    let second = api_keys::create(&db, &key("second")).await.unwrap();
    assert!(
        orgs::revoke_service_account_keys(&db, sa.id, by)
            .await
            .unwrap()
    );
    assert_eq!(live("second").await, None, "made before the revocation");
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let third = api_keys::create(&db, &key("third")).await.unwrap();
    assert_eq!(live("third").await, Some(third));
    assert!(
        api_keys::is_live(&db, third, Owner::ServiceAccount(sa.id))
            .await
            .unwrap()
    );
    assert!(
        !api_keys::is_live(&db, second, Owner::ServiceAccount(sa.id))
            .await
            .unwrap()
    );

    assert!(orgs::delete_service_account(&db, sa.id, by).await.unwrap());
    assert_eq!(live("third").await, None);
}

/// Users from before 0004 get their personal org from the migration.
#[sqlx::test(migrations = false)]
async fn migration_backfills_personal_orgs(pool: PgPool) {
    use sqlx::migrate::Migrate;
    let mut conn = pool.acquire().await.unwrap();
    conn.ensure_migrations_table("_sqlx_migrations")
        .await
        .unwrap();
    for m in anastro_db::MIGRATOR.iter().filter(|m| m.version < 4) {
        conn.apply("_sqlx_migrations", m).await.unwrap();
    }
    for name in ["Old Admin", "acme"] {
        sqlx::query("insert into auth.users (id, name) values ($1, $2)")
            .bind(Uuid::now_v7())
            .bind(name)
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    sqlx::query("insert into auth.orgs (id, name) values ($1, 'acme')")
        .bind(Uuid::now_v7())
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    anastro_db::MIGRATOR.run(&pool).await.unwrap();
    let names: Vec<(String,)> = sqlx::query_as(
        "select o.name from auth.orgs o join auth.org_members m on m.org_id = o.id \
         where o.personal_of = m.user_id and m.role = 'owner' order by o.name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let names: Vec<String> = names.into_iter().map(|(n,)| n).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"old-admin".to_owned()));
    assert!(names.iter().any(|n| n.starts_with("acme-")), "{names:?}");
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn destroyed_machines_dont_hold_a_project(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let by = "user:test";
    let org = orgs::find_org(&db, "alice").await.unwrap().unwrap().id;
    let Created::Created(project) = orgs::create_project(&db, org, "mdm", None, Some(alice), by)
        .await
        .unwrap()
    else {
        panic!("not created");
    };
    sqlx::query(
        "insert into machines.machines (id, project_id, name, owner_id, creator_kind, \
         creator_id, environment, cpus, memory_bytes, disk_bytes, state, desired_state) \
         values ($1, $2, 'gone', $3, 'user', $3, '\"base\"', 1, 1, 1, 'destroyed', 'destroyed')",
    )
    .bind(Uuid::now_v7())
    .bind(project.id)
    .bind(alice)
    .execute(&pool)
    .await
    .unwrap();
    let live = Uuid::now_v7();
    sqlx::query(
        "insert into machines.machines (id, project_id, name, owner_id, creator_kind, \
         creator_id, environment, cpus, memory_bytes, disk_bytes, state) \
         values ($1, $2, 'live', $3, 'user', $3, '\"base\"', 1, 1, 1, 'stopped')",
    )
    .bind(live)
    .bind(project.id)
    .bind(alice)
    .execute(&pool)
    .await
    .unwrap();

    assert_eq!(
        orgs::delete_project(&db, project.id, by).await.unwrap(),
        Delete::InUse
    );
    let left: i64 =
        sqlx::query_scalar("select count(*) from machines.machines where project_id = $1")
            .bind(project.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 2, "a refused delete keeps its destroyed machines");

    sqlx::query("update machines.machines set state = 'destroyed', desired_state = 'destroyed' where id = $1")
        .bind(live)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        orgs::delete_project(&db, project.id, by).await.unwrap(),
        Delete::Deleted
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn an_org_that_changes_while_it_goes_is_retried(pool: PgPool) {
    let db = Db::from(pool.clone());
    let alice = user(&pool, "alice").await;
    let by = "user:test";
    let Created::Created(org) = orgs::create_org(&db, "acme", alice).await.unwrap() else {
        panic!("not created");
    };
    let (lineage, workspace) = (Uuid::now_v7(), Uuid::now_v7());
    for sql in [
        "insert into dwfs.orgs (org_id) values ($1)",
        "insert into dwfs.lineages (id, org_id) values ($2, $1)",
        "insert into dwfs.workspaces (id, org_id, lineage_id, name) values ($3, $1, $2, 'ws')",
    ] {
        sqlx::query(sql)
            .bind(org.id)
            .bind(lineage)
            .bind(workspace)
            .execute(&pool)
            .await
            .unwrap();
    }
    // Something new holds its workspace, not a machine.
    sqlx::query("create table public.holds (workspace uuid references dwfs.workspaces (id))")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into public.holds values ($1)")
        .bind(workspace)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        orgs::delete_org(&db, org.id, by).await.unwrap(),
        Delete::Changed
    );
    sqlx::query("delete from public.holds")
        .execute(&pool)
        .await
        .unwrap();
    // A deadlock (with a GC pass, say) is retried too.
    sqlx::query(
        "create function public.deadlock() returns trigger language plpgsql as $$ \
         begin raise deadlock_detected; end $$",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "create trigger deadlock before delete on dwfs.orgs \
         for each row execute function public.deadlock()",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        orgs::delete_org(&db, org.id, by).await.unwrap(),
        Delete::Changed
    );
    sqlx::query("drop trigger deadlock on dwfs.orgs")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        orgs::delete_org(&db, org.id, by).await.unwrap(),
        Delete::Deleted
    );
}
