//! Prompts recorded before they are accepted, and what a gateway that starts again does with
//! them: a crash is the runtime dropped with its tasks, no shutdown path run, then a new
//! gateway over the same home.

use std::path::Path;

use rusqlite::Connection;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

use super::*;

/// A prompt whose turn panics once it has started (`Turn::run`).
pub(super) const PANIC_TURN: &str = "PANIC-TURN";

/// A model on a closed local port: a turn fails fast.
const CLOSED: &str = "http://127.0.0.1:9/v1";

/// A gateway over `home` whose model is at `api`, owning the home's admissions.
fn gateway(home: &Path, api: &str) -> Arc<Chat> {
    std::fs::write(
        home.join("config.yaml"),
        format!(
            "model:\n  default: m\n  provider: local\nproviders:\n  local:\n    api: {api}\n    \
             name: Local\n    api_mode: chat_completions\n"
        ),
    )
    .unwrap();
    let chat = Arc::new(Chat::new(
        hermes_config::load_config(home.to_str()).unwrap(),
    ));
    chat.claim_admissions();
    chat
}

/// A model that never answers: its listener accepts nothing, so a turn waits until it closes.
fn silent_model() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}/v1", listener.local_addr().unwrap());
    (listener, api)
}

fn canonical(id: u64) -> (Conn, UnboundedReceiver<Outgoing>) {
    let (outbox, events) = unbounded_channel();
    (Conn::new(id, outbox, true), events)
}

async fn create(chat: &Arc<Chat>, conn: &Conn) -> String {
    let snapshot = chat
        .call(
            conn,
            "session.create",
            json!({"request_id": uuid::Uuid::new_v4().to_string()}),
        )
        .await
        .unwrap();
    snapshot["session_id"].as_str().unwrap().to_string()
}

async fn submit(
    chat: &Arc<Chat>,
    conn: &Conn,
    session: &str,
    text: &str,
    submission: &str,
) -> Result<Value, RpcError> {
    chat.call(
        conn,
        "prompt.submit",
        json!({"session_id": session, "text": text, "submission_id": submission}),
    )
    .await
}

/// The next event of type `kind`, skipping others.
async fn next_event(events: &mut UnboundedReceiver<Outgoing>, kind: &str) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap_or_else(|_| panic!("a {kind} event within 10 s"))
            .expect("the session streams");
        let params = serde_json::from_str::<Value>(&frame.text).unwrap()["params"].clone();
        if params["type"] == kind {
            return params;
        }
    }
}

/// Each recorded admission's submission id, status and generation, in admission order.
fn rows(home: &Path) -> Vec<(String, String, Option<i64>)> {
    let db = Connection::open(home.join("desktop_admissions.db")).unwrap();
    let mut rows = db
        .prepare(
            "SELECT input_id, status, generation FROM desktop_admissions \
             ORDER BY session_id, sequence",
        )
        .unwrap();
    rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn sql(home: &Path, statement: &str) {
    Connection::open(home.join("desktop_admissions.db"))
        .unwrap()
        .execute_batch(statement)
        .unwrap();
}

/// Waits until `done` holds, for up to 10 seconds.
async fn eventually(what: &str, done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what} within 10 s");
}

fn settled(home: &Path) -> bool {
    rows(home)
        .iter()
        .all(|(_, status, _)| status != "queued" && status != "started")
}

