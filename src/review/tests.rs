use super::*;

fn sample(event: &str) -> Sample<'_> {
    Sample {
        room: "!source:test",
        event,
        author: "@author:test",
        body: "هل هذه رسالة مزعجة؟",
        image_uri: None,
        input: &Value::Null,
    }
}

fn export(store: &Store) -> Vec<Value> {
    let mut out = vec![];
    store.export_reviewed(&mut out).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[test]
fn original_scan_survives_report_restart_and_corrections() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("review.db");
    let db = Store::open(path.to_str().unwrap())?;
    let input = json!([{"author":"@author:test","room":"!source:test","message":"صورة"},
        {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,AA=="}}]);
    let s = Sample {
        input: &input,
        image_uri: Some("mxc://test/example"),
        ..sample("$target")
    };
    let scan = db.record_scan(
        &s,
        false,
        false,
        &json!({"spam":"original"}),
        json!({"spam_hit":false}),
    )?;
    db.finish_run(&scan, &[], None)?;
    assert_eq!(scan.case_id, None);
    let report = db.record_scan(
        &s,
        true,
        false,
        &json!({"spam":"updated"}),
        json!({"spam_hit":true}),
    )?;
    let id = report.case_id.unwrap();
    db.finish_run(&report, &[], Some("Mirsad #1"))?;
    let db = Store::open(path.to_str().unwrap())?;
    assert!(export(&db).is_empty());
    db.review_action(id, "$first", "@mod:test", "spam")?;
    let rows = export(&db);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["result"], "false_negative");
    assert_eq!(rows[0]["runs"][0]["questions"]["spam"], "original");
    assert_eq!(rows[0]["runs"][1]["source"], "report");
    assert_eq!(rows[0]["input"][0], json!({"message":"صورة"}));
    assert_eq!(rows[0]["input"][1], input[1]);
    db.review_action(id, "$second", "@mod:test", "uncertain")?;
    assert!(!db.review_action(id, "$first", "@mod:test", "spam")?);
    assert!(export(&db).is_empty());
    db.review_action(id, "$third", "@mod:test", "legitimate")?;
    db.review_action(id, "$unlock", "@mod:test", "unban")?;
    assert_eq!(export(&db)[0]["result"], "true_negative");
    Ok(())
}

#[test]
fn skipped_messages_are_not_model_errors_and_only_unselected_scans_expire() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Store::open(tmp.path().join("db").to_str().unwrap())?;
    let id = sample("$skipped").archive(&db.conn()?)?;
    db.review_action(id, "$mark", "@mod:test", "spam")?;
    let run = db.record_scan(
        &sample("$flag"),
        false,
        true,
        &json!({}),
        json!({"spam_hit":true}),
    )?;
    db.finish_run(&run, &["ban failed".into()], None)?;
    let flagged = run.case_id.unwrap();
    db.review_action(flagged, "$correct", "@mod:test", "legitimate")?;
    db.record_scan(
        &sample("$other"),
        false,
        false,
        &json!({}),
        json!({"spam_hit":false}),
    )?;
    db.conn()?.execute("UPDATE review_runs SET ts=1", [])?;
    db.expire_scans()?;
    assert_eq!(
        db.conn()?
            .query_row("SELECT count(*) FROM review_runs", [], |r| r
                .get::<_, i64>(0))?,
        1
    );
    let rows = export(&db);
    assert_eq!(rows[0]["result"], "no_original_scan");
    assert_eq!(rows[1]["result"], "false_positive");
    assert_eq!(rows[1]["runs"][0]["completed_without_errors"], false);
    let (_, content) = card(&db, flagged, "!mods:test", false)?;
    let body = content.body();
    assert!(body.contains(sample("$flag").body));
    assert!(body.contains("❌ ليس سبام · @mod:test"));
    assert!(!body.contains("🔓"));
    Ok(())
}

#[test]
fn reject_stale_or_unrelated_bans() {
    let member = json!({"sender":"@bot:test","state_key":"@author:test",
        "content":{"membership":"ban","reason":"Mirsad #1"}});
    let check = |m: &Value| verify_ban(m, "@bot:test", "@author:test", "Mirsad #1");
    assert!(check(&member).is_ok());
    for (path, value) in [
        ("/sender", "@other:test"),
        ("/state_key", "@other:test"),
        ("/content/membership", "join"),
        ("/content/reason", "Mirsad #2"),
    ] {
        let mut changed = member.clone();
        *changed.pointer_mut(path).unwrap() = json!(value);
        assert!(check(&changed).is_err());
    }
}

#[tokio::test]
async fn matrix_reactions_edit_one_post_and_only_unban_once() -> Result<()> {
    use matrix_sdk::ruma::api::MatrixVersion;
    use wiremock::{
        matchers::{body_partial_json, method, path_regex},
        Mock, MockServer, ResponseTemplate,
    };
    let server = MockServer::start().await;
    Mock::given(path_regex(".*/state/m.room.encryption.*"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"errcode":"M_NOT_FOUND","error":"not encrypted"})),
        )
        .mount(&server)
        .await;
    Mock::given(path_regex(".*/sync$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "next_batch":"t1","rooms":{"join":{"!source:test":{},"!mods:test":{}}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(".*/send/m.room.message/.*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"event_id":"$post"})))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(path_regex(".*/state/m.room.member/.*"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"sender":"@bot:test","state_key":"@author:test",
            "content":{"membership":"ban","reason":"Mirsad #1"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(".*/unban$"))
        .and(body_partial_json(json!({"user_id":"@author:test"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let client = Client::builder()
        .homeserver_url(server.uri())
        .server_versions([MatrixVersion::V1_11])
        .build()
        .await?;
    client
        .matrix_auth()
        .restore_session(
            serde_json::from_value(json!({
        "user_id":"@bot:test","device_id":"TEST","access_token":"test"}))?,
            Default::default(),
        )
        .await?;
    client.sync_once(Default::default()).await?;
    let tmp = tempfile::tempdir()?;
    let store = Store::open(tmp.path().join("db").to_str().unwrap())?;
    let run = store.record_scan(
        &sample("$target"),
        false,
        true,
        &json!({}),
        json!({"spam_hit":true}),
    )?;
    store.finish_run(&run, &[], Some("Mirsad #1"))?;
    let config = toml::from_str(
        r#"
        [matrix]
        user_id = "@bot:test"
        mod_room = "!mods:test"
        reviewer_ids = ["@mod:test"]
    "#,
    )?;
    let state = Arc::new(AppState {
        config,
        store,
        decider: crate::decider::DeciderClient::new(
            server.uri(),
            "test".into(),
            "key".into(),
            "test".into(),
            None,
            5,
        )?,
        questions: json!({}),
        spam_q: Default::default(),
        lang_q: Default::default(),
        cat_q: Default::default(),
        reports: Default::default(),
        review_lock: Default::default(),
        history_cache: Default::default(),
        power_cache: Default::default(),
        last_sync_ts: Default::default(),
        live: Default::default(),
    });
    let id = run.case_id.unwrap();
    publish(&state, &client, id).await?;
    let react = |room: &str, sender: &str, post: &str, event: &str, key: &str| {
        let ev = serde_json::from_value(json!({"type":"m.reaction","event_id":event,"origin_server_ts":1,
            "sender":sender,"content":{"m.relates_to":{"rel_type":"m.annotation","event_id":post,"key":key}}})).unwrap();
        handle_reaction(
            ev,
            client.get_room(&RoomId::parse(room).unwrap()).unwrap(),
            client.clone(),
            Ctx(state.clone()),
        )
    };
    react("!source:test", "@mod:test", "$post", "$wrongroom", "🔓").await;
    react("!mods:test", "@stranger:test", "$post", "$stranger", "🔓").await;
    react("!mods:test", "@mod:test", "$other", "$wrongtarget", "🔓").await;
    react("!mods:test", "@mod:test", "$post", "$ignore", "❤️").await;
    react("!mods:test", "@mod:test", "$post", "$correct", "❌").await;
    assert_eq!(export(&state.store)[0]["result"], "false_positive");
    assert!(card(&state.store, id, "!mods:test", false)?
        .1
        .body()
        .contains("🔓 إلغاء الحظر"));
    for _ in 0..2 {
        react("!mods:test", "@mod:test", "$post", "$unlock", "🔓").await;
    }
    assert!(card(&state.store, id, "!mods:test", false)?
        .1
        .body()
        .contains("بواسطة @mod:test"));
    assert_eq!(export(&state.store)[0]["label"], "legitimate");
    let requests = server.received_requests().await.unwrap();
    let last = requests
        .iter()
        .rev()
        .find(|r| r.url.path().contains("/send/"))
        .unwrap();
    assert_eq!(
        last.body_json::<Value>()?["m.relates_to"]["event_id"],
        "$post"
    );
    Ok(())
}

#[test]
fn review_requires_individual_ids_and_skips_the_private_room() {
    let mut config: crate::config::AppConfig = toml::from_str("").unwrap();
    assert!(config.matrix.reviewer_ids.is_empty());
    config.matrix.reviewer_ids.push("@mod:test".into());
    assert!(config.validate().is_err());
    config.matrix.mod_room = Some("!private:test".into());
    assert!(config.validate().is_ok());
    assert!(!config.room_monitored("!private:test"));
    assert!(config.room_monitored("!public:test"));
    config.matrix.reviewer_ids.push("@*:test".into());
    assert!(config.validate().is_err());
    assert_eq!(action_for("🕊️"), Some("unban"));
    assert_eq!(action_for("👎"), Some("legitimate"));
    assert_eq!(action_for("👍"), Some("spam"));
    assert_eq!(action_for("🤔"), Some("uncertain"));
}
