use super::*;

#[tokio::test]
async fn sqlite_reports_a_non_database_file_without_changing_it() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("cron_jobs.db");
    let contents = b"not a database\n".repeat(300);
    tokio::fs::write(&db_path, &contents).await.unwrap();
    let persistence = SqliteJobPersistence::with_path(db_path.clone());

    assert!(matches!(
        persistence.load_jobs().await,
        Err(CronPersistenceError::Sqlite(message)) if message.contains("not a database")
    ));
    assert_eq!(tokio::fs::read(&db_path).await.unwrap(), contents);
}
