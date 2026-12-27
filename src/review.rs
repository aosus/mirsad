//! Opt-in Matrix review log. The source event identifies the example, the
//! bot's post identifies the controls, and each reaction is an audited command.
use std::{io::Write, sync::Arc};

use anyhow::{ensure, Context, Result};
use matrix_sdk::{
    event_handler::Ctx,
    ruma::{
        api::client::state::get_state_event_for_key::v3::{Request, StateEventFormat},
        events::{
            reaction::OriginalSyncReactionEvent,
            room::message::{
                ImageMessageEventContent, MessageType, ReplacementMetadata, RoomMessageEventContent,
            },
            StateEventType,
        },
        OwnedEventId, RoomId, UserId,
    },
    Client, Room, RoomState,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use tracing::warn;

use crate::{matrix::AppState, store::Store};

pub(crate) struct Sample<'a> {
    pub room: &'a str,
    pub event: &'a str,
    pub author: &'a str,
    pub body: &'a str,
    pub image_uri: Option<&'a str>,
    pub input: &'a Value,
}

impl Sample<'_> {
    pub fn archive(&self, db: &rusqlite::Connection) -> Result<i64> {
        db.execute(
            "INSERT INTO review_cases(room,event,author,body,image_uri,input)
             VALUES(?,?,?,?,?,?) ON CONFLICT(event) DO NOTHING",
            params![
                self.room,
                self.event,
                self.author,
                self.body,
                self.image_uri,
                self.input.to_string()
            ],
        )?;
        Ok(db.query_row(
            "SELECT id FROM review_cases WHERE event=? AND room=? AND author=?",
            [self.event, self.room, self.author],
            |r| r.get(0),
        )?)
    }
}

pub(crate) struct Run {
    id: i64,
    pub case_id: Option<i64>,
}

impl Store {
    pub(crate) fn record_scan(
        &self,
        sample: &Sample<'_>,
        report: bool,
        selected: bool,
        questions: &Value,
        metadata: Value,
    ) -> Result<Run> {
        let mut db = self.conn()?;
        let tx = db.transaction()?;
        let policy = questions.to_string();
        tx.execute(
            "INSERT OR IGNORE INTO review_policies(questions) VALUES(?)",
            [&policy],
        )?;
        tx.execute(
            "INSERT INTO review_runs(event,source,policy,metadata)
            SELECT ?,?,id,? FROM review_policies WHERE questions=?",
            params![
                sample.event,
                if report { "report" } else { "scan" },
                metadata.to_string(),
                policy
            ],
        )?;
        let id = tx.last_insert_rowid();
        let case_id = if selected || report {
            Some(sample.archive(&tx)?)
        } else {
            None
        };
        tx.commit()?;
        Ok(Run { id, case_id })
    }

    pub(crate) fn expire_scans(&self) -> Result<()> {
        self.conn()?.execute(
            "DELETE FROM review_runs WHERE ts < unixepoch() - 30*86400
            AND NOT EXISTS(SELECT 1 FROM review_cases WHERE event=review_runs.event)",
            [],
        )?;
        Ok(())
    }

