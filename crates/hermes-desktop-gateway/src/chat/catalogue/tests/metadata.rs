use super::*;

#[tokio::test]
async fn a_damaged_row_does_not_hide_a_valid_chat_or_expose_a_bad_project() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "good", "Still readable");
    save(&store, "bad", "No date");
    let db = connection(&store).unwrap();
    db.execute_batch(
        "UPDATE sessions SET desktop_project=' bad ' WHERE id='good';
         UPDATE sessions SET updated_at='invalid', desktop_project=x'ff' WHERE id='bad';",
    )
    .unwrap();
    let page = catalogue(&gateway(home.path()), &client(|_| {}), json!({}), 0).await;
    assert_eq!(page["projects"], json!([]));
    assert_eq!(page["sessions"][0]["id"], "good");
    assert_eq!(page["sessions"][0]["project"], "");
    assert!(page["next_offset"].is_null());
}

#[tokio::test]
async fn damaged_picker_metadata_cannot_hide_a_valid_chat() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in [
        "good", "absent", "empty", "binary", "text", "negative", "limit", "flag",
    ] {
        save(&store, id, "Draft");
    }
    connection(&store)
        .unwrap()
        .execute_batch(
            "UPDATE sessions SET desktop_instance=NULL WHERE id='absent';
             UPDATE sessions SET desktop_instance='' WHERE id='empty';
             UPDATE sessions SET desktop_instance=x'ff' WHERE id='binary';
             UPDATE sessions SET desktop_revision='unknown' WHERE id='text';
             UPDATE sessions SET desktop_revision=-1 WHERE id='negative';
             UPDATE sessions SET desktop_revision=9223372036854775807 WHERE id='limit';
             UPDATE sessions SET desktop_pinned=2 WHERE id='flag';",
        )
        .unwrap();
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let params = json!({"catalogue":{}, "chat_view":"active", "limit":8});
    let page = chat.call(&conn, "session.list", params).await.unwrap();
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(page["sessions"][0]["id"], "good");
    assert!(page["next_offset"].is_null());
}

#[tokio::test]
async fn damaged_projects_are_unassigned_and_editable_without_losing_newer_changes() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let chat = gateway(home.path());
    let conn = client(|_| {});
    for id in ["binary", "padded", "invalid_utf8", "assigned"] {
        save(&store, id, "Draft");
    }
    connection(&store)
        .unwrap()
        .execute_batch(
            "UPDATE sessions SET desktop_project=CASE id
           WHEN 'binary' THEN x'ff'
           WHEN 'padded' THEN ' bad '
           WHEN 'invalid_utf8' THEN CAST(x'ff' AS TEXT)
           ELSE 'Valid' END;",
        )
        .unwrap();
    for (filter, count) in [(json!({}), 4), (json!({"project":""}), 3)] {
        let page = chat
            .call(&conn, "session.list", json!({"catalogue":filter,"limit":8}))
            .await
            .unwrap();
        assert_eq!(page["projects"], json!(["Valid"]));
        let rows = page["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), count);
        for row in rows {
            if row["id"] == "assigned" {
                assert_eq!(count, 4);
                assert_eq!(row["project"], "Valid");
            } else {
                assert_eq!(row["project"], "");
            }
        }
    }
    for id in ["binary", "padded", "invalid_utf8"] {
        let req = change(&store, id, "", "Moved");
        for _ in 0..2 {
            let result = chat
                .call(&conn, "session.project.set", req.clone())
                .await
                .unwrap();
            assert_eq!(result["project"], "Moved");
        }
        let stale = change(&store, id, "", "Other");
        assert_eq!(
            chat.call(&conn, "session.project.set", stale)
                .await
                .unwrap_err()
                .0,
            4091
        );
    }
    let after = catalogue(&chat, &conn, json!({"project":""}), 0).await;
    assert_eq!(after["sessions"], json!([]));
    assert_eq!(after["projects"], json!(["Moved", "Valid"]));
}

#[tokio::test]
async fn a_saved_title_suffix_is_searchable_without_extending_the_display_title() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "long", "No match in the preview");
    let shown = "é".repeat(100);
    assert!(store
        .update_session_title("long", &format!("{shown} Résumé"))
        .unwrap());
    let page = catalogue(
        &gateway(home.path()),
        &client(|_| {}),
        json!({"query":"RÉSUMÉ"}),
        0,
    )
    .await;
    assert_eq!(page["sessions"][0]["id"], "long");
    assert_eq!(page["sessions"][0]["title"], shown);
}

#[test]
fn a_short_page_does_not_load_previews_past_its_lookahead() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["new", "next", "old"] {
        save(&store, id, id);
    }
    let db = connection(&store).unwrap();
    // The oldest chat is only needed on a later page. Reading its content fails.
    db.execute_batch(
        "UPDATE sessions SET created_at=CASE id
           WHEN 'old' THEN '2021-01-01T00:00:00Z'
           WHEN 'next' THEN '2022-01-01T00:00:00Z'
           ELSE '2023-01-01T00:00:00Z' END;
         CREATE TEMP VIEW messages AS SELECT id,session_id,role,active,
            CASE WHEN session_id='old' THEN json('invalid') ELSE content END AS content
            FROM main.messages;",
    )
    .unwrap();
    let browse = || serde_json::from_value(json!({})).unwrap();
    let page = matches(&db, None, browse(), None, 1).unwrap();
    assert_eq!(page.sessions[0]["preview"], "new");
    assert_eq!(page.next.unwrap().1, "new");
    assert!(matches(&db, None, browse(), None, 3).is_err());
}
