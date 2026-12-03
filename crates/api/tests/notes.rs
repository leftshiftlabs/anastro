//! Project notes, edited live (§15.3), on real Postgres (`just test`): two
//! apids on one database, each with its own rooms, and editors speaking the
//! y-websocket protocol to them over WebSockets, with `yrs` as their Yjs.

use std::time::Duration;

use anastro_api::{AppState, ServeOptions, app};
use anastro_db::PgPool;
use anastro_iroh_transport::{EndpointId, Peer, SecretKey};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as Ws;
use tower::ServiceExt;
use uuid::Uuid;
use yrs::sync::{Message, MessageReader, SyncMessage};
use yrs::types::xml::{XmlElementPrelim, XmlFragment, XmlTextPrelim};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, ReadTxn, Text, Transact, Update};

fn apid(pool: &PgPool) -> Router {
    app(
        AppState {
            db: Some(pool.clone().into()),
            ..Default::default()
        },
        ServeOptions { ui_dir: None },
    )
}

async fn call(
    api: &Router,
    who: EndpointId,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let mut req = req
        .body(body.map_or(Body::empty(), |b| Body::from(b.to_string())))
        .unwrap();
    req.extensions_mut().insert(Peer(who));
    let res = api.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn user(pool: &PgPool, name: &str) -> (Uuid, EndpointId) {
    let key = SecretKey::generate().public();
    let mut tx = pool.begin().await.unwrap();
    let id = anastro_db::auth::create_user(&mut tx, name, None)
        .await
        .unwrap();
    anastro_db::auth::add_device(&mut tx, id, &key.to_string(), "laptop", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (id, key)
}

/// An editor's Yjs document, synced with the room over its socket.
struct Editor {
    doc: Doc,
    ws: tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
}

impl Editor {
    async fn open(api: &Router, who: EndpointId, project: &str) -> Self {
        let (client, server) = tokio::io::duplex(1 << 20);
        tokio::spawn(anastro_iroh_transport::serve_http(
            server,
            Peer(who),
            api.clone(),
        ));
        let url = format!("ws://anastro/v1/projects/{project}/notes/live");
        let (mut ws, _) = tokio_tungstenite::client_async(url, client).await.unwrap();
        let doc = Doc::new();
        doc.get_or_insert_xml_fragment("default");
        let sv = doc.transact().state_vector();
        ws.send(Ws::Binary(
            Message::Sync(SyncMessage::SyncStep1(sv)).encode_v1().into(),
        ))
        .await
        .unwrap();
        let mut e = Self { doc, ws };
        e.pump(Duration::from_millis(300)).await;
        e
    }

    /// Take what the room sends for `wait`: its updates, and its sync steps answered.
    async fn pump(&mut self, wait: Duration) {
        let deadline = tokio::time::Instant::now() + wait;
        while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, self.ws.next()).await {
            let Ws::Binary(bytes) = frame else { continue };
            let mut replies = Vec::new();
            let mut decoder = DecoderV1::from(bytes.as_ref());
            for msg in MessageReader::new(&mut decoder) {
                match msg.unwrap() {
                    Message::Sync(SyncMessage::SyncStep1(sv)) => {
                        let diff = self.doc.transact().encode_state_as_update_v1(&sv);
                        replies.push(Message::Sync(SyncMessage::SyncStep2(diff)).encode_v1());
                    }
                    Message::Sync(SyncMessage::SyncStep2(u) | SyncMessage::Update(u)) => {
                        self.doc
                            .transact_mut()
                            .apply_update(Update::decode_v1(&u).unwrap())
                            .unwrap();
                    }
                    _ => {}
                }
            }
            for r in replies {
                self.ws.send(Ws::Binary(r.into())).await.unwrap();
            }
        }
    }

    /// Type a paragraph at the end, and send the room the edit.
    async fn write(&mut self, text: &str) {
        let before = self.doc.transact().state_vector();
        {
            let fragment = self.doc.get_or_insert_xml_fragment("default");
            let mut txn = self.doc.transact_mut();
            let p = fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            let t = p.push_back(&mut txn, XmlTextPrelim::new(""));
            t.insert(&mut txn, 0, text);
        }
        let update = self.doc.transact().encode_state_as_update_v1(&before);
        self.ws
            .send(Ws::Binary(
                Message::Sync(SyncMessage::Update(update))
                    .encode_v1()
                    .into(),
            ))
            .await
            .unwrap();
    }

    fn text(&self) -> String {
        let txn = self.doc.transact();
        txn.get_xml_fragment("default")
            .map(|f| f.get_string(&txn))
            .unwrap_or_default()
    }

    /// Wait (taking what the room sends) until its text holds `want`.
    async fn sees(&mut self, want: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !self.text().contains(want) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "never saw {want:?}: {}",
                self.text()
            );
            self.pump(Duration::from_millis(100)).await;
        }
    }

    async fn close(mut self) {
        self.ws.close(None).await.ok();
    }
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn notes_are_edited_live_across_apids_and_compacted_when_everyone_leaves(pool: PgPool) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (one, two) = (apid(&pool), apid(&pool));
    let (_, alice) = user(&pool, "alice").await;
    let (_, bob) = user(&pool, "bob").await;
    let (_, vic) = user(&pool, "vic").await;
    call(
        &one,
        alice,
        Method::POST,
        "/v1/orgs",
        Some(json!({ "name": "acme" })),
    )
    .await;
    for (who, role) in [("bob", "member"), ("vic", "member")] {
        call(
            &one,
            alice,
            Method::PUT,
            &format!("/v1/orgs/acme/members/{who}"),
            Some(json!({ "role": role })),
        )
        .await;
    }
    let (_, project) = call(
        &one,
        alice,
        Method::POST,
        "/v1/projects",
        Some(json!({ "org": "acme", "name": "api" })),
    )
    .await;
    let project = project["id"].as_str().unwrap().to_owned();
    let members = format!("/v1/projects/{project}/members");
    call(
        &one,
        alice,
        Method::PUT,
        &format!("{members}/bob"),
        Some(json!({ "role": "editor" })),
    )
    .await;
    call(
        &one,
        alice,
        Method::PUT,
        &format!("{members}/vic"),
        Some(json!({ "role": "viewer" })),
    )
    .await;

    // Notes saved whole before they were live are where everyone starts.
    let legacy = json!({ "type": "doc", "content": [
        { "type": "heading", "attrs": { "level": 1 }, "content": [{ "type": "text", "text": "Plan" }] },
    ] });
    sqlx::query(
        "insert into notes.project_notes (project_id, content, version) values ($1, $2, 1)",
    )
    .bind(project.parse::<Uuid>().unwrap())
    .bind(&legacy)
    .execute(&pool)
    .await
    .unwrap();

    // Alice and Vic on one apid, Bob on the other.
    let mut a = Editor::open(&one, alice, &project).await;
    let mut b = Editor::open(&two, bob, &project).await;
    let mut v = Editor::open(&one, vic, &project).await;
    for e in [&mut a, &mut b, &mut v] {
        e.sees("Plan").await;
    }
    a.write("from alice").await;
    v.sees("from alice").await;
    b.sees("from alice").await;
    b.write("from bob").await;
    a.sees("from bob").await;
    v.sees("from bob").await;
    // A viewer's edit goes nowhere.
    v.write("from vic").await;
    a.pump(Duration::from_millis(500)).await;
    assert!(!a.text().contains("from vic"), "{}", a.text());

    // Kept as it's typed; Markdown for whoever reads them.
    let (status, notes) = call(
        &one,
        alice,
        Method::GET,
        &format!("/v1/projects/{project}/notes"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{notes}");
    assert_eq!(notes["text"], "# Plan\n\nfrom alice\n\nfrom bob\n");
    assert_eq!(notes["agent_access"], false);
    assert_eq!(notes["updated_by"], "bob");

    // Everyone leaves: the edits are compacted into the state.
    for e in [a, b, v] {
        e.close().await;
    }
    let pending = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("select count(*) from notes.project_note_updates")
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pending().await > 0 {
        assert!(tokio::time::Instant::now() < deadline, "never compacted");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // And come back as they were, from the compacted state.
    let mut again = Editor::open(&two, bob, &project).await;
    again.sees("from bob").await;
    assert!(
        again.text().contains("Plan") && again.text().contains("from alice"),
        "{}",
        again.text()
    );
    again.close().await;

    // Viewers can't let agents in; editors can.
    let settings = format!("/v1/projects/{project}/notes");
    let on = Some(json!({ "agent_access": true }));
    assert_eq!(
        call(&one, vic, Method::PATCH, &settings, on.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&one, bob, Method::PATCH, &settings, on).await.0,
        StatusCode::OK
    );
    assert_eq!(
        call(&one, vic, Method::GET, &settings, None).await.1["agent_access"],
        true
    );
}

#[sqlx::test(migrator = "anastro_db::MIGRATOR")]
async fn live_notes_recheck_mutations_account_identity_and_idle_authority(pool: PgPool) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let api = apid(&pool);
    let (alice_id, alice) = user(&pool, "alice").await;
    let (bob_id, bob) = user(&pool, "bob").await;
    let (replaced_id, replaced) = user(&pool, "replaced").await;
    let (idle_id, idle) = user(&pool, "idle").await;
    let (org, project) = (Uuid::now_v7(), Uuid::now_v7());
    sqlx::query("insert into auth.orgs (id, name) values ($1, $2)")
        .bind(org)
        .bind(format!("org-{org}"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("insert into auth.projects (id, org_id, name) values ($1, $2, 'notes')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await
        .unwrap();
    for user in [alice_id, bob_id, replaced_id, idle_id] {
        sqlx::query(
            "insert into auth.project_members (project_id, user_id, role) values ($1, $2, 'editor')",
        )
        .bind(project)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Losing editor access between frames rejects the update at the mutation
    // boundary even before the periodic idle check is due.
    let mut mutation = Editor::open(&api, alice, &project.to_string()).await;
    sqlx::query(
        "update auth.project_members set role = 'viewer' where project_id = $1 and user_id = $2",
    )
    .bind(project)
    .bind(alice_id)
    .execute(&pool)
    .await
    .unwrap();
    mutation.write("stale editor mutation").await;

    // Reassigning the enrolled key to another authorized account must not
    // turn the old socket into that account's capability.
    let mut replacement = Editor::open(&api, replaced, &project.to_string()).await;
    sqlx::query("update auth.devices set user_id = $2 where endpoint_id = $1")
        .bind(replaced.to_string())
        .bind(bob_id)
        .execute(&pool)
        .await
        .unwrap();
    replacement.write("replacement account mutation").await;

    // An idle socket closes without needing another client frame.
    let mut idle_socket = Editor::open(&api, idle, &project.to_string()).await;
    sqlx::query("update auth.devices set revoked_at = now() where endpoint_id = $1")
        .bind(idle.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(2), idle_socket.ws.next())
        .await
        .expect("revoked idle notes socket should close");
    assert!(matches!(
        ended,
        None | Some(Err(_)) | Some(Ok(Ws::Close(_)))
    ));

    tokio::time::sleep(Duration::from_millis(300)).await;
    let (status, stored) = call(
        &api,
        bob,
        Method::GET,
        &format!("/v1/projects/{project}/notes"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{stored}");
    let text = stored["text"].as_str().unwrap_or_default();
    assert!(!text.contains("stale editor mutation"), "{text}");
    assert!(!text.contains("replacement account mutation"), "{text}");
}