    pub(crate) fn finish_run(
        &self,
        run: &Run,
        failures: &[String],
        ban_reason: Option<&str>,
    ) -> Result<()> {
        let mut db = self.conn()?;
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE review_runs SET failures=? WHERE id=?",
            params![json!(failures).to_string(), run.id],
        )?;
        if let (Some(id), Some(reason)) = (run.case_id, ban_reason) {
            tx.execute(
                "UPDATE review_cases SET ban_reason=? WHERE id=?",
                params![reason, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // Replaying a sync must never override a later correction.
    pub(crate) fn review_action(
        &self,
        id: i64,
        event: &str,
        reviewer: &str,
        action: &str,
    ) -> Result<bool> {
        Ok(self.conn()?.execute(
            "INSERT INTO review_actions(case_id,event,reviewer,action)
            VALUES(?,?,?,?) ON CONFLICT(event) DO NOTHING",
            params![id, event, reviewer, action],
        )? == 1)
    }

    fn case_for_post(&self, room: &str, post: &str) -> Result<Option<i64>> {
        Ok(self
            .conn()?
            .query_row(
                "SELECT id FROM review_cases WHERE mod_room=? AND post=?",
                [room, post],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Export only adjudicated examples. Strip author and room IDs from model
    /// input; the content itself can still contain personal information.
    pub fn export_reviewed(&self, mut out: impl Write) -> Result<()> {
        let db = self.conn()?;
        let mut stmt = db.prepare(
            "SELECT id,event,input,created,
            (SELECT action FROM review_actions WHERE case_id=review_cases.id
             AND action!='unban' ORDER BY id DESC LIMIT 1) AS verdict
            FROM review_cases WHERE verdict IN ('spam','legitimate') ORDER BY id",
        )?;
        let mut cases = stmt.query([])?;
        let mut runs = db.prepare(
            "SELECT source, ts, metadata, failures, questions
            FROM review_runs JOIN review_policies ON review_policies.id=review_runs.policy
            WHERE event=? ORDER BY review_runs.id",
        )?;
        while let Some(row) = cases.next()? {
            let mut input: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
            let header = if input.is_array() {
                &mut input[0]
            } else {
                &mut input
            };
            if let Some(obj) = header.as_object_mut() {
                obj.remove("author");
                obj.remove("room");
            }
            let verdict: String = row.get(4)?;
            let mut history = Vec::new();
            let mut original = None;
            let mut rs = runs.query([row.get::<_, String>(1)?])?;
            while let Some(r) = rs.next()? {
                let source: String = r.get(0)?;
                let mut run: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
                if source == "scan" && original.is_none() {
                    original = run["spam_hit"].as_bool();
                }
                run["source"] = json!(source);
                run["ts"] = json!(r.get::<_, i64>(1)?);
                // Failure text may include Matrix IDs. Keep it in the local audit log.
                run["completed_without_errors"] =
                    json!(r.get::<_, Option<String>>(3)?.map(|s| s == "[]"));
                run["questions"] = serde_json::from_str(&r.get::<_, String>(4)?)?;
                history.push(run);
            }
            let result = match (original, verdict.as_str()) {
                (None, _) => "no_original_scan",
                (Some(true), "spam") => "true_positive",
                (Some(true), _) => "false_positive",
                (Some(false), "spam") => "false_negative",
                (Some(false), _) => "true_negative",
            };
            writeln!(
                out,
                "{}",
                json!({"case":row.get::<_,i64>(0)?, "created":row.get::<_,i64>(3)?,
                "input":input,"label":verdict,"result":result,"runs":history})
            )?;
        }
        Ok(())
    }
}

fn action_for(key: &str) -> Option<&'static str> {
    match key.trim_end_matches('\u{fe0f}') {
        "✅" | "👍" => Some("spam"),
        "❌" | "👎" => Some("legitimate"),
        "🤔" => Some("uncertain"),
        "🔓" | "🕊" => Some("unban"),
        _ => None,
    }
}

pub(crate) async fn handle_reaction(
    ev: OriginalSyncReactionEvent,
    room: Room,
    client: Client,
    ctx: Ctx<Arc<AppState>>,
) {
    let cfg = &ctx.config.matrix;
    if room.state() != RoomState::Joined
        || Some(room.room_id().as_str()) != cfg.mod_room.as_deref()
        || !cfg.reviewer_ids.iter().any(|id| id == ev.sender.as_str())
        || Some(ev.sender.as_ref()) == client.user_id()
    {
        return;
    }
    let annotation = &ev.content.relates_to;
    let Some(action) = action_for(&annotation.key) else {
        return;
    };
    let _guard = ctx.review_lock.lock().await;
    if let Err(e) = process_action(&ctx, &client, &room, &ev, action).await {
        warn!("review reaction {} failed: {e:#}", ev.event_id);
        let _ = room
            .send(RoomMessageEventContent::notice_plain(format!(
                "تعذر تنفيذ الإجراء أو تحديث سجل المراجعة ({action}). يرجى التحقق من الحالة."
            )))
            .await;
    }
}

async fn process_action(
    state: &AppState,
    client: &Client,
    room: &Room,
    ev: &OriginalSyncReactionEvent,
    action: &str,
) -> Result<()> {
    let db = &state.store;
    let post = &ev.content.relates_to.event_id;
    let Some(id) = db.case_for_post(room.room_id().as_str(), post.as_str())? else {
        return Ok(());
    };
    if action == "unban" && state.config.policy.dry_run {
        return Ok(());
    }
    if !db.review_action(id, ev.event_id.as_str(), ev.sender.as_str(), action)? {
        return Ok(());
    }
    if action == "unban" {
        unban(state, client, id, ev.sender.as_str()).await?;
    }
    publish(state, client, id).await
}

fn verify_ban(event: &Value, bot: &str, author: &str, reason: &str) -> Result<()> {
    ensure!(
        event["sender"] == bot
            && event["state_key"] == author
            && event["content"]["membership"] == "ban"
            && event["content"]["reason"] == reason,
        "current membership does not match this Mirsad ban"
    );
    Ok(())
}

async fn unban(state: &AppState, client: &Client, id: i64, reviewer: &str) -> Result<()> {
    let (room_id, author, reason): (String, String, String) = state.store.conn()?.query_row(
        "SELECT room,author,ban_reason FROM review_cases WHERE id=? AND ban_reason IS NOT NULL AND unbanned_by IS NULL",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        state.config.room_monitored(&room_id),
        "source room no longer monitored"
    );
    let room_id = RoomId::parse(room_id)?;
    let room = client
        .get_room(&room_id)
        .context("source room unavailable")?;
    let user = UserId::parse(&author)?;
    // Fetch current state from the homeserver, never rely on cached membership.
    let mut request = Request::new(room_id, StateEventType::RoomMember, author.clone());
    request.format = StateEventFormat::Event;
    let response = client.send(request).await?;
    let member = serde_json::from_str(response.event_or_content.get())?;
    verify_ban(
        &member,
        client.user_id().context("not logged in")?.as_str(),
        &author,
        &reason,
    )?;
    room.unban_user(&user, Some("Mirsad moderator review"))
        .await?;
    state.store.conn()?.execute(
        "UPDATE review_cases SET unbanned_by=? WHERE id=?",
        params![reviewer, id],
    )?;
    Ok(())
}

// Caller holds review_lock so simultaneous corrections edit the same post in order.
pub(crate) async fn publish(state: &AppState, client: &Client, id: i64) -> Result<()> {
    let mod_id = state
        .config
        .matrix
        .mod_room
        .as_deref()
        .context("missing mod room")?;
    let room = client
        .get_room(&RoomId::parse(mod_id)?)
        .context("mod room unavailable")?;
    let (post, content) = card(&state.store, id, mod_id, state.config.policy.dry_run)?;
    if let Some(post) = post {
        room.send(content.make_replacement(ReplacementMetadata::new(post, None)))
            .await?;
    } else {
        let sent = room.send(content).await?;
        state.store.conn()?.execute(
            "UPDATE review_cases SET mod_room=?, post=? WHERE id=?",
            params![mod_id, sent.response.event_id.as_str(), id],
        )?;
    }
    Ok(())
}

fn card(
    store: &Store,
    id: i64,
    mod_id: &str,
    dry_run: bool,
) -> Result<(Option<OwnedEventId>, RoomMessageEventContent)> {
    let db = store.conn()?;
    let mut stmt = db.prepare(
        "SELECT event,room,author,body,image_uri,post,ban_reason,unbanned_by
        FROM review_cases WHERE id=? AND (mod_room IS NULL OR mod_room=?)",
    )?;
    let mut rows = stmt.query(params![id, mod_id])?;
    let row = rows.next()?.context("case unavailable in this mod room")?;
    let event: String = row.get(0)?;
    let mut text = format!(
        "🛡 مرصاد #{} · {} · {}\n",
        id,
        row.get::<_, String>(1)?,
        row.get::<_, String>(2)?
    );
    let latest = db.query_row(
        "SELECT metadata,failures,source FROM review_runs WHERE event=? ORDER BY id DESC LIMIT 1",
        [&event],
        |r| {
            let metadata: String = r.get(0)?;
            let failures: Option<String> = r.get(1)?;
            let source: String = r.get(2)?;
            Ok((metadata, failures, source))
        },
    ).optional()?;
    if let Some((meta, failures, source)) = latest {
        let m: Value = serde_json::from_str(&meta)?;
        text.push_str(&format!(
            "{} · {:.1}% / {:.1}% · {} · {}\n{}: {}\n",
            source,
            m["score"].as_f64().unwrap_or_default() * 100.,
            m["threshold"].as_f64().unwrap_or_default() * 100.,
            m["category"].as_str().unwrap_or_default(),
            m["model"].as_str().unwrap_or_default(),
            m["action"].as_str().unwrap_or_default(),
            match failures.as_deref() {
                Some("[]") => "اكتملت المعالجة",
                Some(_) => "⚠️ لم يكتمل الإجراء",
                None => "قيد المعالجة",
            }
        ));
    } else {
        text.push_str("لا يوجد فحص سابق مسجّل\n");
    }
    let body: String = row.get(3)?;
    let mut chars = body.chars();
    let excerpt: String = chars.by_ref().take(2400).collect();
    text.push_str(&format!("\n│ {}", excerpt.replace('\n', "\n│ ")));
    if chars.next().is_some() {
        text.push('…');
    }
    let verdict = db
        .query_row(
            "SELECT action,reviewer FROM review_actions
        WHERE case_id=? AND action!='unban' ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    text.push_str("\n\n");
    if let Some((action, user)) = verdict {
        let label = match action.as_str() {
            "spam" => "✅ سبام",
            "legitimate" => "❌ ليس سبام",
            _ => "🤔 غير متأكد",
        };
        text.push_str(&format!("{label} · {user}\n"));
    } else {
        text.push_str("⏳ بانتظار المراجعة\n");
    }
    text.push_str("✅/👍 سبام · ❌/👎 ليس سبام · 🤔 غير متأكد");
    if let Some(user) = row.get::<_, Option<String>>(7)? {
        text.push_str(&format!("\n🔓 أُلغِي الحظر بواسطة {user}"));
    } else if !dry_run && row.get::<_, Option<String>>(6)?.is_some() {
        text.push_str("\n🔓 إلغاء الحظر · 🕊️ عبر الجسر");
    }
    let content = match row.get::<_, Option<String>>(4)? {
        Some(uri) => {
            let mut image = ImageMessageEventContent::plain(text, uri.as_str().into());
            image.filename = Some("review-image".into());
            RoomMessageEventContent::new(MessageType::Image(image))
        }
        None => RoomMessageEventContent::text_plain(text),
    };
    Ok((
        row.get::<_, Option<String>>(5)?
            .map(TryInto::try_into)
            .transpose()?,
        content,
    ))
}

#[cfg(test)]
mod tests;