/// The stock desktop resends a prompt with the same `submission_id` after a transport failure:
/// it gets the first receipt back, as the admission now stands, and the prompt runs once.
#[tokio::test]
async fn a_retried_submission_gets_its_receipt_and_runs_once() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    let first = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let again = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    assert_eq!(again["admission_id"], first["admission_id"], "{again}");
    assert_eq!(again["sequence"], first["sequence"], "{again}");
    assert_eq!(again["ref"]["session_id"], session.as_str(), "{again}");

    next_event(&mut events, "message.complete").await;
    eventually("the outcome is recorded", || settled(home.path())).await;
    let late = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    assert_eq!(late["admission_id"], first["admission_id"], "{late}");
    assert_eq!(
        (
            &late["status"],
            &late["outcome"],
            &late["execution_generation"]
        ),
        (&json!("terminal"), &json!("failed"), &json!(1)),
        "{late}"
    );

    let other = submit(&chat, &conn, &session, "different", "s-1").await;
    assert!(
        other
            .as_ref()
            .is_err_and(|(_, m)| m.contains("submission_id")),
        "{other:?}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    let starts = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|frame| frame.text.contains("message.start"))
        .count();
    assert_eq!(starts, 0, "no second run");
    assert_eq!(rows(home.path()).len(), 1);
}

