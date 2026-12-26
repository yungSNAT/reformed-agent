// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! A session for a second window or a reconnecting client, on the legacy wire: `session.resume`
//! (attach to a live or saved session), `session.title` (read or set its title) and
//! `session.status` (inspect a live session), as
//! upstream's tui_gateway/methods_session.py answers them.
//!
//! Differences from upstream at `ae2a81cc`: resume serves a live session or its saved rows
//! only (no lookup by title, no compression tips, no lazy or deferred modes) and its reply has
//! no `started_at` and an `inflight` of null, and its `session_id` is the saved session's id, as
//! in `resumed` and `session_key` (this gateway mints no separate runtime id). A title is not
//! refused for being another session's (this store keeps no title index), one that cleans to
//! nothing is refused as missing rather than clearing the title, no `session.info` event
//! follows a title change, as this gateway's legacy wire sends none, and a title can be set
//! whilst a turn runs, as upstream allows (a turn's save keeps the title).
//!
//! A resume during a turn streams that turn's events from its subscription on. The events
//! sent before it are not replayed in the reply: each event carries its `seq`, so the client
//! asks `session.events.since` for them, and the turn's `message.complete` carries its whole
//! reply.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::{
    Chat, Handler, LiveSession, Reply, Request, RpcError, INVALID_PARAMS, SESSION_NOT_FOUND,
};

mod display_bounds;
#[cfg(test)]
mod display_bounds_tests;

// Upstream's codes: 4006 no session id, 4007 no such session to resume, 4021 no title, 4022 a
// title too long, 5000 the sessions database cannot be read on resume, 5007 a title cannot be
// read or stored.
const SESSION_ID_REQUIRED: i64 = 4006;
const RESUME_NOT_FOUND: i64 = 4007;
const TITLE_REQUIRED: i64 = 4021;
const TITLE_INVALID: i64 = 4022;
const RESUME_STORAGE: i64 = 5000;
const TITLE_STORAGE: i64 = 5007;

pub(super) const METHODS: &[(&str, Handler)] = &[
    ("session.resume", resume),
    ("session.title", title),
    ("session.status", status),
];

async fn saved_title(chat: &Chat, id: String) -> Result<Option<String>, RpcError> {
    // A request may be dropped on its first poll. Admit it before scheduling the store read.
    tokio::task::yield_now().await;
    chat.with_store(move |store| store.get_session_title(&id))
        .await
        .and_then(|read| read.map_err(|e| e.to_string()))
        .map_err(|e| (TITLE_STORAGE, e))
}

/// Both clients render the output directly. The configured model is the choice for the
/// session's next turn. The title is optional, including when its store cannot be read.
fn status(req: Request) -> Reply {
    Box::pin(async move {
        let id = match req.params.get("session_id") {
            Some(Value::String(id)) => id.as_str(),
            None | Some(Value::Null) => "",
            Some(_) => return Err((INVALID_PARAMS, "session_id must be a string".into())),
        };
        let live = req
            .chat
            .lock_sessions()
            .get(id)
            .cloned()
            .ok_or_else(|| (SESSION_NOT_FOUND, "session not found".into()))?;
        let title = saved_title(&req.chat, id.to_owned())
            .await
            .ok()
            .flatten()
            .and_then(|title| clean_title(&title).ok())
            .filter(|title| !title.is_empty())
            .map(|title| format!("\nTitle: {title}"))
            .unwrap_or_default();
        let selected = live.model();
        let model = selected
            .as_deref()
            .or_else(|| req.chat.model())
            .unwrap_or("not configured");
        let ((running, _, _), _) = live.status(id);
        let state = if running { "Yes" } else { "No" };
        Ok(
            json!({"output": format!("Session ID: {id}{title}\nConfigured model: {model}\nAgent Running: {state}")}),
        )
    })
}

fn session_id(params: &Map<String, Value>) -> Result<String, RpcError> {
    match params.get("session_id") {
        Some(Value::String(id)) if !id.is_empty() => Ok(id.clone()),
        None | Some(Value::Null | Value::String(_)) => {
            Err((SESSION_ID_REQUIRED, "session_id required".into()))
        }
        Some(_) => Err((INVALID_PARAMS, "session_id must be a string".into())),
    }
}

