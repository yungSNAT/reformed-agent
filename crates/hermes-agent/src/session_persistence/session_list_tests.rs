use super::SessionPersistence;

fn insert(store: &SessionPersistence, id: &str, platform: Option<&str>, created: &str, count: i64) {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO sessions (id, platform, created_at, updated_at, message_count)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![id, platform, created, count],
        )
        .unwrap();
}

fn ids(page: &super::SessionPage) -> Vec<&str> {
    page.sessions.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn a_page_is_newest_first_without_tool_runs_and_names_where_the_next_starts() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    insert(&store, "a", Some("cli"), "2030-12-01T10:00:01+00:00", 4);
    insert(&store, "b", None, "2030-12-01T10:00:02+00:00", -3);
    insert(&store, "c", Some("tool"), "2030-12-01T10:00:03+00:00", 1);
    insert(&store, "d", Some("cli"), "2030-12-01T10:00:02+00:00", 1);

    let first = store.list_session_page(2, 0).unwrap();
    assert_eq!(ids(&first), ["d", "b"]);
    assert_eq!(first.next_offset, Some(2));
    // A count that is not a count reads as none.
    assert_eq!(first.sessions[1].message_count, 0);
    assert_eq!(first.sessions[1].platform, None);
    let rest = store.list_session_page(2, 2).unwrap();
    assert_eq!(ids(&rest), ["a", "seed"]);
    assert_eq!(rest.next_offset, None);
    assert_eq!(rest.sessions[0].message_count, 4);
    assert_eq!(rest.sessions[0].platform.as_deref(), Some("cli"));
    // A limit that no count can follow still answers.
    let all = store.list_session_page(usize::MAX, usize::MAX).unwrap();
    assert!(all.sessions.is_empty() && all.next_offset.is_none());
}

#[test]
fn no_database_and_no_table_are_empty_pages_and_make_nothing() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let empty = store.list_session_page(5, 0).unwrap();
    assert!(empty.sessions.is_empty() && empty.next_offset.is_none());
    assert!(!store.db_path().exists());

    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch("CREATE TABLE other (id TEXT)")
        .unwrap();
    let empty = store.list_session_page(5, 0).unwrap();
    assert!(empty.sessions.is_empty() && empty.next_offset.is_none());
}

#[test]
fn a_file_that_is_not_a_database_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    std::fs::write(
        store.db_path(),
        "this is not a database file at all, just text",
    )
    .unwrap();
    let error = store.list_session_page(5, 0).unwrap_err().to_string();
    assert!(error.contains("Failed to list sessions"), "{error}");
}

#[test]
fn a_directory_in_the_databases_place_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    std::fs::create_dir(store.db_path()).unwrap();
    let error = store.list_session_page(5, 0).unwrap_err().to_string();
    assert!(error.contains("Failed to"), "{error}");
}
