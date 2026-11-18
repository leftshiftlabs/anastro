//! Board notices (docs/board-automation.md §7): each said once per person
//! and what it's about (`dedupe`), unless they turned its kind off.

use std::collections::HashMap;

use time::OffsetDateTime;
use uuid::Uuid;

use crate::Db;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Notice {
    pub id: Uuid,
    pub user_id: Uuid,
    pub project_id: Uuid,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub link: String,
    pub card_id: Option<Uuid>,
    pub dedupe: String,
    pub created_at: OffsetDateTime,
    pub pushed_at: Option<OffsetDateTime>,
}

/// The setting a notice kind answers to.
pub fn setting_of(kind: &str) -> &'static str {
    match kind {
        "review" => "review",
        "changes" => "changes",
        "step_failed" | "blocked" => "step",
        "trigger_failed" | "trigger_skipped" | "trigger_disabled" => "trigger",
        _ => "source",
    }
}

/// Every setting, and whether it's on without one saved.
pub const SETTINGS: &[(&str, bool)] = &[
    ("review", true),
    ("review_any", false),
    ("changes", true),
    ("step", true),
    ("trigger", true),
    ("source", true),
];

pub struct NewNotice<'a> {
    pub user: Uuid,
    pub project: Uuid,
    pub kind: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub link: &'a str,
    pub card: Option<Uuid>,
    pub dedupe: &'a str,
}

/// Tell one person, once, unless they turned its kind off: whether it's new.
pub async fn add(db: &Db, n: NewNotice<'_>) -> Result<bool, sqlx::Error> {
    let mut conn = db.write().await?;
    Ok(sqlx::query(
        "insert into boards.notices (id, user_id, project_id, kind, title, body, link, card_id, dedupe) \
         select $1, $2, $3, $4, $5, $6, $7, $8, $9 \
         where not exists (select from boards.notice_settings s where s.user_id = $2 and s.kind = $10 and not s.enabled) \
         on conflict (user_id, dedupe) do nothing",
    )
    .bind(Uuid::now_v7())
    .bind(n.user)
    .bind(n.project)
    .bind(n.kind)
    .bind(n.title.chars().take(200).collect::<String>())
    .bind(n.body.chars().take(500).collect::<String>())
    .bind(n.link)
    .bind(n.card)
    .bind(n.dedupe)
    .bind(setting_of(n.kind))
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0)
}

/// The notices boards' state calls for, each made once: reviews waiting
/// (on named approvers, or on editors who asked to hear of any), changes
/// requested and steps failed (to whoever moved the card in). Notices older
/// than 30 days go. How many were made.
pub async fn scan(db: &Db) -> Result<u64, sqlx::Error> {
    let mut conn = db.write().await?;
    let card = "from boards.cards c join boards.columns k on k.id = c.column_id \
         join boards.boards b on b.id = c.board_id join auth.projects p on p.id = b.project_id and p.boards";
    let off = |kind: &str, who: &str| {
        format!(
            "not exists (select from boards.notice_settings s where s.user_id = {who} and s.kind = '{kind}' and not s.enabled)"
        )
    };
    let link = "'/projects/' || b.project_id || '/boards/' || b.id";
    let mut made = 0;
    let statements = [
        // A gate naming its approvers.
        format!(
            "insert into boards.notices (id, user_id, project_id, kind, title, body, link, card_id, dedupe) \
             select gen_random_uuid(), a.u, b.project_id, 'review', 'Review waiting: ' || c.title, \
               b.name || ' · ' || k.name, {link}, c.id, 'review:' || c.id || ':' || c.review_round \
             {card} cross join lateral (select x::uuid as u from jsonb_array_elements_text(k.gate -> 'approvers') x) a \
             where c.review = 'pending' and jsonb_typeof(k.gate -> 'approvers') = 'array' \
               and a.u is distinct from c.entered_by and {} \
               and not exists (select from boards.card_reviews r where r.card_id = c.id and r.round = c.review_round and r.user_id = a.u) \
             on conflict (user_id, dedupe) do nothing",
            off("review", "a.u")
        ),
        // A gate any editor may pass: those who asked.
        format!(
            "insert into boards.notices (id, user_id, project_id, kind, title, body, link, card_id, dedupe) \
             select gen_random_uuid(), m.user_id, b.project_id, 'review', 'Review waiting: ' || c.title, \
               b.name || ' · ' || k.name, {link}, c.id, 'review:' || c.id || ':' || c.review_round \
             {card} join auth.project_members m on m.project_id = b.project_id and m.role in ('editor', 'owner') \
             where c.review = 'pending' and k.gate is not null and jsonb_typeof(k.gate -> 'approvers') is distinct from 'array' \
               and m.user_id is distinct from c.entered_by \
               and exists (select from boards.notice_settings s where s.user_id = m.user_id and s.kind = 'review_any' and s.enabled) \
               and not exists (select from boards.card_reviews r where r.card_id = c.id and r.round = c.review_round and r.user_id = m.user_id) \
             on conflict (user_id, dedupe) do nothing"
        ),
        format!(
            "insert into boards.notices (id, user_id, project_id, kind, title, body, link, card_id, dedupe) \
             select gen_random_uuid(), coalesce(c.entered_by, c.created_by), b.project_id, 'changes', \
               'Changes requested: ' || c.title, b.name || ' · ' || k.name, {link}, c.id, \
               'changes:' || c.id || ':' || c.review_round \
             {card} where c.review = 'changes_requested' and coalesce(c.entered_by, c.created_by) is not null and {} \
             on conflict (user_id, dedupe) do nothing",
            off("changes", "coalesce(c.entered_by, c.created_by)")
        ),
        format!(
            "insert into boards.notices (id, user_id, project_id, kind, title, body, link, card_id, dedupe) \
             select gen_random_uuid(), coalesce(c.entered_by, c.created_by), b.project_id, 'step_failed', \
               'Step failed: ' || c.title, b.name || ' · ' || k.name, {link}, c.id, \
               'step_failed:' || c.id || ':' || floor(extract(epoch from t.updated_at)) \
             {card} join pi.threads t on t.thread_id = c.thread_id \
             where c.step in ('sent', 'running') and t.status = 'failed' and t.updated_at > c.updated_at \
               and coalesce(c.entered_by, c.created_by) is not null and {} \
             on conflict (user_id, dedupe) do nothing",
            off("step", "coalesce(c.entered_by, c.created_by)")
        ),
    ];
    for s in statements {
        made += sqlx::query(sqlx::AssertSqlSafe(s))
            .execute(&mut *conn)
            .await?
            .rows_affected();
    }
    sqlx::query("delete from boards.notices where created_at < now() - interval '30 days'")
        .execute(&mut *conn)
        .await?;
    Ok(made)
}