/// Session `id`'s saved user and assistant messages, read on the blocking pool.
async fn saved_rows(chat: &Arc<Chat>, id: &str) -> Result<Vec<Value>, RpcError> {
    let (reader, lookup) = (Arc::clone(chat), id.to_string());
    // A read that panics is a storage failure, as a store error is.
    match chat.with_store(move |_| reader.history(&lookup)).await {
        Ok(None) => Err((RESUME_NOT_FOUND, "session not found".into())),
        Ok(Some(Ok(rows))) => Ok(rows),
        Ok(Some(Err(e))) | Err(e) => Err((RESUME_STORAGE, e)),
    }
}

async fn saved_row_count(chat: &Chat, id: &str) -> Result<usize, RpcError> {
    if !super::valid_session_id(id) {
        return Err((RESUME_NOT_FOUND, "session not found".into()));
    }
    let lookup = id.to_string();
    chat.with_store(move |store| store.local_message_count(&lookup))
        .await
        .and_then(|read| read.map_err(|e| e.to_string()))
        .map_err(|e| (RESUME_STORAGE, e))?
        .ok_or_else(|| (RESUME_NOT_FOUND, "session not found".into()))
}

async fn resolve_resume_session(
    chat: &Arc<Chat>,
    id: &str,
    request: display_bounds::HistoryPageRequest,
) -> Result<Arc<LiveSession>, RpcError> {
    if let Some(session) = chat.lock_sessions().get(id).cloned() {
        return Ok(session);
    }
    let count = saved_row_count(chat, id).await?;
    // One made live during the read is taken as it is.
    let mut sessions = chat.lock_sessions();
    if let Some(session) = sessions.get(id) {
        return Ok(Arc::clone(session));
    }
    if count == 0 {
        return Err((RESUME_NOT_FOUND, "session not found".into()));
    }
    // A rejected cursor must not bring a saved session back to life.
    request.end(count)?;
    let session = chat.restore_session(id);
    sessions.insert(id.to_owned(), Arc::clone(&session));
    Ok(session)
}

/// Replaces each oversized inline image in a saved row's string `content` with a short notice,
/// for the canonical wire's snapshot.
pub(super) fn bound_inline_images(row: &mut Value) {
    display_bounds::bound_row_content(row, display_bounds::DEFAULT_MAX_INLINE_IMAGE_BYTES);
}

/// Attaches the connection to a live session, or to one saved earlier, and answers with its
/// saved messages (each with `text`, which the terminal UI reads, and `content`), oversized
/// inline images replaced: all of them unless the client pages with `limit` or `before`.
fn resume(req: Request) -> Reply {
    Box::pin(async move {
        let id = session_id(&req.params)?;
        let page_request = display_bounds::parse_page_request(&req.params)?;
        // Nothing changes before the first wait, so a handler dropped there (a busy
        // connection's) leaves no subscription.
        tokio::task::yield_now().await;
        let session = resolve_resume_session(&req.chat, &id, page_request).await?;
        // A turn can compress the history, even after a cold probe. Keep the cursor
        // check and the subscribed read on the same side of that turn's save.
        let publication = if page_request.before.is_some() {
            let guard = session.publication.lock().await;
            page_request.end(saved_row_count(&req.chat, &id).await?)?;
            Some(guard)
        } else {
            None
        };
        // The session streams to this connection before the rows that answer are read, so a
        // turn that ends meanwhile, on this or another connection, is not lost: its last
        // events follow this reply, and may repeat what the rows already hold. The
        // subscription stays on a failed read: the connection may have streamed it already.
        session.subscribe(req.conn.id, &req.conn.outbox);
        let rows = saved_rows(&req.chat, &id).await?;
        drop(publication);
        let ((running, _, _), _) = session.status(&id);
        let page = display_bounds::build_resume_page(rows, page_request)?;
        Ok(display_bounds::build_resume_reply(
            &id,
            page,
            req.chat.session_info(),
            running,
        ))
    })
}

