//! `anastroctl project notes`: a project's shared notes (§15.3). `show`
//! prints them as Markdown, `append` adds a paragraph live, over the
//! WebSocket the web UI edits them on (as one more editor, with Yjs), and
//! `agents on|off` lets the project's agents read them, or not.

use anastro_api_types::orgs::ProjectNotes;
use anastro_iroh_transport::{API_ALPN, Method, build, header, upgraded};
use anyhow::{Context as _, bail};
use clap::{Subcommand, ValueEnum};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::json;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as Ws;
use tokio_tungstenite::tungstenite::protocol::Role;
use uuid::Uuid;
use yrs::sync::{Message, MessageReader, SyncMessage};
use yrs::types::xml::{XmlElementPrelim, XmlFragment, XmlTextPrelim};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{Doc, ReadTxn, Text, Transact, Update};

use crate::orgs::{org, project};
use crate::remote::{self, Session};

#[derive(Subcommand)]
pub enum NotesCmd {
    /// Print them, as Markdown (the default).
    #[command(alias = "show")]
    Get,
    /// Add a paragraph at the end, live: whoever has them open sees it.
    Append { text: String },
    /// Let the project's agents read them, or not.
    Agents {
        #[arg(value_enum)]
        to: OnOff,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

pub async fn notes(
    session: &Session,
    flag: Option<&str>,
    project_name: &str,
    cmd: Option<NotesCmd>,
) -> anyhow::Result<()> {
    let o = org(session, flag).await?;
    let p = project(session, &o, project_name).await?;
    let path = format!("/v1/projects/{}/notes", p.id);
    match cmd.unwrap_or(NotesCmd::Get) {
        NotesCmd::Get => {
            let n: ProjectNotes = session.call(None, Method::GET, &path, None).await?;
            print!("{}", n.text);
            eprintln!(
                "agents {} read them{}",
                if n.agent_access { "may" } else { "may not" },
                n.updated_by
                    .map(|by| format!("; last edited by {by}"))
                    .unwrap_or_default()
            );
        }
        NotesCmd::Agents { to } => {
            let on = matches!(to, OnOff::On);
            let _: serde_json::Value = session
                .call(
                    None,
                    Method::PATCH,
                    &path,
                    Some(&json!({ "agent_access": on })),
                )
                .await?;
            println!(
                "agents {} read {}'s notes",
                if on { "may" } else { "may not" },
                p.name
            );
        }
        NotesCmd::Append { text } => append(session, p.id, &text).await?,
    }
    Ok(())
}

/// Join the notes as an editor, take the document, add a paragraph, and
/// wait until `apid` has it (it answers a sync step only after what came before).
async fn append(session: &Session, project: Uuid, text: &str) -> anyhow::Result<()> {
    let mut last = None;
    for node in session.nodes(&[])? {
        let client = match session.client(&node, API_ALPN).await {
            Ok(c) => c,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        let mut req = build(
            Method::GET,
            &format!("/v1/projects/{project}/notes/live"),
            None,
        )?;
        let headers = req.headers_mut();
        let value = header::HeaderValue::from_static;
        headers.insert(header::CONNECTION, value("upgrade"));
        headers.insert(header::UPGRADE, value("websocket"));
        headers.insert(header::SEC_WEBSOCKET_VERSION, value("13"));
        headers.insert(
            header::SEC_WEBSOCKET_KEY,
            header::HeaderValue::from_str(&data_encoding::BASE64.encode(&key))?,
        );
        let resp = client.send_streaming(req).await?;
        if resp.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
            let status = resp.status().as_u16();
            let bytes = resp.into_body().collect().await?.to_bytes();
            bail!("{}: {}", node.name, remote::problem(status, &bytes));
        }
        let mut ws =
            WebSocketStream::from_raw_socket(upgraded(resp).await?, Role::Client, None).await;
        let doc = Doc::new();
        let fragment = doc.get_or_insert_xml_fragment("default");
        let ask = |doc: &Doc| {
            Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector())).encode_v1()
        };
        ws.send(Ws::Binary(ask(&doc).into())).await?;
        until_answered(&mut ws, &doc)
            .await
            .context("taking the notes")?;

        let before = doc.transact().state_vector();
        {
            let mut txn = doc.transact_mut();
            let p = fragment.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            let t = p.push_back(&mut txn, XmlTextPrelim::new(""));
            t.insert(&mut txn, 0, text);
        }
        let update = doc.transact().encode_state_as_update_v1(&before);
        ws.send(Ws::Binary(
            Message::Sync(SyncMessage::Update(update))
                .encode_v1()
                .into(),
        ))
        .await?;
        // Answered once the edit before it is kept.
        ws.send(Ws::Binary(ask(&doc).into())).await?;
        until_answered(&mut ws, &doc)
            .await
            .context("keeping the edit")?;
        ws.close(None).await.ok();
        return Ok(());
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("context has no nodes")))
}

/// Apply what `apid` sends, answering its sync steps, until it answers ours.
async fn until_answered<S>(ws: &mut WebSocketStream<S>, doc: &Doc) -> anyhow::Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(30), ws.next())
            .await
            .context("apid didn't answer in 30 s")?
            .context("the notes' socket closed")??;
        let Ws::Binary(bytes) = frame else { continue };
        let mut answered = false;
        let mut replies = Vec::new();
        let mut decoder = DecoderV1::from(bytes.as_ref());
        for msg in MessageReader::new(&mut decoder) {
            match msg? {
                Message::Sync(SyncMessage::SyncStep1(sv)) => {
                    let diff = doc.transact().encode_state_as_update_v1(&sv);
                    replies.push(Message::Sync(SyncMessage::SyncStep2(diff)).encode_v1());
                }
                Message::Sync(SyncMessage::SyncStep2(u)) => {
                    doc.transact_mut().apply_update(Update::decode_v1(&u)?)?;
                    answered = true;
                }
                Message::Sync(SyncMessage::Update(u)) => {
                    doc.transact_mut().apply_update(Update::decode_v1(&u)?)?;
                }
                _ => {}
            }
        }
        for r in replies {
            ws.send(Ws::Binary(r.into())).await?;
        }
        if answered {
            return Ok(());
        }
    }
}