/// A person's notices, newest first, in one org or all.
pub async fn list(
    db: &Db,
    user: Uuid,
    org: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Notice>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_as(
        "select n.* from boards.notices n join auth.projects p on p.id = n.project_id \
         where n.user_id = $1 and ($2::uuid is null or p.org_id = $2) order by n.created_at desc limit $3",
    )
    .bind(user)
    .bind(org)
    .bind(limit)
    .fetch_all(&mut *conn)
    .await
}

/// Take a notice to push, newest hour only; older ones are let go.
pub async fn take_unpushed(db: &Db) -> Result<Option<Notice>, sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "update boards.notices set pushed_at = now() where pushed_at is null and created_at <= now() - interval '1 hour'",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query_as(
        "update boards.notices set pushed_at = now() where id = \
           (select id from boards.notices where pushed_at is null order by created_at limit 1 for update skip locked) \
         returning *",
    )
    .fetch_optional(&mut *conn)
    .await
}

/// A person's settings, with the defaults for those never saved.
pub async fn settings(db: &Db, user: Uuid) -> Result<HashMap<String, bool>, sqlx::Error> {
    let mut conn = db.read().await?;
    let saved: Vec<(String, bool)> =
        sqlx::query_as("select kind, enabled from boards.notice_settings where user_id = $1")
            .bind(user)
            .fetch_all(&mut *conn)
            .await?;
    let mut out: HashMap<String, bool> = SETTINGS
        .iter()
        .map(|(k, on)| ((*k).to_owned(), *on))
        .collect();
    out.extend(saved);
    Ok(out)
}

pub async fn set_setting(
    db: &Db,
    user: Uuid,
    kind: &str,
    enabled: bool,
) -> Result<(), sqlx::Error> {
    let mut conn = db.write().await?;
    sqlx::query(
        "insert into boards.notice_settings (user_id, kind, enabled) values ($1, $2, $3) \
         on conflict (user_id, kind) do update set enabled = excluded.enabled",
    )
    .bind(user)
    .bind(kind)
    .bind(enabled)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The project's owners: its own, and its org's owners and admins.
pub async fn project_owners(db: &Db, project: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut conn = db.read().await?;
    sqlx::query_scalar(
        "select user_id from auth.project_members where project_id = $1 and role = 'owner' \
         union select m.user_id from auth.org_members m join auth.projects p on p.org_id = m.org_id \
           where p.id = $1 and m.role in ('owner', 'admin')",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await
}