/// Reads a live session's title (no `title`) or sets it. A session with no saved row yet gets
/// one now, holding the title, as upstream saves the row for an explicit title.
fn title(req: Request) -> Reply {
    Box::pin(async move {
        let id = session_id(&req.params)?;
        if !req.chat.lock_sessions().contains_key(&id) {
            return Err((SESSION_NOT_FOUND, "session not found".into()));
        }
        let Some(given) = req.params.get("title") else {
            let title = saved_title(&req.chat, id.clone()).await?;
            return Ok(json!({"title": title.unwrap_or_default(), "session_key": id}));
        };
        let title = match given {
            Value::String(title) => clean_title(title)?,
            Value::Null => String::new(),
            _ => return Err((INVALID_PARAMS, "title must be a string".into())),
        };
        if title.is_empty() {
            return Err((TITLE_REQUIRED, "title required".into()));
        }
        // A request its connection answers busy is dropped at its first poll: wait once here,
        // so the store write below is never queued for a request answered busy.
        tokio::task::yield_now().await;
        let model = req.chat.model().map(str::to_string);
        let (key, value) = (id.clone(), title.clone());
        req.chat
            .write_store(move |store| {
                if store.update_session_title(&key, &value)? {
                    return Ok(());
                }
                store.persist_session(
                    &key,
                    &[],
                    model.as_deref(),
                    Some("desktop"),
                    Some(&value),
                    None,
                )
            })
            .await
            .and_then(|saved| saved.map_err(|e| e.to_string()))
            .map_err(|e| (TITLE_STORAGE, e))?;
        Ok(json!({"pending": false, "title": title, "session_key": id}))
    })
}

/// Upstream's longest title, in characters (hermes_state.py `MAX_TITLE_LENGTH`).
pub(super) const MAX_TITLE_CHARS: usize = 100;

/// `text` without C0, DEL or C1 controls (tab, line breaks and U+0085 count as whitespace) or
/// zero-width, bidi-override, object-replacement and annotation characters, each run of
/// whitespace one space, trimmed: how a title is stored and how a listing shows a title, a
/// source and the start of a message.
pub(crate) fn visible_words(text: &str) -> String {
    let invisible = |c: &char| {
        matches!(c,
            '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'
            | '\u{7f}'..='\u{84}' | '\u{86}'..='\u{9f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}'
            | '\u{feff}' | '\u{fff9}'..='\u{fffc}')
    };
    let kept: String = text.chars().filter(|c| !invisible(c)).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `title` as upstream's `sanitize_title` stores it ([`visible_words`]); longer than
/// [`MAX_TITLE_CHARS`] is refused with 4022.
fn clean_title(title: &str) -> Result<String, RpcError> {
    let cleaned = visible_words(title);
    let length = cleaned.chars().count();
    if length > MAX_TITLE_CHARS {
        return Err((
            TITLE_INVALID,
            format!("Title too long ({length} chars, max {MAX_TITLE_CHARS})"),
        ));
    }
    Ok(cleaned)
}

#[cfg(test)]
#[path = "cold_resume_tests.rs"]
mod cold_resume_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Conn;

    #[tokio::test]
    async fn status_and_session_id_reject_missing_null_and_non_string_session_ids() {
        let chat = Arc::new(Chat::new(hermes_config::GatewayConfig::default()));
        let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
        let conn = Conn::new(1, outbox, false);

        for params in [
            Map::new(),
            serde_json::from_value::<Map<String, Value>>(json!({"session_id": null})).unwrap(),
        ] {
            let err = status(Request {
                chat: Arc::clone(&chat),
                conn: conn.clone(),
                params,
            })
            .await
            .unwrap_err();
            assert_eq!(err.0, SESSION_NOT_FOUND);
        }
        let non_string =
            serde_json::from_value::<Map<String, Value>>(json!({"session_id": 42})).unwrap();
        let err = status(Request {
            chat,
            conn,
            params: non_string.clone(),
        })
        .await
        .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS);

        for params in [
            Map::new(),
            serde_json::from_value::<Map<String, Value>>(json!({"session_id": null})).unwrap(),
            serde_json::from_value::<Map<String, Value>>(json!({"session_id": ""})).unwrap(),
        ] {
            assert_eq!(session_id(&params).unwrap_err().0, SESSION_ID_REQUIRED);
        }
        assert_eq!(session_id(&non_string).unwrap_err().0, INVALID_PARAMS);
    }
}