/// A prompt whose admission cannot be written is refused, so the client never holds an
/// acceptance the gateway would lose; the session stays idle for the next one.
#[tokio::test]
async fn a_prompt_the_store_cannot_record_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let (_model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON desktop_admissions \
                  BEGIN SELECT RAISE(ABORT, 'disk full'); END;";
    sql(home.path(), refuse);
    let refused = submit(&chat, &conn, &session, "U1", "s-1")
        .await
        .unwrap_err();
    assert_eq!(refused.0, 5001, "{}", refused.1);
    // The store's own message, which can name a path, stays in the gateway's log.
    assert!(!refused.1.contains("disk full"), "{}", refused.1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(events.try_recv().is_err(), "nothing ran");

    sql(home.path(), "DROP TRIGGER refuse;");
    let taken = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    assert_eq!(taken["status"], "started", "{taken}");

    // Behind the running turn, too, a prompt that cannot be recorded is not queued.
    sql(home.path(), refuse);
    let refused = submit(&chat, &conn, &session, "U2", "s-2")
        .await
        .unwrap_err();
    assert_eq!(refused.0, 5001, "{}", refused.1);
    sql(home.path(), "DROP TRIGGER refuse;");
    let queued = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    assert_eq!(
        (&queued["status"], &queued["sequence"]),
        (&json!("queued"), &json!(2))
    );
}

/// A queued prompt whose start cannot be written is not run: its client gets an error, it is
/// recorded as failed, and the prompt behind it runs.
#[tokio::test]
async fn a_prompt_whose_start_cannot_be_recorded_is_not_run_and_the_next_runs() {
    let home = tempfile::tempdir().unwrap();
    let (model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let second = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    let third = submit(&chat, &conn, &session, "U3", "s-3").await.unwrap();
    assert_eq!(second["status"], "queued", "{second}");
    sql(
        home.path(),
        "CREATE TRIGGER no_start BEFORE UPDATE ON desktop_admissions \
         WHEN NEW.status = 'started' AND OLD.text = 'U2' \
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    );
    drop(model);

    next_event(&mut events, "message.complete").await;
    let refused = next_event(&mut events, "message.complete").await;
    assert_eq!(refused["admission_id"], second["admission_id"], "{refused}");
    assert_eq!(refused["payload"]["status"], "error", "{refused}");
    let error = refused["payload"]["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("not run") && !error.contains("injected"),
        "{refused}"
    );
    let started = next_event(&mut events, "message.start").await;
    assert_eq!(started["admission_id"], third["admission_id"], "{started}");

    eventually("every outcome is recorded", || settled(home.path())).await;
    let recorded = rows(home.path());
    assert_eq!(recorded[1], ("s-2".into(), "failed".into(), None));
    assert_eq!(recorded[2].1, "failed");
    assert_eq!(recorded[2].2, Some(3), "{recorded:?}");
}

/// A turn whose outcome cannot be written still answers its client; its admission stays
/// `started`, so a gateway that starts again reports it `unknown` rather than running it again.
#[tokio::test]
async fn a_turn_whose_outcome_cannot_be_recorded_is_unknown_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    sql(
        home.path(),
        "CREATE TRIGGER no_outcome BEFORE UPDATE ON desktop_admissions \
         WHEN NEW.status IN ('completed', 'failed') \
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    );
    let first = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let complete = next_event(&mut events, "message.complete").await;
    assert_eq!(complete["payload"]["status"], "error", "{complete}");
    eventually("the runner ends", || Arc::strong_count(&chat) == 1).await;
    assert_eq!(rows(home.path())[0].1, "started");
    drop(chat);

    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(2);
    let snapshot = chat
        .call(&conn, "session.resume", json!({"session_id": session}))
        .await
        .unwrap();
    let pending = &snapshot["pending"][0];
    assert_eq!(pending["admission_id"], first["admission_id"], "{snapshot}");
    assert_eq!(pending["status"], "unknown", "{snapshot}");
    assert_eq!(pending["execution_generation"], 1, "{snapshot}");
    assert_eq!(rows(home.path())[0].1, "unknown");
}

/// A crash with a turn mid-flight and prompts queued behind it: the started turn is reported
/// `unknown` and never run again, and the queued prompts run once each, in order, after the
/// gateway starts again.
#[test]
fn after_a_crash_queued_prompts_run_in_order_and_the_started_turn_is_unknown() {
    let home = tempfile::tempdir().unwrap();
    let (model, api) = silent_model();
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let crashed = runtime();
    let (session, receipts) = crashed.block_on(async {
        let chat = gateway(home.path(), &api);
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        let mut receipts = Vec::new();
        for n in 1..=3 {
            if n == 3 {
                // The last prompt takes an image, which must come back with it.
                use base64::Engine as _;
                let png = [
                    &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..],
                    b"image",
                ]
                .concat();
                let png = base64::engine::general_purpose::STANDARD.encode(png);
                chat.call(
                    &conn,
                    "image.attach_bytes",
                    json!({"session_id": session, "content_base64": png}),
                )
                .await
                .unwrap();
            }
            let text = format!("U{n}");
            let submission = format!("s-{n}");
            receipts.push(
                submit(&chat, &conn, &session, &text, &submission)
                    .await
                    .unwrap(),
            );
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        (session, receipts)
    });
    drop(crashed);
    drop(model);

    // The store, reopened, holds what the client was told.
    let started = |n: i64| ("s-1".to_string(), "started".to_string(), Some(n));
    let queued = |id: &str| (id.to_string(), "queued".to_string(), None);
    assert_eq!(
        rows(home.path()),
        [started(1), queued("s-2"), queued("s-3")]
    );

    runtime().block_on(async {
        let chat = gateway(home.path(), CLOSED);
        let (conn, mut events) = canonical(2);
        let snapshot = chat
            .call(&conn, "session.resume", json!({"session_id": session}))
            .await
            .unwrap();
        let pending: Vec<(&Value, &Value)> = snapshot["pending"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (&row["admission_id"], &row["status"]))
            .collect();
        assert_eq!(
            pending,
            [
                (&receipts[0]["admission_id"], &json!("unknown")),
                (&receipts[1]["admission_id"], &json!("queued")),
                (&receipts[2]["admission_id"], &json!("queued")),
            ],
            "{snapshot}"
        );
        for receipt in &receipts[1..] {
            let start = next_event(&mut events, "message.start").await;
            assert_eq!(start["admission_id"], receipt["admission_id"], "{start}");
            next_event(&mut events, "message.complete").await;
        }
        eventually("every outcome is recorded", || {
            rows(home.path())
                .iter()
                .all(|(_, s, _)| s != "queued" && s != "started")
        })
        .await;
        let retried = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
        assert_eq!(
            retried["admission_id"], receipts[1]["admission_id"],
            "{retried}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|frame| frame.text.contains("message.start")),
            "nothing ran again"
        );
        let saved = chat.history(&session).unwrap().unwrap();
        assert!(
            saved.iter().any(|row| {
                row["content"].as_str().is_some_and(|text| {
                    text.starts_with("U3") && text.contains("[Image attached at:")
                })
            }),
            "{saved:?}"
        );
    });
    let unknown = ("s-1".to_string(), "unknown".to_string(), Some(1));
    let failed = |id: &str, n| (id.to_string(), "failed".to_string(), Some(n));
    assert_eq!(
        rows(home.path()),
        [unknown, failed("s-2", 2), failed("s-3", 3)]
    );
}

/// A turn that panics records its outcome and answers its client with an error, and the
/// prompt queued behind it still runs.
#[tokio::test]
async fn a_turn_that_panics_records_its_outcome_and_the_next_prompt_runs() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    let live = chat.lock_sessions().get(&session).cloned().unwrap();
    let hold = chat.hold(&session, &live).expect("an idle session");
    let panics = submit(&chat, &conn, &session, PANIC_TURN, "s-1")
        .await
        .unwrap();
    let next = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    drop(hold);

    let complete = next_event(&mut events, "message.complete").await;
    assert_eq!(
        complete["admission_id"], panics["admission_id"],
        "{complete}"
    );
    assert_eq!(complete["payload"]["status"], "error", "{complete}");
    let start = next_event(&mut events, "message.start").await;
    assert_eq!(start["admission_id"], next["admission_id"], "{start}");
    next_event(&mut events, "message.complete").await;
    eventually("every outcome is recorded", || settled(home.path())).await;
    assert_eq!(
        rows(home.path()),
        [
            ("s-1".to_string(), "failed".to_string(), Some(1)),
            ("s-2".to_string(), "failed".to_string(), Some(2)),
        ]
    );
}

/// The test clock of [`settled_receipts_are_kept_7_days_and_at_most_1024`].
static NOW: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1_800_000_000);

fn test_now() -> i64 {
    NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// Settled admissions are kept for 7 days and at most 1,024 of them; waiting ones are kept.
#[test]
fn settled_receipts_are_kept_7_days_and_at_most_1024() {
    let home = tempfile::tempdir().unwrap();
    let mut store = admissions::Admissions::claim(home.path()).unwrap();
    store.now = test_now;
    let advance = |seconds| NOW.fetch_add(seconds, std::sync::atomic::Ordering::SeqCst);
    let prompt = |n: u64| Queued {
        owner: 0,
        text: format!("U{n}"),
        images: Vec::new(),
        admission: None,
        receipt: format!("a{n}"),
    };
    let ids = || -> Vec<String> {
        store
            .with(|db| {
                db.prepare("SELECT admission_id FROM desktop_admissions ORDER BY rowid")?
                    .query_map([], |row| row.get(0))?
                    .collect()
            })
            .unwrap()
    };
    store.insert("s", &prompt(1), 1, Some(1), None).unwrap();
    store.set("a1", "completed", None).unwrap();
    store.insert("s", &prompt(2), 2, None, None).unwrap();
    advance(admissions::KEEP_SECONDS);
    store.prune().unwrap();
    assert_eq!(ids(), ["a1", "a2"], "kept for exactly 7 days");
    advance(1);
    store.prune().unwrap();
    assert_eq!(ids(), ["a2"], "pruned after 7 days; a waiting one is kept");

    let mut seed = String::from("BEGIN;");
    for n in 3..=admissions::KEEP_RECEIPTS + 3 {
        seed.push_str(&format!(
            "INSERT INTO desktop_admissions (admission_id, session_id, canonical, sequence,              text, images, status, updated_at, digest)              VALUES ('a{n}', 's', 0, {n}, '', '[]', 'failed', {}, '');",
            test_now()
        ));
    }
    seed.push_str("COMMIT;");
    store.with(|db| db.execute_batch(&seed)).unwrap();
    store.prune().unwrap();
    let kept = ids();
    assert_eq!(kept.len(), admissions::KEEP_RECEIPTS as usize + 1);
    assert_eq!(&kept[..2], ["a2", "a4"], "the oldest receipt goes first");
}

/// Only one gateway records a home's prompts: a second one on the same home, or one that
/// cannot open the lock, keeps its prompts in memory and touches no row.
#[tokio::test]
async fn a_gateway_that_does_not_own_the_home_records_nothing() {
    let home = tempfile::tempdir().unwrap();
    let first = gateway(home.path(), CLOSED);
    let second = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    let session = create(&first, &conn).await;
    submit(&first, &conn, &session, "U1", "s-1").await.unwrap();
    let session = create(&second, &conn).await;
    submit(&second, &conn, &session, "U2", "s-2").await.unwrap();
    let texts: Vec<String> = rows(home.path()).into_iter().map(|r| r.0).collect();
    assert_eq!(texts, ["s-1"]);

    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir(elsewhere.path().join("desktop_admissions.lock")).unwrap();
    let third = gateway(elsewhere.path(), CLOSED);
    let session = create(&third, &conn).await;
    submit(&third, &conn, &session, "U3", "s-3").await.unwrap();
}

/// A store that cannot be read at start-up recovers nothing, and the gateway, which still owns
/// the home, refuses prompts it cannot record.
#[tokio::test]
async fn a_store_unreadable_at_start_up_refuses_prompts() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("desktop_admissions.db")).unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (outbox, _events) = unbounded_channel();
    let legacy = Conn::new(1, outbox, false);
    let session = chat.create(&legacy)["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let refused = chat
        .call(
            &legacy,
            "prompt.submit",
            json!({"session_id": session, "text": "U1"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.0, 5001, "{}", refused.1);
    let (conn, _events) = canonical(2);
    let session = create(&chat, &conn).await;
    let refused = submit(&chat, &conn, &session, "U1", "s-1")
        .await
        .unwrap_err();
    assert_eq!(refused.0, 5001, "{}", refused.1);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// The status and turn generation recorded for submission `input_id`.
fn admission(home: &Path, input_id: &str) -> (String, Option<i64>) {
    Connection::open(home.join("desktop_admissions.db"))
        .unwrap()
        .query_row(
            "SELECT status, generation FROM desktop_admissions WHERE input_id = ?1",
            [input_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// Stops a gateway over `home` as a crash does, with submission `s-1` running and `s-2`
/// waiting behind it; answers the session.
fn crash_with_a_prompt_waiting(home: &Path) -> String {
    let (model, api) = silent_model();
    let session = runtime().block_on(async {
        let chat = gateway(home, &api);
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
        session
    });
    drop(model);
    session
}

/// A model that sends back the model each request names, then refuses the request.
fn recording_model() -> (std::sync::mpsc::Receiver<String>, String) {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}/v1", listener.local_addr().unwrap());
    let (seen, models) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = std::io::BufReader::new(&stream);
            let (mut line, mut length) = (String::new(), 0);
            while reader.read_line(&mut line).unwrap() > 2 {
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap_or_default();
            if let Some(model) = request["model"].as_str() {
                let _ = seen.send(model.to_string());
            }
            let refusal = "HTTP/1.1 400 Bad Request\r\ncontent-length: 2\r\n\
                           content-type: application/json\r\nconnection: close\r\n\r\n{}";
            let _ = (&stream).write_all(refusal.as_bytes());
        }
    });
    (models, api)
}

async fn choose(chat: &Arc<Chat>, conn: &Conn, session: &str, model: &str) {
    chat.call(
        conn,
        "config.set",
        json!({"session_id": session, "key": "model", "value": model}),
    )
    .await
    .unwrap();
}

/// A prompt left waiting runs after a restart on the model its session chose, also when the
/// choice changed whilst it waited, as it would have run had the gateway not stopped.
#[test]
fn a_recovered_prompt_runs_on_the_model_its_session_chose() {
    let home = tempfile::tempdir().unwrap();
    let (silent, api) = silent_model();
    runtime().block_on(async {
        let chat = gateway(home.path(), &api);
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        choose(&chat, &conn, &session, "local:first").await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let queued = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
        assert_eq!(queued["status"], "queued", "{queued}");
        choose(&chat, &conn, &session, "local:chosen").await;
    });
    drop(silent);

    let (models, api) = recording_model();
    let model = runtime().block_on(async {
        let _chat = gateway(home.path(), &api);
        tokio::task::spawn_blocking(move || models.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
    });
    assert_eq!(model.as_deref(), Ok("chosen"));
}

/// A prompt left waiting longer than receipts are kept is not run after a restart: it is
/// recorded as failed, with no turn.
#[test]
fn a_prompt_left_waiting_past_the_receipt_window_is_not_run() {
    let home = tempfile::tempdir().unwrap();
    let session = crash_with_a_prompt_waiting(home.path());
    sql(
        home.path(),
        "UPDATE desktop_admissions SET updated_at = updated_at - 8 * 86400 \
         WHERE input_id = 's-2';",
    );
    runtime().block_on(async {
        let chat = gateway(home.path(), CLOSED);
        eventually("the prompt is settled", || {
            admission(home.path(), "s-2").0 == "failed"
        })
        .await;
        let (conn, _events) = canonical(2);
        let receipt = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
        assert_eq!(receipt["outcome"], "failed", "{receipt}");
        let error = receipt["error"].as_str().unwrap_or_default();
        assert!(error.contains("7 days"), "{receipt}");
    });
    assert_eq!(admission(home.path(), "s-2"), ("failed".into(), None));
}

/// A prompt left waiting whose images cannot be read back is not run without them after a
/// restart: it is recorded as failed, with no turn.
#[test]
fn a_recovered_prompt_whose_images_cannot_be_read_back_is_not_run() {
    let home = tempfile::tempdir().unwrap();
    crash_with_a_prompt_waiting(home.path());
    sql(
        home.path(),
        "UPDATE desktop_admissions SET images = 'garbled' WHERE input_id = 's-2';",
    );
    runtime().block_on(async {
        let _chat = gateway(home.path(), CLOSED);
        eventually("the prompt is settled", || {
            admission(home.path(), "s-2").0 == "failed"
        })
        .await;
    });
    assert_eq!(admission(home.path(), "s-2"), ("failed".into(), None));
}

/// A client that resends a prompt on a new connection, after a transport failure, sees its
/// turn's events there as the first connection does.
#[tokio::test]
async fn a_resend_on_a_new_connection_streams_its_turn() {
    let home = tempfile::tempdir().unwrap();
    let (model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    let first = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let (again, mut resent) = canonical(2);
    let receipt = submit(&chat, &again, &session, "U1", "s-1").await.unwrap();
    assert_eq!(receipt["admission_id"], first["admission_id"], "{receipt}");
    drop(model);
    let complete = next_event(&mut resent, "message.complete").await;
    assert_eq!(
        complete["admission_id"], first["admission_id"],
        "{complete}"
    );
}

/// Two first sends of one submission at once: the prompt runs once and both get its receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sends_of_one_submission_both_get_its_receipt() {
    let home = tempfile::tempdir().unwrap();
    let (_model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    // The session's queue holds 16 prompts: 1 runs and 15 wait.
    for round in 0..16 {
        let id = format!("s-{round}");
        let sends = [1, 2].map(|n| {
            let (chat, session, id) = (Arc::clone(&chat), session.clone(), id.clone());
            tokio::spawn(async move {
                let (conn, _events) = canonical(round * 2 + n);
                submit(&chat, &conn, &session, "same", &id).await
            })
        });
        let [a, b] = sends;
        let (a, b) = (a.await.unwrap().unwrap(), b.await.unwrap().unwrap());
        assert_eq!(a["admission_id"], b["admission_id"], "{a} {b}");
    }
}

/// Once a prompt's turn has ended, its text is in no file of the store, before and after its
/// row is pruned.
#[tokio::test]
async fn a_settled_prompts_text_is_in_no_file() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    let secret = "SECRET-0123456789abcdef-SECRET";
    let in_a_file = || {
        std::fs::read_dir(home.path())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("desktop_admissions.db")
            })
            .any(|entry| {
                let bytes = std::fs::read(entry.path()).unwrap();
                bytes
                    .windows(secret.len())
                    .any(|window| window == secret.as_bytes())
            })
    };
    submit(&chat, &conn, &session, secret, "s-1").await.unwrap();
    next_event(&mut events, "message.complete").await;
    eventually("the outcome is recorded", || settled(home.path())).await;
    assert!(!in_a_file(), "the settled prompt's text is kept");

    sql(
        home.path(),
        "UPDATE desktop_admissions SET updated_at = updated_at - 8 * 86400;",
    );
    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    next_event(&mut events, "message.complete").await;
    eventually("the old receipt is pruned", || rows(home.path()).len() == 1).await;
    assert!(!in_a_file(), "the pruned prompt's text is kept");
}

/// The store's files are the owner's alone.
#[cfg(unix)]
#[tokio::test]
async fn the_store_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let _chat = gateway(home.path(), CLOSED);
    for name in ["desktop_admissions.db", "desktop_admissions.lock"] {
        let mode = std::fs::metadata(home.path().join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

/// A gateway started as the last one stops waits briefly for its lock, then records.
#[tokio::test]
async fn a_gateway_waits_briefly_for_the_last_ones_lock() {
    let home = tempfile::tempdir().unwrap();
    let lock = std::fs::File::create(home.path().join("desktop_admissions.lock")).unwrap();
    lock.lock().unwrap();
    let stopping = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(lock);
    });
    let chat = gateway(home.path(), CLOSED);
    stopping.join().unwrap();
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    assert_eq!(rows(home.path()).len(), 1);
}

/// A prompt whose admission was removed whilst it waited (its session deleted) is not run.
#[tokio::test]
async fn a_waiting_prompt_whose_admission_was_removed_is_not_run() {
    let home = tempfile::tempdir().unwrap();
    let (model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let second = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    sql(
        home.path(),
        "DELETE FROM desktop_admissions WHERE input_id = 's-2';",
    );
    drop(model);
    next_event(&mut events, "message.complete").await;
    let refused = next_event(&mut events, "message.complete").await;
    assert_eq!(refused["admission_id"], second["admission_id"], "{refused}");
    let error = refused["payload"]["error"].as_str().unwrap_or_default();
    assert!(error.contains("not run"), "{refused}");
}

/// Pruning that fails is housekeeping: the prompt whose start it follows still runs.
#[tokio::test]
async fn a_prune_that_fails_does_not_stop_a_prompt() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U0", "s-0").await.unwrap();
    next_event(&mut events, "message.complete").await;
    eventually("the outcome is recorded", || settled(home.path())).await;
    sql(
        home.path(),
        "UPDATE desktop_admissions SET updated_at = updated_at - 8 * 86400;
         CREATE TRIGGER keep BEFORE DELETE ON desktop_admissions
         BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    );
    let live = chat.lock_sessions().get(&session).cloned().unwrap();
    let hold = chat.hold(&session, &live).expect("an idle session");
    let queued = submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    drop(hold);
    let start = next_event(&mut events, "message.start").await;
    assert_eq!(start["admission_id"], queued["admission_id"], "{start}");
}

/// An empty `submission_id` is no retry key: it is refused.
#[tokio::test]
async fn an_empty_submission_id_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    let refused = submit(&chat, &conn, &session, "U1", "").await.unwrap_err();
    assert_eq!(refused.0, 4001, "{}", refused.1);
    assert!(refused.1.contains("submission_id"), "{}", refused.1);
}

/// 2 first sends of one submission, the second reaching the store whilst the first's write
/// waits: the second is refused by the store and answers the first's receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_send_that_loses_the_race_to_record_answers_the_winners_receipt() {
    let home = tempfile::tempdir().unwrap();
    let (_model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    // Reads go on; the first send's insert waits for this write lock.
    let writer = Connection::open(home.path().join("desktop_admissions.db")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let sends = [1, 2].map(|n| {
        let (chat, session) = (Arc::clone(&chat), session.clone());
        tokio::spawn(async move {
            let (conn, _events) = canonical(10 + n);
            submit(&chat, &conn, &session, "same", "s-1").await
        })
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    writer.execute_batch("COMMIT;").unwrap();
    let [a, b] = sends;
    let (a, b) = (a.await.unwrap().unwrap(), b.await.unwrap().unwrap());
    assert_eq!(a["admission_id"], b["admission_id"], "{a} {b}");
    assert_eq!(rows(home.path()).len(), 1);
}

/// A model that the session's waiting prompts cannot be recorded to run on is not chosen.
#[tokio::test]
async fn a_model_its_waiting_prompts_cannot_record_is_not_chosen() {
    let home = tempfile::tempdir().unwrap();
    let (_model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    sql(
        home.path(),
        "CREATE TRIGGER no_model BEFORE UPDATE OF model ON desktop_admissions          BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    );
    let refused = chat
        .call(
            &conn,
            "config.set",
            json!({"session_id": session, "key": "model", "value": "local:chosen"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.0, 5001, "{}", refused.1);
    assert!(!refused.1.contains("injected"), "{}", refused.1);
    let live = chat.lock_sessions().get(&session).cloned().unwrap();
    assert_eq!(live.model(), None);
}

/// Every write reaches the disk with its journal's removal, and what a write removes or
/// replaces is overwritten in the file.
#[test]
fn the_store_syncs_each_commit_and_overwrites_what_it_removes() {
    let home = tempfile::tempdir().unwrap();
    let store = admissions::Admissions::claim(home.path()).unwrap();
    let pragma = |name: &str| {
        store
            .with(|db| db.pragma_query_value(None, name, |row| row.get::<_, i64>(0)))
            .unwrap()
    };
    // EXTRA is 3.
    assert_eq!((pragma("synchronous"), pragma("secure_delete")), (3, 1));
}

/// A gateway that stops during recovery, after the started turn became `unknown` and before
/// anything ran, leaves what the next start recovers.
#[test]
fn a_crash_during_recovery_leaves_the_same_prompts_to_recover() {
    let home = tempfile::tempdir().unwrap();
    crash_with_a_prompt_waiting(home.path());
    let recovered = || -> Vec<(Option<String>, String)> {
        admissions::Admissions::claim(home.path())
            .unwrap()
            .recover()
            .unwrap()
            .into_iter()
            .map(|row| (row.input_id, row.status))
            .collect()
    };
    let first = recovered();
    assert_eq!(
        first,
        [
            (Some("s-1".into()), "unknown".into()),
            (Some("s-2".into()), "queued".into())
        ]
    );
    assert_eq!(recovered(), first);
}

/// A waiting prompt whose start cannot be recorded, nor its failure, stays waiting in the
/// store: its client is told it did not run, and it runs once after a restart.
#[test]
fn a_prompt_whose_start_and_failure_cannot_be_recorded_runs_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    runtime().block_on(async {
        let (model, api) = silent_model();
        let chat = gateway(home.path(), &api);
        let (conn, mut events) = canonical(1);
        let session = create(&chat, &conn).await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let second = submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
        sql(
            home.path(),
            "CREATE TRIGGER frozen BEFORE UPDATE ON desktop_admissions              WHEN OLD.input_id = 's-2' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
        drop(model);
        next_event(&mut events, "message.complete").await;
        let refused = next_event(&mut events, "message.complete").await;
        assert_eq!(refused["admission_id"], second["admission_id"], "{refused}");
    });
    assert_eq!(admission(home.path(), "s-2"), ("queued".into(), None));
    sql(home.path(), "DROP TRIGGER frozen;");
    runtime().block_on(async {
        let _chat = gateway(home.path(), CLOSED);
        eventually("the prompt runs", || {
            admission(home.path(), "s-2").0 == "failed"
        })
        .await;
    });
    // The session's only waiting prompt is its first turn after the restart.
    assert_eq!(admission(home.path(), "s-2"), ("failed".into(), Some(1)));
}
